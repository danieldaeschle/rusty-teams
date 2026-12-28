use rusqlite::params;

use crate::{Result, Store};

#[derive(Debug, PartialEq, Eq)]
pub struct DiscardedUpload {
    pub drive_id: String,
    pub item_id: String,
    pub etag: String,
}

impl Store {
    /// Record the exact cloud version before sharing it. Sync must leave it alone
    /// until the send fails or the next app start finds an interrupted upload.
    pub fn stage_agent_upload(&self, outbox_id: &str, file: &DiscardedUpload) -> Result<()> {
        self.lock()?.execute(
            "INSERT INTO discarded_uploads (drive_id, item_id, etag, agent_outbox_id)
             VALUES (?1, ?2, ?3, ?4)",
            params![file.drive_id, file.item_id, file.etag, outbox_id],
        )?;
        Ok(())
    }

    /// Called once before the agent server starts. Queued messages already dropped
    /// their holds in the same transaction that saved the outbox row.
    pub fn recover_agent_uploads(&self) -> Result<()> {
        self.lock()?.execute(
            "UPDATE discarded_uploads SET agent_outbox_id = NULL WHERE agent_outbox_id IS NOT NULL",
            [],
        )?;
        Ok(())
    }

    pub fn queue_discard(&self, file: &DiscardedUpload) -> Result<()> {
        self.lock()?.execute(
            "INSERT INTO discarded_uploads (drive_id, item_id, etag)
             VALUES (?1, ?2, ?3) ON CONFLICT DO UPDATE SET agent_outbox_id = NULL",
            params![file.drive_id, file.item_id, file.etag],
        )?;
        Ok(())
    }

    pub fn discard_pending(&self, file: &DiscardedUpload) -> Result<bool> {
        Ok(self.read()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM discarded_uploads
             WHERE drive_id = ?1 AND item_id = ?2 AND etag = ?3 AND agent_outbox_id IS NULL)",
            params![file.drive_id, file.item_id, file.etag],
            |row| row.get(0),
        )?)
    }

    pub fn pending_discards(&self) -> Result<Vec<DiscardedUpload>> {
        let connection = self.read()?;
        let mut statement = connection.prepare(
            "SELECT drive_id, item_id, etag FROM discarded_uploads WHERE agent_outbox_id IS NULL",
        )?;
        Ok(statement
            .query_map([], |row| {
                Ok(DiscardedUpload {
                    drive_id: row.get(0)?,
                    item_id: row.get(1)?,
                    etag: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn finish_discard(&self, drive_id: &str, item_id: &str, etag: &str) -> Result<()> {
        self.lock()?.execute(
            "DELETE FROM discarded_uploads
             WHERE drive_id = ?1 AND item_id = ?2 AND etag = ?3",
            params![drive_id, item_id, etag],
        )?;
        Ok(())
    }
}
