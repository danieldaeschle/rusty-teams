//! The accounts the app loads, in the order of the account menu, and the one the window showed
//! last. Lives in the default account's data folder, beside its own caches.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use store::account::Account;

pub const ACCOUNTS_FILE: &str = "accounts.json";

/// An account's folder: `None` is the default account, a name a named account (ADR 0030).
pub type Slot = Option<String>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accounts {
    pub slots: Vec<Slot>,
    /// The slot the window showed last.
    #[serde(default)]
    pub shown: Slot,
    /// The experimental account group in the rail, for every account.
    #[serde(default)]
    pub account_rail: bool,
    /// The experimental account tab bar in the title bar, for every account.
    #[serde(default)]
    pub account_tabs: bool,
    /// The expanded account tabs with their per-module counts, for every account.
    #[serde(default)]
    pub expanded_tabs: bool,
    /// Orgs turned off in Settings > Accounts and orgs, by account.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inactive_orgs: Vec<InactiveOrgs>,
}

/// The orgs of one account that are turned off: tenant ids.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InactiveOrgs {
    pub slot: Slot,
    pub orgs: Vec<String>,
}

impl Accounts {
    pub fn path() -> Option<PathBuf> {
        store::account::process()
            .data_local_dir()
            .map(|folder| folder.join(ACCOUNTS_FILE))
    }

    /// `None` without a readable file. Invalid account names and repeated slots are dropped.
    pub fn load(path: &Path) -> Option<Accounts> {
        let saved: Accounts = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        let mut accounts = Accounts {
            slots: Vec::new(),
            shown: saved.shown,
            account_rail: saved.account_rail,
            account_tabs: saved.account_tabs,
            expanded_tabs: saved.expanded_tabs,
            inactive_orgs: saved.inactive_orgs,
        };
        for slot in saved.slots {
            match account(&slot) {
                Ok(_) => {
                    accounts.add(&slot);
                }
                Err(error) => crate::diagnostics::record(format!(
                    "accounts: {:?} left off the list: {error}",
                    slot.as_deref().unwrap_or_default()
                )),
            }
        }
        Some(accounts)
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        // A crash halfway through an in-place write would leave a file `load` cannot read, and
        // every added account would drop off the list.
        let mut temp = path.as_os_str().to_owned();
        temp.push(".tmp");
        let temp = PathBuf::from(temp);
        let written = std::fs::File::create(&temp).and_then(|mut file| {
            std::io::Write::write_all(&mut file, &bytes)?;
            file.sync_all()
        });
        written
            .and_then(|()| std::fs::rename(&temp, path))
            .inspect_err(|_| {
                let _ = std::fs::remove_file(&temp);
            })
    }

    /// Adds `slot` at the end. False when it is listed already.
    pub fn add(&mut self, slot: &Slot) -> bool {
        if self.slots.contains(slot) {
            return false;
        }
        self.slots.push(slot.clone());
        true
    }

    /// Takes `slot` off the list. False when it is not listed. A shown slot that goes leaves
    /// `shown` to the caller, which picks the account shown instead.
    pub fn remove(&mut self, slot: &Slot) -> bool {
        let before = self.slots.len();
        self.slots.retain(|listed| listed != slot);
        self.inactive_orgs.retain(|inactive| inactive.slot != *slot);
        self.slots.len() != before
    }

    /// Whether the org `org_id` of the account of `slot` is on. Orgs are on until turned off.
    pub fn is_org_active(&self, slot: &Slot, org_id: &str) -> bool {
        !self
            .inactive_orgs
            .iter()
            .any(|inactive| inactive.slot == *slot && inactive.orgs.iter().any(|id| id == org_id))
    }

    /// Turns the org `org_id` of the account of `slot` on or off. False when it already was.
    pub fn set_org_active(&mut self, slot: &Slot, org_id: &str, active: bool) -> bool {
        if self.is_org_active(slot, org_id) == active {
            return false;
        }
        if active {
            for inactive in &mut self.inactive_orgs {
                if inactive.slot == *slot {
                    inactive.orgs.retain(|id| id != org_id);
                }
            }
            self.inactive_orgs
                .retain(|inactive| !inactive.orgs.is_empty());
        } else if let Some(inactive) = self
            .inactive_orgs
            .iter_mut()
            .find(|inactive| inactive.slot == *slot)
        {
            inactive.orgs.push(org_id.to_owned());
        } else {
            self.inactive_orgs.push(InactiveOrgs {
                slot: slot.clone(),
                orgs: vec![org_id.to_owned()],
            });
        }
        true
    }

    /// The slot to show at start: the one shown last, else the first.
    pub fn shown_index(&self) -> usize {
        self.slots
            .iter()
            .position(|slot| *slot == self.shown)
            .unwrap_or(0)
    }
}

/// Names of the accounts added from the account menu: `account-2`, `account-3`, ...
const ADDED_PREFIX: &str = "account-";
const FIRST_ADDED: usize = 2;

/// The folder name for an account added from the account menu: the first `account-N` (N from 2)
/// that is neither taken by `slots` nor has a data folder `has_folder` reports, so an account
/// closed earlier, whose folder stays, does not come back as a new one.
pub fn next_free_slot<'a>(
    slots: impl IntoIterator<Item = &'a Slot>,
    has_folder: impl Fn(&Account) -> bool,
) -> Option<Slot> {
    let taken: Vec<&Slot> = slots.into_iter().collect();
    (FIRST_ADDED..).take(1000).find_map(|number| {
        let name = format!("{ADDED_PREFIX}{number}");
        let account = Account::named(&name).ok()?;
        let slot = Some(name);
        (!taken.contains(&&slot) && !has_folder(&account)).then_some(slot)
    })
}

/// Whether `account` has a data folder on disk.
pub fn has_data_folder(account: &Account) -> bool {
    account
        .data_local_dir()
        .is_some_and(|folder| folder.exists())
}

pub fn account(slot: &Slot) -> Result<Account, String> {
    match slot {
        None => Ok(Account::default()),
        Some(name) => Account::named(name),
    }
}

pub fn slot_of(account: &Account) -> Slot {
    account.name().map(str::to_owned)
}

/// The accounts to load at start. Without a saved list the default account is in it when it
/// was used before or no account was asked for, so a named account alone gets no empty sign-in
/// beside it. An asked account joins the list and is shown.
pub fn start_list(saved: Option<Accounts>, asked: Option<&str>, default_used: bool) -> Accounts {
    let mut accounts = saved.unwrap_or_else(|| Accounts {
        slots: (asked.is_none() || default_used)
            .then_some(None)
            .into_iter()
            .collect(),
        ..Accounts::default()
    });
    if let Some(name) = asked {
        let slot = Some(name.to_owned());
        accounts.add(&slot);
        accounts.shown = slot;
    }
    if accounts.slots.is_empty() {
        accounts.slots.push(None);
        accounts.shown = None;
    }
    accounts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str) -> Slot {
        Some(name.to_owned())
    }

    #[test]
    fn a_missing_file_is_no_list_and_a_saved_one_comes_back() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("nested").join(ACCOUNTS_FILE);
        assert_eq!(Accounts::load(&path), None);
        let accounts = Accounts {
            slots: vec![None, named("work")],
            shown: named("work"),
            account_rail: true,
            account_tabs: true,
            expanded_tabs: true,
            inactive_orgs: vec![InactiveOrgs {
                slot: named("work"),
                orgs: vec!["tenant-b".to_owned()],
            }],
        };
        accounts.save(&path).unwrap();
        assert_eq!(Accounts::load(&path), Some(accounts.clone()));
        assert_eq!(accounts.shown_index(), 1);
    }

    #[test]
    fn saving_replaces_the_file_whole_and_leaves_no_temp_file() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(ACCOUNTS_FILE);
        std::fs::write(&path, b"{\"slots\":[null,\"account-2\",\"account-3\"]}").unwrap();
        let accounts = Accounts {
            slots: vec![None],
            ..Accounts::default()
        };
        accounts.save(&path).unwrap();
        assert_eq!(Accounts::load(&path), Some(accounts));
        let names: Vec<_> = std::fs::read_dir(folder.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, [ACCOUNTS_FILE]);
    }

    #[test]
    fn invalid_names_and_repeats_are_dropped() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(ACCOUNTS_FILE);
        std::fs::write(
            &path,
            r#"{"slots":[null,"../evil","Work","work","work",null],"shown":"gone"}"#,
        )
        .unwrap();
        let accounts = Accounts::load(&path).unwrap();
        assert_eq!(accounts.slots, [None, named("work")]);
        assert_eq!(accounts.shown_index(), 0);
        std::fs::write(&path, b"not json").unwrap();
        assert_eq!(Accounts::load(&path), None);
    }

    #[test]
    fn without_a_list_the_default_account_joins_only_when_used_or_nothing_was_asked() {
        assert_eq!(start_list(None, None, false).slots, [None]);
        assert_eq!(start_list(None, None, true).slots, [None]);
        let alone = start_list(None, Some("work"), false);
        assert_eq!(alone.slots, [named("work")]);
        assert_eq!(alone.shown_index(), 0);
        let beside = start_list(None, Some("work"), true);
        assert_eq!(beside.slots, [None, named("work")]);
        assert_eq!(beside.shown_index(), 1);
    }

    #[test]
    fn a_saved_list_keeps_its_order_and_an_asked_account_joins_it() {
        let saved = Accounts {
            slots: vec![named("work")],
            shown: named("work"),
            ..Accounts::default()
        };
        assert_eq!(start_list(Some(saved.clone()), None, true), saved);
        let asked = start_list(Some(saved), Some("home"), true);
        assert_eq!(asked.slots, [named("work"), named("home")]);
        assert_eq!(asked.shown, named("home"));
        let again = start_list(Some(asked.clone()), Some("work"), false);
        assert_eq!(again.slots, asked.slots);
        assert_eq!(again.shown_index(), 0);
        assert_eq!(
            start_list(Some(Accounts::default()), None, false).slots,
            [None]
        );
    }

    #[test]
    fn removing_a_slot_keeps_the_others_in_order() {
        let mut accounts = Accounts {
            slots: vec![None, named("work"), named("home")],
            shown: named("work"),
            ..Accounts::default()
        };
        accounts.set_org_active(&named("work"), "tenant-b", false);
        assert!(accounts.remove(&named("work")));
        assert!(accounts.inactive_orgs.is_empty(), "its orgs go with it");
        assert_eq!(accounts.slots, [None, named("home")]);
        assert!(!accounts.remove(&named("work")));
        assert!(accounts.remove(&None));
        assert_eq!(accounts.slots, [named("home")]);
    }

    #[test]
    fn orgs_are_on_until_turned_off_per_account() {
        let mut accounts = Accounts::default();
        assert!(accounts.is_org_active(&None, "tenant-b"));
        assert!(accounts.set_org_active(&None, "tenant-b", false));
        assert!(!accounts.set_org_active(&None, "tenant-b", false));
        assert!(!accounts.is_org_active(&None, "tenant-b"));
        assert!(
            accounts.is_org_active(&named("work"), "tenant-b"),
            "per account"
        );
        assert!(accounts.set_org_active(&named("work"), "tenant-c", false));
        assert!(accounts.set_org_active(&None, "tenant-b", true));
        assert!(accounts.is_org_active(&None, "tenant-b"));
        assert_eq!(
            accounts.inactive_orgs,
            [InactiveOrgs {
                slot: named("work"),
                orgs: vec!["tenant-c".to_owned()],
            }]
        );
    }

    #[test]
    fn a_list_saved_before_the_settings_reads_with_them_off() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(ACCOUNTS_FILE);
        std::fs::write(&path, br#"{"slots":[null],"shown":null}"#).unwrap();
        let accounts = Accounts::load(&path).unwrap();
        assert!(!accounts.account_rail);
        assert!(!accounts.account_tabs);
        assert!(!accounts.expanded_tabs);
        assert!(accounts.inactive_orgs.is_empty());
    }

    #[test]
    fn an_added_account_takes_the_first_free_name_without_a_folder() {
        let none = |_: &Account| false;
        assert_eq!(next_free_slot(&[None], none), Some(named("account-2")));
        assert_eq!(next_free_slot(&[], none), Some(named("account-2")));
        let listed = [None, named("account-2"), named("work"), named("account-4")];
        assert_eq!(next_free_slot(&listed, none), Some(named("account-3")));
        // A closed account keeps its folder: its name is not handed out again.
        let folders = |account: &Account| account.name() == Some("account-3");
        assert_eq!(next_free_slot(&listed, folders), Some(named("account-5")));
        let slot = next_free_slot(&listed, folders).unwrap();
        assert!(account(&slot).is_ok(), "a valid account name");
        assert_eq!(next_free_slot(&[], |_: &Account| true), None);
    }

    #[test]
    fn a_slot_is_its_account() {
        assert_eq!(account(&None).unwrap(), Account::default());
        let work = account(&named("work")).unwrap();
        assert_eq!(slot_of(&work), named("work"));
        assert!(account(&named("Work")).is_err());
    }
}
