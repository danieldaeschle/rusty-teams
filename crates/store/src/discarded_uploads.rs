use std::fs::{File, TryLockError};

use rusqlite::params;

use crate::{Error, Result, Store};

#[derive(Debug, PartialEq, Eq)]
pub struct DiscardedUpload {
    pub drive_id: String,
    pub item_id: String,
    pub etag: String,
}

/// Keep this alive until the outbox transaction commits or the send fails.
#[must_use]
pub struct StagedUpload {
    _lock: Option<File>,
    outbox_id: String,
    file: DiscardedUpload,
}

impl Store {
    // A second app started with --database may share the cache. Lock a separate,
    // empty file so SQLite can keep using the database while we wait for Teams.
    fn upload_lock(&self) -> Result<Option<File>> {
        let connection = self.read()?;
        let path = connection.path().ok_or(Error::UploadLock)?;
        if path.is_empty() {
            return Ok(None);
        }
        File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(format!("{path}.uploads.lock"))
            .map(Some)
            .map_err(|_| Error::UploadLock)
    }

    /// Record the exact cloud version before sharing it. Sync must leave it alone
    /// until the send fails or the next app start finds an interrupted upload.
    pub fn stage_agent_upload(
        &self,
        outbox_id: &str,
        file: DiscardedUpload,
    ) -> Result<StagedUpload> {
        let lock = self.upload_lock()?;
        if let Some(lock) = &lock {
            lock.try_lock_shared().map_err(|_| Error::UploadLock)?;
        }
        self.lock()?.execute(
            "INSERT INTO discarded_uploads (drive_id, item_id, etag, agent_outbox_id)
             VALUES (?1, ?2, ?3, ?4)",
            params![file.drive_id, file.item_id, file.etag, outbox_id],
        )?;
        Ok(StagedUpload {
            _lock: lock,
            outbox_id: outbox_id.to_owned(),
            file,
        })
    }

    /// A picker may already have reclaimed the version. Never recreate its row.
    pub fn abandon_agent_upload(&self, upload: StagedUpload) -> Result<Option<DiscardedUpload>> {
        let file = upload.file;
        let changed = self.lock()?.execute(
            "UPDATE discarded_uploads SET agent_outbox_id = NULL
             WHERE drive_id = ?1 AND item_id = ?2 AND etag = ?3 AND agent_outbox_id = ?4",
            params![file.drive_id, file.item_id, file.etag, upload.outbox_id],
        )?;
        Ok((changed == 1).then_some(file))
    }

    /// Called once before the agent server starts. Queued messages already dropped
    /// their holds in the same transaction that saved the outbox row.
    pub fn recover_agent_uploads(&self) -> Result<()> {
        let staged: bool = self.read()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM discarded_uploads WHERE agent_outbox_id IS NOT NULL)",
            [],
            |row| row.get(0),
        )?;
        if !staged {
            return Ok(());
        }
        let lock = self.upload_lock()?;
        if let Some(lock) = &lock {
            match lock.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => return Ok(()),
                Err(TryLockError::Error(_)) => return Err(Error::UploadLock),
            }
        }
        self.lock()?.execute(
            "UPDATE discarded_uploads SET agent_outbox_id = NULL WHERE agent_outbox_id IS NOT NULL",
            [],
        )?;
        Ok(())
    }

    pub fn queue_discard(&self, file: &DiscardedUpload) -> Result<()> {
        self.lock()?.execute(
            "INSERT INTO discarded_uploads (drive_id, item_id, etag)
             VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING",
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
