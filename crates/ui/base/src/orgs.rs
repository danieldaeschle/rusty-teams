//! The organizations of the signed-in account and which one the window shows.
//!
//! Lives in its own file beside the caches, because it decides which cache to open.
//! The home tenant keeps `cache.sqlite3`; a guest tenant gets `cache-<tenant id>.sqlite3`.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const ORGS_FILE: &str = "orgs.json";
/// Start flag that opens one chat once the app has loaded it, also in an app that already runs.
pub const OPEN_CONVERSATION_FLAG: &str = "--open-conversation";
/// Start flag older versions passed when they restarted after a refused guest org; it is dropped.
pub const REFUSED_ORG_FLAG: &str = "--refused-org";
/// Start flag that opens a Teams message link at that message, the way the OS hands such a link to the app.
pub const OPEN_LINK_FLAG: &str = "--open-link";
pub const HOME_DATABASE: &str = "cache.sqlite3";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Org {
    pub id: String,
    pub name: String,
    /// Another org than the account's home org, so it needs its own tokens and cache: a tenant
    /// the account is a guest in, or a second tenant it is a member of (`member`).
    pub guest: bool,
    /// The account is a member of this other org, not a guest. It is opened, watched and cached
    /// like a guest org; only the name shown differs.
    #[serde(default)]
    pub member: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Orgs {
    /// Tenant id of the org the window shows; `None` is the home tenant.
    pub active: Option<String>,
    pub list: Vec<Org>,
    /// Tenant ids of the guest orgs switched off in the settings: not in the profile menu, no
    /// notifications.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub off: Vec<String>,
    /// Set when the account's home tenant is the Microsoft consumer tenant, where no work session
    /// can run: the guest tenant that takes its place, whichever org the window shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_guest: Option<String>,
}

impl Orgs {
    pub fn path(account: &store::account::Account) -> Option<PathBuf> {
        account
            .data_local_dir()
            .map(|folder| folder.join(ORGS_FILE))
    }

    /// A missing or unreadable file is the home tenant with no known orgs.
    pub fn load(path: &Path) -> Orgs {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(path, bytes)
    }

    /// The active org when it is a guest tenant, the only case that needs its own tokens and cache.
    pub fn active_guest(&self) -> Option<&Org> {
        let active = self.active.as_deref()?;
        self.list
            .iter()
            .find(|org| org.guest && org.id == active && is_tenant_id(&org.id))
    }

    /// The guest tenant that takes the place of the home tenant, see `primary_guest`. Another one
    /// when the account has left it.
    pub fn consumer_guest(&self) -> Option<&Org> {
        let primary = self.primary_guest.as_deref()?;
        let mut guests = (self.list.iter()).filter(|org| org.guest && is_tenant_id(&org.id));
        (guests.clone().find(|org| org.id == primary)).or_else(|| guests.next())
    }

    /// The cache of the session that always runs: the home tenant's, or that of the guest tenant
    /// in its place.
    pub fn primary_database_file(&self) -> String {
        match self.consumer_guest() {
            Some(org) => guest_database(&org.id),
            None => HOME_DATABASE.to_owned(),
        }
    }

    /// The org this list marks active: the open guest org, else the home org.
    pub fn current(&self) -> Option<&Org> {
        self.active_guest()
            .or_else(|| self.list.iter().find(|org| !org.guest))
    }

    pub fn is_active(&self, org: &Org) -> bool {
        match self.active_guest() {
            Some(active) => active.id == org.id,
            None => !org.guest,
        }
    }

    pub fn is_on(&self, org: &Org) -> bool {
        !org.guest || self.is_active(org) || !self.off.contains(&org.id)
    }

    pub fn set_on(&mut self, org_id: &str, on: bool) {
        self.off.retain(|off| off != org_id);
        if !on {
            self.off.push(org_id.to_owned());
        }
    }

    pub fn database_file(&self) -> String {
        match self.active_guest() {
            Some(org) => guest_database(&org.id),
            None => HOME_DATABASE.to_owned(),
        }
    }

    /// Takes the account's current org list; an active org that is gone falls back to home.
    pub fn replace_list(&mut self, mut list: Vec<Org>) {
        if self.primary_guest.is_some() {
            // A tenant can have a personal account as a member. It is not its home for that.
            for org in &mut list {
                org.guest = true;
            }
        }
        self.list = list;
        if self.active_guest().is_none() {
            self.active = None;
        }
    }

    /// Runs the account in `tenant_id`, also before its name is known.
    pub fn enter_guest(&mut self, tenant_id: &str) {
        match self.list.iter_mut().find(|org| org.id == tenant_id) {
            Some(org) => org.guest = true,
            None => self.list.push(Org {
                id: tenant_id.to_owned(),
                name: tenant_id.to_owned(),
                guest: true,
                member: false,
            }),
        }
        self.active = Some(tenant_id.to_owned());
    }

    /// Another account can sign in next, with a home tenant of its own.
    pub fn forget_consumer_home(path: &Path) -> std::io::Result<()> {
        let mut orgs = Orgs::load(path);
        if orgs.primary_guest.take().is_none() {
            return Ok(());
        }
        orgs.active = None;
        orgs.save(path)
    }

    pub fn activate(&mut self, org: &Org) {
        self.active = org.guest.then(|| org.id.clone());
    }
}

fn guest_database(tenant_id: &str) -> String {
    format!("cache-{tenant_id}.sqlite3")
}

/// Tenant ids are GUIDs; anything else must not end up in a file name.
pub fn is_tenant_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|character| character.is_ascii_hexdigit() || character == '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn org(id: &str, guest: bool) -> Org {
        Org {
            id: id.into(),
            name: id.into(),
            guest,
            member: false,
        }
    }

    #[test]
    fn a_guest_org_gets_its_own_cache_and_home_keeps_the_old_one() {
        let mut orgs = Orgs {
            active: None,
            list: vec![org("aaaa-01", false), org("bbbb-02", true)],
            ..Orgs::default()
        };
        assert_eq!(orgs.database_file(), "cache.sqlite3");
        assert!(orgs.is_active(&orgs.list[0].clone()));
        orgs.activate(&orgs.list[1].clone());
        assert_eq!(orgs.database_file(), "cache-bbbb-02.sqlite3");
        assert!(orgs.is_active(&orgs.list[1].clone()));
        orgs.activate(&orgs.list[0].clone());
        assert_eq!(orgs.active, None);
    }

    #[test]
    fn a_guest_org_can_be_switched_off_but_the_shown_and_the_home_org_stay() {
        let mut orgs = Orgs {
            active: None,
            list: vec![org("aaaa-01", false), org("bbbb-02", true)],
            off: Vec::new(),
            ..Orgs::default()
        };
        let (home, guest) = (orgs.list[0].clone(), orgs.list[1].clone());
        orgs.set_on(&guest.id, false);
        orgs.set_on(&home.id, false);
        assert!(!orgs.is_on(&guest) && orgs.is_on(&home));
        orgs.activate(&guest);
        assert!(orgs.is_on(&guest));
        orgs.activate(&home);
        orgs.set_on(&guest.id, true);
        assert!(orgs.is_on(&guest));
    }

    #[test]
    fn a_file_of_an_earlier_version_has_every_org_on() {
        let orgs: Orgs = serde_json::from_str(r#"{"active":null,"list":[]}"#).unwrap();
        assert!(orgs.off.is_empty());
    }

    #[test]
    fn an_unknown_or_unsafe_active_org_is_the_home_tenant() {
        let mut orgs = Orgs {
            active: Some("../evil".into()),
            list: vec![org("../evil", true)],
            ..Orgs::default()
        };
        assert_eq!(orgs.database_file(), "cache.sqlite3");
        orgs.active = Some("bbbb-02".into());
        orgs.replace_list(vec![org("aaaa-01", false)]);
        assert_eq!(orgs.active, None);
    }

    #[test]
    fn the_current_org_is_the_open_guest_org_else_home() {
        let mut orgs = Orgs {
            active: None,
            list: vec![org("bbbb-02", true), org("aaaa-01", false)],
            ..Orgs::default()
        };
        assert_eq!(orgs.current(), Some(&org("aaaa-01", false)));
        orgs.activate(&org("bbbb-02", true));
        assert_eq!(orgs.current(), Some(&org("bbbb-02", true)));
        assert_eq!(Orgs::default().current(), None);
    }

    #[test]
    fn the_tenant_in_place_of_the_home_stays_while_another_one_shows() {
        let mut orgs = Orgs {
            active: Some("cccc-03".into()),
            list: vec![
                org("aaaa-01", false),
                org("bbbb-02", true),
                org("cccc-03", true),
            ],
            primary_guest: Some("bbbb-02".into()),
            ..Orgs::default()
        };
        assert_eq!(orgs.consumer_guest(), Some(&org("bbbb-02", true)));
        assert_eq!(orgs.primary_database_file(), "cache-bbbb-02.sqlite3");
        assert_eq!(orgs.database_file(), "cache-cccc-03.sqlite3");

        orgs.list.remove(1);
        assert_eq!(orgs.consumer_guest(), Some(&org("cccc-03", true)));

        orgs.primary_guest = None;
        assert_eq!(orgs.consumer_guest(), None);
        assert_eq!(orgs.primary_database_file(), HOME_DATABASE);
    }

    #[test]
    fn a_tenant_with_the_personal_account_as_a_member_stays_the_one_to_start_in() {
        let mut orgs = Orgs {
            list: vec![org("aaaa-01", false)],
            primary_guest: Some("aaaa-01".into()),
            ..Orgs::default()
        };
        orgs.enter_guest("aaaa-01");
        assert_eq!(orgs.consumer_guest().unwrap().id, "aaaa-01");
        orgs.replace_list(vec![org("aaaa-01", false)]);
        assert_eq!(orgs.consumer_guest().unwrap().id, "aaaa-01");
        assert_eq!(orgs.database_file(), "cache-aaaa-01.sqlite3");
    }

    #[test]
    fn another_account_does_not_start_in_the_tenant_of_the_personal_one() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(ORGS_FILE);
        let mut orgs = Orgs {
            primary_guest: Some("aaaa-01".into()),
            ..Orgs::default()
        };
        orgs.enter_guest("aaaa-01");
        orgs.save(&path).unwrap();
        Orgs::forget_consumer_home(&path).unwrap();
        let orgs = Orgs::load(&path);
        assert_eq!(orgs.consumer_guest(), None);
        assert_eq!(orgs.active, None);
    }
}
