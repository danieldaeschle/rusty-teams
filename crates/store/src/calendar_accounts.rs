use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{Error, Result};
use crate::store::Store;

pub const CALENDAR_ACCOUNTS_KEY: &str = "calendar.accounts";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CalendarProvider {
    #[default]
    Outlook,
    Google,
    CalDav,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarRef {
    pub provider: CalendarProvider,
    /// Stable account id (empty for the single Outlook mailbox).
    #[serde(default)]
    pub account_id: String,
    /// Provider calendar id (`primary` for Google default, empty for Outlook, href for CalDAV).
    #[serde(default)]
    pub calendar_id: String,
}

impl CalendarRef {
    pub fn outlook() -> Self {
        CalendarRef {
            provider: CalendarProvider::Outlook,
            account_id: String::new(),
            calendar_id: String::new(),
        }
    }

    pub fn google(account_id: impl Into<String>, calendar_id: impl Into<String>) -> Self {
        CalendarRef {
            provider: CalendarProvider::Google,
            account_id: account_id.into(),
            calendar_id: calendar_id.into(),
        }
    }

    pub fn caldav(account_id: impl Into<String>, calendar_id: impl Into<String>) -> Self {
        CalendarRef {
            provider: CalendarProvider::CalDav,
            account_id: account_id.into(),
            calendar_id: calendar_id.into(),
        }
    }

    pub fn key(&self) -> String {
        format!(
            "{}:{}:{}",
            match self.provider {
                CalendarProvider::Outlook => "outlook",
                CalendarProvider::Google => "google",
                CalendarProvider::CalDav => "caldav",
            },
            self.account_id,
            self.calendar_id
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoogleCalendarInfo {
    pub id: String,
    pub summary: String,
    #[serde(default = "default_true")]
    pub selected: bool,
    #[serde(default)]
    pub primary: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct GoogleTokenSet {
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    /// Unix seconds when the access token expires.
    #[serde(default)]
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoogleAccount {
    pub id: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub calendars: Vec<GoogleCalendarInfo>,
    // Deserialize legacy plaintext credentials, but never write them back to SQLite.
    #[serde(default, skip_serializing)]
    pub tokens: GoogleTokenSet,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalDavCalendarInfo {
    /// Collection href (calendar id).
    pub id: String,
    pub summary: String,
    #[serde(default = "default_true")]
    pub selected: bool,
    #[serde(default)]
    pub writable: bool,
    #[serde(default)]
    pub color: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalDavAccount {
    pub id: String,
    /// Normalized base URL without userinfo.
    pub url: String,
    pub username: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub calendars: Vec<CalDavCalendarInfo>,
    /// mailto: addresses from calendar-user-address-set.
    #[serde(default)]
    pub user_addresses: Vec<String>,
    #[serde(default)]
    pub schedule_outbox: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IcsSubscription {
    pub id: String,
    pub url: String,
    pub summary: String,
    #[serde(default = "default_true")]
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarAccounts {
    #[serde(default = "CalendarRef::outlook")]
    pub home: CalendarRef,
    /// Extra write targets beyond home (may include Google / CalDAV calendars).
    #[serde(default)]
    pub write_targets: Vec<CalendarRef>,
    /// Show Outlook mailbox events in the calendar grid.
    #[serde(default = "default_true")]
    pub outlook_selected: bool,
    #[serde(default)]
    pub google_accounts: Vec<GoogleAccount>,
    #[serde(default)]
    pub caldav_accounts: Vec<CalDavAccount>,
    #[serde(default)]
    pub ics_subscriptions: Vec<IcsSubscription>,
}

impl Default for CalendarAccounts {
    fn default() -> Self {
        CalendarAccounts {
            home: CalendarRef::outlook(),
            write_targets: Vec::new(),
            outlook_selected: true,
            google_accounts: Vec::new(),
            caldav_accounts: Vec::new(),
            ics_subscriptions: Vec::new(),
        }
    }
}

impl CalendarAccounts {
    pub fn from_json(text: &str) -> std::result::Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| json!({}).to_string())
    }

    pub fn has_google(&self) -> bool {
        !self.google_accounts.is_empty()
    }

    pub fn has_caldav(&self) -> bool {
        !self.caldav_accounts.is_empty()
    }

    pub fn has_ics(&self) -> bool {
        !self.ics_subscriptions.is_empty()
    }

    pub fn google_account(&self, id: &str) -> Option<&GoogleAccount> {
        self.google_accounts.iter().find(|account| account.id == id)
    }

    pub fn google_account_mut(&mut self, id: &str) -> Option<&mut GoogleAccount> {
        self.google_accounts
            .iter_mut()
            .find(|account| account.id == id)
    }

    pub fn caldav_account(&self, id: &str) -> Option<&CalDavAccount> {
        self.caldav_accounts.iter().find(|account| account.id == id)
    }

    pub fn caldav_account_mut(&mut self, id: &str) -> Option<&mut CalDavAccount> {
        self.caldav_accounts
            .iter_mut()
            .find(|account| account.id == id)
    }

    /// Adds the account, or replaces the one with the same email and keeps its id.
    pub fn connect_google(&mut self, mut account: GoogleAccount) {
        if let Some(existing) = self
            .google_accounts
            .iter_mut()
            .find(|item| item.email.eq_ignore_ascii_case(&account.email))
        {
            account.id = existing.id.clone();
            *existing = account;
            return;
        }
        self.google_accounts.push(account);
    }

    pub fn disconnect_google(&mut self, account_id: &str) {
        self.google_accounts
            .retain(|account| account.id != account_id);
        self.clear_refs_for(CalendarProvider::Google, account_id);
    }

    pub fn disconnect_caldav(&mut self, account_id: &str) {
        self.caldav_accounts
            .retain(|account| account.id != account_id);
        self.clear_refs_for(CalendarProvider::CalDav, account_id);
    }

    pub fn disconnect_ics(&mut self, subscription_id: &str) {
        self.ics_subscriptions
            .retain(|subscription| subscription.id != subscription_id);
    }

    fn clear_refs_for(&mut self, provider: CalendarProvider, account_id: &str) {
        if self.home.provider == provider && self.home.account_id == account_id {
            self.home = CalendarRef::outlook();
        }
        self.write_targets
            .retain(|target| !(target.provider == provider && target.account_id == account_id));
    }

    /// Home plus extra write targets, de-duplicated by key.
    pub fn resolved_write_targets(&self) -> Vec<CalendarRef> {
        let mut targets = vec![self.home.clone()];
        for target in &self.write_targets {
            if targets
                .iter()
                .all(|existing| existing.key() != target.key())
            {
                targets.push(target.clone());
            }
        }
        targets
    }
}

pub(crate) struct CachedGoogleTokens {
    tokens: GoogleTokenSet,
    persisted: bool,
}

const GOOGLE_SERVICE: &str = "rusty-teams.google-calendar";

// Secret Service's synchronous API drives its own async runtime; do not nest it in a
// caller's Tokio runtime. This also keeps all platform keyring access off that runtime.
fn with_google_entry<T: Send>(
    account_id: &str,
    operation: impl FnOnce(keyring::Entry) -> std::result::Result<T, keyring::Error> + Send,
) -> std::result::Result<T, ()> {
    std::thread::scope(|scope| {
        scope
            .spawn(move || {
                keyring::Entry::new(GOOGLE_SERVICE, account_id)
                    .and_then(operation)
                    .map_err(|_| ())
            })
            .join()
            .unwrap_or(Err(()))
    })
}

pub fn delete_google_refresh_token(account_id: &str) -> Result<()> {
    with_google_entry(account_id, |entry| match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error),
    })
    .map_err(|_| Error::GoogleCredentials)
}

pub fn load_calendar_accounts(store: &Store) -> CalendarAccounts {
    load_with_credentials(
        store,
        |id| with_google_entry(id, |entry| entry.get_password()),
        |id, token| with_google_entry(id, |entry| entry.set_password(token)),
    )
}

fn load_with_credentials(
    store: &Store,
    load: impl Fn(&str) -> std::result::Result<String, ()>,
    save: impl Fn(&str, &str) -> std::result::Result<(), ()>,
) -> CalendarAccounts {
    let Ok(mut cached) = store.google_tokens.lock() else {
        return CalendarAccounts::default();
    };
    let json = store
        .meta(CALENDAR_ACCOUNTS_KEY)
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut accounts = CalendarAccounts::from_json(&json).unwrap_or_default();
    let legacy = accounts
        .google_accounts
        .iter()
        .any(|account| account.tokens != GoogleTokenSet::default());
    for account in &mut accounts.google_accounts {
        let credentials = cached.entry(account.id.clone()).or_insert_with(|| {
            let mut tokens = std::mem::take(&mut account.tokens);
            let persisted = if tokens.refresh_token.is_empty() {
                tokens.refresh_token = load(&account.id).unwrap_or_default();
                !tokens.refresh_token.is_empty()
            } else {
                let saved = save(&account.id, &tokens.refresh_token).is_ok();
                if !saved {
                    log::warn!("Google keyring unavailable: migrated tokens kept only for this run; reconnect after restart");
                }
                saved
            };
            CachedGoogleTokens { tokens, persisted }
        });
        account.tokens = credentials.tokens.clone();
    }
    if legacy {
        // Even a locked/unavailable keyring must never leave plaintext credentials in meta.
        if store
            .set_meta(CALENDAR_ACCOUNTS_KEY, &accounts.to_json())
            .is_err()
        {
            log::error!("could not remove legacy Google tokens from calendar metadata");
        } else if let Ok(connection) = store.lock() {
            // Remove old plaintext pages from the WAL as well as the current metadata.
            if connection
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                .is_err()
            {
                log::warn!("could not truncate the calendar credential migration WAL");
            }
        }
    }
    accounts
}

pub fn save_calendar_accounts(store: &Store, accounts: &CalendarAccounts) -> Result<()> {
    let mut cached = store.google_tokens.lock().map_err(|_| Error::Poisoned)?;
    for account in &accounts.google_accounts {
        let changed = cached.get(&account.id).is_none_or(|existing| {
            !existing.persisted || existing.tokens.refresh_token != account.tokens.refresh_token
        });
        if changed && !account.tokens.refresh_token.is_empty() {
            if with_google_entry(&account.id, |entry| {
                entry.set_password(&account.tokens.refresh_token)
            })
            .is_err()
            {
                if let Some(existing) = cached.get_mut(&account.id) {
                    existing.tokens = account.tokens.clone();
                    existing.persisted = false;
                }
                return Err(Error::GoogleCredentials);
            }
        }
    }
    for id in cached
        .keys()
        .filter(|id| accounts.google_account(id).is_none())
    {
        delete_google_refresh_token(id)?;
    }
    store.set_meta(CALENDAR_ACCOUNTS_KEY, &accounts.to_json())?;
    cached.retain(|id, _| accounts.google_account(id).is_some());
    for account in &accounts.google_accounts {
        cached.insert(
            account.id.clone(),
            CachedGoogleTokens {
                tokens: account.tokens.clone(),
                persisted: !account.tokens.refresh_token.is_empty(),
            },
        );
    }
    Ok(())
}

/// Save Google tokens refreshed during a fetch without touching anything else.
///
/// A fetch works on a copy of the accounts it read before it started. Saving that copy
/// back would undo a calendar toggle the user made meanwhile, so only tokens are merged
/// into the accounts as they are stored now.
pub fn merge_google_tokens(store: &Store, fetched: &CalendarAccounts) -> Result<()> {
    let mut current = load_calendar_accounts(store);
    let mut changed = false;
    for account in &mut current.google_accounts {
        if let Some(fresh) = fetched.google_account(&account.id)
            && fresh.tokens != account.tokens
        {
            account.tokens = fresh.tokens.clone();
            changed = true;
        }
    }
    if changed {
        save_calendar_accounts(store, &current)?;
    }
    Ok(())
}

/// Keep CalDAV metadata that a fetch refreshed without clobbering toggles.
pub fn merge_caldav_metadata(store: &Store, fetched: &CalendarAccounts) -> Result<()> {
    let mut current = load_calendar_accounts(store);
    let mut changed = false;
    for account in &mut current.caldav_accounts {
        if let Some(fresh) = fetched.caldav_account(&account.id) {
            if fresh.user_addresses != account.user_addresses {
                account.user_addresses = fresh.user_addresses.clone();
                changed = true;
            }
            if fresh.schedule_outbox != account.schedule_outbox {
                account.schedule_outbox = fresh.schedule_outbox.clone();
                changed = true;
            }
            for calendar in &mut account.calendars {
                if let Some(fresh_cal) = fresh.calendars.iter().find(|c| c.id == calendar.id)
                    && (fresh_cal.summary != calendar.summary
                        || fresh_cal.writable != calendar.writable
                        || fresh_cal.color != calendar.color)
                {
                    calendar.summary = fresh_cal.summary.clone();
                    calendar.writable = fresh_cal.writable;
                    calendar.color = fresh_cal.color.clone();
                    changed = true;
                }
            }
        }
    }
    if changed {
        save_calendar_accounts(store, &current)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use tempfile::tempdir;

    #[test]
    fn defaults_to_outlook_home() {
        let accounts = CalendarAccounts::default();
        assert_eq!(accounts.home.provider, CalendarProvider::Outlook);
        assert!(accounts.write_targets.is_empty());
        assert!(!accounts.has_google());
        assert!(!accounts.has_caldav());
    }

    #[test]
    fn roundtrips_through_store_meta() {
        let directory = tempdir().unwrap();
        let store = Store::open(&directory.path().join("db.sqlite")).unwrap();
        let mut accounts = CalendarAccounts::default();
        accounts.google_accounts.push(GoogleAccount {
            id: "g1".into(),
            email: "joe@example.com".into(),
            calendars: vec![GoogleCalendarInfo {
                id: "primary".into(),
                summary: "Joe".into(),
                selected: true,
                primary: true,
            }],
            tokens: GoogleTokenSet {
                access_token: "access".into(),
                refresh_token: String::new(),
                expires_at: 1,
            },
        });
        accounts.caldav_accounts.push(CalDavAccount {
            id: "c1".into(),
            url: "https://cloud.example/remote.php/dav/".into(),
            username: "joe".into(),
            display_name: "Nextcloud".into(),
            calendars: vec![CalDavCalendarInfo {
                id: "/calendars/joe/personal/".into(),
                summary: "Personal".into(),
                selected: true,
                writable: true,
                color: None,
            }],
            user_addresses: vec!["mailto:joe@example.com".into()],
            schedule_outbox: None,
        });
        accounts.home = CalendarRef::caldav("c1", "/calendars/joe/personal/");
        accounts.write_targets.push(CalendarRef::outlook());
        save_calendar_accounts(&store, &accounts).unwrap();
        let loaded = load_calendar_accounts(&store);
        assert_eq!(loaded.home, accounts.home);
        assert_eq!(loaded.google_accounts[0].email, "joe@example.com");
        assert_eq!(loaded.caldav_accounts[0].username, "joe");
        assert_eq!(loaded.resolved_write_targets().len(), 2);
    }

    #[test]
    fn legacy_tokens_move_out_of_meta_even_when_the_keyring_is_unavailable() {
        for available in [true, false] {
            let store = Store::open_in_memory().unwrap();
            store.set_meta(CALENDAR_ACCOUNTS_KEY, r#"{"google_accounts":[{"id":"legacy","tokens":{"access_token":"old-access","refresh_token":"old-refresh","expires_at":42}}]}"#).unwrap();
            let loaded = load_with_credentials(
                &store,
                |_| panic!("legacy refresh token should be migrated"),
                |id, token| {
                    assert_eq!(id, "legacy");
                    assert_eq!(token, "old-refresh");
                    if available { Ok(()) } else { Err(()) }
                },
            );
            assert_eq!(
                loaded.google_accounts[0].tokens.refresh_token,
                "old-refresh"
            );
            let metadata = store.meta(CALENDAR_ACCOUNTS_KEY).unwrap().unwrap();
            assert!(!metadata.contains("tokens"));
            assert!(!metadata.contains("old-access"));
            assert!(!metadata.contains("old-refresh"));
            let loaded_again = load_with_credentials(
                &store,
                |_| panic!("use memory"),
                |_, _| panic!("use memory"),
            );
            assert_eq!(loaded_again, loaded);
            assert!(!loaded_again.to_json().contains("old-refresh"));
            let restarted = Store::open_in_memory().unwrap();
            restarted
                .set_meta(CALENDAR_ACCOUNTS_KEY, &metadata)
                .unwrap();
            let restored = load_with_credentials(
                &restarted,
                |id| {
                    assert_eq!(id, "legacy");
                    if available {
                        Ok("old-refresh".to_owned())
                    } else {
                        Err(())
                    }
                },
                |_, _| panic!("already migrated"),
            );
            assert!(restored.google_accounts[0].tokens.access_token.is_empty());
            assert_eq!(restored.google_accounts[0].tokens.expires_at, 0);
            assert_eq!(
                restored.google_accounts[0].tokens.refresh_token,
                if available { "old-refresh" } else { "" }
            );
        }
    }

    #[test]
    fn disconnect_clears_home_and_write_targets() {
        let mut accounts = CalendarAccounts {
            home: CalendarRef::google("g1", "primary"),
            write_targets: vec![CalendarRef::google("g1", "work")],
            outlook_selected: true,
            google_accounts: vec![GoogleAccount {
                id: "g1".into(),
                email: "a@b.c".into(),
                calendars: Vec::new(),
                tokens: GoogleTokenSet::default(),
            }],
            caldav_accounts: Vec::new(),
            ics_subscriptions: Vec::new(),
        };
        accounts.disconnect_google("g1");
        assert!(!accounts.has_google());
        assert_eq!(accounts.home.provider, CalendarProvider::Outlook);
        assert!(accounts.write_targets.is_empty());
    }

    #[test]
    fn connect_google_replaces_the_same_email_and_keeps_the_id() {
        let mut accounts = CalendarAccounts {
            google_accounts: vec![GoogleAccount {
                id: "g1".into(),
                email: "A@B.C".into(),
                calendars: Vec::new(),
                tokens: GoogleTokenSet::default(),
            }],
            ..CalendarAccounts::default()
        };
        accounts.connect_google(GoogleAccount {
            id: "fresh".into(),
            email: "a@b.c".into(),
            calendars: Vec::new(),
            tokens: GoogleTokenSet {
                access_token: "new".into(),
                ..GoogleTokenSet::default()
            },
        });
        assert_eq!(accounts.google_accounts.len(), 1);
        assert_eq!(accounts.google_accounts[0].id, "g1");
        assert_eq!(accounts.google_accounts[0].tokens.access_token, "new");
    }

    #[test]
    fn disconnect_caldav_clears_refs() {
        let mut accounts = CalendarAccounts {
            home: CalendarRef::caldav("c1", "/cal/"),
            write_targets: vec![CalendarRef::caldav("c1", "/cal/")],
            outlook_selected: true,
            google_accounts: Vec::new(),
            caldav_accounts: vec![CalDavAccount {
                id: "c1".into(),
                url: "https://example/dav/".into(),
                username: "u".into(),
                display_name: String::new(),
                calendars: Vec::new(),
                user_addresses: Vec::new(),
                schedule_outbox: None,
            }],
            ics_subscriptions: Vec::new(),
        };
        accounts.disconnect_caldav("c1");
        assert!(!accounts.has_caldav());
        assert_eq!(accounts.home.provider, CalendarProvider::Outlook);
        assert!(accounts.write_targets.is_empty());
    }

    #[test]
    fn token_merge_keeps_a_toggle_made_during_the_fetch() {
        let directory = tempdir().unwrap();
        let store = Store::open(&directory.path().join("db.sqlite")).unwrap();
        let mut stored = CalendarAccounts::default();
        stored.google_accounts.push(GoogleAccount {
            id: "g1".into(),
            email: "me@example.com".into(),
            calendars: vec![GoogleCalendarInfo {
                id: "work".into(),
                summary: "Work".into(),
                selected: true,
                primary: false,
            }],
            tokens: GoogleTokenSet::default(),
        });
        save_calendar_accounts(&store, &stored).unwrap();
        let mut fetched = load_calendar_accounts(&store);
        fetched.google_accounts[0].tokens.access_token = "fresh".into();
        stored.google_accounts[0].calendars[0].selected = false;
        stored.outlook_selected = false;
        save_calendar_accounts(&store, &stored).unwrap();

        merge_google_tokens(&store, &fetched).unwrap();

        let merged = load_calendar_accounts(&store);
        assert!(!merged.outlook_selected);
        assert!(!merged.google_accounts[0].calendars[0].selected);
        assert_eq!(merged.google_accounts[0].tokens.access_token, "fresh");
    }
}
