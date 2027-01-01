//! Whether the sign-in that Chromium saved is protected by a keyring.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use session::msal_key::MSAL_KEY_COOKIE;

use crate::config::{Config, Engine, Platform};

const COOKIES: &str = "Default/Cookies";
/// Chromium on Linux marks what it encrypts: `v10` is the key every Chromium knows
/// (`posix_key_provider.cc`), `v11` and `v12` are keys from a keyring.
const FIXED_KEY: &[u8] = b"v10";

/// `profile_name` is the Chromium profile of the account. Reads a file, so not on the UI thread.
/// False while nobody is signed in.
pub fn saved_without_keyring(profile_name: &str) -> bool {
    Platform::detect() == Platform::Linux
        && Config::detect().is_ok_and(|config| {
            let config = match config.engine {
                Engine::Chromium => config.with_profile_name(profile_name),
                Engine::Firefox => return false,
            };
            uses_fixed_key(Path::new(&config.profile)).unwrap_or(false)
        })
}

fn uses_fixed_key(profile: &Path) -> rusqlite::Result<bool> {
    let cookies = Connection::open_with_flags(
        profile.join(COOKIES),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    cookies.busy_timeout(Duration::from_secs(1))?;
    cookies.query_row(
        "SELECT EXISTS (SELECT 1 FROM cookies
                        WHERE name = ?1 AND substr(encrypted_value, 1, 3) = ?2)",
        (MSAL_KEY_COOKIE, FIXED_KEY),
        |row| row.get(0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_sign_in_saved_with_the_fixed_key_counts() {
        for (name, saved, expected) in [
            (MSAL_KEY_COOKIE, &b"v10made-up"[..], true),
            (MSAL_KEY_COOKIE, b"v11made-up", false),
            (MSAL_KEY_COOKIE, b"v12made-up", false),
            ("another", b"v10made-up", false),
        ] {
            let profile = tempfile::tempdir().unwrap();
            assert!(uses_fixed_key(profile.path()).is_err(), "no profile yet");
            std::fs::create_dir(profile.path().join("Default")).unwrap();
            let cookies = Connection::open(profile.path().join(COOKIES)).unwrap();
            cookies
                .execute_batch("CREATE TABLE cookies (name TEXT, encrypted_value BLOB)")
                .unwrap();
            cookies
                .execute("INSERT INTO cookies VALUES (?1, ?2)", (name, saved))
                .unwrap();
            assert_eq!(uses_fixed_key(profile.path()), Ok(expected), "{name}");
        }
    }
}
