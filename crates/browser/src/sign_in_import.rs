//! Copies the Microsoft sign-in cookies of a Chromium profile the user already signs in with into
//! the app's own sign-in profile, so the first sign-in there needs no password or MFA.
//!
//! Only the rows of the Entra sign-in hosts are copied, as stored: Chromium encrypts cookie values
//! with a key per browser brand (the "Chrome Safe Storage" secret on Linux and macOS), so they
//! decrypt in the sign-in browser only when both profiles belong to the same browser. A session
//! the sign-in browser cannot use ends in the normal sign-in. See ADR 0061.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use thiserror::Error;

use crate::config::{Config, Engine};

/// The hosts whose cookies hold the Entra session (`ESTSAUTH`, `ESTSAUTHPERSISTENT`, `buid`, ...).
const SIGN_IN_HOSTS: &str =
    "('login.microsoftonline.com', '.login.microsoftonline.com', '.microsoftonline.com')";
/// Chromium's cookie database in a profile folder. Linux and macOS keep it there; Windows moved
/// it to `Network/Cookies`.
const COOKIES_FILE: &str = "Cookies";
/// The profile folder of the app's sign-in browser inside its user data folder.
const DEFAULT_PROFILE: &str = "Default";
/// SQLite's rollback journal beside a database. A copy without it may hold half a transaction.
const JOURNAL_SUFFIX: &str = "-journal";

#[derive(Debug, Error)]
pub enum ImportError {
    #[error("the sign-in browser is Firefox; the import copies Chromium cookies only")]
    Firefox,
    #[error("the import needs the Chromium sign-in browser of Linux or macOS")]
    Platform,
    #[error("a browser still runs on the sign-in profile {0} (pid {1}): quit it first")]
    Running(String, String),
    #[error("{0} has no cookie database")]
    NoCookies(PathBuf),
    #[error("{0} holds no Microsoft sign-in")]
    NoSignIn(PathBuf),
    #[error(
        "the profile's cookie database is version {source_version}, the sign-in profile's \
         version {target_version}: import from a profile of the sign-in browser, and after a \
         browser update start and quit Rusty Teams once so its profile is updated too"
    )]
    Version {
        source_version: String,
        target_version: String,
    },
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("cookie database: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

impl Config {
    /// Copies the Microsoft sign-in cookies of the Chromium profile folder `source` (such as
    /// `~/.config/google-chrome/Profile 1`) into this sign-in profile, replacing the sign-in it
    /// holds. Returns the number of cookies copied.
    pub fn import_sign_in(&self, source: &Path) -> Result<usize, ImportError> {
        if self.engine == Engine::Firefox {
            return Err(ImportError::Firefox);
        }
        if !self.platform.uses_unix_paths() {
            return Err(ImportError::Platform);
        }
        // Chromium reads its cookies at start and writes its own back: an import under a running
        // browser would be lost, or refused by its lock.
        if let Some(pid) = crate::process::profile_holder(self.platform, &self.profile) {
            return Err(ImportError::Running(self.profile.clone(), pid));
        }
        import_sign_in_cookies(source, Path::new(&self.profile))
    }
}

pub(crate) fn import_sign_in_cookies(source: &Path, target: &Path) -> Result<usize, ImportError> {
    let source_file = source.join(COOKIES_FILE);
    if !source_file.is_file() {
        return Err(ImportError::NoCookies(source.to_path_buf()));
    }
    // The source browser keeps its database open, so it is read from a copy. The copy holds every
    // site's cookies: it stays in a private temporary folder that is removed on return.
    let snapshot_folder = tempfile::tempdir()?;
    let snapshot = snapshot_folder.path().join(COOKIES_FILE);
    std::fs::copy(&source_file, &snapshot)?;
    let journal = with_suffix(&source_file, JOURNAL_SUFFIX);
    if journal.is_file() {
        // Opening the copy rolls back what the journal says was half written.
        std::fs::copy(&journal, with_suffix(&snapshot, JOURNAL_SUFFIX))?;
    }
    let snapshot_connection = Connection::open(&snapshot)?;
    snapshot_connection.execute(
        &format!("DELETE FROM cookies WHERE host_key NOT IN {SIGN_IN_HOSTS}"),
        [],
    )?;
    let sign_in_rows: usize =
        snapshot_connection.query_row("SELECT COUNT(*) FROM cookies", [], |row| row.get(0))?;
    if sign_in_rows == 0 {
        return Err(ImportError::NoSignIn(source.to_path_buf()));
    }
    let target_folder = target.join(DEFAULT_PROFILE);
    let target_file = target_folder.join(COOKIES_FILE);
    if target_file.exists() {
        drop(snapshot_connection);
        return merge_into(&snapshot, &target_file);
    }
    // A sign-in profile without cookies gets a compact copy of the snapshot, which holds only the
    // sign-in now: the sign-in browser opens a database of its own schema as it is.
    let created = if !target.exists() {
        Some(target)
    } else if !target_folder.exists() {
        Some(target_folder.as_path())
    } else {
        None
    };
    create_private_folder(&target_folder)?;
    let written = sqlite_path(&target_file)
        .map_err(ImportError::from)
        .and_then(|path| {
            snapshot_connection.execute("VACUUM INTO ?1", [path])?;
            restrict_to_user(&target_file)?;
            Ok(())
        });
    if let Err(error) = written {
        // The app takes an existing profile folder for one that signed in before.
        match created {
            Some(folder) => {
                let _ = std::fs::remove_dir_all(folder);
            }
            None => {
                let _ = std::fs::remove_file(&target_file);
            }
        }
        return Err(error);
    }
    Ok(sign_in_rows)
}

/// The cookies are the user's alone, as Chromium keeps them; `VACUUM INTO` follows the umask.
fn restrict_to_user(file: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

/// A path SQL takes as text. A lossy one would name another file.
fn sqlite_path(file: &Path) -> std::io::Result<&str> {
    file.to_str().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidFilename,
            file.display().to_string(),
        )
    })
}

fn with_suffix(file: &Path, suffix: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Replaces the sign-in rows of `target` by those of `snapshot`, which holds nothing else.
fn merge_into(snapshot: &Path, target: &Path) -> Result<usize, ImportError> {
    let mut connection = Connection::open(target)?;
    connection.execute("ATTACH DATABASE ?1 AS source", [sqlite_path(snapshot)?])?;
    let source_version = schema_version(&connection, "source")?;
    let target_version = schema_version(&connection, "main")?;
    if source_version != target_version {
        return Err(ImportError::Version {
            source_version: source_version.unwrap_or_default(),
            target_version: target_version.unwrap_or_default(),
        });
    }
    // By name: a database Chromium migrated has its added columns in another order than a new one.
    let columns = column_list(&connection)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute(
        &format!("DELETE FROM main.cookies WHERE host_key IN {SIGN_IN_HOSTS}"),
        [],
    )?;
    let copied = transaction.execute(
        &format!("INSERT INTO main.cookies ({columns}) SELECT {columns} FROM source.cookies"),
        [],
    )?;
    transaction.commit()?;
    Ok(copied)
}

fn column_list(connection: &Connection) -> rusqlite::Result<String> {
    let mut statement =
        connection.prepare("SELECT name FROM pragma_table_info('cookies', 'main')")?;
    let names = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(names
        .iter()
        .map(|name| format!("\"{}\"", name.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(", "))
}

/// Chromium's cookie schema version, `meta.version`: the same version has the same columns.
fn schema_version(connection: &Connection, database: &str) -> rusqlite::Result<Option<String>> {
    connection
        .query_row(
            &format!("SELECT CAST(value AS TEXT) FROM {database}.meta WHERE key = 'version'"),
            [],
            |row| row.get(0),
        )
        .optional()
}

/// The profile holds the session, so a folder the import creates is the user's alone, as the
/// browser makes it.
fn create_private_folder(folder: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Chromium's cookie database of schema version 24, as Chrome 159 creates it.
    const CHROMIUM_SCHEMA: &str = "
        CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
        CREATE TABLE cookies(creation_utc INTEGER NOT NULL,host_key TEXT NOT NULL,
            top_frame_site_key TEXT NOT NULL,name TEXT NOT NULL,value TEXT NOT NULL,
            encrypted_value BLOB NOT NULL,path TEXT NOT NULL,expires_utc INTEGER NOT NULL,
            is_secure INTEGER NOT NULL,is_httponly INTEGER NOT NULL,
            last_access_utc INTEGER NOT NULL,has_expires INTEGER NOT NULL,
            is_persistent INTEGER NOT NULL,priority INTEGER NOT NULL,samesite INTEGER NOT NULL,
            source_scheme INTEGER NOT NULL,source_port INTEGER NOT NULL,
            last_update_utc INTEGER NOT NULL,source_type INTEGER NOT NULL,
            has_cross_site_ancestor INTEGER NOT NULL);
        CREATE UNIQUE INDEX cookies_unique_index ON cookies(host_key, top_frame_site_key,
            has_cross_site_ancestor, name, path, source_scheme, source_port);";

    type Cookie<'a> = (&'a str, &'a str, &'a [u8]);

    fn cookie_database(file: &Path, schema: &str, version: &str, cookies: &[Cookie]) {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let connection = Connection::open(file).unwrap();
        connection.execute_batch(schema).unwrap();
        connection
            .execute("INSERT INTO meta VALUES ('version', ?1)", [version])
            .unwrap();
        let columns: Vec<String> = connection
            .prepare("SELECT name FROM pragma_table_info('cookies')")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for (host, name, value) in cookies {
            let values: Vec<rusqlite::types::Value> = columns
                .iter()
                .map(|column| match column.as_str() {
                    "host_key" => (*host).to_owned().into(),
                    "name" => (*name).to_owned().into(),
                    "encrypted_value" => value.to_vec().into(),
                    "path" => "/".to_owned().into(),
                    "top_frame_site_key" | "value" => String::new().into(),
                    _ => 0i64.into(),
                })
                .collect();
            let placeholders = vec!["?"; columns.len()].join(", ");
            connection
                .execute(
                    &format!("INSERT INTO cookies VALUES ({placeholders})"),
                    rusqlite::params_from_iter(values),
                )
                .unwrap();
        }
    }

    fn cookies(file: &Path) -> Vec<(String, String, Vec<u8>)> {
        let connection = Connection::open(file).unwrap();
        let mut statement = connection
            .prepare("SELECT host_key, name, encrypted_value FROM cookies ORDER BY host_key, name")
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    struct Profiles {
        _folder: tempfile::TempDir,
        source: PathBuf,
        target: PathBuf,
    }

    impl Profiles {
        fn new() -> Profiles {
            let folder = tempfile::tempdir().unwrap();
            Profiles {
                source: folder.path().join("google-chrome/Profile 1"),
                target: folder.path().join("rusty-teams-chrome"),
                _folder: folder,
            }
        }

        fn everyday(self) -> Profiles {
            self.source_cookies(&[
                (
                    ".login.microsoftonline.com",
                    "ESTSAUTHPERSISTENT",
                    b"v11 persistent",
                ),
                ("login.microsoftonline.com", "buid", b"v11 buid"),
                (".microsoftonline.com", "wlidperf", b"v10 perf"),
                (".evil-login.microsoftonline.com", "ESTSAUTH", b"v11 other"),
                (".example.com", "session", b"v11 other site"),
            ])
        }

        fn source_cookies(self, cookies: &[Cookie]) -> Profiles {
            cookie_database(
                &self.source.join(COOKIES_FILE),
                CHROMIUM_SCHEMA,
                "24",
                cookies,
            );
            self
        }

        fn target_file(&self) -> PathBuf {
            self.target.join(DEFAULT_PROFILE).join(COOKIES_FILE)
        }

        fn signed_in_before(self, version: &str, cookies: &[Cookie]) -> Profiles {
            cookie_database(&self.target_file(), CHROMIUM_SCHEMA, version, cookies);
            self
        }

        fn import(&self) -> Result<usize, ImportError> {
            import_sign_in_cookies(&self.source, &self.target)
        }
    }

    fn sign_in_rows() -> Vec<(String, String, Vec<u8>)> {
        [
            (
                ".login.microsoftonline.com",
                "ESTSAUTHPERSISTENT",
                "v11 persistent",
            ),
            (".microsoftonline.com", "wlidperf", "v10 perf"),
            ("login.microsoftonline.com", "buid", "v11 buid"),
        ]
        .iter()
        .map(|(host, name, value)| ((*host).into(), (*name).into(), value.as_bytes().to_vec()))
        .collect()
    }

    #[test]
    fn a_new_sign_in_profile_gets_only_the_sign_in_cookies() {
        let profiles = Profiles::new().everyday();

        assert_eq!(profiles.import().unwrap(), 3);

        assert_eq!(cookies(&profiles.target_file()), sign_in_rows());
        let files: Vec<_> = std::fs::read_dir(profiles.target.join(DEFAULT_PROFILE))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(files, [COOKIES_FILE], "no copy of the other sites is left");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(profiles.target_file())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let source = cookies(&profiles.source.join(COOKIES_FILE));
        assert_eq!(source.len(), 5, "the source stays as it was");
    }

    #[test]
    fn an_existing_sign_in_profile_keeps_its_other_cookies_and_replaces_the_sign_in() {
        let profiles = Profiles::new().everyday().signed_in_before(
            "24",
            &[
                ("login.microsoftonline.com", "buid", b"v11 stale buid"),
                (
                    ".login.microsoftonline.com",
                    "ESTSAUTH",
                    b"v11 stale session",
                ),
                ("teams.cloud.microsoft", "authtoken", b"v11 teams"),
            ],
        );

        assert_eq!(profiles.import().unwrap(), 3);

        let mut expected = sign_in_rows();
        expected.push((
            "teams.cloud.microsoft".into(),
            "authtoken".into(),
            b"v11 teams".to_vec(),
        ));
        assert_eq!(cookies(&profiles.target_file()), expected);
    }

    #[test]
    fn columns_are_matched_by_name() {
        let profiles = Profiles::new().everyday();
        // The same columns as the source, in another order.
        let reordered = CHROMIUM_SCHEMA.replace(
            "creation_utc INTEGER NOT NULL,host_key TEXT NOT NULL,",
            "host_key TEXT NOT NULL,creation_utc INTEGER NOT NULL,",
        );
        cookie_database(&profiles.target_file(), &reordered, "24", &[]);

        assert_eq!(profiles.import().unwrap(), 3);

        assert_eq!(cookies(&profiles.target_file()), sign_in_rows());
    }

    #[test]
    fn another_cookie_schema_is_refused_and_the_target_stays_as_it_was() {
        let profiles = Profiles::new().everyday().signed_in_before(
            "23",
            &[("login.microsoftonline.com", "buid", b"v11 own buid")],
        );

        let error = profiles.import().unwrap_err();

        assert!(matches!(error, ImportError::Version { .. }), "{error}");
        assert_eq!(cookies(&profiles.target_file()).len(), 1);
    }

    #[test]
    fn a_profile_without_a_sign_in_is_reported_and_keeps_the_own_sign_in() {
        let profiles = Profiles::new()
            .source_cookies(&[(".example.com", "session", b"v11")])
            .signed_in_before(
                "24",
                &[("login.microsoftonline.com", "buid", b"v11 own buid")],
            );

        let error = profiles.import().unwrap_err();

        assert!(matches!(error, ImportError::NoSignIn(_)), "{error}");
        assert_eq!(cookies(&profiles.target_file()).len(), 1);
    }

    #[test]
    fn a_failed_import_creates_no_sign_in_profile() {
        // The app takes an existing profile folder for one that signed in before.
        let profiles = Profiles::new().source_cookies(&[(".example.com", "session", b"v11")]);

        assert!(profiles.import().is_err());

        assert!(!profiles.target.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_sign_in_profile_the_import_could_not_write_is_removed() {
        use std::os::unix::ffi::OsStrExt;
        let mut profiles = Profiles::new().everyday();
        // SQLite takes the path as text, so a name that is not UTF-8 fails after the folder exists.
        profiles.target = profiles
            .target
            .with_file_name(std::ffi::OsStr::from_bytes(b"rusty-teams-\xff"));

        assert!(profiles.import().is_err());

        assert!(!profiles.target.exists());
    }

    #[test]
    fn a_folder_without_cookies_is_reported() {
        let profiles = Profiles::new();

        let error = profiles.import().unwrap_err();

        assert!(matches!(error, ImportError::NoCookies(_)), "{error}");
        assert!(!profiles.target.exists());
    }
}
