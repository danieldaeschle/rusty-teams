use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};

use crate::error::Result;
use crate::store::Store;
use crate::time::{from_millis, to_millis};

impl Store {
    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        if let Some(home) = self.app_settings_store(key) {
            return home.meta(key);
        }
        let connection = self.read()?;
        Ok(connection
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        if let Some(home) = self.app_settings_store(key) {
            return home.set_meta(key, value);
        }
        let connection = self.lock()?;
        connection.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Writes every pair in one transaction: either all of them are stored or none is. Keys of
    /// app settings live in another cache and are written one by one.
    pub fn set_metas(&self, pairs: &[(&str, &str)]) -> Result<()> {
        if pairs
            .iter()
            .any(|(key, _)| self.app_settings_store(key).is_some())
        {
            for (key, value) in pairs {
                self.set_meta(key, value)?;
            }
            return Ok(());
        }
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        for (key, value) in pairs {
            transaction.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn meta_time(&self, key: &str) -> Result<Option<DateTime<Utc>>> {
        Ok(self
            .meta(key)?
            .and_then(|value| value.parse().ok())
            .map(from_millis))
    }

    pub fn set_meta_time(&self, key: &str, time: DateTime<Utc>) -> Result<()> {
        self.set_meta(key, &to_millis(time).to_string())
    }
}
