//! A named account has its own data, sign-in browser and ports beside the default one, in the
//! same process. Without a name every name, path and port stays the default.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use directories::ProjectDirs;

use crate::store::{DATA_DIR_NAME, LEGACY_DATA_DIR_NAME};

pub const ACCOUNT_FLAG: &str = "--account";
const MAX_NAME_LENGTH: usize = 32;
const PORT_SPAN: u32 = 1000;
const PORT_PROBES: u32 = 8;

static PROCESS: OnceLock<Account> = OnceLock::new();

fn validate(name: &str) -> Result<(), String> {
    validate_with(name, has_folder)
}

/// A reserved name whose account `exists` already stays usable, so nobody loses an account they
/// made before the reservation; only new ones are refused.
fn validate_with(name: &str, exists: impl Fn(&str) -> bool) -> Result<(), String> {
    if !is_valid_name(name) {
        return Err(format!(
            "invalid account name {name:?}: use 1 to {MAX_NAME_LENGTH} characters from a-z, 0-9, - and _"
        ));
    }
    if is_reserved_name(name) {
        if !exists(name) {
            return Err(format!(
                "invalid account name {name:?}: \"{PERSONAL_SCOPE}\" and names starting with \"{PERSONAL_SCOPE}-\" are reserved"
            ));
        }
        warn_reserved_once(name);
    }
    Ok(())
}

/// Waits for the app's logger: the start checks the name before it installs one.
fn warn_reserved_once(name: &str) {
    static WARNED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    if !log::log_enabled!(log::Level::Warn) {
        return;
    }
    let Ok(mut warned) = WARNED.lock() else {
        return;
    };
    if warned.iter().any(|known| known == name) {
        return;
    }
    warned.push(name.to_owned());
    log::warn!(
        "account {name:?} has a reserved name: its sign-in browser profile can be the default account's personal profile"
    );
}

/// Whether the named account has a data folder, under the current or the old product name.
fn has_folder(name: &str) -> bool {
    [DATA_DIR_NAME, LEGACY_DATA_DIR_NAME]
        .into_iter()
        .any(|base| {
            named_dirs(base, Some(name)).is_some_and(|directories| {
                directories.data_local_dir().is_dir() || directories.data_dir().is_dir()
            })
        })
}

/// Browser profiles are `rusty-teams-chrome[-personal][-name]`. Without this reservation the
/// default account's personal profile (`…-personal`) would be the work profile of an account
/// named `personal`, and account `a`'s personal profile (`…-personal-a`) the work profile of
/// `personal-a`: shared cookies, and a sign-out that deletes the other's profile. The default
/// account and generated `account-N` names keep their existing paths.
const PERSONAL_SCOPE: &str = "personal";

fn is_reserved_name(name: &str) -> bool {
    name.strip_prefix(PERSONAL_SCOPE)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
}

/// The name ends up in paths, socket names and the window class.
fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_LENGTH
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
}

/// The default account, which the process belongs to. Names that belong to the process (the
/// single instance socket, the window class, the tray, autostart, logs) derive from it. Every
/// loaded account uses its own [`Account`].
pub fn process() -> &'static Account {
    PROCESS.get_or_init(Account::default)
}

/// The default account (no name) or a named one. Clones share the folder name, which is
/// resolved on the first `dirs` and then kept, so it never changes under a running session.
#[derive(Debug, Clone, Default)]
pub struct Account(Arc<Inner>);

#[derive(Debug, Default)]
struct Inner {
    name: Option<String>,
    base: OnceLock<&'static str>,
}

impl PartialEq for Account {
    fn eq(&self, other: &Account) -> bool {
        self.name() == other.name()
    }
}

impl Eq for Account {}

impl Account {
    pub fn named(name: &str) -> Result<Account, String> {
        validate(name)?;
        Ok(Account::unchecked(Some(name)))
    }

    fn unchecked(name: Option<&str>) -> Account {
        Account(Arc::new(Inner {
            name: name.map(str::to_owned),
            base: OnceLock::new(),
        }))
    }

    pub fn name(&self) -> Option<&str> {
        self.0.name.as_deref()
    }

    pub fn dirs(&self) -> Option<ProjectDirs> {
        let base = *self.0.base.get_or_init(|| base_name(self.name()));
        named_dirs(base, self.name())
    }

    /// The account's local data folder: its caches, context, orgs and sign-out marker.
    pub fn data_local_dir(&self) -> Option<PathBuf> {
        self.dirs()
            .map(|directories| directories.data_local_dir().to_path_buf())
    }

    pub fn scoped<'a>(&self, base: &'a str) -> Cow<'a, str> {
        scoped_for(base, self.name())
    }

    /// The ports this account's sign-in browser may use, in the order to try them.
    pub fn port_candidates(&self, base: u16) -> Vec<u16> {
        ports_for(base, self.name())
    }

    /// Ports the sign-in browser falls back to when another browser holds every candidate.
    pub fn fallback_ports(&self, base: u16) -> Vec<u16> {
        fallback_ports_for(base, self.name())
    }

    /// Moves this account's folders from the old product name (`ms-teams-linux`) to
    /// `RustyTeams`. Runs before anything resolves a path, and only while no other instance of
    /// the account runs. A folder that cannot move (another process holds a file in it) keeps
    /// the old name for this run; the next start tries again.
    pub fn move_legacy_folders(&self) -> Result<bool, String> {
        let account = self.name();
        let (Some(legacy), Some(new)) = (
            named_dirs(LEGACY_DATA_DIR_NAME, account),
            named_dirs(DATA_DIR_NAME, account),
        ) else {
            return Ok(false);
        };
        move_folders(&folder_pairs(&legacy, &new, account))
    }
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
    fn names_that_would_share_a_browser_profile_are_rejected() {
        let new = |_: &str| false;
        for name in ["personal", "personal-work", "personal-", "personal-a-b"] {
            assert!(validate_with(name, new).is_err(), "{name}");
        }
        for name in [
            "work",
            "account-1",
            "personalwork",
            "my-personal",
            "personal_x",
            "a",
        ] {
            assert!(validate_with(name, new).is_ok(), "{name}");
        }
    }

    #[test]
    fn an_existing_account_with_a_reserved_name_still_loads() {
        let existing = |name: &str| name == "personal-old";
        assert!(validate_with("personal-old", existing).is_ok());
        assert!(validate_with("personal-new", existing).is_err());
        assert!(validate_with("../personal", |_| true).is_err());
    }

    #[test]
    fn no_two_accounts_and_contexts_share_a_profile_name() {
        let names = [
            "work",
            "personal-x",
            "personal",
            "a",
            "a-personal",
            "personal-a",
            "account-1",
            "account-12",
            "my-personal",
            "personalwork",
            "x-personal-a",
            "personal_a",
            "a_b",
            "b",
            "chrome",
            "a-b",
            "personal-personal",
        ];
        let accounts: Vec<Option<&str>> = std::iter::once(None)
            .chain(
                names
                    .iter()
                    .copied()
                    .filter(|name| validate_with(name, |_| false).is_ok())
                    .map(Some),
            )
            .collect();
        let mut seen = std::collections::HashMap::new();
        for base in ["rusty-teams-chrome", "rusty-teams-firefox"] {
            for context in ["", "-personal"] {
                for account in &accounts {
                    let profile = scoped_for(&format!("{base}{context}"), *account).into_owned();
                    let previous = seen.insert(profile.clone(), (base, context, *account));
                    assert!(
                        previous.is_none(),
                        "{profile}: {previous:?} and {account:?}"
                    );
                }
            }
        }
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
    fn an_account_gets_a_sibling_data_folder() {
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
    }

    #[test]
    fn an_account_answers_for_its_own_name() {
        assert!(Account::named("Work").is_err());
        let work = Account::named("work").unwrap();
        assert_eq!(work.name(), Some("work"));
        assert_eq!(work.scoped("rusty-teams"), "rusty-teams-work");
        assert_eq!(work.port_candidates(9222), ports_for(9222, Some("work")));
        assert!(work.fallback_ports(9222).is_empty());
        assert_eq!(work, work.clone());
        assert_ne!(work, Account::default());

        let default = Account::default();
        assert_eq!(default.name(), None);
        assert_eq!(default.scoped("rusty-teams"), "rusty-teams");
        assert_eq!(default.port_candidates(9222), [9222]);
        assert_eq!(default.fallback_ports(9222), fallback_ports_for(9222, None));
    }

    #[test]
    fn two_accounts_in_one_process_keep_their_own_folders() {
        let work = Account::named("work")
            .unwrap()
            .dirs()
            .expect("home directory");
        let home = Account::named("home")
            .unwrap()
            .dirs()
            .expect("home directory");
        assert_ne!(work.data_local_dir(), home.data_local_dir());
        assert!(work.data_local_dir().to_string_lossy().contains("-work"));
        assert!(home.data_local_dir().to_string_lossy().contains("-home"));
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
