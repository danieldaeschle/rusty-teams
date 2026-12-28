use std::collections::HashSet;

use rusqlite::params;

use crate::error::Result;
use crate::store::Store;

pub(crate) const MARK_SHARED_REPLY: &str =
    "INSERT OR IGNORE INTO shared_replies (conversation_id, message_id) VALUES (?1, ?2)";

impl Store {
    /// Replies in a thread that were also sent to the channel or chat. Only added to: Teams does
    /// not take a reply back out of the channel.
    pub fn mark_shared_replies(&self, conversation_id: &str, message_ids: &[String]) -> Result<()> {
        if message_ids.is_empty() {
            return Ok(());
        }
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        {
            let mut insert = transaction.prepare(MARK_SHARED_REPLY)?;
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
    use crate::models::MessageRecord;

    #[test]
    fn a_message_that_arrives_as_shared_is_marked_and_told_once() {
        let store = Store::open_in_memory().unwrap();
        let mut reply = MessageRecord {
            conversation_id: "19:a".to_owned(),
            message_id: "r1".to_owned(),
            reply_to_id: Some("m1".to_owned()),
            ..Default::default()
        };
        store.upsert_messages(std::slice::from_ref(&reply)).unwrap();
        assert!(store.shared_reply_ids("19:a").unwrap().is_empty());
        // Known from before the app read the flag.
        reply.shared_in_main = true;
        let updated = || {
            let changes = store.upsert_message_changes(std::slice::from_ref(&reply), false);
            changes.unwrap().updated.len()
        };
        assert_eq!(updated(), 1);
        assert_eq!(updated(), 0);
        assert!(store.shared_reply_ids("19:a").unwrap().contains("r1"));
        let of_the_chat = MessageRecord {
            message_id: "m1".to_owned(),
            reply_to_id: None,
            ..reply.clone()
        };
        store.upsert_messages(&[of_the_chat]).unwrap();
        assert!(!store.shared_reply_ids("19:a").unwrap().contains("m1"));
    }

    #[test]
    fn a_reply_that_only_gets_the_mark_is_told_with_its_stored_links() {
        let store = Store::open_in_memory().unwrap();
        let links = r#"[{"url":"https://example.com"}]"#;
        let stored = MessageRecord {
            conversation_id: "19:a".to_owned(),
            message_id: "r1".to_owned(),
            reply_to_id: Some("m1".to_owned()),
            links_json: links.to_owned(),
            ..Default::default()
        };
        let listed = MessageRecord {
            links_json: "[]".to_owned(),
            shared_in_main: true,
            ..stored.clone()
        };
        store.upsert_messages(&[stored]).unwrap();
        let changes = store.upsert_message_changes(&[listed], false).unwrap();
        assert_eq!(changes.updated.len(), 1);
        assert_eq!(changes.updated[0].links_json, links);
    }

    #[test]
    fn an_older_version_of_an_edited_reply_still_tells_that_it_is_shared() {
        let store = Store::open_in_memory().unwrap();
        let older = MessageRecord {
            conversation_id: "19:a".to_owned(),
            message_id: "r1".to_owned(),
            reply_to_id: Some("m1".to_owned()),
            body_html: "<p>first</p>".to_owned(),
            shared_in_main: true,
            ..Default::default()
        };
        let edited = MessageRecord {
            body_html: "<p>edited</p>".to_owned(),
            edited_at: Some(older.created_at + chrono::Duration::minutes(1)),
            shared_in_main: false,
            ..older.clone()
        };
        store.upsert_messages(&[edited]).unwrap();
        let changes = store.upsert_message_changes(&[older], true).unwrap();
        assert!(store.shared_reply_ids("19:a").unwrap().contains("r1"));
        let told: Vec<&str> = changes
            .updated
            .iter()
            .map(|r| r.body_html.as_str())
            .collect();
        assert_eq!(told, ["<p>edited</p>"], "the newer text stays");
    }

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
}
