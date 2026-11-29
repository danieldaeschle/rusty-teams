//! A named account runs as its own instance beside the default one: own data, own sign-in
//! browser, own ports. Without an account every name, path and port stays the default.

use std::borrow::Cow;
use std::sync::OnceLock;

use directories::ProjectDirs;

use crate::store::DATA_DIR_NAME;

pub const ACCOUNT_FLAG: &str = "--account";
const MAX_NAME_LENGTH: usize = 32;
const PORT_SPAN: u32 = 1000;

static ACCOUNT: OnceLock<String> = OnceLock::new();

/// The name ends up in paths, socket names and the window class.
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_LENGTH
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
}

/// Set once at start, before anything resolves a path.
pub fn select(name: &str) -> Result<(), String> {
    if !is_valid_name(name) {
        return Err(format!(
            "invalid account name {name:?}: use 1 to {MAX_NAME_LENGTH} characters from a-z, 0-9, - and _"
        ));
    }
    ACCOUNT
        .set(name.to_owned())
        .map_err(|_| "the account is already set".to_owned())
}

pub fn current() -> Option<&'static str> {
    ACCOUNT.get().map(String::as_str)
}

pub fn scoped(base: &str) -> Cow<'_, str> {
    scoped_for(base, current())
}

pub fn scoped_port(base: u16) -> u16 {
    port_for(base, current())
}

/// The flags that start this same account again.
pub fn arguments() -> Vec<String> {
    current()
        .map(|name| vec![ACCOUNT_FLAG.to_owned(), name.to_owned()])
        .unwrap_or_default()
}

pub fn project_dirs() -> Option<ProjectDirs> {
    ProjectDirs::from("", "", &scoped(DATA_DIR_NAME))
}

fn scoped_for<'a>(base: &'a str, account: Option<&str>) -> Cow<'a, str> {
    match account {
        Some(name) => Cow::Owned(format!("{base}-{name}")),
        None => Cow::Borrowed(base),
    }
}

/// Stable across runs and builds, so a restarted instance finds the browser it left running.
fn port_for(base: u16, account: Option<&str>) -> u16 {
    let Some(name) = account else {
        return base;
    };
    let offset = 1 + fnv1a(name.as_bytes()) % PORT_SPAN;
    u16::try_from(u32::from(base) + offset).unwrap_or(base)
}

fn fnv1a(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_profile_names_and_ports_stay_the_default() {
        assert_eq!(scoped_for("rusty-teams", None), "rusty-teams");
        assert_eq!(port_for(9222, None), 9222);
    }

    #[test]
    fn a_profile_suffixes_names() {
        assert_eq!(
            scoped_for("ms-teams-linux", Some("work")),
            "ms-teams-linux-work"
        );
    }

    #[test]
    fn a_profile_port_is_stable_and_never_the_default() {
        let port = port_for(9222, Some("work"));
        assert_eq!(port, port_for(9222, Some("work")));
        assert!((9223..=9222 + PORT_SPAN as u16).contains(&port));
        assert_ne!(
            port_for(9222, Some("work")),
            port_for(9222, Some("menicon"))
        );
    }

    #[test]
    fn names_that_could_leave_a_folder_are_rejected() {
        for name in ["", "../x", "a/b", "Work", "two words", &"x".repeat(33)] {
            assert!(!is_valid_name(name), "{name:?}");
        }
        for name in ["work", "client-2", "a_b"] {
            assert!(is_valid_name(name), "{name:?}");
        }
    }
}
