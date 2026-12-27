use std::collections::HashSet;

use rusqlite::params;

use crate::error::Result;
use crate::store::Store;

impl Store {
    /// Replies of a Threads channel that were also sent to the channel. Only added to: Teams does
    /// not take a reply back out of the channel.
    pub fn mark_shared_replies(&self, conversation_id: &str, message_ids: &[String]) -> Result<()> {
        if message_ids.is_empty() {
            return Ok(());
        }
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        {
            let mut insert = transaction.prepare(
                "INSERT OR IGNORE INTO shared_replies (conversation_id, message_id) VALUES (?1, ?2)",
            )?;
            for message_id in message_ids {
                insert.execute(params![conversation_id, message_id])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn shared_reply_ids(&self, conversation_id: &str) -> Result<HashSet<String>> {
        let connection = self.read()?;
        let mut statement = connection
            .prepare("SELECT message_id FROM shared_replies WHERE conversation_id = ?1")?;
        let ids = statement
            .query_map(params![conversation_id], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<HashSet<_>, _>>()?;
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marked_replies_are_read_back_per_conversation_and_marking_twice_changes_nothing() {
        let store = Store::open_in_memory().unwrap();
        let ids = vec!["r1".to_owned(), "r2".to_owned()];
        store.mark_shared_replies("19:a", &ids).unwrap();
        store.mark_shared_replies("19:a", &ids[..1]).unwrap();
        store
            .mark_shared_replies("19:b", &["r9".to_owned()])
            .unwrap();
        assert_eq!(
            store.shared_reply_ids("19:a").unwrap(),
            HashSet::from(["r1".to_owned(), "r2".to_owned()])
        );
        assert_eq!(
            store.shared_reply_ids("19:b").unwrap(),
            HashSet::from(["r9".to_owned()])
        );
        assert!(store.shared_reply_ids("19:none").unwrap().is_empty());
    }

    #[test]
    fn a_channel_is_threaded_only_when_its_layout_says_so() {
        use crate::models::{ChannelLayoutRecord, TeamLayoutRecord, TeamRights};
        let store = Store::open_in_memory().unwrap();
        let channel = |channel_id: &str, threaded| ChannelLayoutRecord {
            channel_id: channel_id.into(),
            general: false,
            hidden: false,
            tabs: Vec::new(),
            notifications: Default::default(),
            substrate_group_id: None,
            threaded,
        };
        assert!(
            !store.channel_threaded("19:a").unwrap(),
            "unknown: not threaded"
        );
        store
            .replace_team_layout(&[TeamLayoutRecord {
                team_id: "t".into(),
                copy_blocked: false,
                hidden: false,
                rights: TeamRights::default(),
                channels: vec![channel("19:a", true), channel("19:b", false)],
            }])
            .unwrap();
        assert!(store.channel_threaded("19:a").unwrap());
        assert!(!store.channel_threaded("19:b").unwrap());
    }
}
