use rusqlite::Connection;

use crate::error::Result;
use crate::store::Store;

const TEXT_CLEANUP_KEY: &str = "deleted_text_cleanup";
const VACUUM: &str = "vacuum";
const CHECKPOINT: &str = "checkpoint";

impl Store {
    /// Once per database: clears the text that was deleted before deletes overwrote it. Takes a
    /// second or two with a large database, so never on the UI thread.
    pub fn finish_deleted_text_cleanup(&self) -> Result<()> {
        if self.meta(TEXT_CLEANUP_KEY)?.unwrap_or_default().is_empty() {
            return Ok(());
        }
        let connection = self.lock()?;
        // Another run can have finished while this one waited.
        let phase: String = connection.query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [TEXT_CLEANUP_KEY],
            |row| row.get(0),
        )?;
        if phase.is_empty() {
            return Ok(());
        }
        clear_free_pages(&connection, TEXT_CLEANUP_KEY, &phase)
    }
}

/// Rebuilds the file and its search index without the copies of deleted rows. `key` in `meta`
/// keeps what is left to do, `phase`, for the next try.
pub(crate) fn clear_free_pages(connection: &Connection, key: &str, phase: &str) -> Result<()> {
    let set_phase =
        |phase: &str| connection.execute("UPDATE meta SET value = ?2 WHERE key = ?1", [key, phase]);
    if phase == VACUUM {
        connection.execute_batch(
            "INSERT INTO message_search (message_search) VALUES ('optimize');
             INSERT INTO title_search (title_search) VALUES ('optimize'); VACUUM;",
        )?;
        set_phase(CHECKPOINT)?;
    }
    let busy: i64 =
        connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
    if busy != 0 {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            Some("the cleanup of deleted content is busy".to_owned()),
        )
        .into());
    }
    set_phase("")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::models::MessageRecord;

    const CHAT: &str = "19:left@thread.v2";

    fn message(id: &str, body: &str) -> MessageRecord {
        MessageRecord {
            conversation_id: CHAT.to_owned(),
            message_id: id.to_owned(),
            created_at: Utc::now(),
            body_html: body.to_owned(),
            ..MessageRecord::default()
        }
    }

    fn holds(path: &std::path::Path, word: &str) -> bool {
        ["", "-wal"].iter().any(|suffix| {
            let file = format!("{}{suffix}", path.display());
            std::fs::read(file).is_ok_and(|bytes| {
                bytes
                    .to_ascii_lowercase()
                    .windows(word.len())
                    .any(|found| found == word.as_bytes())
            })
        })
    }

    #[test]
    fn deleted_text_is_gone_from_the_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        let store = Store::open(&path).unwrap();
        store.finish_deleted_text_cleanup().unwrap();
        assert_eq!(store.meta(TEXT_CLEANUP_KEY).unwrap().as_deref(), Some(""));

        store
            .upsert_messages(&[message("1", "zanzibar"), message("2", "xylophone")])
            .unwrap();
        assert!(holds(&path, "zanzibar"));
        store.forget_history(CHAT).unwrap();
        let checkpoint = "PRAGMA wal_checkpoint(TRUNCATE)";
        let connection = store.lock().unwrap();
        connection.query_row(checkpoint, [], |_| Ok(())).unwrap();
        assert!(!holds(&path, "zanzibar") && !holds(&path, "xylophone"));
    }

    #[test]
    fn text_deleted_before_this_version_is_cleared_once() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        let store = Store::open(&path).unwrap();
        {
            let connection = store.lock().unwrap();
            connection
                .execute_batch(
                    "PRAGMA secure_delete = OFF;
                     INSERT INTO message_search (message_search, rank) VALUES ('secure-delete', 0);",
                )
                .unwrap();
        }
        store.upsert_messages(&[message("1", "zanzibar")]).unwrap();
        store.forget_history(CHAT).unwrap();
        assert!(holds(&path, "zanzibar"));
        store.finish_deleted_text_cleanup().unwrap();
        assert!(!holds(&path, "zanzibar"));
    }
}
