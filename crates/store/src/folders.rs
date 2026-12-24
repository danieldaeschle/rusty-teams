use rusqlite::params;

use crate::error::Result;
use crate::models::FolderRecord;
use crate::store::Store;

impl Store {
    pub fn replace_folders(
        &self,
        folders: &[FolderRecord],
        pinned_channel_ids: &[String],
    ) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        transaction.execute("DELETE FROM folders", [])?;
        transaction.execute("DELETE FROM pinned_channels", [])?;
        {
            let mut insert_folder = transaction.prepare_cached(
                "INSERT INTO folders (id, position, name, kind, expanded, sort_type, emoji, unread_only) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            let mut insert_item = transaction.prepare_cached(
                "INSERT INTO folder_items (folder_id, position, conversation_id) VALUES (?1, ?2, ?3)",
            )?;
            for (position, folder) in folders.iter().enumerate() {
                insert_folder.execute(params![
                    folder.id,
                    position as i64,
                    folder.name,
                    folder.kind,
                    folder.expanded,
                    folder.sort_type,
                    folder.emoji,
                    folder.unread_only
                ])?;
                for (item_position, conversation_id) in folder.conversation_ids.iter().enumerate() {
                    insert_item.execute(params![
                        folder.id,
                        item_position as i64,
                        conversation_id
                    ])?;
                }
            }
            let mut insert_channel = transaction.prepare_cached(
                "INSERT INTO pinned_channels (position, channel_id) VALUES (?1, ?2)",
            )?;
            for (position, channel_id) in pinned_channel_ids.iter().enumerate() {
                insert_channel.execute(params![position as i64, channel_id])?;
            }
        }
        Ok(transaction.commit()?)
    }

    /// Replaces chat folders atomically while keeping existing local `expanded` flags and leaving
    /// `pinned_channels` untouched.
    pub fn replace_folders_preserving_expanded(&self, folders: &[FolderRecord]) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        let mut existing_expanded = std::collections::HashMap::new();
        {
            let mut query = transaction.prepare_cached("SELECT id, expanded FROM folders")?;
            let rows = query.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
            })?;
            for row in rows {
                let (id, expanded) = row?;
                existing_expanded.insert(id, expanded);
            }
        }
        transaction.execute("DELETE FROM folders", [])?;
        {
            let mut insert_folder = transaction.prepare_cached(
                "INSERT INTO folders (id, position, name, kind, expanded, sort_type, emoji, unread_only) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            let mut insert_item = transaction.prepare_cached(
                "INSERT INTO folder_items (folder_id, position, conversation_id) VALUES (?1, ?2, ?3)",
            )?;
            for (position, folder) in folders.iter().enumerate() {
                let expanded = existing_expanded
                    .get(&folder.id)
                    .copied()
                    .unwrap_or(folder.expanded);
                insert_folder.execute(params![
                    folder.id,
                    position as i64,
                    folder.name,
                    folder.kind,
                    expanded,
                    folder.sort_type,
                    folder.emoji,
                    folder.unread_only
                ])?;
                for (item_position, conversation_id) in folder.conversation_ids.iter().enumerate() {
                    insert_item.execute(params![
                        folder.id,
                        item_position as i64,
                        conversation_id
                    ])?;
                }
            }
        }
        Ok(transaction.commit()?)
    }

    pub fn folders(&self) -> Result<Vec<FolderRecord>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT id, name, kind, expanded, sort_type, emoji, unread_only FROM folders ORDER BY position",
        )?;
        let mut folders = statement
            .query_map([], |row| {
                Ok(FolderRecord {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    kind: row.get(2)?,
                    expanded: row.get(3)?,
                    sort_type: row.get(4)?,
                    conversation_ids: Vec::new(),
                    emoji: row.get(5)?,
                    unread_only: row.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut items = connection.prepare_cached(
            "SELECT conversation_id FROM folder_items WHERE folder_id = ?1 ORDER BY position",
        )?;
        for folder in &mut folders {
            folder.conversation_ids = items
                .query_map([&folder.id], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<_>>()?;
        }
        Ok(folders)
    }

    pub fn set_folder_expanded(&self, folder_id: &str, expanded: bool) -> Result<()> {
        let connection = self.lock()?;
        connection.execute(
            "UPDATE folders SET expanded = ?2 WHERE id = ?1",
            params![folder_id, expanded],
        )?;
        Ok(())
    }

    pub fn pinned_channel_ids(&self) -> Result<Vec<String>> {
        let connection = self.read()?;
        let mut statement = connection
            .prepare_cached("SELECT channel_id FROM pinned_channels ORDER BY position")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn replace_pinned_channels(&self, channel_ids: &[String]) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        transaction.execute("DELETE FROM pinned_channels", [])?;
        {
            let mut insert_channel = transaction.prepare_cached(
                "INSERT INTO pinned_channels (position, channel_id) VALUES (?1, ?2)",
            )?;
            for (position, channel_id) in channel_ids.iter().enumerate() {
                insert_channel.execute(params![position as i64, channel_id])?;
            }
        }
        Ok(transaction.commit()?)
    }
}
