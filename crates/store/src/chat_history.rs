use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use crate::error::Result;
use crate::store::Store;
use crate::sync_state::{read_sync_state, write_sync_state};
use crate::time::from_millis;

impl Store {
    /// "Remove chat history", per chat up to a time in milliseconds. The messages up to it go from
    /// the database and the search, and none of them is stored again: the service still lists them
    /// when a newer message brings the chat back. An earlier time than the known one changes nothing.
    /// Returns the chats that lost messages.
    pub fn clear_histories(&self, cleared: &[(String, i64)]) -> Result<Vec<String>> {
        let known = self.cleared_histories()?;
        let newer: Vec<&(String, i64)> = cleared
            .iter()
            .filter(|(chat_id, until)| known.get(chat_id).is_none_or(|known| known < until))
            .collect();
        let mut emptied = Vec::new();
        for (chat_id, until) in newer {
            // One lock per chat: the first sync can find the removed histories of years.
            let mut connection = self.lock()?;
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            transaction.execute(
                "INSERT INTO cleared_history (conversation_id, cleared_until) VALUES (?1, ?2)
                 ON CONFLICT (conversation_id) DO UPDATE SET
                    cleared_until = max(cleared_until, excluded.cleared_until)",
                params![chat_id, until],
            )?;
            let deleted = delete_messages(&transaction, chat_id, *until)?;
            if let Some(mut state) = read_sync_state(&transaction, chat_id)? {
                // The next catch-up need not walk through the removed messages.
                state.newest_seen = state.newest_seen.max(Some(from_millis(*until)));
                write_sync_state(&transaction, chat_id, &state)?;
            }
            transaction.commit()?;
            if deleted {
                emptied.push(chat_id.clone());
            }
        }
        Ok(emptied)
    }

    /// The time in milliseconds up to which the chat's history was removed.
    pub fn history_cleared_until(&self, chat_id: &str) -> Result<Option<i64>> {
        cleared_until(&*self.read()?, chat_id)
    }

    /// Deletes every message of a chat the user left. A chat they are added to again loads anew.
    pub fn forget_history(&self, chat_id: &str) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        delete_messages(&transaction, chat_id, i64::MAX)?;
        transaction.execute(
            "DELETE FROM sync_state WHERE conversation_id = ?1",
            [chat_id],
        )?;
        transaction.commit()?;
        Ok(())
    }

    fn cleared_histories(&self) -> Result<HashMap<String, i64>> {
        let connection = self.read()?;
        let mut statement = connection
            .prepare_cached("SELECT conversation_id, cleared_until FROM cleared_history")?;
        let cleared = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(cleared)
    }
}

pub(crate) fn cleared_until(connection: &Connection, conversation_id: &str) -> Result<Option<i64>> {
    Ok(connection
        .prepare_cached("SELECT cleared_until FROM cleared_history WHERE conversation_id = ?1")?
        .query_row([conversation_id], |row| row.get(0))
        .optional()?)
}

fn delete_messages(transaction: &Transaction<'_>, chat_id: &str, until: i64) -> Result<bool> {
    for sql in [
        "DELETE FROM message_search WHERE rowid IN (
            SELECT k.id FROM search_keys k JOIN messages m
                ON m.conversation_id = k.conversation_id AND m.message_id = k.message_id
            WHERE k.conversation_id = ?1 AND m.created_at <= ?2)",
        "DELETE FROM search_keys WHERE conversation_id = ?1 AND message_id IN (
            SELECT message_id FROM messages WHERE conversation_id = ?1 AND created_at <= ?2)",
        "DELETE FROM shared_replies WHERE conversation_id = ?1 AND message_id IN (
            SELECT message_id FROM messages WHERE conversation_id = ?1 AND created_at <= ?2)",
    ] {
        transaction.execute(sql, params![chat_id, until])?;
    }
    // Last: the ones above find their rows through it.
    let deleted = transaction.execute(
        "DELETE FROM messages WHERE conversation_id = ?1 AND created_at <= ?2",
        params![chat_id, until],
    )?;
    Ok(deleted > 0)
}
