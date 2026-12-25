use rusqlite::params;

use crate::error::Result;
use crate::models::ReminderRecord;
use crate::store::Store;
use crate::time::{from_millis, to_millis};

impl Store {
    /// Every reminder, soonest first.
    pub fn reminders(&self) -> Result<Vec<ReminderRecord>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT conversation_id, message_id, root_id, author_id, author_name, preview,
                    remind_at, created_at, notified
             FROM message_reminders ORDER BY remind_at, conversation_id, message_id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(ReminderRecord {
                conversation_id: row.get(0)?,
                message_id: row.get(1)?,
                root_id: row.get(2)?,
                author_id: row.get(3)?,
                author_name: row.get(4)?,
                preview: row.get(5)?,
                remind_at: from_millis(row.get(6)?),
                created_at: from_millis(row.get(7)?),
                notified: row.get(8)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Adds the reminder, or replaces the one already set on the same message.
    pub fn save_reminder(&self, record: &ReminderRecord) -> Result<()> {
        upsert(&*self.lock()?, record)
    }

    /// Makes the table hold exactly `records`: the list Teams answered.
    pub fn replace_reminders(&self, records: &[ReminderRecord]) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        transaction.execute("DELETE FROM message_reminders", [])?;
        for record in records {
            upsert(&transaction, record)?;
        }
        Ok(transaction.commit()?)
    }

    pub fn delete_reminder(&self, conversation_id: &str, message_id: &str) -> Result<()> {
        self.lock()?.execute(
            "DELETE FROM message_reminders WHERE conversation_id = ?1 AND message_id = ?2",
            [conversation_id, message_id],
        )?;
        Ok(())
    }
}

fn upsert(connection: &rusqlite::Connection, record: &ReminderRecord) -> Result<()> {
    connection.execute(
        "INSERT INTO message_reminders (conversation_id, message_id, root_id, author_id,
            author_name, preview, remind_at, created_at, notified)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT (conversation_id, message_id) DO UPDATE SET
            root_id = excluded.root_id, author_id = excluded.author_id,
            author_name = excluded.author_name, preview = excluded.preview,
            remind_at = excluded.remind_at, created_at = excluded.created_at,
            notified = excluded.notified",
        params![
            record.conversation_id,
            record.message_id,
            record.root_id,
            record.author_id,
            record.author_name,
            record.preview,
            to_millis(record.remind_at),
            to_millis(record.created_at),
            record.notified,
        ],
    )?;
    Ok(())
}
