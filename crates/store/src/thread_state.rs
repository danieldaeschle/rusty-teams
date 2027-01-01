use rusqlite::{OptionalExtension, params};

use crate::error::Result;
use crate::store::Store;

/// The state of one thread or post of a channel, as the channel's list, its feed or a follow made
/// here gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadStateRecord {
    pub root_id: String,
    /// Code of `PostFollowState`: 1 explicit follow, 2 implicit follow, 3 explicit unfollow, 0 when
    /// Teams says there is none; `None` when nothing said.
    pub follow: Option<i64>,
    /// Newest reply id seen (`ch` of the list, `l2ch` of the feed).
    pub seen_reply_id: Option<i64>,
    /// Replies with a higher id are unread (`chb` of the list, `l2chBookmark` of the feed); `None`
    /// once the thread is read.
    pub unread_after: Option<i64>,
}

impl Store {
    /// Stores the state of the given threads. A thread the feed does not list (older than its page)
    /// keeps what it had, and so does a follow value the feed makes no statement about (`follow`
    /// is `None`): `Some(0)` says Teams has none. Returns whether anything differs from what was
    /// stored.
    pub fn upsert_thread_states(
        &self,
        conversation_id: &str,
        states: &[ThreadStateRecord],
    ) -> Result<bool> {
        if states.is_empty() {
            return Ok(false);
        }
        // Read, merge and write in one transaction on the one writing connection: two refreshes of
        // a channel cannot merge against a state the other has already replaced.
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        let known = read_states(&transaction, conversation_id)?;
        let changed: Vec<ThreadStateRecord> = states
            .iter()
            .map(|state| {
                let stored = known.iter().find(|stored| stored.root_id == state.root_id);
                ThreadStateRecord {
                    follow: state.follow.or(stored.and_then(|stored| stored.follow)),
                    // A list entry without `ch` keeps the newest reply seen that is stored.
                    seen_reply_id: state
                        .seen_reply_id
                        .or(stored.and_then(|stored| stored.seen_reply_id)),
                    ..state.clone()
                }
            })
            .filter(|merged| {
                known.iter().find(|stored| stored.root_id == merged.root_id) != Some(merged)
            })
            .collect();
        if changed.is_empty() {
            return Ok(false);
        }
        {
            let mut upsert = transaction.prepare(
                "INSERT INTO thread_state (conversation_id, root_id, follow, seen_reply_id, unread_after)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (conversation_id, root_id) DO UPDATE SET
                     follow = excluded.follow,
                     seen_reply_id = excluded.seen_reply_id,
                     unread_after = excluded.unread_after",
            )?;
            for state in &changed {
                upsert.execute(params![
                    conversation_id,
                    state.root_id,
                    state.follow,
                    state.seen_reply_id,
                    state.unread_after
                ])?;
            }
        }
        transaction.commit()?;
        Ok(true)
    }

    /// Keeps a follow or unfollow made in the app. A thread the lists never told of gets a row with
    /// that follow state only, so a post of a Posts channel keeps it too.
    pub fn set_thread_follow(
        &self,
        conversation_id: &str,
        root_id: &str,
        follow: i64,
    ) -> Result<()> {
        self.lock()?.execute(
            "INSERT INTO thread_state (conversation_id, root_id, follow) VALUES (?1, ?2, ?3)
             ON CONFLICT (conversation_id, root_id) DO UPDATE SET follow = excluded.follow",
            params![conversation_id, root_id, follow],
        )?;
        Ok(())
    }

    /// Keeps a thread read here: the newest reply seen moves forward (never back) and the unread
    /// mark is gone. The follow state stays as it was. A thread the lists never told of gets a row
    /// with these two values only.
    ///
    /// A list or feed answer that was asked before the read reached Teams can still carry the old
    /// unread mark and put it back here until the next read of the thread. The same gap exists for
    /// a follow made in the app.
    pub fn set_thread_read(
        &self,
        conversation_id: &str,
        root_id: &str,
        seen_reply_id: i64,
    ) -> Result<()> {
        self.lock()?.execute(
            "INSERT INTO thread_state (conversation_id, root_id, seen_reply_id, unread_after)
             VALUES (?1, ?2, ?3, NULL)
             ON CONFLICT (conversation_id, root_id) DO UPDATE SET
                 seen_reply_id = max(coalesce(seen_reply_id, excluded.seen_reply_id),
                                     excluded.seen_reply_id),
                 unread_after = NULL",
            params![conversation_id, root_id, seen_reply_id],
        )?;
        Ok(())
    }

    /// Where the next read of the channel's `rcmetadata` list starts (`startTime`); `0` for a
    /// channel that was never read.
    pub fn thread_state_since(&self, conversation_id: &str) -> Result<i64> {
        let connection = self.read()?;
        Ok(connection
            .query_row(
                "SELECT since_ms FROM thread_state_sync WHERE conversation_id = ?1",
                params![conversation_id],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0))
    }

    /// Moves the cursor forward. A smaller value than the stored one is ignored: two reads of a
    /// channel may finish in either order, and the cursor never goes back.
    pub fn set_thread_state_since(&self, conversation_id: &str, since_ms: i64) -> Result<()> {
        self.lock()?.execute(
            "INSERT INTO thread_state_sync (conversation_id, since_ms) VALUES (?1, ?2)
             ON CONFLICT (conversation_id) DO UPDATE SET since_ms = max(since_ms, excluded.since_ms)",
            params![conversation_id, since_ms],
        )?;
        Ok(())
    }

    /// Whether the channel is laid out as Threads, as the sidebar refresh stored it.
    pub fn channel_is_threaded(&self, channel_id: &str) -> Result<bool> {
        let connection = self.read()?;
        Ok(connection
            .query_row(
                "SELECT threaded FROM channel_layout WHERE channel_id = ?1",
                params![channel_id],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    pub fn thread_state(
        &self,
        conversation_id: &str,
        root_id: &str,
    ) -> Result<Option<ThreadStateRecord>> {
        let connection = self.read()?;
        let mut statement = connection.prepare(
            "SELECT root_id, follow, seen_reply_id, unread_after FROM thread_state
             WHERE conversation_id = ?1 AND root_id = ?2",
        )?;
        let mut rows = statement.query_map(params![conversation_id, root_id], |row| {
            Ok(ThreadStateRecord {
                root_id: row.get(0)?,
                follow: row.get(1)?,
                seen_reply_id: row.get(2)?,
                unread_after: row.get(3)?,
            })
        })?;
        Ok(rows.next().transpose()?)
    }

    pub fn thread_states(&self, conversation_id: &str) -> Result<Vec<ThreadStateRecord>> {
        let connection = self.read()?;
        read_states(&connection, conversation_id)
    }
}

fn read_states(
    connection: &rusqlite::Connection,
    conversation_id: &str,
) -> Result<Vec<ThreadStateRecord>> {
    let mut statement = connection.prepare(
        "SELECT root_id, follow, seen_reply_id, unread_after FROM thread_state
         WHERE conversation_id = ?1 ORDER BY root_id",
    )?;
    let states = statement
        .query_map(params![conversation_id], |row| {
            Ok(ThreadStateRecord {
                root_id: row.get(0)?,
                follow: row.get(1)?,
                seen_reply_id: row.get(2)?,
                unread_after: row.get(3)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(states)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(root: &str, follow: Option<i64>, unread_after: Option<i64>) -> ThreadStateRecord {
        ThreadStateRecord {
            root_id: root.to_owned(),
            follow,
            seen_reply_id: Some(50),
            unread_after,
        }
    }

    #[test]
    fn a_channel_is_threaded_when_its_layout_says_so() {
        let store = Store::open_in_memory().unwrap();
        store
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO channel_layout (channel_id, threaded) VALUES ('a', 1), ('b', 0)",
                [],
            )
            .unwrap();
        assert!(store.channel_is_threaded("a").unwrap());
        assert!(!store.channel_is_threaded("b").unwrap());
        assert!(!store.channel_is_threaded("unknown").unwrap());
    }

    #[test]
    fn states_are_kept_per_conversation_and_an_update_replaces_the_row() {
        let store = Store::open_in_memory().unwrap();
        assert!(
            store
                .upsert_thread_states("19:a", &[state("1", Some(2), None), state("2", None, None)])
                .unwrap()
        );
        store
            .upsert_thread_states("19:b", &[state("9", Some(1), None)])
            .unwrap();
        assert!(
            store
                .upsert_thread_states("19:a", &[state("1", Some(3), Some(40))])
                .unwrap()
        );
        assert_eq!(
            store.thread_states("19:a").unwrap(),
            vec![state("1", Some(3), Some(40)), state("2", None, None)]
        );
        assert_eq!(store.thread_states("19:b").unwrap().len(), 1);
        assert!(store.thread_states("19:none").unwrap().is_empty());
    }

    #[test]
    fn a_feed_that_says_nothing_about_following_keeps_the_stored_follow_and_none_clears_it() {
        let store = Store::open_in_memory().unwrap();
        store
            .upsert_thread_states("19:a", &[state("1", Some(3), None)])
            .unwrap();
        // No statement: only the markers move.
        assert!(
            store
                .upsert_thread_states("19:a", &[state("1", None, Some(40))])
                .unwrap()
        );
        let kept = store.thread_state("19:a", "1").unwrap().unwrap();
        assert_eq!((kept.follow, kept.unread_after), (Some(3), Some(40)));
        // The same markers again with no statement change nothing.
        assert!(
            !store
                .upsert_thread_states("19:a", &[state("1", None, Some(40))])
                .unwrap()
        );
        // Teams says it has none.
        assert!(
            store
                .upsert_thread_states("19:a", &[state("1", Some(0), Some(40))])
                .unwrap()
        );
        assert_eq!(
            store.thread_state("19:a", "1").unwrap().unwrap().follow,
            Some(0)
        );
        assert_eq!(store.thread_state("19:a", "2").unwrap(), None);
        assert_eq!(store.thread_state("19:b", "1").unwrap(), None);
    }

    #[test]
    fn writing_the_same_state_again_reports_no_change() {
        let store = Store::open_in_memory().unwrap();
        let states = [state("1", Some(2), None)];
        assert!(store.upsert_thread_states("19:a", &states).unwrap());
        assert!(!store.upsert_thread_states("19:a", &states).unwrap());
        assert!(!store.upsert_thread_states("19:a", &[]).unwrap());
    }

    #[test]
    fn an_app_change_of_a_thread_the_lists_never_listed_is_kept() {
        let store = Store::open_in_memory().unwrap();
        store.set_thread_follow("19:a", "7", 1).unwrap();
        assert_eq!(
            store.thread_state("19:a", "7").unwrap(),
            Some(ThreadStateRecord {
                root_id: "7".to_owned(),
                follow: Some(1),
                seen_reply_id: None,
                unread_after: None,
            })
        );
        // A listed thread keeps its markers when only the follow state changes.
        store
            .upsert_thread_states("19:a", &[state("8", Some(2), Some(40))])
            .unwrap();
        store.set_thread_follow("19:a", "8", 3).unwrap();
        assert_eq!(
            store.thread_state("19:a", "8").unwrap(),
            Some(state("8", Some(3), Some(40)))
        );
    }

    #[test]
    fn reading_a_thread_moves_the_newest_reply_forward_clears_the_mark_and_keeps_the_follow() {
        let store = Store::open_in_memory().unwrap();
        store
            .upsert_thread_states("19:a", &[state("1", Some(3), Some(40))])
            .unwrap();
        store.set_thread_read("19:a", "1", 90).unwrap();
        assert_eq!(
            store.thread_state("19:a", "1").unwrap(),
            Some(ThreadStateRecord {
                root_id: "1".to_owned(),
                follow: Some(3),
                seen_reply_id: Some(90),
                unread_after: None,
            })
        );
        // An older reply never moves it back.
        store.set_thread_read("19:a", "1", 60).unwrap();
        assert_eq!(
            store
                .thread_state("19:a", "1")
                .unwrap()
                .unwrap()
                .seen_reply_id,
            Some(90)
        );
        // Other threads and other channels stay as they were.
        store
            .upsert_thread_states("19:a", &[state("2", None, Some(40))])
            .unwrap();
        store.set_thread_read("19:a", "1", 95).unwrap();
        assert_eq!(
            store.thread_state("19:a", "2").unwrap(),
            Some(state("2", None, Some(40)))
        );
        assert_eq!(store.thread_state("19:b", "1").unwrap(), None);
    }

    #[test]
    fn a_thread_the_lists_never_listed_gets_a_row_with_what_was_read() {
        let store = Store::open_in_memory().unwrap();
        store.set_thread_read("19:a", "7", 70).unwrap();
        assert_eq!(
            store.thread_state("19:a", "7").unwrap(),
            Some(ThreadStateRecord {
                root_id: "7".to_owned(),
                follow: None,
                seen_reply_id: Some(70),
                unread_after: None,
            })
        );
        // A row that has a follow state but no reply seen yet gets the value, not NULL.
        store.set_thread_follow("19:a", "8", 1).unwrap();
        store.set_thread_read("19:a", "8", 80).unwrap();
        let row = store.thread_state("19:a", "8").unwrap().unwrap();
        assert_eq!((row.follow, row.seen_reply_id), (Some(1), Some(80)));
    }

    #[test]
    fn the_cursor_of_a_channel_starts_at_zero_and_never_goes_back() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(store.thread_state_since("19:a").unwrap(), 0);
        store.set_thread_state_since("19:a", 5000).unwrap();
        store.set_thread_state_since("19:a", 4000).unwrap();
        store.set_thread_state_since("19:b", 10).unwrap();
        assert_eq!(store.thread_state_since("19:a").unwrap(), 5000);
        assert_eq!(store.thread_state_since("19:b").unwrap(), 10);
        store.set_thread_state_since("19:a", 6000).unwrap();
        assert_eq!(store.thread_state_since("19:a").unwrap(), 6000);
    }

    #[test]
    fn the_newest_reply_seen_is_kept_when_an_update_has_none() {
        let store = Store::open_in_memory().unwrap();
        store
            .upsert_thread_states("19:a", &[state("1", Some(2), Some(40))])
            .unwrap();
        let without = ThreadStateRecord {
            seen_reply_id: None,
            ..state("1", None, None)
        };
        assert!(store.upsert_thread_states("19:a", &[without]).unwrap());
        let row = store.thread_state("19:a", "1").unwrap().unwrap();
        assert_eq!(
            (row.seen_reply_id, row.follow, row.unread_after),
            (Some(50), Some(2), None),
            "the reply high-water mark and the follow state stay, a read thread has no bookmark"
        );
    }
}
