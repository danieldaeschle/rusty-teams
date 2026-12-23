use rusqlite::params;

use crate::{Result, Store};

#[derive(Debug, PartialEq, Eq)]
pub struct DiscardedUpload {
    pub drive_id: String,
    pub item_id: String,
    pub etag: String,
}

impl Store {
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
             WHERE drive_id = ?1 AND item_id = ?2 AND etag = ?3)",
            params![file.drive_id, file.item_id, file.etag],
            |row| row.get(0),
        )?)
    }

    pub fn pending_discards(&self) -> Result<Vec<DiscardedUpload>> {
        let connection = self.read()?;
        let mut statement =
            connection.prepare("SELECT drive_id, item_id, etag FROM discarded_uploads")?;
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
