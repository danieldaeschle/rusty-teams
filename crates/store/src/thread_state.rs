use rusqlite::params;

use crate::error::Result;
use crate::store::Store;

/// The state of one thread of a Threads channel, as the channel feed gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadStateRecord {
    pub root_id: String,
    /// Code of `PostFollowState`: 1 explicit follow, 2 implicit follow, 3 explicit unfollow, 0 when
    /// Teams says there is none; `None` when the feed never said.
    pub follow: Option<i64>,
    /// Newest reply id seen (`l2ch`).
    pub seen_reply_id: Option<i64>,
    /// Replies with a higher id are unread (`l2chBookmark`); `None` once the thread is read.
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

    /// Follows a change made in the app. A thread the feed never told of stays unknown.
    pub fn set_thread_follow(
        &self,
        conversation_id: &str,
        root_id: &str,
        follow: i64,
    ) -> Result<()> {
        self.lock()?.execute(
            "UPDATE thread_state SET follow = ?3 WHERE conversation_id = ?1 AND root_id = ?2",
            params![conversation_id, root_id, follow],
        )?;
        Ok(())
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
}
