use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::chat_history::cleared_until;
use crate::error::Result;
use crate::models::SyncState;
use crate::retention::retention_until;
use crate::store::Store;
use crate::time::{optional_from_millis, optional_to_millis};

impl Store {
    pub fn sync_state(&self, conversation_id: &str) -> Result<Option<SyncState>> {
        let connection = self.read()?;
        read_sync_state(&connection, conversation_id)
    }

    pub fn set_sync_state(&self, conversation_id: &str, state: &SyncState) -> Result<()> {
        let connection = self.lock()?;
        write_sync_state(&connection, conversation_id, state)
    }

    /// Read and merge sync progress in one write transaction. The callback must not call Store.
    pub fn update_sync_state<T>(
        &self,
        conversation_id: &str,
        update: impl FnOnce(&mut SyncState) -> T,
    ) -> Result<T> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before = read_sync_state(&transaction, conversation_id)?;
        let mut state = before.clone().unwrap_or_default();
        let result = update(&mut state);
        if before.as_ref() != Some(&state) {
            write_sync_state(&transaction, conversation_id, &state)?;
        }
        transaction.commit()?;
        Ok(result)
    }
}

pub(crate) fn read_sync_state(
    connection: &Connection,
    conversation_id: &str,
) -> Result<Option<SyncState>> {
    let state = connection
        .query_row(
                "SELECT newest_seen, oldest_loaded, has_more, older_cursor, delta_link FROM sync_state WHERE conversation_id = ?1",
                [conversation_id],
                |row| {
                    Ok(SyncState {
                        newest_seen: optional_from_millis(row.get(0)?),
                        oldest_loaded: optional_from_millis(row.get(1)?),
                        has_more: row.get(2)?,
                        older_cursor: row.get(3)?,
                        delta_link: row.get(4)?,
                    })
                },
            )
            .optional()?;
    Ok(state)
}

pub(crate) fn write_sync_state(
    connection: &Connection,
    conversation_id: &str,
    state: &SyncState,
) -> Result<()> {
    // Everything older than a removed chat history is removed too: there is nothing to load.
    // Not in a channel, which lists its posts by their last reply.
    let is_chat: bool = connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM chats WHERE id = ?1)",
        [conversation_id],
        |row| row.get(0),
    )?;
    let retained_from = if is_chat {
        retention_until(connection, conversation_id)?
    } else {
        None
    };
    let cleared = cleared_until(connection, conversation_id)?.max(retained_from);
    let ends = optional_to_millis(state.oldest_loaded)
        .zip(cleared)
        .is_some_and(|(oldest, until)| oldest <= until);
    let has_more = state.has_more && !ends;
    connection.execute(
            "INSERT INTO sync_state (conversation_id, newest_seen, oldest_loaded, has_more, older_cursor, delta_link)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (conversation_id) DO UPDATE SET
                newest_seen = excluded.newest_seen, oldest_loaded = excluded.oldest_loaded,
                has_more = excluded.has_more, older_cursor = excluded.older_cursor,
                delta_link = excluded.delta_link",
            params![
                conversation_id,
                optional_to_millis(state.newest_seen),
                optional_to_millis(state.oldest_loaded),
                has_more,
                state.older_cursor.as_ref().filter(|_| !ends),
                state.delta_link,
            ],
        )?;
    Ok(())
}
