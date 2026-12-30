use std::collections::HashMap;
use std::time::{Duration, Instant};

use chatsvc::ConversationState;
use chrono::{DateTime, Utc};
use store::ChatRecord;

/// The longest a read mark the server accepted outweighs a chat listing that does not show it.
const CONFIRMED_READ_GRACE: Duration = Duration::from_secs(300);

/// Read marks and unread marks the server accepted from this app, by chat or channel id. A listing
/// fetched before the mark landed, or one that lags behind it, would otherwise undo it.
#[derive(Default)]
pub(crate) struct ConfirmedReads {
    marks: HashMap<String, ConfirmedMark>,
    /// Whether the user has marked the chat as unread, for each chat listed so far.
    marked_unread: HashMap<String, bool>,
}

/// A chat that another device marked as unread, or whose mark it removed.
pub(crate) struct UnreadMark {
    pub(crate) chat_id: String,
    pub(crate) is_set: bool,
}

#[derive(Clone, Copy)]
struct ConfirmedMark {
    mark: Mark,
    /// As sent to the server, which other devices compare too.
    marked_at: DateTime<Utc>,
    confirmed_at: Instant,
}

#[derive(Clone, Copy)]
enum Mark {
    /// The last message time sent in the read mark.
    ReadUpTo(DateTime<Utc>),
    UnreadFrom(DateTime<Utc>),
}

impl ConfirmedReads {
    pub(crate) fn confirm(
        &mut self,
        chat_id: &str,
        read_up_to: DateTime<Utc>,
        marked_at: DateTime<Utc>,
        now: Instant,
    ) {
        self.marked_unread.insert(chat_id.to_owned(), false);
        self.insert(chat_id, Mark::ReadUpTo(read_up_to), marked_at, now);
    }

    pub(crate) fn confirm_unread(
        &mut self,
        chat_id: &str,
        unread_from: DateTime<Utc>,
        marked_at: DateTime<Utc>,
        now: Instant,
    ) {
        self.marked_unread.insert(chat_id.to_owned(), true);
        self.insert(chat_id, Mark::UnreadFrom(unread_from), marked_at, now);
    }

    fn insert(&mut self, chat_id: &str, mark: Mark, marked_at: DateTime<Utc>, now: Instant) {
        let mark = ConfirmedMark {
            mark,
            marked_at,
            confirmed_at: now,
        };
        self.marks.insert(chat_id.to_owned(), mark);
    }

    /// Whether the last listing, or a later mark from this app, has the chat marked as unread.
    pub(crate) fn is_marked_unread(&self, chat_id: &str) -> bool {
        self.marked_unread.get(chat_id) == Some(&true)
    }

    /// The last message time of a read mark the server accepted lately.
    pub(crate) fn read_up_to(&self, chat_id: &str) -> Option<DateTime<Utc>> {
        match self.marks.get(chat_id)?.mark {
            Mark::ReadUpTo(read_up_to) => Some(read_up_to),
            Mark::UnreadFrom(_) => None,
        }
    }

    /// Puts the confirmed marks over a listing that does not show them or something newer yet.
    /// Returns the chats another device has marked as unread since the last listing, and the
    /// marked ones it has read.
    pub(crate) fn apply(&mut self, records: &mut [ChatRecord], now: Instant) -> Vec<UnreadMark> {
        self.drop_expired(now);
        let mut changed_elsewhere = Vec::new();
        for record in records.iter_mut() {
            let confirmed = self.marks.get(&record.id).copied();
            let superseded = confirmed.is_none_or(|confirmed| confirmed.is_superseded_by(record));
            if superseded {
                self.marks.remove(&record.id);
                changed_elsewhere.extend(self.unread_mark_change(record));
                continue;
            }
            if let Some(confirmed) = confirmed {
                confirmed.put_over(record);
            }
        }
        changed_elsewhere
    }

    /// The mark as listed, when it was different before. The first listing of a chat changes
    /// nothing: its mark can be older than the start of the app.
    fn unread_mark_change(&mut self, record: &ChatRecord) -> Option<UnreadMark> {
        let is_set = record.marked_unread;
        let known = self.marked_unread.insert(record.id.clone(), is_set);
        (known == Some(!is_set)).then(|| UnreadMark {
            chat_id: record.id.clone(),
            is_set,
        })
    }

    /// The same for the read marks chatsvc lists: unread and mentions are worked out from them.
    /// States that show the read mark do not end it: a refresh with older ones may still be
    /// under way.
    pub(crate) fn apply_to_states(&mut self, states: &mut [ConversationState], now: Instant) {
        self.drop_expired(now);
        for state in states.iter_mut() {
            let Some(read_up_to) = self.read_up_to(&state.id) else {
                continue;
            };
            state.read.consumed_until_ms = state
                .read
                .consumed_until_ms
                .max(read_up_to.timestamp_millis());
        }
    }

    fn drop_expired(&mut self, now: Instant) {
        self.marks.retain(|_, confirmed| {
            now.duration_since(confirmed.confirmed_at) < CONFIRMED_READ_GRACE
        });
    }
}

impl ConfirmedMark {
    /// Whether the listing shows this mark, or a later one from another device.
    fn is_superseded_by(&self, record: &ChatRecord) -> bool {
        let changed_since = record
            .mark_changed_at
            .is_some_and(|at| at.timestamp_millis() >= self.marked_at.timestamp_millis());
        match self.mark {
            Mark::ReadUpTo(read_up_to) if !record.marked_unread => {
                record.last_read_at >= Some(read_up_to)
            }
            Mark::ReadUpTo(_) | Mark::UnreadFrom(_) => changed_since,
        }
    }

    fn put_over(&self, record: &mut ChatRecord) {
        record.read_from_server = true;
        match self.mark {
            Mark::ReadUpTo(read_up_to) => {
                record.last_read_at = Some(read_up_to);
                record.unread =
                    record.unread && record.last_message_at.is_some_and(|at| at > read_up_to);
                record.marked_unread = false;
            }
            Mark::UnreadFrom(unread_from) => {
                record.last_read_at = Some(unread_from);
                record.unread = true;
                record.marked_unread = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 6, 9, minute, 0).unwrap()
    }

    fn listed(last_message: u32, read: u32) -> ChatRecord {
        ChatRecord {
            id: "chat-1".into(),
            last_message_at: Some(at(last_message)),
            last_read_at: Some(at(read)),
            unread: last_message > read,
            read_from_server: true,
            ..ChatRecord::default()
        }
    }

    #[test]
    fn a_lagging_listing_keeps_the_confirmed_read() {
        let now = Instant::now();
        let mut confirmed = ConfirmedReads::default();
        confirmed.confirm("chat-1", at(10), at(11), now);
        let mut records = [listed(10, 2)];
        confirmed.apply(&mut records, now);
        assert!(!records[0].unread);
        assert_eq!(records[0].last_read_at, Some(at(10)));
    }

    fn listed_marked_unread(last_message: u32, marked: u32) -> ChatRecord {
        ChatRecord {
            unread: true,
            marked_unread: true,
            mark_changed_at: Some(at(marked)),
            ..listed(last_message, last_message - 1)
        }
    }

    #[test]
    fn a_lagging_listing_keeps_the_chat_marked_unread_until_one_shows_the_mark() {
        let now = Instant::now();
        let mut confirmed = ConfirmedReads::default();
        confirmed.confirm_unread("chat-1", at(9), at(11), now);

        let mut lagging = [listed(10, 10)];
        confirmed.apply(&mut lagging, now);
        assert!(lagging[0].unread);
        assert_eq!(lagging[0].last_read_at, Some(at(9)));

        confirmed.apply(&mut [listed_marked_unread(10, 11)], now);
        let mut read_elsewhere = [listed(10, 10)];
        confirmed.apply(&mut read_elsewhere, now);
        assert!(!read_elsewhere[0].unread);
    }

    #[test]
    fn a_read_on_another_device_ends_a_mark_that_no_listing_has_shown() {
        for (read_elsewhere, unread) in [(10, true), (12, false)] {
            let now = Instant::now();
            let mut confirmed = ConfirmedReads::default();
            confirmed.confirm_unread("chat-1", at(9), at(11), now);
            let mut records = [ChatRecord {
                mark_changed_at: Some(at(read_elsewhere)),
                ..listed(10, 10)
            }];
            let told = confirmed.apply(&mut records, now);
            assert_eq!(records[0].unread, unread, "read at minute {read_elsewhere}");
            assert_eq!(told.len(), usize::from(!unread));
        }
    }

    #[test]
    fn a_mark_as_unread_counts_against_a_confirmed_read_only_when_it_is_newer() {
        for (marked, unread) in [(10, false), (12, true)] {
            let now = Instant::now();
            let mut confirmed = ConfirmedReads::default();
            confirmed.confirm("chat-1", at(10), at(11), now);
            let mut records = [listed_marked_unread(10, marked)];
            confirmed.apply(&mut records, now);
            assert_eq!(records[0].unread, unread, "marked at minute {marked}");
        }
    }

    #[test]
    fn an_older_mark_as_unread_is_not_news_when_another_device_has_read_further() {
        let now = Instant::now();
        let mut confirmed = ConfirmedReads::default();
        confirmed.confirm("chat-1", at(10), at(11), now);
        let mut records = [listed_marked_unread(20, 10)];
        assert!(confirmed.apply(&mut records, now).is_empty());
        assert!(!records[0].marked_unread);
        assert!(!confirmed.is_marked_unread("chat-1"));
    }

    #[test]
    fn only_a_mark_changed_on_another_device_since_the_last_listing_is_told() {
        let now = Instant::now();
        let mut confirmed = ConfirmedReads::default();
        let told = |confirmed: &mut ConfirmedReads, record: ChatRecord| {
            let changes = confirmed.apply(&mut [record], now);
            changes.first().map(|change| change.is_set)
        };
        let marked = || listed_marked_unread(10, 11);
        let read = || listed(10, 10);
        assert_eq!(
            told(&mut confirmed, marked()),
            None,
            "marked before the start"
        );
        assert_eq!(told(&mut confirmed, read()), Some(false));
        assert_eq!(told(&mut confirmed, read()), None);
        assert_eq!(told(&mut confirmed, marked()), Some(true));
        assert_eq!(told(&mut confirmed, marked()), None);

        confirmed.confirm("chat-1", at(10), at(12), now);
        assert_eq!(told(&mut confirmed, read()), None, "read here");
        confirmed.confirm_unread("chat-1", at(9), at(13), now);
        let marked_here = listed_marked_unread(10, 13);
        assert_eq!(told(&mut confirmed, marked_here), None, "marked here");
    }

    #[test]
    fn a_newer_message_or_a_newer_listing_wins() {
        let now = Instant::now();
        let mut confirmed = ConfirmedReads::default();
        confirmed.confirm("chat-1", at(10), at(11), now);
        let mut records = [listed(20, 2), listed(20, 15)];
        records[1].id = "chat-1".into();
        confirmed.apply(&mut records, now);
        assert!(records[0].unread);
        assert_eq!(records[0].last_read_at, Some(at(10)));
        assert!(records[1].unread);
        assert_eq!(records[1].last_read_at, Some(at(15)));

        let mut lagging = [listed(10, 2)];
        confirmed.apply(&mut lagging, now);
        assert!(
            lagging[0].unread,
            "a listing that showed the read mark ends the override"
        );
    }

    #[test]
    fn the_grace_ends() {
        let now = Instant::now();
        let mut confirmed = ConfirmedReads::default();
        confirmed.confirm("chat-1", at(10), at(11), now);
        let mut records = [listed(10, 2)];
        confirmed.apply(&mut records, now + CONFIRMED_READ_GRACE);
        assert!(records[0].unread);
    }

    #[test]
    fn a_lagging_state_is_raised_even_after_a_newer_one_until_the_grace_ends() {
        let state = |read: u32| ConversationState {
            id: "channel-1".into(),
            read: chatsvc::ReadHorizon {
                consumed_until_ms: at(read).timestamp_millis(),
                last_message_ms: at(10).timestamp_millis(),
                ..chatsvc::ReadHorizon::default()
            },
            ..ConversationState::default()
        };
        let now = Instant::now();
        let mut confirmed = ConfirmedReads::default();
        confirmed.confirm("channel-1", at(10), at(11), now);

        let mut lagging = [state(2)];
        confirmed.apply_to_states(&mut lagging, now);
        assert!(!lagging[0].read.is_unread("me"));

        let mut newer = [state(12)];
        confirmed.apply_to_states(&mut newer, now);
        assert_eq!(
            newer[0].read.consumed_until_ms,
            at(12).timestamp_millis(),
            "a newer read mark stays"
        );
        let mut late = [state(2)];
        confirmed.apply_to_states(&mut late, now);
        assert!(!late[0].read.is_unread("me"));

        let mut expired = [state(2)];
        confirmed.apply_to_states(&mut expired, now + CONFIRMED_READ_GRACE);
        assert!(expired[0].read.is_unread("me"));
    }
}
