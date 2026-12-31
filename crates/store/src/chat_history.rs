use std::collections::HashMap;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use crate::error::Result;
use crate::retention::retention_until;
use crate::store::Store;
use crate::sync_state::{read_sync_state, write_sync_state};
use crate::time::from_millis;

impl Store {
    /// "Remove chat history", per chat up to a time in milliseconds. The messages up to it go from
    /// the database and the search, and none of them is stored again: the service still lists them
    /// when a newer message brings the chat back. An earlier time than the known one changes nothing.
    /// `changed` gets each chat that lost messages or its line in the chat list, also those before
    /// one that fails.
    pub fn clear_histories(
        &self,
        cleared: &[(String, i64)],
        mut changed: impl FnMut(&str),
    ) -> Result<()> {
        let known = self.cleared_histories()?;
        let newer: Vec<&(String, i64)> = cleared
            .iter()
            .filter(|(chat_id, until)| known.get(chat_id).is_none_or(|known| known < until))
            .collect();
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
            // A newer call keeps the chat listed without a line of its own.
            let line = transaction.execute(
                "UPDATE chats SET preview_at = NULL, last_message_preview = NULL,
                    last_message_sender_id = NULL, last_message_sender_name = NULL,
                    last_message_deleted = 0
                 WHERE id = ?1 AND preview_at <= ?2",
                params![chat_id, until],
            )?;
            if let Some(mut state) = read_sync_state(&transaction, chat_id)? {
                // The next catch-up need not walk through the removed messages.
                state.newest_seen = state.newest_seen.max(Some(from_millis(*until)));
                write_sync_state(&transaction, chat_id, &state)?;
            }
            transaction.commit()?;
            drop(connection);
            if deleted || line > 0 {
                changed(chat_id);
            }
        }
        Ok(())
    }

    /// The newest thing known of a chat, listed or stored: a departure can be stored before the
    /// list has it.
    pub fn newest_known_at(&self, chat_id: &str) -> Result<Option<DateTime<Utc>>> {
        let stored = self.messages(chat_id, None, 1)?;
        let stored = stored.last().map(|message| message.created_at);
        Ok(self.newest_listed_at(chat_id)?.max(stored))
    }

    /// The time in milliseconds up to which the chat's history was removed, by the user or by the
    /// retention policy.
    pub fn history_cleared_until(&self, chat_id: &str) -> Result<Option<i64>> {
        let connection = self.read()?;
        Ok(cleared_until(&connection, chat_id)?.max(retention_until(&connection, chat_id)?))
    }

    /// Deletes the messages of the chats the user is no longer in. Returns how many chats had some.
    pub fn forget_histories(&self, chat_ids: &[String]) -> Result<usize> {
        let mut forgotten = 0;
        for chat_id in chat_ids {
            if !self.messages(chat_id, None, 1)?.is_empty() {
                self.forget_history(chat_id)?;
                forgotten += 1;
            }
        }
        Ok(forgotten)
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
    let old = "conversation_id = ?1 AND created_at <= ?2";
    delete_messages_where(transaction, old, chat_id, until)
}

/// `condition` picks rows of `messages`, with the conversation as `?1` and the time as `?2`.
pub(crate) fn delete_messages_where(
    transaction: &Transaction<'_>,
    condition: &str,
    conversation_id: &str,
    until: i64,
) -> Result<bool> {
    let picked = format!("SELECT message_id FROM messages WHERE {condition}");
    for sql in [
        format!(
            "DELETE FROM message_search WHERE rowid IN (
                SELECT id FROM search_keys WHERE conversation_id = ?1 AND message_id IN ({picked}))"
        ),
        format!("DELETE FROM search_keys WHERE conversation_id = ?1 AND message_id IN ({picked})"),
        format!(
            "DELETE FROM shared_replies WHERE conversation_id = ?1 AND message_id IN ({picked})"
        ),
    ] {
        transaction.execute(&sql, params![conversation_id, until])?;
    }
    // Last: the ones above find their rows through it.
    let deleted = transaction.execute(
        &format!("DELETE FROM messages WHERE {condition}"),
        params![conversation_id, until],
    )?;
    Ok(deleted > 0)
}
