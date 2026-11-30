//! A named account runs as its own instance beside the default one: own data, own sign-in
//! browser, own ports. Without an account every name, path and port stays the default.

use std::borrow::Cow;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use directories::ProjectDirs;

use crate::store::DATA_DIR_NAME;

pub const ACCOUNT_FLAG: &str = "--account";
const MAX_NAME_LENGTH: usize = 32;
const PORT_SPAN: u32 = 1000;
const PORT_PROBES: u32 = 8;

static SELECTION: Selection = Selection::new();

/// Once anything has read the account, selecting one would leave names already derived from
/// the default behind, so `select` refuses.
struct Selection {
    name: OnceLock<String>,
    read: AtomicBool,
}

impl Selection {
    const fn new() -> Selection {
        Selection {
            name: OnceLock::new(),
            read: AtomicBool::new(false),
        }
    }

    fn select(&self, name: &str) -> Result<(), String> {
        if !is_valid_name(name) {
            return Err(format!(
                "invalid account name {name:?}: use 1 to {MAX_NAME_LENGTH} characters from a-z, 0-9, - and _"
            ));
        }
        if self.read.load(Ordering::SeqCst) {
            return Err("the account was read before it was selected".to_owned());
        }
        self.name
            .set(name.to_owned())
            .map_err(|_| "the account is already set".to_owned())
    }

    fn current(&self) -> Option<&str> {
        self.read.store(true, Ordering::SeqCst);
        self.name.get().map(String::as_str)
    }
}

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
    SELECTION.select(name)
}

pub fn current() -> Option<&'static str> {
    SELECTION.current()
}

pub fn scoped(base: &str) -> Cow<'_, str> {
    scoped_for(base, current())
}

/// The ports this account's sign-in browser may use, in the order to try them.
pub fn port_candidates(base: u16) -> Vec<u16> {
    ports_for(base, current())
}

/// The flags that start this same account again.
pub fn arguments() -> Vec<String> {
    arguments_for(current())
}

pub fn project_dirs() -> Option<ProjectDirs> {
    project_dirs_for(current())
}

fn arguments_for(account: Option<&str>) -> Vec<String> {
    account
        .map(|name| vec![ACCOUNT_FLAG.to_owned(), name.to_owned()])
        .unwrap_or_default()
}

fn project_dirs_for(account: Option<&str>) -> Option<ProjectDirs> {
    ProjectDirs::from("", "", &scoped_for(DATA_DIR_NAME, account))
}

pub fn scoped_for<'a>(base: &'a str, account: Option<&str>) -> Cow<'a, str> {
    match account {
        Some(name) => Cow::Owned(format!("{base}-{name}")),
        None => Cow::Borrowed(base),
    }
}

/// Stable across runs and builds, so a restarted instance finds the browser it left running.
/// An account never gets `base`, the port of the default account.
fn ports_for(base: u16, account: Option<&str>) -> Vec<u16> {
    let Some(name) = account else {
        return vec![base];
    };
    let room = u32::from(u16::MAX - base).saturating_sub(PORT_PROBES - 1);
    let first = u32::from(base) + 1 + fnv1a(name.as_bytes()) % PORT_SPAN.min(room).max(1);
    (first..first + PORT_PROBES)
        .filter_map(|port| u16::try_from(port).ok())
        .collect()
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
        assert_eq!(ports_for(9222, None), [9222]);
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
        let ports = ports_for(9222, Some("work"));
        assert_eq!(ports, ports_for(9222, Some("work")));
        assert_eq!(ports.len(), PORT_PROBES as usize);
        assert!(ports.windows(2).all(|pair| pair[1] == pair[0] + 1));
        assert!((9223..=9222 + (PORT_SPAN + PORT_PROBES) as u16).contains(&ports[0]));
        assert_ne!(ports[0], ports_for(9222, Some("home"))[0]);
    }

    #[test]
    fn colliding_names_share_their_probe_order() {
        assert_eq!(ports_for(9222, Some("bad")), ports_for(9222, Some("work")));
    }

    #[test]
    fn ports_near_the_top_of_the_range_stay_valid_and_skip_the_base() {
        for base in [65000, 65530, u16::MAX - 1] {
            let ports = ports_for(base, Some("work"));
            assert!(!ports.is_empty(), "{base}");
            assert!(ports.iter().all(|port| *port > base), "{base}");
        }
    }

    #[test]
    fn an_account_is_selected_once_and_only_before_it_is_read() {
        let selection = Selection::new();
        assert!(selection.select("Work").is_err());
        selection.select("work").unwrap();
        assert!(selection.select("other").is_err());
        assert_eq!(selection.current(), Some("work"));

        let late = Selection::new();
        assert_eq!(late.current(), None);
        assert_eq!(
            late.select("work"),
            Err("the account was read before it was selected".to_owned())
        );
        assert_eq!(late.current(), None);
    }

    #[test]
    fn an_account_gets_a_sibling_data_folder_and_restart_flags() {
        let default = project_dirs_for(None).expect("home directory");
        let work = project_dirs_for(Some("work")).expect("home directory");
        let as_default = |path: &std::path::Path| {
            path.to_string_lossy()
                .replace("ms-teams-linux-work", "ms-teams-linux")
        };
        for (work, default) in [
            (work.data_dir(), default.data_dir()),
            (work.data_local_dir(), default.data_local_dir()),
            (work.cache_dir(), default.cache_dir()),
        ] {
            assert_ne!(work, default);
            assert_eq!(as_default(work), default.to_string_lossy());
        }
        assert!(arguments_for(None).is_empty());
        assert_eq!(arguments_for(Some("work")), ["--account", "work"]);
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
