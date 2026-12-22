use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};

use crate::error::Result;
use crate::store::Store;
use crate::time::to_millis;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedCalendarEvent {
    pub key: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub payload: String,
}

impl Store {
    pub fn cached_calendar_events(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<String>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT payload FROM calendar_events WHERE start_at < ?1 AND end_at > ?2 \
             ORDER BY start_at ASC, end_at ASC",
        )?;
        let payloads = statement
            .query_map(params![to_millis(to), to_millis(from)], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(payloads)
    }

    pub fn replace_calendar_events(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        events: &[CachedCalendarEvent],
        keep: (DateTime<Utc>, DateTime<Utc>),
    ) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        transaction.execute(
            "DELETE FROM calendar_events \
             WHERE (start_at < ?1 AND end_at > ?2) OR end_at < ?3 OR start_at > ?4",
            params![
                to_millis(to),
                to_millis(from),
                to_millis(keep.0),
                to_millis(keep.1)
            ],
        )?;
        {
            let mut insert = transaction.prepare_cached(
                "INSERT OR REPLACE INTO calendar_events (event_key, start_at, end_at, payload) \
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for event in events {
                insert.execute(params![
                    event.key,
                    to_millis(event.start),
                    to_millis(event.end),
                    event.payload,
                ])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// The cached payload of one event, by its key.
    pub fn cached_calendar_event(&self, key: &str) -> Result<Option<String>> {
        let connection = self.read()?;
        let mut statement = connection
            .prepare_cached("SELECT payload FROM calendar_events WHERE event_key = ?1")?;
        let mut rows = statement.query(params![key])?;
        Ok(match rows.next()? {
            Some(row) => Some(row.get(0)?),
            None => None,
        })
    }

    /// Rewrites the payload of a cached event with what `change` makes of it. The row is read and
    /// written under the write lock, so no save comes between. `None` from `change`, or an event
    /// no longer cached, writes nothing.
    pub fn change_cached_calendar_event(
        &self,
        key: &str,
        change: impl FnOnce(&str) -> Option<String>,
    ) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        let payload: Option<String> = transaction
            .query_row(
                "SELECT payload FROM calendar_events WHERE event_key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(changed) = payload.as_deref().and_then(change) {
            transaction.execute(
                "UPDATE calendar_events SET payload = ?2 WHERE event_key = ?1",
                params![key, changed],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn clear_calendar_events(&self) -> Result<()> {
        let connection = self.lock()?;
        connection.execute("DELETE FROM calendar_events", [])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, TimeZone, Utc};

    use super::CachedCalendarEvent;
    use crate::store::Store;

    fn event(key: &str, day: u32, payload: &str) -> CachedCalendarEvent {
        let start = Utc.with_ymd_and_hms(2026, 12, day, 9, 0, 0).unwrap();
        CachedCalendarEvent {
            key: key.to_owned(),
            start,
            end: start + Duration::hours(1),
            payload: payload.to_owned(),
        }
    }

    #[test]
    fn a_range_reads_back_what_was_saved_for_it() {
        let store = Store::open_in_memory().unwrap();
        let from = Utc.with_ymd_and_hms(2026, 12, 7, 0, 0, 0).unwrap();
        let to = from + Duration::days(7);
        let keep = (from - Duration::days(90), to + Duration::days(365));
        store
            .replace_calendar_events(
                from,
                to,
                &[event("b", 9, "second"), event("a", 8, "first")],
                keep,
            )
            .unwrap();
        assert_eq!(
            store.cached_calendar_events(from, to).unwrap(),
            vec!["first".to_owned(), "second".to_owned()]
        );
        let next_week = to + Duration::days(7);
        assert!(
            store
                .cached_calendar_events(to, next_week)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn one_cached_event_reads_and_rewrites_by_its_key() {
        let store = Store::open_in_memory().unwrap();
        let from = Utc.with_ymd_and_hms(2026, 12, 7, 0, 0, 0).unwrap();
        let to = from + Duration::days(7);
        let keep = (from - Duration::days(90), to + Duration::days(365));
        let saved = [event("a", 8, "first"), event("b", 9, "second")];
        store
            .replace_calendar_events(from, to, &saved, keep)
            .unwrap();
        assert_eq!(
            store.cached_calendar_event("a").unwrap().as_deref(),
            Some("first")
        );
        store
            .change_cached_calendar_event("a", |payload| Some(format!("{payload}, changed")))
            .unwrap();
        // Nothing to change leaves the row.
        store.change_cached_calendar_event("b", |_| None).unwrap();
        assert_eq!(
            store.cached_calendar_events(from, to).unwrap(),
            vec!["first, changed".to_owned(), "second".to_owned()]
        );
    }

    #[test]
    fn a_new_load_drops_events_gone_from_the_range_and_keeps_other_ranges() {
        let store = Store::open_in_memory().unwrap();
        let from = Utc.with_ymd_and_hms(2026, 12, 7, 0, 0, 0).unwrap();
        let to = from + Duration::days(7);
        let keep = (from - Duration::days(90), to + Duration::days(365));
        store
            .replace_calendar_events(
                from,
                to,
                &[event("a", 8, "first"), event("b", 9, "second")],
                keep,
            )
            .unwrap();
        store
            .replace_calendar_events(to, to + Duration::days(7), &[event("c", 15, "later")], keep)
            .unwrap();
        store
            .replace_calendar_events(from, to, &[event("b", 9, "moved")], keep)
            .unwrap();
        assert_eq!(
            store.cached_calendar_events(from, to).unwrap(),
            vec!["moved".to_owned()]
        );
        assert_eq!(
            store
                .cached_calendar_events(to, to + Duration::days(7))
                .unwrap(),
            vec!["later".to_owned()]
        );
    }

    #[test]
    fn events_older_than_the_kept_window_are_dropped() {
        let store = Store::open_in_memory().unwrap();
        let from = Utc.with_ymd_and_hms(2026, 12, 7, 0, 0, 0).unwrap();
        let to = from + Duration::days(7);
        let later = to + Duration::days(7);
        store
            .replace_calendar_events(from, to, &[event("a", 8, "old")], (from, later))
            .unwrap();
        store
            .replace_calendar_events(to, later, &[], (to, later))
            .unwrap();
        assert!(store.cached_calendar_events(from, to).unwrap().is_empty());
    }

    #[test]
    fn events_too_far_ahead_are_dropped_and_clear_empties_the_cache() {
        let store = Store::open_in_memory().unwrap();
        let from = Utc.with_ymd_and_hms(2026, 12, 7, 0, 0, 0).unwrap();
        let to = from + Duration::days(7);
        let wide = (from - Duration::days(1), to + Duration::days(1));
        store
            .replace_calendar_events(from, to, &[event("a", 8, "kept")], wide)
            .unwrap();
        store
            .replace_calendar_events(from, from, &[], (from, from))
            .unwrap();
        assert!(store.cached_calendar_events(from, to).unwrap().is_empty());
        store
            .replace_calendar_events(from, to, &[event("a", 8, "kept")], wide)
            .unwrap();
        store.clear_calendar_events().unwrap();
        assert_eq!(store.cached_calendar_event("anything").unwrap(), None);
        // A row no longer cached stays out.
        store
            .change_cached_calendar_event("anything", |_| Some("{}".to_owned()))
            .unwrap();
        assert_eq!(store.cached_calendar_event("anything").unwrap(), None);
        assert!(store.cached_calendar_events(from, to).unwrap().is_empty());
    }
}
