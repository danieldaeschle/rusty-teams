use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{Error, Result};
use crate::keyring_entry::{KeyringEntry, KeyringError, keyring_entry};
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

/// Another calendar of the Outlook mailbox (holidays, shared) or a Microsoft 365 group calendar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlookCalendarInfo {
    /// Graph calendar id, or the group id for a group calendar.
    pub id: String,
    pub name: String,
    /// Listed under "Groups", as Outlook does.
    #[serde(default)]
    pub group: bool,
    #[serde(default)]
    pub selected: bool,
    /// A colleague's calendar shared into the mailbox (read with `Calendars.Read.Shared`).
    #[serde(default)]
    pub shared: bool,
    /// The last load was refused for lack of permission. The list says so next to the name.
    #[serde(default)]
    pub no_access: bool,
}

impl OutlookCalendarInfo {
    /// Mailbox calendars start on, as in Outlook. A user is in a group for every team, so
    /// group calendars start off.
    pub fn new(id: impl Into<String>, name: impl Into<String>, group: bool) -> Self {
        OutlookCalendarInfo {
            id: id.into(),
            name: name.into(),
            group,
            selected: !group,
            shared: false,
            no_access: false,
        }
    }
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
    /// The mailbox's other calendars and the group calendars, as last listed.
    #[serde(default)]
    pub outlook_calendars: Vec<OutlookCalendarInfo>,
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
            outlook_calendars: Vec::new(),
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

#[derive(Clone)]
pub(crate) struct CachedGoogleTokens {
    tokens: GoogleTokenSet,
    persisted: bool,
}

const GOOGLE_SERVICE: &str = "rusty-teams.google-calendar";
const GOOGLE_KEYRING_READ_BACKOFF: std::time::Duration = std::time::Duration::from_secs(60);

// Secret Service's synchronous API drives its own async runtime; do not nest it in a
// caller's Tokio runtime. This also keeps all platform keyring access off that runtime.
fn with_google_entry<T: Send>(
    account_id: &str,
    operation: impl FnOnce(KeyringEntry) -> std::result::Result<T, KeyringError> + Send,
) -> std::result::Result<T, ()> {
    std::thread::scope(|scope| {
        scope
            .spawn(move || {
                // Never wait: sync and UI-thread callers land here, and a merge that already
                // holds the turn calls in from this other thread. Take the turn only if free.
                let _turn = crate::try_keyring_lock();
                keyring_entry(GOOGLE_SERVICE, account_id)
                    .and_then(operation)
                    .map_err(|_| ())
            })
            .join()
            .unwrap_or(Err(()))
    })
}

pub fn delete_google_refresh_token(account_id: &str) -> Result<()> {
    with_google_entry(account_id, |entry| match entry.delete_credential() {
        Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
        Err(error) => Err(error),
    })
    .map_err(|_| Error::GoogleCredentials)
}

pub fn load_calendar_accounts(store: &Store) -> CalendarAccounts {
    load_with_credentials(
        store,
        |id| {
            with_google_entry(id, |entry| match entry.get_password() {
                Ok(token) => Ok(Some(token)),
                Err(KeyringError::NoEntry) => Ok(None),
                Err(error) => Err(error),
            })
        },
        |id, token| with_google_entry(id, |entry| entry.set_password(token)),
    )
}

const TOKEN_CLEANUP_KEY: &str = "calendar.google_token_cleanup";

fn load_with_credentials(
    store: &Store,
    load: impl Fn(&str) -> std::result::Result<Option<String>, ()>,
    save: impl Fn(&str, &str) -> std::result::Result<(), ()>,
) -> CalendarAccounts {
    let json = store
        .meta(CALENDAR_ACCOUNTS_KEY)
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut accounts = CalendarAccounts::from_json(&json).unwrap_or_default();
    for account in &mut accounts.google_accounts {
        let existing = store
            .google_tokens
            .lock()
            .ok()
            .and_then(|cached| cached.get(&account.id).cloned());
        if let Some(existing) = existing {
            account.tokens = existing.tokens;
            continue;
        }
        // Never hold the cache mutex while a keyring unlock prompt or IPC is pending.
        let mut tokens = std::mem::take(&mut account.tokens);
        let persisted = if tokens.refresh_token.is_empty() {
            let backing_off = store
                .google_token_read_failures
                .lock()
                .is_ok_and(|failures| {
                    failures
                        .get(&account.id)
                        .is_some_and(|failed| failed.elapsed() < GOOGLE_KEYRING_READ_BACKOFF)
                });
            if backing_off {
                account.tokens = tokens;
                continue;
            }
            match load(&account.id) {
                Ok(token) => {
                    if let Ok(mut failures) = store.google_token_read_failures.lock() {
                        failures.remove(&account.id);
                    }
                    tokens.refresh_token = token.unwrap_or_default();
                    !tokens.refresh_token.is_empty()
                }
                Err(()) => {
                    if let Ok(mut failures) = store.google_token_read_failures.lock() {
                        failures.insert(account.id.clone(), std::time::Instant::now());
                    }
                    log::warn!(
                        "Google credentials unavailable in the keyring; retrying after the read backoff"
                    );
                    account.tokens = tokens;
                    continue;
                }
            }
        } else {
            let persisted = save(&account.id, &tokens.refresh_token).is_ok();
            if !persisted {
                log::warn!(
                    "Google keyring unavailable: legacy credentials kept in the private database for migration on restart"
                );
            }
            persisted
        };
        let credentials = CachedGoogleTokens { tokens, persisted };
        if let Ok(mut cached) = store.google_tokens.lock() {
            account.tokens = cached
                .entry(account.id.clone())
                .or_insert(credentials)
                .tokens
                .clone();
        }
    }
    let cached = store
        .google_tokens
        .lock()
        .map(|cached| cached.clone())
        .unwrap_or_default();
    let previous = serde_json::from_str(&json).unwrap_or(json!({}));
    let metadata = metadata_with_legacy_tokens(&accounts, &previous, &cached);
    if legacy_tokens_removed(&previous, &metadata) {
        if write_accounts_metadata(store, &metadata, true).is_err() {
            log::error!("could not migrate legacy Google calendar metadata");
        }
    }
    accounts
}

/// Preserve only pre-existing credentials whose migration has not succeeded.
/// New tokens never enter JSON, even when saving a new connection fails.
fn metadata_with_legacy_tokens(
    accounts: &CalendarAccounts,
    previous: &serde_json::Value,
    cached: &std::collections::HashMap<String, CachedGoogleTokens>,
) -> serde_json::Value {
    let mut metadata = serde_json::to_value(accounts).expect("calendar accounts serialize");
    for account in metadata["google_accounts"]
        .as_array_mut()
        .into_iter()
        .flatten()
    {
        let Some(id) = account["id"].as_str() else {
            continue;
        };
        if cached
            .get(id)
            .is_some_and(|credentials| credentials.persisted)
        {
            continue;
        }
        if let Some(tokens) = previous["google_accounts"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|old| old["id"].as_str() == Some(id))
            .and_then(|old| old.get("tokens"))
        {
            account["tokens"] = tokens.clone();
        }
    }
    metadata
}

fn legacy_tokens_removed(previous: &serde_json::Value, metadata: &serde_json::Value) -> bool {
    previous["google_accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|old| {
            old.get("tokens").is_some()
                && !metadata["google_accounts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|new| new["id"] == old["id"] && new.get("tokens") == old.get("tokens"))
        })
}

fn write_accounts_metadata(
    store: &Store,
    metadata: &serde_json::Value,
    migrating: bool,
) -> Result<()> {
    if migrating {
        store.replace_secret_meta(CALENDAR_ACCOUNTS_KEY, &metadata.to_string())
    } else {
        store.set_meta(CALENDAR_ACCOUNTS_KEY, &metadata.to_string())
    }
}

impl Store {
    /// Writes over a value that held a secret. The next calendar fetch clears the older copies
    /// in the file, see [`finish_google_token_cleanup`].
    pub fn replace_secret_meta(&self, key: &str, value: &str) -> Result<()> {
        if let Some(home) = self.app_settings_store(key) {
            return home.replace_secret_meta(key, value);
        }
        let mut connection = self.lock()?;
        let previous: i64 =
            connection.pragma_query_value(None, "secure_delete", |row| row.get(0))?;
        connection.pragma_update(None, "secure_delete", "ON")?;
        let result = (|| -> Result<()> {
            let transaction = connection.transaction()?;
            transaction.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                rusqlite::params![key, value],
            )?;
            transaction.execute(
                "INSERT INTO meta (key, value) VALUES (?1, 'vacuum') ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [TOKEN_CLEANUP_KEY],
            )?;
            transaction.commit()?;
            Ok(())
        })();
        connection.pragma_update(None, "secure_delete", previous)?;
        result
    }
}

/// Complete migration maintenance from a background fetch, never a UI metadata getter.
pub fn finish_google_token_cleanup(store: &Store) -> Result<()> {
    let phase = store.meta(TOKEN_CLEANUP_KEY)?.unwrap_or_default();
    if phase.is_empty() {
        return Ok(());
    }
    let connection = store.lock()?;
    if phase == "vacuum" {
        // Rebuild once to eliminate historical copies in freelist pages.
        connection.execute_batch("VACUUM;")?;
        connection.execute(
            "UPDATE meta SET value = 'checkpoint' WHERE key = ?1",
            [TOKEN_CLEANUP_KEY],
        )?;
    }
    let busy: i64 =
        connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
    if busy != 0 {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            Some("Google credential WAL cleanup is busy".to_owned()),
        )
        .into());
    }
    connection.execute(
        "UPDATE meta SET value = '' WHERE key = ?1",
        [TOKEN_CLEANUP_KEY],
    )?;
    Ok(())
}

/// Replaces everything that is stored, and signs out of each Google account that `accounts` does
/// not have. To change something use [`update_calendar_accounts`]: what was read before can be old.
pub fn save_calendar_accounts(store: &Store, accounts: &CalendarAccounts) -> Result<()> {
    let _writing = store
        .calendar_accounts_write
        .lock()
        .map_err(|_| Error::Poisoned)?;
    save_locked(store, accounts)
}

/// Saves what `change` makes of the stored accounts, with no other save between the read and
/// the write. `None` leaves them as they are.
pub fn update_calendar_accounts(
    store: &Store,
    change: impl FnOnce(CalendarAccounts) -> Option<CalendarAccounts>,
) -> Result<()> {
    // Reads the credentials into the cache first: a keyring prompt must not hold up other saves.
    load_calendar_accounts(store);
    let _writing = store
        .calendar_accounts_write
        .lock()
        .map_err(|_| Error::Poisoned)?;
    match change(load_calendar_accounts(store)) {
        Some(accounts) => save_locked(store, &accounts),
        None => Ok(()),
    }
}

fn save_locked(store: &Store, accounts: &CalendarAccounts) -> Result<()> {
    save_with_credentials(
        store,
        accounts,
        |id, token| with_google_entry(id, |entry| entry.set_password(token)),
        |id| delete_google_refresh_token(id).map_err(|_| ()),
    )
}

fn save_with_credentials(
    store: &Store,
    accounts: &CalendarAccounts,
    save: impl Fn(&str, &str) -> std::result::Result<(), ()>,
    delete: impl Fn(&str) -> std::result::Result<(), ()>,
) -> Result<()> {
    let previous: serde_json::Value =
        serde_json::from_str(&store.meta(CALENDAR_ACCOUNTS_KEY)?.unwrap_or_default())
            .unwrap_or(json!({}));
    let mut cached = store
        .google_tokens
        .lock()
        .map_err(|_| Error::Poisoned)?
        .clone();
    let removed: std::collections::HashSet<_> = previous["google_accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|account| account["id"].as_str())
        .filter(|id| {
            accounts.google_account(id).is_none()
                && cached
                    .get(*id)
                    .is_none_or(|credentials| credentials.persisted)
        })
        .map(str::to_owned)
        .chain(
            cached
                .iter()
                .filter(|(id, credentials)| {
                    credentials.persisted && accounts.google_account(id).is_none()
                })
                .map(|(id, _)| id.clone()),
        )
        .collect();
    for account in &accounts.google_accounts {
        let existing = cached.get(&account.id);
        let changed = existing
            .is_none_or(|existing| existing.tokens.refresh_token != account.tokens.refresh_token);
        if existing.is_none() && account.tokens == GoogleTokenSet::default() {
            // A failed read must remain retryable even if an unrelated setting is saved.
            continue;
        }
        let mut persisted = existing.is_some_and(|existing| existing.persisted);
        if changed && !account.tokens.refresh_token.is_empty() {
            save(&account.id, &account.tokens.refresh_token)
                .map_err(|_| Error::GoogleCredentials)?;
            persisted = true;
        }
        cached.insert(
            account.id.clone(),
            CachedGoogleTokens {
                tokens: account.tokens.clone(),
                persisted,
            },
        );
    }
    let metadata = metadata_with_legacy_tokens(accounts, &previous, &cached);
    write_accounts_metadata(
        store,
        &metadata,
        legacy_tokens_removed(&previous, &metadata),
    )?;
    cached.retain(|id, _| accounts.google_account(id).is_some());
    *store.google_tokens.lock().map_err(|_| Error::Poisoned)? = cached;
    store
        .google_token_read_failures
        .lock()
        .map_err(|_| Error::Poisoned)?
        .retain(|id, _| accounts.google_account(id).is_some());
    for id in removed {
        if delete(&id).is_err() {
            log::warn!("Google refresh token could not be deleted from the keyring");
        }
    }
    Ok(())
}

/// Save Google tokens refreshed during a fetch without touching anything else.
///
/// A fetch works on a copy of the accounts it read before it started. Saving that copy
/// back would undo a calendar toggle the user made meanwhile, so only tokens are merged
/// into the accounts as they are stored now.
pub fn merge_google_tokens(store: &Store, fetched: &CalendarAccounts) -> Result<()> {
    update_calendar_accounts(store, |mut current| {
        let mut changed = false;
        for account in &mut current.google_accounts {
            if let Some(fresh) = fetched.google_account(&account.id)
                && fresh.tokens != account.tokens
                && (!fresh.tokens.refresh_token.is_empty()
                    || account.tokens.refresh_token.is_empty())
            {
                account.tokens = fresh.tokens.clone();
                changed = true;
            }
        }
        changed.then_some(current)
    })
}

/// Store a fresh list of the other Outlook calendars. Known calendars keep their check box,
/// new ones take their default, and calendars that are gone are dropped. Without a list for
/// one kind (`None`, the request failed), the stored calendars of that kind stay.
pub fn merge_outlook_calendars(
    store: &Store,
    mailbox: Option<Vec<OutlookCalendarInfo>>,
    groups: Option<Vec<OutlookCalendarInfo>>,
) -> Result<CalendarAccounts> {
    let mut saved = CalendarAccounts::default();
    update_calendar_accounts(store, |mut accounts| {
        let previous = std::mem::take(&mut accounts.outlook_calendars);
        let keep =
            |listed: Option<Vec<OutlookCalendarInfo>>, group: bool| -> Vec<OutlookCalendarInfo> {
                match listed {
                    None => previous
                        .iter()
                        .filter(|calendar| calendar.group == group)
                        .cloned()
                        .collect(),
                    Some(listed) => listed
                        .into_iter()
                        .map(|mut calendar| {
                            if let Some(known) = previous.iter().find(|known| {
                                known.id == calendar.id && known.group == calendar.group
                            }) {
                                calendar.selected = known.selected;
                                calendar.no_access = known.no_access;
                            }
                            calendar
                        })
                        .collect(),
                }
            };
        let mut merged = keep(mailbox, false);
        merged.extend(keep(groups, true));
        let changed = merged != previous;
        accounts.outlook_calendars = merged;
        saved = accounts.clone();
        changed.then_some(accounts)
    })?;
    Ok(saved)
}

/// Record which other Outlook calendars were refused for lack of permission (`true`) or
/// loaded (`false`). Saves only when a mark changed, so a toggle made meanwhile stays.
pub fn set_outlook_calendar_access(store: &Store, marks: &[(String, bool, bool)]) -> Result<()> {
    update_calendar_accounts(store, |mut accounts| {
        let mut changed = false;
        for (id, group, no_access) in marks {
            if let Some(calendar) = accounts
                .outlook_calendars
                .iter_mut()
                .find(|calendar| &calendar.id == id && calendar.group == *group)
                && calendar.no_access != *no_access
            {
                calendar.no_access = *no_access;
                changed = true;
            }
        }
        changed.then_some(accounts)
    })
}

/// Keep CalDAV metadata that a fetch refreshed without clobbering toggles.
pub fn merge_caldav_metadata(store: &Store, fetched: &CalendarAccounts) -> Result<()> {
    update_calendar_accounts(store, |mut current| {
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
        changed.then_some(current)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use tempfile::tempdir;

    #[test]
    fn a_new_outlook_list_keeps_the_check_boxes_the_user_set() {
        let dir = tempdir().unwrap();
        let store = Store::open(&dir.path().join("cache.sqlite3")).unwrap();
        let first = merge_outlook_calendars(
            &store,
            Some(vec![
                OutlookCalendarInfo::new("h", "Holidays in Italy", false),
                OutlookCalendarInfo::new("b", "Birthdays", false),
            ]),
            Some(vec![OutlookCalendarInfo::new("g", "Team vacation", true)]),
        )
        .unwrap();
        let selected: Vec<bool> = first.outlook_calendars.iter().map(|c| c.selected).collect();
        assert_eq!(selected, [true, true, false]);

        let mut accounts = load_calendar_accounts(&store);
        accounts.outlook_calendars[0].selected = false;
        accounts.outlook_calendars[2].selected = true;
        save_calendar_accounts(&store, &accounts).unwrap();

        // Birthdays is gone; the groups request failed this time.
        let second = merge_outlook_calendars(
            &store,
            Some(vec![OutlookCalendarInfo::new(
                "h",
                "Holidays in Italy",
                false,
            )]),
            None,
        )
        .unwrap();
        let kept: Vec<(&str, bool)> = second
            .outlook_calendars
            .iter()
            .map(|calendar| (calendar.id.as_str(), calendar.selected))
            .collect();
        assert_eq!(kept, [("h", false), ("g", true)]);
        assert_eq!(load_calendar_accounts(&store), second);

        set_outlook_calendar_access(&store, &[("g".into(), true, true)]).unwrap();
        let marked = load_calendar_accounts(&store);
        assert!(marked.outlook_calendars[1].no_access);
        assert!(marked.outlook_calendars[1].selected, "the check box stays");
        // A new list keeps the mark until the calendar loads again.
        let relisted = merge_outlook_calendars(
            &store,
            None,
            Some(vec![OutlookCalendarInfo::new("g", "Team vacation", true)]),
        )
        .unwrap();
        assert!(relisted.outlook_calendars[1].no_access);
    }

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
                refresh_token: "refresh".into(),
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
        save_with_credentials(
            &store,
            &accounts,
            |id, token| {
                assert_eq!((id, token), ("g1", "refresh"));
                assert!(store.google_tokens.try_lock().is_ok());
                Ok(())
            },
            |_| panic!("nothing removed"),
        )
        .unwrap();
        let loaded = load_calendar_accounts(&store);
        assert_eq!(loaded, accounts);
        assert!(
            !store
                .meta(CALENDAR_ACCOUNTS_KEY)
                .unwrap()
                .unwrap()
                .contains("tokens")
        );
        let restarted = Store::open(&directory.path().join("db.sqlite")).unwrap();
        let restored = load_with_credentials(
            &restarted,
            |id| {
                assert_eq!(id, "g1");
                Ok(Some("refresh".to_owned()))
            },
            |_, _| panic!("already saved"),
        );
        assert!(restored.google_accounts[0].tokens.access_token.is_empty());
        assert_eq!(restored.google_accounts[0].tokens.refresh_token, "refresh");
        assert_eq!(loaded.home, accounts.home);
        assert_eq!(loaded.google_accounts[0].email, "joe@example.com");
        assert_eq!(loaded.caldav_accounts[0].username, "joe");
        assert_eq!(loaded.resolved_write_targets().len(), 2);
    }

    const LEGACY_ACCOUNTS: &str = r#"{"google_accounts":[{"id":"legacy","tokens":{"access_token":"old-access","refresh_token":"old-refresh","expires_at":42}}]}"#;

    #[test]
    fn legacy_migration_preserves_failed_writes_and_retries_after_restart() {
        for available in [true, false] {
            let directory = tempdir().unwrap();
            let path = directory.path().join("db.sqlite");
            let store = Store::open(&path).unwrap();
            let secure_delete: i64 = store
                .lock()
                .unwrap()
                .pragma_query_value(None, "secure_delete", |row| row.get(0))
                .unwrap();
            store
                .set_meta(CALENDAR_ACCOUNTS_KEY, LEGACY_ACCOUNTS)
                .unwrap();
            let loaded = load_with_credentials(
                &store,
                |_| panic!("legacy token exists"),
                |id, token| {
                    assert_eq!((id, token), ("legacy", "old-refresh"));
                    assert!(store.google_tokens.try_lock().is_ok());
                    if available { Ok(()) } else { Err(()) }
                },
            );
            assert_eq!(
                loaded.google_accounts[0].tokens.refresh_token,
                "old-refresh"
            );
            let metadata = store.meta(CALENDAR_ACCOUNTS_KEY).unwrap().unwrap();
            assert_eq!(metadata.contains("old-refresh"), !available);
            let restored_setting: i64 = store
                .lock()
                .unwrap()
                .pragma_query_value(None, "secure_delete", |row| row.get(0))
                .unwrap();
            assert_eq!(restored_setting, secure_delete);
            if available {
                assert_eq!(
                    store.meta(TOKEN_CLEANUP_KEY).unwrap().as_deref(),
                    Some("vacuum")
                );
                finish_google_token_cleanup(&store).unwrap();
                assert_eq!(store.meta(TOKEN_CLEANUP_KEY).unwrap().as_deref(), Some(""));
                assert!(
                    !std::fs::read(&path)
                        .unwrap()
                        .windows(b"old-refresh".len())
                        .any(|bytes| bytes == b"old-refresh")
                );
            }
            let loaded_again = load_with_credentials(
                &store,
                |_| panic!("cached"),
                |_, _| panic!("cached until restart"),
            );
            assert_eq!(loaded_again, loaded);
            drop(store);
            let restarted = Store::open(&path).unwrap();
            let restored = load_with_credentials(
                &restarted,
                |_| Ok(Some("old-refresh".to_owned())),
                |_, token| {
                    assert!(!available);
                    assert_eq!(token, "old-refresh");
                    Ok(())
                },
            );
            assert_eq!(
                restored.google_accounts[0].tokens.refresh_token,
                "old-refresh"
            );
            assert!(
                !restarted
                    .meta(CALENDAR_ACCOUNTS_KEY)
                    .unwrap()
                    .unwrap()
                    .contains("tokens")
            );
            assert!(!restored.to_json().contains("old-refresh"));
        }
    }

    #[test]
    fn a_busy_migration_checkpoint_is_retained_and_retried() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("db.sqlite");
        let store = Store::open(&path).unwrap();
        store
            .lock()
            .unwrap()
            .busy_timeout(std::time::Duration::ZERO)
            .unwrap();
        store
            .set_meta(CALENDAR_ACCOUNTS_KEY, LEGACY_ACCOUNTS)
            .unwrap();
        let reader = rusqlite::Connection::open(&path).unwrap();
        reader
            .execute_batch("BEGIN; SELECT value FROM meta;")
            .unwrap();
        load_with_credentials(&store, |_| panic!("legacy"), |_, _| Ok(()));
        assert_eq!(
            store.meta(TOKEN_CLEANUP_KEY).unwrap().as_deref(),
            Some("vacuum")
        );
        assert!(finish_google_token_cleanup(&store).is_err());
        assert_eq!(
            store.meta(TOKEN_CLEANUP_KEY).unwrap().as_deref(),
            Some("checkpoint")
        );
        assert!(finish_google_token_cleanup(&store).is_err());
        reader.execute_batch("ROLLBACK;").unwrap();
        finish_google_token_cleanup(&store).unwrap();
        assert_eq!(store.meta(TOKEN_CLEANUP_KEY).unwrap().as_deref(), Some(""));
    }

    #[test]
    fn failed_reads_remain_retryable_even_after_saving_a_setting() {
        let store = Store::open_in_memory().unwrap();
        store
            .set_meta(
                CALENDAR_ACCOUNTS_KEY,
                r#"{"google_accounts":[{"id":"g1"}]}"#,
            )
            .unwrap();
        let mut accounts = load_with_credentials(
            &store,
            |_| {
                assert!(store.google_tokens.try_lock().is_ok());
                Err(())
            },
            |_, _| panic!("no token to save"),
        );
        assert!(store.google_tokens.lock().unwrap().is_empty());
        accounts.outlook_selected = false;
        save_with_credentials(
            &store,
            &accounts,
            |_, _| panic!("unchanged"),
            |_| panic!("nothing removed"),
        )
        .unwrap();
        assert!(store.google_tokens.lock().unwrap().is_empty());
        load_with_credentials(
            &store,
            |_| panic!("render must respect backoff"),
            |_, _| panic!("no token"),
        );
        store.google_token_read_failures.lock().unwrap().insert(
            "g1".into(),
            std::time::Instant::now() - GOOGLE_KEYRING_READ_BACKOFF,
        );
        let loaded = load_with_credentials(
            &store,
            |_| Ok(Some("recovered".to_owned())),
            |_, _| panic!("already saved"),
        );
        assert_eq!(loaded.google_accounts[0].tokens.refresh_token, "recovered");
        assert!(!loaded.outlook_selected);
    }

    #[test]
    fn an_unpersisted_token_does_not_block_settings_or_disconnect() {
        let store = Store::open_in_memory().unwrap();
        store
            .set_meta(CALENDAR_ACCOUNTS_KEY, LEGACY_ACCOUNTS)
            .unwrap();
        let mut accounts = load_with_credentials(&store, |_| panic!("legacy"), |_, _| Err(()));
        accounts.outlook_selected = false;
        save_with_credentials(
            &store,
            &accounts,
            |_, _| panic!("unchanged token"),
            |_| panic!("nothing removed"),
        )
        .unwrap();
        assert!(
            !load_with_credentials(&store, |_| panic!("cached"), |_, _| panic!("cached"))
                .outlook_selected
        );
        assert!(
            store
                .meta(CALENDAR_ACCOUNTS_KEY)
                .unwrap()
                .unwrap()
                .contains("old-refresh")
        );
        accounts.disconnect_google("legacy");
        save_with_credentials(
            &store,
            &accounts,
            |_, _| panic!("nothing to save"),
            |_| panic!("unpersisted token must not be deleted"),
        )
        .unwrap();
        assert!(!load_calendar_accounts(&store).has_google());
        assert!(
            !store
                .meta(CALENDAR_ACCOUNTS_KEY)
                .unwrap()
                .unwrap()
                .contains("old-refresh")
        );
    }

    #[test]
    fn new_or_changed_tokens_require_keyring_storage_but_delete_is_best_effort() {
        let store = Store::open_in_memory().unwrap();
        let mut accounts = CalendarAccounts::from_json(LEGACY_ACCOUNTS).unwrap();
        assert!(
            save_with_credentials(
                &store,
                &accounts,
                |_, _| Err(()),
                |_| panic!("nothing removed")
            )
            .is_err()
        );
        assert!(store.meta(CALENDAR_ACCOUNTS_KEY).unwrap().is_none());
        assert!(store.google_tokens.lock().unwrap().is_empty());
        save_with_credentials(
            &store,
            &accounts,
            |_, _| {
                assert!(store.google_tokens.try_lock().is_ok());
                Ok(())
            },
            |_| panic!("nothing removed"),
        )
        .unwrap();
        let original = store.meta(CALENDAR_ACCOUNTS_KEY).unwrap();
        accounts.google_accounts[0].tokens.refresh_token = "rotated".into();
        assert!(
            save_with_credentials(
                &store,
                &accounts,
                |_, _| Err(()),
                |_| panic!("nothing removed")
            )
            .is_err()
        );
        assert_eq!(store.meta(CALENDAR_ACCOUNTS_KEY).unwrap(), original);
        assert_eq!(
            load_calendar_accounts(&store).google_accounts[0]
                .tokens
                .refresh_token,
            "old-refresh"
        );
        accounts.disconnect_google("legacy");
        let deleted = std::cell::Cell::new(false);
        save_with_credentials(
            &store,
            &accounts,
            |_, _| panic!("nothing to save"),
            |id| {
                assert!(store.google_tokens.try_lock().is_ok());
                assert_eq!(id, "legacy");
                deleted.set(true);
                Err(())
            },
        )
        .unwrap();
        assert!(deleted.get());
        assert!(!load_calendar_accounts(&store).has_google());
    }

    #[test]
    fn disconnect_deletes_an_uncached_account_after_a_failed_keyring_read() {
        let store = Store::open_in_memory().unwrap();
        store
            .set_meta(
                CALENDAR_ACCOUNTS_KEY,
                r#"{"google_accounts":[{"id":"unread"}]}"#,
            )
            .unwrap();
        let mut accounts =
            load_with_credentials(&store, |_| Err(()), |_, _| panic!("nothing to save"));
        assert!(store.google_tokens.lock().unwrap().is_empty());
        accounts.disconnect_google("unread");
        let deleted = std::cell::Cell::new(false);
        save_with_credentials(
            &store,
            &accounts,
            |_, _| panic!("nothing to save"),
            |id| {
                assert_eq!(id, "unread");
                deleted.set(true);
                Err(())
            },
        )
        .unwrap();
        assert!(deleted.get());
        assert!(!load_calendar_accounts(&store).has_google());
    }

    #[test]
    fn an_empty_fetch_snapshot_does_not_erase_a_recovered_refresh_token() {
        let store = Store::open_in_memory().unwrap();
        store
            .set_meta(
                CALENDAR_ACCOUNTS_KEY,
                r#"{"google_accounts":[{"id":"g1"}]}"#,
            )
            .unwrap();
        let fetched = load_with_credentials(&store, |_| Err(()), |_, _| panic!("nothing to save"));
        store.google_token_read_failures.lock().unwrap().insert(
            "g1".into(),
            std::time::Instant::now() - GOOGLE_KEYRING_READ_BACKOFF,
        );
        let recovered = load_with_credentials(
            &store,
            |_| Ok(Some("recovered".into())),
            |_, _| panic!("already saved"),
        );
        merge_google_tokens(&store, &fetched).unwrap();
        assert_eq!(load_calendar_accounts(&store), recovered);
        assert_eq!(
            recovered.google_accounts[0].tokens.refresh_token,
            "recovered"
        );
    }

    #[test]
    fn disconnect_clears_home_and_write_targets() {
        let mut accounts = CalendarAccounts {
            home: CalendarRef::google("g1", "primary"),
            write_targets: vec![CalendarRef::google("g1", "work")],
            outlook_selected: true,
            outlook_calendars: Vec::new(),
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
            outlook_calendars: Vec::new(),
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

    /// Every merge starts while an account is being added, so it must not write what it read
    /// before that.
    #[test]
    fn a_merge_keeps_an_account_added_meanwhile() {
        type Merge = fn(&Store, &CalendarAccounts);
        let merges: [Merge; 4] = [
            |store, fetched| merge_google_tokens(store, fetched).unwrap(),
            |store, fetched| merge_caldav_metadata(store, fetched).unwrap(),
            |store, _| {
                let listed = vec![OutlookCalendarInfo::new("new", "New", false)];
                merge_outlook_calendars(store, Some(listed), None).unwrap();
            },
            |store, _| set_outlook_calendar_access(store, &[("b".into(), false, true)]).unwrap(),
        ];
        for (index, merge) in merges.into_iter().enumerate() {
            let directory = tempdir().unwrap();
            let store = Store::open(&directory.path().join("db.sqlite")).unwrap();
            let caldav = CalDavAccount {
                id: "c".into(),
                url: String::new(),
                username: String::new(),
                display_name: String::new(),
                calendars: Vec::new(),
                user_addresses: Vec::new(),
                schedule_outbox: None,
            };
            let before = CalendarAccounts {
                caldav_accounts: vec![caldav.clone()],
                google_accounts: vec![GoogleAccount {
                    id: "g".into(),
                    email: "a@example.com".into(),
                    calendars: Vec::new(),
                    tokens: GoogleTokenSet::default(),
                }],
                outlook_calendars: vec![OutlookCalendarInfo::new("b", "Birthdays", false)],
                ..Default::default()
            };
            save_calendar_accounts(&store, &before).unwrap();
            let mut fetched = before.clone();
            fetched.google_accounts[0].tokens.access_token = "fresh".into();
            fetched.caldav_accounts[0].user_addresses = vec!["a@example.com".into()];
            std::thread::scope(|scope| {
                let (store, fetched) = (&store, &fetched);
                let mut other = None;
                update_calendar_accounts(store, |mut now| {
                    other = Some(scope.spawn(move || merge(store, fetched)));
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    now.ics_subscriptions.push(IcsSubscription {
                        id: "added".into(),
                        url: String::new(),
                        summary: String::new(),
                        selected: true,
                    });
                    Some(now)
                })
                .unwrap();
                other.unwrap().join().unwrap();
            });
            let after = load_calendar_accounts(&store);
            assert_eq!(after.ics_subscriptions.len(), 1, "merge {index}");
            let changed = [
                after.google_accounts[0].tokens.access_token == "fresh",
                !after.caldav_accounts[0].user_addresses.is_empty(),
                after.outlook_calendars[0].id == "new",
                after.outlook_calendars[0].no_access,
            ];
            assert!(changed[index], "merge {index} saved its own change");
        }
    }

    #[test]
    fn a_save_during_an_update_waits_for_it() {
        let directory = tempdir().unwrap();
        let store = Store::open(&directory.path().join("db.sqlite")).unwrap();
        save_calendar_accounts(&store, &CalendarAccounts::default()).unwrap();
        std::thread::scope(|scope| {
            let (started, start) = std::sync::mpsc::channel();
            let store = &store;
            let mut other = None;
            update_calendar_accounts(store, |mut now| {
                other = Some(scope.spawn(move || {
                    started.send(()).unwrap();
                    let accounts = CalendarAccounts {
                        outlook_selected: false,
                        ..Default::default()
                    };
                    save_calendar_accounts(store, &accounts).unwrap();
                }));
                start.recv().unwrap();
                std::thread::sleep(std::time::Duration::from_millis(50));
                assert!(!other.as_ref().unwrap().is_finished());
                now.outlook_selected = true;
                Some(now)
            })
            .unwrap();
            other.unwrap().join().unwrap();
        });
        assert!(!load_calendar_accounts(&store).outlook_selected);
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
        let mut fetched =
            load_with_credentials(&store, |_| Ok(None), |_, _| panic!("no token to save"));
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
