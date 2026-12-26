use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};

use crate::error::Result;
use crate::store::Store;
use crate::time::{from_millis, to_millis};

/// One value of a database another process owns. Nothing is migrated or written.
pub fn read_meta(path: &std::path::Path, key: &str) -> Result<Option<String>> {
    Ok(crate::store::open_reader(path)?
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
            row.get(0)
        })
        .optional()?)
}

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
    /// app settings live in another cache: pairs of both kinds are written one by one.
    pub fn set_metas(&self, pairs: &[(&str, &str)]) -> Result<()> {
        if let Some((first, _)) = pairs.first()
            && let Some(home) = self.app_settings_store(first)
            && pairs
                .iter()
                .all(|(key, _)| self.app_settings_store(key).is_some())
        {
            return home.set_metas(pairs);
        }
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

    /// Read related organization-local metadata from one SQLite snapshot.
    pub fn org_meta_snapshot<const N: usize>(
        &self,
        keys: [&str; N],
    ) -> Result<[Option<String>; N]> {
        let connection = self.read()?;
        let transaction = connection.unchecked_transaction()?;
        let mut values = [const { None }; N];
        {
            let mut query = transaction.prepare("SELECT value FROM meta WHERE key = ?1")?;
            for (key, value) in keys.into_iter().zip(&mut values) {
                // An invalid value belongs to this key only. Keep neighboring
                // preferences from the same snapshot.
                *value = query
                    .query_row([key], |row| Ok(row.get::<_, String>(0).ok()))
                    .optional()?
                    .flatten();
            }
        }
        transaction.commit()?;
        Ok(values)
    }

    /// Persist related organization-local metadata in one transaction.
    pub fn set_org_meta_batch(&self, values: &[(&str, String)]) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        {
            let mut upsert = transaction.prepare(
                "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            )?;
            for (key, value) in values {
                upsert.execute(params![key, value])?;
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn org_meta_snapshot_keeps_valid_preferences_next_to_a_bad_value() {
        let store = Store::open_in_memory().unwrap();
        store.set_meta("previews", "false").unwrap();
        store
            .lock()
            .unwrap()
            .execute("INSERT INTO meta (key, value) VALUES ('layout', X'FF')", [])
            .unwrap();
        let [layout, previews] = store.org_meta_snapshot(["layout", "previews"]).unwrap();
        assert_eq!(layout, None);
        assert_eq!(previews.as_deref(), Some("false"));
    }

    #[test]
    fn org_meta_batch_rolls_back_every_setting_on_error() {
        let store = Store::open_in_memory().unwrap();
        store.set_meta("adaptive", "false").unwrap();
        store
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER reject_layout BEFORE INSERT ON meta
             WHEN NEW.key = 'layout' BEGIN SELECT RAISE(ABORT, 'test failure'); END;",
            )
            .unwrap();

        assert!(
            store
                .set_org_meta_batch(&[
                    ("adaptive", "true".to_owned()),
                    ("layout", "false".to_owned()),
                ])
                .is_err()
        );
        let [adaptive, layout] = store.org_meta_snapshot(["adaptive", "layout"]).unwrap();
        assert_eq!(adaptive.as_deref(), Some("false"));
        assert_eq!(layout, None);
    }
}
