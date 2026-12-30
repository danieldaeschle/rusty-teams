//! The accounts the app loads, in the order of the profile menu, and the one the window showed
//! last. Kept in the default account's data folder, beside its own caches.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use store::account::Account;

const ACCOUNTS_FILE: &str = "accounts.json";
const UNREADABLE_EXTENSION: &str = "json.unreadable";
/// Names of the accounts added from the profile menu: `account-2`, `account-3`, ...
const ADDED_PREFIX: &str = "account-";
const ADDED_NUMBERS: std::ops::Range<usize> = 2..1000;

/// An account's folder: `None` is the default account, a name a named one.
pub type Slot = Option<String>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accounts {
    slots: Vec<Slot>,
    #[serde(default)]
    shown: Slot,
}

impl Default for Accounts {
    fn default() -> Accounts {
        Accounts {
            slots: vec![None],
            shown: None,
        }
    }
}

impl Accounts {
    /// The list of an app that runs on one account alone.
    pub fn only(slot: Slot) -> Accounts {
        Accounts {
            slots: vec![slot.clone()],
            shown: slot,
        }
    }

    pub fn path() -> Option<PathBuf> {
        Some(Account::default().data_local_dir()?.join(ACCOUNTS_FILE))
    }

    /// The saved list. A file that cannot be read is set aside, never written over, and the
    /// accounts with a cache in `folder_of` make up the list again.
    pub fn load(path: &Path, folder_of: impl Fn(&Account) -> Option<PathBuf>) -> Accounts {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Accounts::default();
            }
            Err(error) => {
                return Accounts::recovered(path, &error.to_string(), folder_of);
            }
        };
        match serde_json::from_slice::<Accounts>(&bytes) {
            Ok(saved) => saved.checked(),
            Err(error) => Accounts::recovered(path, &error.to_string(), folder_of),
        }
    }

    fn recovered(
        path: &Path,
        reason: &str,
        folder_of: impl Fn(&Account) -> Option<PathBuf>,
    ) -> Accounts {
        set_aside(path);
        crate::diagnostics::record(format!("accounts: list unreadable: {reason}"));
        let mut accounts = Accounts::default();
        for slot in added_slots() {
            let has_cache = account(&slot)
                .ok()
                .and_then(|account| folder_of(&account))
                .is_some_and(|folder| holds_cache(&folder));
            if has_cache {
                accounts.add(slot);
            }
        }
        // A start reads the list more than once.
        if let Err(error) = accounts.save(path) {
            crate::diagnostics::record(format!("accounts: not saved: {error}"));
        }
        accounts
    }

    /// The name of the first account when that is not the default one. Changes nothing on disk.
    pub fn first(path: &Path) -> Option<String> {
        let saved: Accounts = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        saved.checked().slots.swap_remove(0)
    }

    /// Names end up in paths, so an invalid one never leaves the file.
    fn checked(self) -> Accounts {
        let mut accounts = Accounts {
            slots: Vec::new(),
            shown: self.shown,
        };
        for slot in self.slots {
            if account(&slot).is_ok() {
                accounts.add(slot);
            }
        }
        if accounts.slots.is_empty() {
            accounts.slots.push(None);
        }
        accounts
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        let temporary = path.with_extension("json.tmp");
        let written = std::fs::File::create(&temporary).and_then(|mut file| {
            std::io::Write::write_all(&mut file, &bytes)?;
            file.sync_all()
        });
        written
            .and_then(|()| std::fs::rename(&temporary, path))
            .inspect_err(|_| {
                let _ = std::fs::remove_file(&temporary);
            })
    }

    pub fn slots(&self) -> &[Slot] {
        &self.slots
    }

    pub fn add(&mut self, slot: Slot) {
        if !self.slots.contains(&slot) {
            self.slots.push(slot);
        }
    }

    /// The last account stays: the app always loads one.
    pub fn remove(&mut self, slot: &Slot) {
        if self.slots.len() > 1 {
            self.slots.retain(|listed| listed != slot);
        }
    }

    pub fn show(&mut self, slot: Slot) {
        self.shown = slot;
    }

    /// The account to show at start: the one shown last, else the first.
    pub fn shown_index(&self) -> usize {
        self.slots
            .iter()
            .position(|slot| *slot == self.shown)
            .unwrap_or(0)
    }

    /// A folder for one more account. One that exists is not taken, also after its account
    /// signed out: its logs are somebody else's.
    pub fn next_free(&self, folder_of: impl Fn(&Account) -> Option<PathBuf>) -> Option<Slot> {
        added_slots().find(|slot| {
            !self.slots.contains(slot)
                && account(slot)
                    .ok()
                    .and_then(|account| folder_of(&account))
                    .is_some_and(|folder| !folder.exists())
        })
    }
}

pub fn account(slot: &Slot) -> Result<Account, String> {
    match slot {
        None => Ok(Account::default()),
        Some(name) => Account::named(name),
    }
}

fn set_aside(path: &Path) {
    if let Err(error) = std::fs::rename(path, path.with_extension(UNREADABLE_EXTENSION)) {
        crate::diagnostics::record(format!("accounts: not set aside: {error}"));
    }
}

fn added_slots() -> impl Iterator<Item = Slot> {
    ADDED_NUMBERS.map(|number| Some(format!("{ADDED_PREFIX}{number}")))
}

fn holds_cache(folder: &Path) -> bool {
    std::fs::read_dir(folder).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("cache") && name.ends_with(".sqlite3")
        })
    })
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use store::account::Account;

    use super::{ACCOUNTS_FILE, Accounts, Slot};

    fn named(name: &str) -> Slot {
        Some(name.to_owned())
    }

    fn folders(root: &Path) -> impl Fn(&Account) -> Option<PathBuf> {
        let root = root.to_owned();
        move |account| Some(root.join(account.name().unwrap_or("default")))
    }

    #[test]
    fn a_missing_list_is_the_default_account_and_a_saved_one_comes_back() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("nested").join(ACCOUNTS_FILE);
        let mut accounts = Accounts::load(&path, folders(root.path()));
        assert_eq!(accounts.slots(), [None]);
        accounts.add(named("account-2"));
        accounts.add(named("account-2"));
        accounts.show(named("account-2"));
        accounts.save(&path).unwrap();
        let loaded = Accounts::load(&path, folders(root.path()));
        assert_eq!(loaded, accounts);
        assert_eq!(loaded.slots(), [None, named("account-2")]);
        assert_eq!(loaded.shown_index(), 1);
        let files = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(files, 1, "no temporary file stays");
    }

    #[test]
    fn names_that_could_leave_the_folder_and_repeats_are_dropped() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(ACCOUNTS_FILE);
        let text = r#"{"slots":[null,"../evil","work","work",null],"shown":"gone"}"#;
        std::fs::write(&path, text).unwrap();
        let accounts = Accounts::load(&path, folders(root.path()));
        assert_eq!(accounts.slots(), [None, named("work")]);
        assert_eq!(accounts.shown_index(), 0);
        std::fs::write(&path, r#"{"slots":["../evil"]}"#).unwrap();
        let accounts = Accounts::load(&path, folders(root.path()));
        assert_eq!(accounts.slots(), [None]);
    }

    #[test]
    fn an_unreadable_list_is_kept_aside_and_made_again_from_the_caches() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(ACCOUNTS_FILE);
        std::fs::write(&path, "not json").unwrap();
        for (folder, file) in [("account-2", "app.log"), ("account-3", "cache.sqlite3")] {
            let folder = root.path().join(folder);
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(folder.join(file), "").unwrap();
        }
        let accounts = Accounts::load(&path, folders(root.path()));
        assert_eq!(accounts.slots(), [None, named("account-3")]);
        let aside = root.path().join("accounts.json.unreadable");
        assert_eq!(std::fs::read_to_string(aside).unwrap(), "not json");
        let again = Accounts::load(&path, folders(root.path()));
        assert_eq!(again, accounts);
    }

    #[test]
    fn the_first_account_has_a_name_once_the_default_one_signed_out() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(ACCOUNTS_FILE);
        assert_eq!(Accounts::first(&path), None);
        let mut accounts = Accounts::default();
        accounts.add(named("account-2"));
        accounts.save(&path).unwrap();
        assert_eq!(Accounts::first(&path), None);
        accounts.remove(&None);
        accounts.save(&path).unwrap();
        assert_eq!(Accounts::first(&path), named("account-2"));
    }

    #[test]
    fn one_more_account_never_gets_a_folder_that_exists() {
        let root = tempfile::tempdir().unwrap();
        let mut accounts = Accounts::default();
        accounts.add(named("account-2"));
        std::fs::create_dir(root.path().join("account-3")).unwrap();
        let next = accounts.next_free(folders(root.path()));
        assert_eq!(next, Some(named("account-4")));
    }

    #[test]
    fn the_last_account_stays_on_the_list() {
        let mut accounts = Accounts::default();
        accounts.add(named("account-2"));
        accounts.remove(&None);
        assert_eq!(accounts.slots(), [named("account-2")]);
        accounts.remove(&named("account-2"));
        assert_eq!(accounts.slots(), [named("account-2")]);
    }
}
