//! A named account runs as its own instance beside the default one: own data, own sign-in
//! browser, own ports. Without an account every name, path and port stays the default.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use directories::ProjectDirs;

use crate::store::{DATA_DIR_NAME, LEGACY_DATA_DIR_NAME};

pub const ACCOUNT_FLAG: &str = "--account";
const MAX_NAME_LENGTH: usize = 32;
const PORT_SPAN: u32 = 1000;
const PORT_PROBES: u32 = 8;

static SELECTION: Selection = Selection::new();
static BASE_NAME: OnceLock<&'static str> = OnceLock::new();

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
fn is_valid_name(name: &str) -> bool {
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

/// Ports the sign-in browser falls back to when another browser holds every candidate.
pub fn fallback_ports(base: u16) -> Vec<u16> {
    fallback_ports_for(base, current())
}

/// The flags that start this same account again.
pub fn arguments() -> Vec<String> {
    arguments_for(current())
}

pub fn project_dirs() -> Option<ProjectDirs> {
    let account = current();
    let base = *BASE_NAME.get_or_init(|| base_name(account));
    named_dirs(base, account)
}

/// Moves this account's folders from the old product name (`ms-teams-linux`) to `RustyTeams`.
/// Runs before anything resolves a path, and only while no other instance of the account runs.
/// A folder that cannot move (another process holds a file in it) keeps the old name for this
/// run; the next start tries again.
pub fn move_legacy_folders() -> Result<bool, String> {
    let account = current();
    let (Some(legacy), Some(new)) = (
        named_dirs(LEGACY_DATA_DIR_NAME, account),
        named_dirs(DATA_DIR_NAME, account),
    ) else {
        return Ok(false);
    };
    move_folders(&folder_pairs(&legacy, &new, account))
}

fn base_name(account: Option<&str>) -> &'static str {
    let exists = |name| {
        named_dirs(name, account).is_some_and(|directories| {
            directories.data_local_dir().is_dir() || directories.data_dir().is_dir()
        })
    };
    if exists(LEGACY_DATA_DIR_NAME) && !exists(DATA_DIR_NAME) {
        LEGACY_DATA_DIR_NAME
    } else {
        DATA_DIR_NAME
    }
}

fn folder_pairs(
    legacy: &ProjectDirs,
    new: &ProjectDirs,
    account: Option<&str>,
) -> Vec<(PathBuf, PathBuf)> {
    let (legacy_name, new_name) = (
        scoped_for(LEGACY_DATA_DIR_NAME, account),
        scoped_for(DATA_DIR_NAME, account),
    );
    let mut pairs = Vec::new();
    for (old, current) in [
        (legacy.data_local_dir(), new.data_local_dir()),
        (legacy.data_dir(), new.data_dir()),
        (legacy.cache_dir(), new.cache_dir()),
    ] {
        if let (Some(old), Some(current)) = (
            product_folder(old, &legacy_name),
            product_folder(current, &new_name),
        ) && !pairs.iter().any(|(known, _)| *known == old)
        {
            pairs.push((old, current));
        }
    }
    pairs
}

fn product_folder(path: &Path, name: &str) -> Option<PathBuf> {
    path.ancestors()
        .find(|folder| {
            folder
                .file_name()
                .is_some_and(|file_name| file_name.to_string_lossy().eq_ignore_ascii_case(name))
        })
        .map(Path::to_path_buf)
}

fn move_folders(pairs: &[(PathBuf, PathBuf)]) -> Result<bool, String> {
    let mut moved = false;
    let mut failures = Vec::new();
    for (index, (old, new)) in pairs.iter().enumerate() {
        if !old.is_dir() {
            continue;
        }
        if new.exists() {
            let left = format!("{} left behind: {} exists", old.display(), new.display());
            if index == 0 {
                return Err(left);
            }
            failures.push(left);
            continue;
        }
        match std::fs::rename(old, new) {
            Ok(()) => moved = true,
            Err(error) if index == 0 => {
                return Err(format!("{} not moved: {error}", old.display()));
            }
            Err(error) => failures.push(format!("{} not moved: {error}", old.display())),
        }
    }
    if failures.is_empty() {
        Ok(moved)
    } else {
        Err(failures.join("; "))
    }
}

fn arguments_for(account: Option<&str>) -> Vec<String> {
    account
        .map(|name| vec![ACCOUNT_FLAG.to_owned(), name.to_owned()])
        .unwrap_or_default()
}

fn named_dirs(base: &str, account: Option<&str>) -> Option<ProjectDirs> {
    ProjectDirs::from("", "", &scoped_for(base, account))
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

/// The default account falls back to the seven ports just below `base`, so a browser of another
/// profile on `base` (the user's Chrome with remote debugging on) does not block its sign-in.
/// Accounts only use ports above `base` and need no fallback.
fn fallback_ports_for(base: u16, account: Option<&str>) -> Vec<u16> {
    if account.is_some() {
        return Vec::new();
    }
    (1..PORT_PROBES as u16)
        .filter_map(|offset| base.checked_sub(offset))
        .filter(|port| *port > 0)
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
    fn without_an_account_names_and_ports_stay_the_default() {
        assert_eq!(scoped_for("rusty-teams", None), "rusty-teams");
        assert_eq!(ports_for(9222, None), [9222]);
    }

    #[test]
    fn only_the_default_account_falls_back_below_its_port() {
        assert_eq!(
            fallback_ports_for(9222, None),
            [9221, 9220, 9219, 9218, 9217, 9216, 9215]
        );
        assert_eq!(fallback_ports_for(3, None), [2, 1]);
        assert!(fallback_ports_for(9222, Some("work")).is_empty());
    }

    #[test]
    fn an_account_suffixes_names() {
        assert_eq!(scoped_for("rusty-teams", Some("work")), "rusty-teams-work");
    }

    #[test]
    fn an_account_port_is_stable_and_never_the_default() {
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
    fn the_legacy_folders_move_to_the_new_name_data_first() {
        let root = tempfile::tempdir().unwrap();
        let (data, cache) = (root.path().join("data"), root.path().join("cache"));
        let legacy_data = data.join(LEGACY_DATA_DIR_NAME);
        let legacy_cache = cache.join(LEGACY_DATA_DIR_NAME);
        std::fs::create_dir_all(&legacy_data).unwrap();
        std::fs::create_dir_all(&legacy_cache).unwrap();
        std::fs::write(legacy_data.join("cache.sqlite3"), "db").unwrap();
        let pairs = [
            (legacy_data, data.join(DATA_DIR_NAME)),
            (legacy_cache, cache.join(DATA_DIR_NAME)),
        ];
        assert_eq!(move_folders(&pairs), Ok(true));
        assert_eq!(
            std::fs::read_to_string(data.join(DATA_DIR_NAME).join("cache.sqlite3")).unwrap(),
            "db"
        );
        assert!(cache.join(DATA_DIR_NAME).is_dir());
        assert!(!pairs[0].0.exists() && !pairs[1].0.exists());
        assert_eq!(
            move_folders(&pairs),
            Ok(false),
            "a second start moves nothing"
        );
    }

    #[test]
    fn a_cache_folder_left_behind_moves_on_a_later_start() {
        let root = tempfile::tempdir().unwrap();
        let (old_cache, new_cache) = (root.path().join("old-cache"), root.path().join("new-cache"));
        std::fs::create_dir_all(&old_cache).unwrap();
        let pairs = [
            (root.path().join("old-data"), root.path().join("new-data")),
            (old_cache, new_cache.clone()),
        ];
        std::fs::create_dir_all(&pairs[0].1).unwrap();
        assert_eq!(move_folders(&pairs), Ok(true));
        assert!(new_cache.is_dir());
    }

    #[test]
    fn an_existing_new_folder_is_never_overwritten() {
        let root = tempfile::tempdir().unwrap();
        let (old, new) = (root.path().join("old"), root.path().join("new"));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        assert!(move_folders(&[(old.clone(), new)]).is_err());
        assert!(old.is_dir());
    }

    #[test]
    fn the_product_folder_is_the_one_named_after_the_product() {
        let legacy = named_dirs(LEGACY_DATA_DIR_NAME, Some("work")).expect("home directory");
        let new = named_dirs(DATA_DIR_NAME, Some("work")).expect("home directory");
        let pairs = folder_pairs(&legacy, &new, Some("work"));
        assert!(!pairs.is_empty() && pairs.len() <= 3);
        for (old, current) in &pairs {
            assert_eq!(old.file_name().unwrap(), "ms-teams-linux-work");
            assert!(
                current
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .eq_ignore_ascii_case("RustyTeams-work")
            );
            assert_eq!(old.parent(), current.parent());
        }
        assert!(legacy.data_local_dir().starts_with(&pairs[0].0));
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
        let default = named_dirs(DATA_DIR_NAME, None).expect("home directory");
        let work = named_dirs(DATA_DIR_NAME, Some("work")).expect("home directory");
        let as_default = |path: &std::path::Path| {
            path.to_string_lossy()
                .replace("RustyTeams-work", "RustyTeams")
                .replace("rustyteams-work", "rustyteams")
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
