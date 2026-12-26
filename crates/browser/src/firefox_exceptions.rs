//! Puts the Teams sites of the app's Firefox profile on Firefox's tracking protection exception
//! list, the list Settings > Privacy & Security > Enhanced Tracking Protection > Manage Exceptions
//! edits. Firefox keeps it as `trackingprotection` rows in the profile's `permissions.sqlite`.
//!
//! Teams renews its web token every 24 hours in a hidden `login.microsoftonline.com` frame. Under
//! Firefox's third-party cookie restrictions that frame answers `interaction_required` and Teams
//! asks for sign-in again. The exception lifts the restrictions for the Teams page only.
//!
//! The cookie prefs in `user.js` would lift the restrictions for every site, and Firefox resets
//! them on start when the profile has a tracking protection category set (LibreWolf sets
//! `strict`). LibreWolf's autoconfig, read after `user.js`, also clears
//! `permissions.manager.defaultsUrl`. See ADR 0050.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use session::{App, MCAS_SUFFIX};

const PERMISSION_TYPE: &str = "trackingprotection";
const ALLOW_ACTION: i64 = 1;
const EXPIRE_NEVER: i64 = 0;

/// The schema version Firefox gives a database with only the `moz_perms` and `moz_hosts` tables.
/// Firefox upgrades it from there on start; a newer schema is Firefox's to create.
const FIRST_SCHEMA_VERSION: i64 = 12;

/// Firefox's own `moz_perms` and `moz_hosts` tables (`PermissionManager::CreateTable`).
const CREATE_TABLES: &str = "CREATE TABLE moz_perms (
    id INTEGER PRIMARY KEY, origin TEXT, type TEXT, permission INTEGER,
    expireType INTEGER, expireTime INTEGER, modificationTime INTEGER);
CREATE TABLE moz_hosts (
    id INTEGER PRIMARY KEY, host TEXT, type TEXT, permission INTEGER,
    expireType INTEGER, expireTime INTEGER, modificationTime INTEGER,
    isInBrowserElement INTEGER);";

/// The sites of the apps this launch opens, the work ones also through the MCAS proxy. Firefox
/// looks the exception up under `https://` and the page's host, whatever the page's scheme.
pub(crate) fn app_origins(start_urls: &[String]) -> Vec<String> {
    let mut origins = Vec::new();
    for app in [App::Teams, App::Personal] {
        if !start_urls.iter().any(|url| app.is_app_url(url)) {
            continue;
        }
        for origin in app.origins() {
            if origin.ends_with(".microsoft.us")
                && !start_urls.iter().any(|url| {
                    url::Url::parse(url).ok().is_some_and(|parsed| {
                        parsed.scheme() == "https"
                            && parsed.port().is_none()
                            && parsed.host_str() == origin.strip_prefix("https://")
                    })
                })
            {
                continue;
            }
            origins.push((*origin).to_owned());
            if app == App::Teams && !origin.ends_with(".microsoft.us") {
                origins.push(format!("{origin}{MCAS_SUFFIX}"));
            }
        }
    }
    origins
}

/// Adds the missing exceptions for the apps in `start_urls`. Called right before the app starts Firefox on its own profile.
/// On Linux and macOS a Firefox still running on the profile keeps the database locked, so this
/// fails and the next launch adds them.
pub(crate) fn allow_app_sites(profile: &Path, start_urls: &[String]) -> rusqlite::Result<()> {
    let mut connection = Connection::open_with_flags(
        profile.join("permissions.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
    )?;
    connection.busy_timeout(Duration::from_secs(1))?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let has_table: bool = transaction.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'moz_perms')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        let version: i64 = transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version != 0 {
            // A database Firefox made in some other shape: leave it to Firefox.
            return Ok(());
        }
        transaction.execute_batch(CREATE_TABLES)?;
        transaction.pragma_update(None, "user_version", FIRST_SCHEMA_VERSION)?;
    }
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64);
    for origin in app_origins(start_urls) {
        transaction.execute(
            "INSERT INTO moz_perms
                 (origin, type, permission, expireType, expireTime, modificationTime)
             SELECT ?1, ?2, ?3, ?4, 0, ?5
             WHERE NOT EXISTS (SELECT 1 FROM moz_perms WHERE origin = ?1 AND type = ?2)",
            params![origin, PERMISSION_TYPE, ALLOW_ACTION, EXPIRE_NEVER, now_ms],
        )?;
    }
    transaction.commit()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work() -> Vec<String> {
        vec!["https://teams.cloud.microsoft/?login_hint=user%40example.com".to_owned()]
    }

    fn exceptions(profile: &Path) -> Vec<(String, i64, i64)> {
        let connection = Connection::open(profile.join("permissions.sqlite")).unwrap();
        let mut statement = connection
            .prepare(
                "SELECT origin, permission, expireType FROM moz_perms
                 WHERE type = 'trackingprotection' ORDER BY origin",
            )
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn a_new_profile_gets_a_database_firefox_upgrades() {
        let profile = tempfile::tempdir().unwrap();
        allow_app_sites(profile.path(), &work()).unwrap();
        let connection = Connection::open(profile.path().join("permissions.sqlite")).unwrap();
        let version: i64 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, FIRST_SCHEMA_VERSION);
        connection
            .prepare("SELECT host, isInBrowserElement FROM moz_hosts")
            .unwrap();
        let stored = exceptions(profile.path());
        assert_eq!(stored.len(), app_origins(&work()).len());
        assert!(
            stored
                .iter()
                .all(|(_, permission, expire)| *permission == ALLOW_ACTION
                    && *expire == EXPIRE_NEVER)
        );
    }

    #[test]
    fn every_work_site_is_an_exception_once() {
        let profile = tempfile::tempdir().unwrap();
        allow_app_sites(profile.path(), &work()).unwrap();
        allow_app_sites(profile.path(), &work()).unwrap();
        let origins: Vec<String> = exceptions(profile.path())
            .into_iter()
            .map(|(origin, _, _)| origin)
            .collect();
        assert!(!origins.contains(&"https://teams.live.com".to_owned()));
        for origin in [
            "https://teams.cloud.microsoft",
            "https://teams.cloud.microsoft.mcas.ms",
            "https://teams.microsoft.com",
            "https://teams.microsoft.com.mcas.ms",
        ] {
            assert_eq!(
                origins.iter().filter(|stored| *stored == origin).count(),
                1,
                "{origin} in {origins:?}"
            );
        }
    }

    #[test]
    fn a_personal_session_gets_only_its_own_site() {
        assert_eq!(
            app_origins(&["https://teams.live.com/".to_owned()]),
            ["https://teams.live.com"]
        );
        assert_eq!(
            app_origins(&["https://teams.cloud.microsoft.mcas.ms/".to_owned()]).len(),
            4
        );
        assert!(app_origins(&["https://outlook.cloud.microsoft/mail/".to_owned()]).is_empty());
    }

    #[test]
    fn rows_firefox_wrote_stay_as_they_are() {
        let profile = tempfile::tempdir().unwrap();
        let path = profile.path().join("permissions.sqlite");
        {
            let connection = Connection::open(&path).unwrap();
            connection.execute_batch(CREATE_TABLES).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE moz_origin_interactions (
                         origin TEXT PRIMARY KEY, lastInteractionTime INTEGER)",
                )
                .unwrap();
            connection.pragma_update(None, "user_version", 13).unwrap();
            connection
                .execute_batch(
                    "INSERT INTO moz_perms (origin, type, permission, expireType, expireTime,
                         modificationTime)
                     VALUES ('https://teams.cloud.microsoft', 'desktop-notification', 1, 0, 0, 7),
                            ('https://teams.cloud.microsoft', 'trackingprotection', 1, 0, 0, 7);",
                )
                .unwrap();
        }
        allow_app_sites(profile.path(), &work()).unwrap();
        let connection = Connection::open(&path).unwrap();
        let version: i64 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, 13);
        let kept: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM moz_perms WHERE modificationTime = 7",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(kept, 2);
        assert_eq!(exceptions(profile.path()).len(), app_origins(&work()).len());
    }

    #[test]
    fn a_database_in_another_shape_is_left_alone() {
        let profile = tempfile::tempdir().unwrap();
        let path = profile.path().join("permissions.sqlite");
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute_batch("CREATE TABLE moz_hosts_v4 (id INTEGER PRIMARY KEY)")
                .unwrap();
            connection.pragma_update(None, "user_version", 4).unwrap();
        }
        allow_app_sites(profile.path(), &work()).unwrap();
        let connection = Connection::open(&path).unwrap();
        let has_perms: bool = connection
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'moz_perms')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!has_perms);
    }
}
