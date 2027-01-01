use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags};

use crate::error::{Error, Result};
use crate::migrations;

pub const DATA_DIR_NAME: &str = "RustyTeams";
pub const LEGACY_DATA_DIR_NAME: &str = "ms-teams-linux";
const DATABASE_FILE: &str = "cache.sqlite3";
const SLOW_WAIT: Duration = Duration::from_millis(50);
const SLOW_HOLD: Duration = Duration::from_millis(100);
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const WRITER_CACHE_SIZE_KIB: i64 = -16_000;
const READER_CACHE_SIZE_KIB: i64 = -8_000;
const JOURNAL_SIZE_LIMIT_BYTES: i64 = 67_108_864;
const READERS: usize = 3;

static SLOW_LOCK_REPORTER: OnceLock<fn(String)> = OnceLock::new();

pub fn report_slow_locks_to(reporter: fn(String)) {
    let _ = SLOW_LOCK_REPORTER.set(reporter);
}

fn report_slow_lock(message: String) {
    if let Some(reporter) = SLOW_LOCK_REPORTER.get() {
        reporter(message);
    }
}

/// Where the app keeps the home org's data. On Windows the local folder, not the roaming one.
pub fn default_database_path(account: &crate::account::Account) -> Result<PathBuf> {
    let folder = account.data_local_dir().ok_or(Error::NoDataDirectory)?;
    Ok(folder.join(DATABASE_FILE))
}

pub struct Store {
    connection: Mutex<Connection>,
    /// WAL lets these read while the writer holds `connection`; `None` for an in-memory store.
    readers: Option<ReaderPool>,
    pub(crate) google_tokens: Mutex<HashMap<String, crate::calendar_accounts::CachedGoogleTokens>>,
    pub(crate) google_token_read_failures: Mutex<HashMap<String, Instant>>,
    /// Held while the calendar accounts are saved, and from read to save in an update.
    pub(crate) calendar_accounts_write: Mutex<()>,
    /// A guest org's cache keeps the app's settings in the home org's cache.
    pub(crate) app_settings: std::sync::OnceLock<crate::app_settings::AppSettings>,
}

struct ReaderPool {
    idle: Mutex<Vec<Connection>>,
    available: Condvar,
}

impl ReaderPool {
    fn new(connections: Vec<Connection>) -> Self {
        ReaderPool {
            idle: Mutex::new(connections),
            available: Condvar::new(),
        }
    }

    fn checkout(&self) -> Result<Connection> {
        let mut idle = self.idle.lock().map_err(|_| Error::Poisoned)?;
        loop {
            if let Some(connection) = idle.pop() {
                return Ok(connection);
            }
            idle = self.available.wait(idle).map_err(|_| Error::Poisoned)?;
        }
    }

    fn checkin(&self, connection: Connection) {
        if let Ok(mut idle) = self.idle.lock() {
            idle.push(connection);
            self.available.notify_one();
        }
    }
}

impl Store {
    pub fn open_default(account: &crate::account::Account) -> Result<Self> {
        Self::open_in_account(&default_database_path(account)?, account)
    }

    /// Opens a cache of `account`: its data folder is made private also when it already existed.
    pub fn open_in_account(path: &Path, account: &crate::account::Account) -> Result<Self> {
        let folder = default_database_path(account)
            .ok()
            .and_then(|path| path.parent().map(Path::to_owned));
        Self::open_with_private_folder(path, folder.as_deref())
    }

    /// Opens a cache; only a folder it creates is made private.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_private_folder(path, None)
    }

    fn open_with_private_folder(path: &Path, private_folder: Option<&Path>) -> Result<Self> {
        #[cfg(not(unix))]
        let _ = private_folder;
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            #[cfg(unix)]
            let created = !parent.exists();
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder
                .create(parent)
                .map_err(|source| Error::DataDirectory {
                    path: parent.display().to_string(),
                    source,
                })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if created || private_folder == Some(parent) {
                    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
                        .map_err(|source| Error::DataDirectory {
                            path: parent.display().to_string(),
                            source,
                        })?;
                }
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            (|| -> std::io::Result<()> {
                let file = std::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .mode(0o600)
                    .open(path)?;
                file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
                tighten_sidecars(path)
            })()
            .map_err(|source| Error::DataDirectory {
                path: path.display().to_string(),
                source,
            })?;
        }
        let connection = Connection::open(path)?;
        connection.busy_timeout(BUSY_TIMEOUT)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        let mut store = Self::from_connection(connection)?;
        #[cfg(unix)]
        tighten_sidecars(path).map_err(|source| Error::DataDirectory {
            path: path.display().to_string(),
            source,
        })?;
        let readers: Vec<Connection> = (0..READERS)
            .map(|_| open_reader(path))
            .collect::<Result<_>>()?;
        store.readers = Some(ReaderPool::new(readers));
        Ok(store)
    }

    /// For a look from outside while the app may be closed: changes nothing, not even the schema.
    /// `None` when an older version wrote it and only the app can bring it up to date.
    pub fn open_read_only(path: &Path) -> Result<Option<Self>> {
        let connection = open_reader(path)?;
        let found: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let supported = migrations::latest_version();
        match found.cmp(&supported) {
            std::cmp::Ordering::Less => Ok(None),
            std::cmp::Ordering::Equal => Ok(Some(Self::with_connection(connection))),
            std::cmp::Ordering::Greater => Err(Error::SchemaTooNew { found, supported }),
        }
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    fn from_connection(mut connection: Connection) -> Result<Self> {
        connection.busy_timeout(BUSY_TIMEOUT)?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        connection.pragma_update(None, "temp_store", "MEMORY")?;
        connection.pragma_update(None, "cache_size", WRITER_CACHE_SIZE_KIB)?;
        connection.pragma_update(None, "journal_size_limit", JOURNAL_SIZE_LIMIT_BYTES)?;
        migrations::migrate(&mut connection)?;
        connection.pragma_update(None, "secure_delete", "ON")?;
        Ok(Self::with_connection(connection))
    }

    fn with_connection(connection: Connection) -> Self {
        Store {
            connection: Mutex::new(connection),
            readers: None,
            google_tokens: Mutex::new(HashMap::new()),
            google_token_read_failures: Mutex::new(HashMap::new()),
            calendar_accounts_write: Mutex::new(()),
            app_settings: std::sync::OnceLock::new(),
        }
    }

    pub fn schema_version(&self) -> Result<i64> {
        Ok(self
            .lock()?
            .pragma_query_value(None, "user_version", |row| row.get(0))?)
    }

    #[track_caller]
    pub(crate) fn lock(&self) -> Result<StoreGuard<'_>> {
        let location = Location::caller();
        let asked = Instant::now();
        let connection = self.connection.lock().map_err(|_| Error::Poisoned)?;
        guard(GuardedConnection::Locked(connection), location, asked)
    }

    /// A read-only connection, so a long write elsewhere does not block the caller.
    #[track_caller]
    pub(crate) fn read(&self) -> Result<StoreGuard<'_>> {
        let location = Location::caller();
        let asked = Instant::now();
        let Some(pool) = &self.readers else {
            let connection = self.connection.lock().map_err(|_| Error::Poisoned)?;
            return guard(GuardedConnection::Locked(connection), location, asked);
        };
        let connection = pool.checkout()?;
        guard(
            GuardedConnection::Pooled {
                pool,
                connection: Some(connection),
            },
            location,
            asked,
        )
    }
}

#[cfg(unix)]
fn tighten_sidecars(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for suffix in ["-wal", "-shm"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        match std::fs::set_permissions(Path::new(&name), std::fs::Permissions::from_mode(0o600)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(crate) fn open_reader(path: &Path) -> Result<Connection> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(BUSY_TIMEOUT)?;
    connection.pragma_update(None, "temp_store", "MEMORY")?;
    connection.pragma_update(None, "cache_size", READER_CACHE_SIZE_KIB)?;
    Ok(connection)
}

enum GuardedConnection<'a> {
    Locked(MutexGuard<'a, Connection>),
    Pooled {
        pool: &'a ReaderPool,
        connection: Option<Connection>,
    },
}

fn guard<'a>(
    connection: GuardedConnection<'a>,
    location: &'static Location<'static>,
    asked: Instant,
) -> Result<StoreGuard<'a>> {
    let waited = asked.elapsed();
    if waited >= SLOW_WAIT {
        report_slow_lock(format!(
            "store lock waited {} ms at {location} on {}",
            waited.as_millis(),
            thread_label()
        ));
    }
    Ok(StoreGuard {
        connection,
        location,
        taken: Instant::now(),
    })
}

pub(crate) struct StoreGuard<'a> {
    connection: GuardedConnection<'a>,
    location: &'static Location<'static>,
    taken: Instant,
}

impl Deref for StoreGuard<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        match &self.connection {
            GuardedConnection::Locked(connection) => connection,
            GuardedConnection::Pooled { connection, .. } => connection
                .as_ref()
                .expect("pooled connection present until drop"),
        }
    }
}

impl DerefMut for StoreGuard<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        match &mut self.connection {
            GuardedConnection::Locked(connection) => connection,
            GuardedConnection::Pooled { connection, .. } => connection
                .as_mut()
                .expect("pooled connection present until drop"),
        }
    }
}

impl Drop for StoreGuard<'_> {
    fn drop(&mut self) {
        if let GuardedConnection::Pooled { pool, connection } = &mut self.connection
            && let Some(connection) = connection.take()
        {
            pool.checkin(connection);
        }
        let held = self.taken.elapsed();
        if held >= SLOW_HOLD {
            report_slow_lock(format!(
                "store lock held {} ms at {} on {}",
                held.as_millis(),
                self.location,
                thread_label()
            ));
        }
    }
}

fn thread_label() -> String {
    let thread = std::thread::current();
    thread
        .name()
        .map_or_else(|| format!("{:?}", thread.id()), str::to_owned)
}

pub(crate) fn json_ids(ids: &[String]) -> String {
    serde_json::to_string(ids).unwrap_or_else(|_| "[]".to_owned())
}

#[cfg(test)]
mod tests {
    use super::Store;

    #[cfg(unix)]
    #[test]
    fn database_and_sidecars_are_private_in_new_and_existing_directories() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let parent = directory.path().join("data");
        let path = parent.join("cache.sqlite3");
        for _ in 0..2 {
            let store = Store::open(&path).unwrap();
            store.set_meta("key", "private").unwrap();
            for (path, expected) in [
                (parent.clone(), 0o700),
                (path.clone(), 0o600),
                (parent.join("cache.sqlite3-wal"), 0o600),
                (parent.join("cache.sqlite3-shm"), 0o600),
            ] {
                assert_eq!(
                    std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                    expected,
                    "{}",
                    path.display()
                );
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o777)).unwrap();
            }
            // Reopen while WAL/SHM still exist, to cover tightening existing files.
            let reopened = Store::open(&path).unwrap();
            assert_eq!(
                std::fs::metadata(&parent).unwrap().permissions().mode() & 0o777,
                0o777
            );
            for file in [
                &path,
                &parent.join("cache.sqlite3-wal"),
                &parent.join("cache.sqlite3-shm"),
            ] {
                assert_eq!(
                    std::fs::metadata(file).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
            drop(reopened);
            std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_existing_account_folder_is_made_private_and_another_folder_is_not() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let (own, other) = (directory.path().join("own"), directory.path().join("other"));
        for folder in [&own, &other] {
            std::fs::create_dir(folder).unwrap();
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o755)).unwrap();
            Store::open_with_private_folder(&folder.join("cache.sqlite3"), Some(&own)).unwrap();
        }
        let mode = |folder: &std::path::Path| {
            std::fs::metadata(folder).unwrap().permissions().mode() & 0o777
        };
        assert_eq!((mode(&own), mode(&other)), (0o700, 0o755));
    }

    #[cfg(unix)]
    #[test]
    fn opening_a_custom_database_does_not_chmod_a_shared_directory() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o1777))
            .unwrap();
        let path = directory.path().join("cache.sqlite3");
        let store = Store::open(&path).unwrap();
        store.set_meta("private", "value").unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(directory.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o7777,
            0o1777
        );
    }

    #[test]
    fn a_read_does_not_wait_for_a_held_write_lock() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("cache.sqlite3")).unwrap();
        store.set_meta("key", "before").unwrap();
        let writer = store.lock().unwrap();
        writer
            .execute_batch("BEGIN IMMEDIATE; UPDATE meta SET value = 'during' WHERE key = 'key';")
            .unwrap();
        assert_eq!(store.meta("key").unwrap().as_deref(), Some("before"));
        writer.execute_batch("COMMIT;").unwrap();
        drop(writer);
        assert_eq!(store.meta("key").unwrap().as_deref(), Some("during"));
    }

    #[test]
    fn writer_and_reader_connections_apply_tuning_pragmas() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("cache.sqlite3")).unwrap();
        {
            let writer = store.lock().unwrap();
            let busy_timeout: i64 = writer
                .pragma_query_value(None, "busy_timeout", |row| row.get(0))
                .unwrap();
            let temp_store: i64 = writer
                .pragma_query_value(None, "temp_store", |row| row.get(0))
                .unwrap();
            let cache_size: i64 = writer
                .pragma_query_value(None, "cache_size", |row| row.get(0))
                .unwrap();
            let journal_size_limit: i64 = writer
                .pragma_query_value(None, "journal_size_limit", |row| row.get(0))
                .unwrap();
            assert_eq!(busy_timeout, 5_000);
            assert_eq!(temp_store, 2); // MEMORY
            assert_eq!(cache_size, -16_000);
            assert_eq!(journal_size_limit, 67_108_864);
        }
        {
            let reader = store.read().unwrap();
            let busy_timeout: i64 = reader
                .pragma_query_value(None, "busy_timeout", |row| row.get(0))
                .unwrap();
            let temp_store: i64 = reader
                .pragma_query_value(None, "temp_store", |row| row.get(0))
                .unwrap();
            let cache_size: i64 = reader
                .pragma_query_value(None, "cache_size", |row| row.get(0))
                .unwrap();
            assert_eq!(busy_timeout, 5_000);
            assert_eq!(temp_store, 2); // MEMORY
            assert_eq!(cache_size, -8_000);
        }

        let memory = Store::open_in_memory().unwrap();
        let conn = memory.lock().unwrap();
        let busy_timeout: i64 = conn
            .pragma_query_value(None, "busy_timeout", |row| row.get(0))
            .unwrap();
        let temp_store: i64 = conn
            .pragma_query_value(None, "temp_store", |row| row.get(0))
            .unwrap();
        let cache_size: i64 = conn
            .pragma_query_value(None, "cache_size", |row| row.get(0))
            .unwrap();
        assert_eq!(busy_timeout, 5_000);
        assert_eq!(temp_store, 2);
        assert_eq!(cache_size, -16_000);
    }

    #[test]
    fn reader_pool_avoids_head_of_line_blocking_and_handles_concurrency() {
        use std::sync::{Arc, mpsc};
        use std::time::Duration;

        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&directory.path().join("cache.sqlite3")).unwrap());
        store.set_meta("k", "v").unwrap();

        // Hold all three readers; release only the second while the first and third stay held.
        // A waiting reader must take the freed connection instead of blocking behind the first.
        let r1 = store.read().unwrap();
        let r2 = store.read().unwrap();
        let r3 = store.read().unwrap();

        let (started_tx, started_rx) = mpsc::channel();
        let (acquired_tx, acquired_rx) = mpsc::channel();
        let store_for_waiter = Arc::clone(&store);
        let waiter = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let guard = store_for_waiter.read().unwrap();
            let value: String = guard
                .query_row("SELECT value FROM meta WHERE key = 'k'", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(value, "v");
            acquired_tx.send(()).unwrap();
        });

        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(r2);
        acquired_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("waiting reader must acquire freed reader without waiting on first reader");
        drop(r1);
        drop(r3);
        waiter.join().unwrap();

        // Concurrent readers and writers share the pool cleanly without deadlocking.
        let mut handles = Vec::new();
        for thread_idx in 0..12 {
            let store = Arc::clone(&store);
            handles.push(std::thread::spawn(move || {
                for iter in 0..40 {
                    if thread_idx == 0 && iter % 4 == 0 {
                        store.set_meta("k", &format!("v-{iter}")).unwrap();
                    } else {
                        assert!(store.meta("k").unwrap().is_some());
                    }
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
    }
}
