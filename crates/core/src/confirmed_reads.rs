use std::collections::HashMap;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use store::ChatRecord;

/// The longest a read mark the server accepted outweighs a chat listing that does not show it.
const CONFIRMED_READ_GRACE: Duration = Duration::from_secs(300);

/// Read marks the server accepted from this app, by chat id. A chat listing fetched before the
/// read mark landed, or one that lags behind it, would otherwise bring the unread badge back.
#[derive(Default)]
pub(crate) struct ConfirmedReads(HashMap<String, (DateTime<Utc>, Instant)>);

impl ConfirmedReads {
    /// `read_up_to` is the last message time sent in the read mark.
    pub(crate) fn confirm(&mut self, chat_id: &str, read_up_to: DateTime<Utc>, now: Instant) {
        self.0.insert(chat_id.to_owned(), (read_up_to, now));
    }

    pub(crate) fn forget(&mut self, chat_id: &str) {
        self.0.remove(chat_id);
    }

    /// Raises a listed read mark that is older than a confirmed one; a listing that shows it
    /// ends the override. A message newer than the confirmed read mark still makes the chat
    /// unread.
    pub(crate) fn apply(&mut self, records: &mut [ChatRecord], now: Instant) {
        self.0.retain(|_, (_, confirmed_at)| {
            now.duration_since(*confirmed_at) < CONFIRMED_READ_GRACE
        });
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
}
