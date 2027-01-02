use chrono::{DateTime, TimeDelta, Utc};
use rusqlite::params;

use crate::error::Result;
use crate::store::Store;
use crate::time::{from_millis, to_millis};

/// As in Teams: for this long a deleted message of one's own keeps its line with "Undo".
pub const RESTORABLE_FOR: TimeDelta = TimeDelta::hours(24);

impl Store {
    /// (conversation id, message id, when) of own messages deleted here after `since`. Older ones
    /// are dropped.
    pub fn restorable_deletes(
        &self,
        since: DateTime<Utc>,
    ) -> Result<Vec<(String, String, DateTime<Utc>)>> {
        let connection = self.lock()?;
        connection.execute(
            "DELETE FROM restorable_deletes WHERE deleted_at <= ?1",
            [to_millis(since)],
        )?;
        let mut statement = connection
            .prepare("SELECT conversation_id, message_id, deleted_at FROM restorable_deletes")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, from_millis(row.get(2)?)))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn save_restorable_delete(
        &self,
        conversation_id: &str,
        message_id: &str,
        deleted_at: DateTime<Utc>,
    ) -> Result<()> {
        self.lock()?.execute(
            "INSERT OR REPLACE INTO restorable_deletes (conversation_id, message_id, deleted_at)
             VALUES (?1, ?2, ?3)",
            params![conversation_id, message_id, to_millis(deleted_at)],
        )?;
        Ok(())
    }

    pub fn remove_restorable_delete(&self, conversation_id: &str, message_id: &str) -> Result<()> {
        self.lock()?.execute(
            "DELETE FROM restorable_deletes WHERE conversation_id = ?1 AND message_id = ?2",
            [conversation_id, message_id],
        )?;
        Ok(())
    }
}
