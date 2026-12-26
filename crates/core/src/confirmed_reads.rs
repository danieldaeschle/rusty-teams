use std::collections::HashMap;
use std::time::{Duration, Instant};

use chatsvc::ConversationState;
use chrono::{DateTime, Utc};
use store::ChatRecord;

/// The longest a read mark the server accepted outweighs a chat listing that does not show it.
const CONFIRMED_READ_GRACE: Duration = Duration::from_secs(300);

/// Read marks the server accepted from this app, by chat or channel id. A listing fetched before the
/// read mark landed, or one that lags behind it, would otherwise bring the unread badge back.
#[derive(Default)]
pub(crate) struct ConfirmedReads(HashMap<String, (DateTime<Utc>, Instant)>);

impl ConfirmedReads {
    /// `read_up_to` is the last message time sent in the read mark.
    pub(crate) fn confirm(&mut self, chat_id: &str, read_up_to: DateTime<Utc>, now: Instant) {
        self.0.insert(chat_id.to_owned(), (read_up_to, now));
    }

    /// The last message time of a read mark the server accepted lately.
    pub(crate) fn read_up_to(&self, chat_id: &str) -> Option<DateTime<Utc>> {
        self.0.get(chat_id).map(|(read_up_to, _)| *read_up_to)
    }

    pub(crate) fn forget(&mut self, chat_id: &str) {
        self.0.remove(chat_id);
    }

    /// Raises a listed read mark that is older than a confirmed one; a listing that shows it
    /// ends the override. A message newer than the confirmed read mark still makes the chat
    /// unread.
    pub(crate) fn apply(&mut self, records: &mut [ChatRecord], now: Instant) {
        self.drop_expired(now);
        for record in records.iter_mut() {
            let Some((read_up_to, _)) = self.0.get(&record.id).copied() else {
                continue;
            };
            if record
                .last_read_at
                .is_some_and(|listed| listed >= read_up_to)
            {
                self.0.remove(&record.id);
                continue;
            }
            record.last_read_at = Some(read_up_to);
            record.read_from_server = true;
            record.unread =
                record.unread && record.last_message_at.is_some_and(|at| at > read_up_to);
        }
    }

    /// The same for the read marks chatsvc lists: unread and mentions are worked out from them.
    /// States that show the read mark do not end it: a refresh with older ones may still be
    /// under way.
    pub(crate) fn apply_to_states(&mut self, states: &mut [ConversationState], now: Instant) {
        self.drop_expired(now);
        for state in states.iter_mut() {
            let Some((read_up_to, _)) = self.0.get(&state.id) else {
                continue;
            };
            state.read.consumed_until_ms = state
                .read
                .consumed_until_ms
                .max(read_up_to.timestamp_millis());
        }
    }

    fn drop_expired(&mut self, now: Instant) {
        self.0.retain(|_, (_, confirmed_at)| {
            now.duration_since(*confirmed_at) < CONFIRMED_READ_GRACE
        });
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
        confirmed.confirm("chat-1", at(10), now);
        let mut records = [listed(10, 2)];
        confirmed.apply(&mut records, now);
        assert!(!records[0].unread);
        assert_eq!(records[0].last_read_at, Some(at(10)));
    }

    #[test]
    fn a_newer_message_or_a_newer_listing_wins() {
        let now = Instant::now();
        let mut confirmed = ConfirmedReads::default();
        confirmed.confirm("chat-1", at(10), now);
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
    fn the_grace_ends_and_a_forgotten_read_no_longer_counts() {
        let now = Instant::now();
        let mut confirmed = ConfirmedReads::default();
        confirmed.confirm("chat-1", at(10), now);
        let mut records = [listed(10, 2)];
        confirmed.apply(&mut records, now + CONFIRMED_READ_GRACE);
        assert!(records[0].unread);

        confirmed.confirm("chat-1", at(10), now);
        confirmed.forget("chat-1");
        confirmed.apply(&mut records, now);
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
        confirmed.confirm("channel-1", at(10), now);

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
