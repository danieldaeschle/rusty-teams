//! Copies the Microsoft sign-in cookies of a Chromium profile the user already signs in with into
//! the app's own sign-in profile, so the first sign-in there needs no password or MFA.
//!
//! Only the rows of the Entra sign-in hosts are copied, as stored: Chromium encrypts cookie values
//! with a key per browser brand (the "Chrome Safe Storage" secret on Linux and macOS), so they
//! decrypt in the sign-in browser only when both profiles belong to the same browser. A session
//! the sign-in browser cannot use ends in the normal sign-in.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use thiserror::Error;

use crate::config::{Config, Engine};

/// The hosts whose cookies hold the Entra session (`ESTSAUTH`, `ESTSAUTHPERSISTENT`, `buid`, ...).
const SIGN_IN_HOSTS: &str =
    "('login.microsoftonline.com', '.login.microsoftonline.com', '.microsoftonline.com')";
/// Chromium's cookie database inside its profile folder.
const COOKIES_FILE: &str = "Default/Cookies";
/// The copy of the source database the import reads, beside the target: the source browser keeps
/// its own database open and locked.
const SNAPSHOT_FILE: &str = "Default/Cookies-sign-in-import";

#[derive(Debug, Error)]
pub enum ImportError {
    #[error("the sign-in browser is Firefox; the import copies Chromium cookies only")]
    Firefox,
    #[error("the import needs the Chromium sign-in browser of Linux or macOS")]
    Platform,
    #[error("{0} has no cookie database")]
    NoCookies(PathBuf),
    #[error("{0} holds no Microsoft sign-in")]
    NoSignIn(PathBuf),
    #[error(
        "the cookie databases differ (version {source_version} and {target_version}): \
         import from a profile of the sign-in browser"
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
    /// `~/.config/google-chrome/Profile 1`) into this sign-in profile. The sign-in browser must not
    /// run. Returns the number of cookies copied.
    pub fn import_sign_in(&self, source: &Path) -> Result<usize, ImportError> {
        if self.engine == Engine::Firefox {
            return Err(ImportError::Firefox);
        }
        if !self.platform.uses_unix_paths() {
            return Err(ImportError::Platform);
        }
        import_sign_in_cookies(source, Path::new(&self.profile))
    }
}

pub(crate) fn import_sign_in_cookies(source: &Path, target: &Path) -> Result<usize, ImportError> {
    let source_file = source.join("Cookies");
    if !source_file.is_file() {
        return Err(ImportError::NoCookies(source.to_path_buf()));
    }
    let target_file = target.join(COOKIES_FILE);
    let snapshot = target.join(SNAPSHOT_FILE);
    create_private_folder(snapshot.parent().unwrap_or(target))?;
    std::fs::copy(&source_file, &snapshot)?;
    let result = copy_sign_in(&snapshot, &target_file);
    let _ = std::fs::remove_file(&snapshot);
    match result {
        Ok(0) => Err(ImportError::NoSignIn(source.to_path_buf())),
        other => other,
    }
}

fn copy_sign_in(snapshot: &Path, target_file: &Path) -> Result<usize, ImportError> {
    let sign_in_rows: usize = Connection::open(snapshot)?.query_row(
        &format!("SELECT COUNT(*) FROM cookies WHERE host_key IN {SIGN_IN_HOSTS}"),
        [],
        |row| row.get(0),
    )?;
    if sign_in_rows == 0 {
        return Ok(0);
    }
    if target_file.exists() {
        merge_into(snapshot, target_file)
    } else {
        keep_only_sign_in(snapshot)?;
        std::fs::rename(snapshot, target_file)?;
        Ok(sign_in_rows)
    }
}

/// A sign-in profile that does not exist yet gets the snapshot itself, with every other site's
/// cookies taken out: the sign-in browser opens a database of its own schema as it is.
fn keep_only_sign_in(snapshot: &Path) -> Result<(), ImportError> {
    let connection = Connection::open(snapshot)?;
    connection.execute(
        &format!("DELETE FROM cookies WHERE host_key NOT IN {SIGN_IN_HOSTS}"),
        [],
    )?;
    // Deleted rows stay readable in free pages until a vacuum.
    connection.execute_batch("VACUUM")?;
    Ok(())
}

/// Replaces the sign-in rows of `target` by those of `snapshot`. Fails while the sign-in browser
/// runs: Chromium holds its cookie database locked.
fn merge_into(snapshot: &Path, target: &Path) -> Result<usize, ImportError> {
    let mut connection = Connection::open(target)?;
    connection.execute("ATTACH DATABASE ?1 AS source", [snapshot.to_string_lossy()])?;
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
        &format!(
            "INSERT INTO main.cookies ({columns}) SELECT {columns} FROM source.cookies \
             WHERE host_key IN {SIGN_IN_HOSTS}"
        ),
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

    /// The columns of Chromium's `cookies` table that matter here; the real one has more.
    fn cookie_database(folder: &Path, version: &str, cookies: &[(&str, &str, &[u8])]) {
        std::fs::create_dir_all(folder).unwrap();
        let connection = Connection::open(folder.join("Cookies")).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE meta (key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
                 CREATE TABLE cookies (host_key TEXT NOT NULL, name TEXT NOT NULL,
                     path TEXT NOT NULL, encrypted_value BLOB NOT NULL,
                     UNIQUE (host_key, name, path));",
            )
            .unwrap();
        connection
            .execute("INSERT INTO meta VALUES ('version', ?1)", [version])
            .unwrap();
        for (host, name, value) in cookies {
            connection
                .execute(
                    "INSERT INTO cookies VALUES (?1, ?2, '/', ?3)",
                    rusqlite::params![host, name, value],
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

    fn everyday_profile(folder: &Path) {
        cookie_database(
            folder,
            "24",
            &[
                (
                    ".login.microsoftonline.com",
                    "ESTSAUTHPERSISTENT",
                    b"v11 persistent",
                ),
                ("login.microsoftonline.com", "buid", b"v11 buid"),
                (".microsoftonline.com", "wlidperf", b"v10 perf"),
                (".evil-login.microsoftonline.com", "ESTSAUTH", b"v11 other"),
                (".example.com", "session", b"v11 other site"),
            ],
        );
    }

    fn sign_in_rows() -> Vec<(String, String, Vec<u8>)> {
        vec![
            (
                ".login.microsoftonline.com".into(),
                "ESTSAUTHPERSISTENT".into(),
                b"v11 persistent".to_vec(),
            ),
            (
                ".microsoftonline.com".into(),
                "wlidperf".into(),
                b"v10 perf".to_vec(),
            ),
            (
                "login.microsoftonline.com".into(),
                "buid".into(),
                b"v11 buid".to_vec(),
            ),
        ]
    }

    #[test]
    fn a_new_sign_in_profile_gets_only_the_sign_in_cookies() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("Profile 1");
        let target = folder.path().join("rusty-teams-chrome");
        everyday_profile(&source);

        assert_eq!(import_sign_in_cookies(&source, &target).unwrap(), 3);

        assert_eq!(cookies(&target.join(COOKIES_FILE)), sign_in_rows());
        assert!(!target.join(SNAPSHOT_FILE).exists());
        assert_eq!(
            cookies(&source.join("Cookies")).len(),
            5,
            "the source stays as it was"
        );
    }

    #[test]
    fn an_existing_sign_in_profile_keeps_its_other_cookies_and_replaces_the_sign_in() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("Profile 1");
        let target = folder.path().join("rusty-teams-chrome");
        everyday_profile(&source);
        cookie_database(
            &target.join("Default"),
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

        assert_eq!(import_sign_in_cookies(&source, &target).unwrap(), 3);

        let mut expected = sign_in_rows();
        expected.push((
            "teams.cloud.microsoft".into(),
            "authtoken".into(),
            b"v11 teams".to_vec(),
        ));
        assert_eq!(cookies(&target.join(COOKIES_FILE)), expected);
    }

    #[test]
    fn columns_are_matched_by_name() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("Profile 1");
        let target = folder.path().join("rusty-teams-chrome");
        everyday_profile(&source);
        let target_default = target.join("Default");
        std::fs::create_dir_all(&target_default).unwrap();
        Connection::open(target_default.join("Cookies"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE meta (key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
                 INSERT INTO meta VALUES ('version', '24');
                 CREATE TABLE cookies (name TEXT NOT NULL, encrypted_value BLOB NOT NULL,
                     host_key TEXT NOT NULL, path TEXT NOT NULL,
                     UNIQUE (host_key, name, path));",
            )
            .unwrap();

        assert_eq!(import_sign_in_cookies(&source, &target).unwrap(), 3);

        assert_eq!(cookies(&target.join(COOKIES_FILE)), sign_in_rows());
    }

    #[test]
    fn another_cookie_schema_is_refused_and_the_target_stays_as_it_was() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("Profile 1");
        let target = folder.path().join("rusty-teams-chrome");
        everyday_profile(&source);
        cookie_database(
            &target.join("Default"),
            "23",
            &[("login.microsoftonline.com", "buid", b"v11 own buid")],
        );

        let error = import_sign_in_cookies(&source, &target).unwrap_err();

        assert!(matches!(error, ImportError::Version { .. }), "{error}");
        assert_eq!(cookies(&target.join(COOKIES_FILE)).len(), 1);
        assert!(!target.join(SNAPSHOT_FILE).exists());
    }

    #[test]
    fn a_profile_without_a_sign_in_is_reported_and_keeps_the_own_sign_in() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("Profile 1");
        let target = folder.path().join("rusty-teams-chrome");
        cookie_database(&source, "24", &[(".example.com", "session", b"v11")]);
        cookie_database(
            &target.join("Default"),
            "24",
            &[("login.microsoftonline.com", "buid", b"v11 own buid")],
        );

        let error = import_sign_in_cookies(&source, &target).unwrap_err();

        assert!(matches!(error, ImportError::NoSignIn(_)), "{error}");
        assert_eq!(cookies(&target.join(COOKIES_FILE)).len(), 1);
    }

    #[test]
    fn a_folder_without_cookies_is_reported() {
        let folder = tempfile::tempdir().unwrap();

        let error =
            import_sign_in_cookies(&folder.path().join("missing"), folder.path()).unwrap_err();

        assert!(matches!(error, ImportError::NoCookies(_)), "{error}");
    }
}
