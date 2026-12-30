use std::collections::HashMap;

use rusqlite::{OptionalExtension, params};

use crate::attachment_images::{DRAFT_OWNER, delete_images};
use crate::error::Result;
use crate::models::DraftRecord;
use crate::store::Store;
use crate::time::to_millis;

/// What this device and Teams both had when a draft was last in step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftSync {
    pub conversation_id: String,
    /// Empty until the list shows the draft this device created.
    pub draft_id: String,
    pub client_message_id: String,
    /// `None` after this device wrote: the next list tells the version.
    pub version: Option<i64>,
    /// The stored local draft at that time; `None` when there was none.
    pub payload: Option<String>,
}

impl Store {
    pub fn draft_syncs(&self) -> Result<HashMap<String, DraftSync>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT conversation_id, draft_id, client_message_id, version, payload FROM draft_sync",
        )?;
        let syncs = statement
            .query_map([], |row| {
                Ok(DraftSync {
                    conversation_id: row.get(0)?,
                    draft_id: row.get(1)?,
                    client_message_id: row.get(2)?,
                    version: row.get(3)?,
                    payload: row.get(4)?,
                })
            })?
            .map(|sync| sync.map(|sync| (sync.conversation_id.clone(), sync)))
            .collect::<rusqlite::Result<_>>()?;
        Ok(syncs)
    }

    pub fn save_draft_sync(&self, sync: &DraftSync) -> Result<()> {
        self.lock()?.execute(
            "INSERT OR REPLACE INTO draft_sync
                (conversation_id, draft_id, client_message_id, version, payload)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                sync.conversation_id,
                sync.draft_id,
                sync.client_message_id,
                sync.version,
                sync.payload
            ],
        )?;
        Ok(())
    }

    /// A draft that came from Teams is about to be replaced by text typed before it arrived. Both
    /// sides count as changed from then on, so neither overwrites the other.
    pub fn note_draft_conflict(&self, conversation_id: &str) -> Result<()> {
        self.lock()?.execute(
            "UPDATE draft_sync SET payload = NULL, version = 0
             WHERE conversation_id = ?1 AND payload =
                (SELECT payload FROM drafts WHERE conversation_id = ?1)",
            [conversation_id],
        )?;
        Ok(())
    }

    pub fn delete_draft_sync(&self, conversation_id: &str) -> Result<()> {
        self.lock()?.execute(
            "DELETE FROM draft_sync WHERE conversation_id = ?1",
            [conversation_id],
        )?;
        Ok(())
    }

    /// Puts the draft Teams has in place of the local one, or removes it. Does nothing and
    /// answers `false` when the local draft is no longer `expected`.
    pub fn replace_draft(
        &self,
        conversation_id: &str,
        expected: Option<&str>,
        record: Option<&DraftRecord>,
    ) -> Result<bool> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        let current: Option<String> = transaction
            .query_row(
                "SELECT payload FROM drafts WHERE conversation_id = ?1",
                [conversation_id],
                |row| row.get(0),
            )
            .optional()?;
        if current.as_deref() != expected {
            return Ok(false);
        }
        transaction.execute(
            "DELETE FROM drafts WHERE conversation_id = ?1",
            [conversation_id],
        )?;
        delete_images(&transaction, DRAFT_OWNER, conversation_id)?;
        if let Some(record) = record {
            transaction.execute(
                "INSERT INTO drafts (conversation_id, payload, preview, updated_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    conversation_id,
                    record.payload,
                    record.preview,
                    to_millis(record.updated_at)
                ],
            )?;
        }
        transaction.commit()?;
        Ok(true)
    }
}
