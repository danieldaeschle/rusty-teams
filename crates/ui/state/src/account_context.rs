//! Active Teams context for one signed-in Microsoft account (ADR 0031).
//!
//! Guest org switching remains a work-context detail via [`app_base::orgs`].

use std::path::{Path, PathBuf};

use app_base::orgs::{ORGS_FILE, Orgs};
use serde::{Deserialize, Serialize};
use store::account::Account;

pub const CONTEXT_FILE: &str = "account-context.json";
/// One-shot flag written by «switch account». Without it the Work browser profile from the
/// previous sign-in is detected on the next cold start and the email prompt never appears.
const SKIP_PROFILE_DETECTION_FILE: &str = "switch-account-skip-profile-detection";
const WORK_CHROME_PROFILE: &str = "rusty-teams-chrome";
const WORK_FIREFOX_PROFILE: &str = "rusty-teams-firefox";
const PERSONAL_CHROME_PROFILE: &str = "rusty-teams-chrome-personal";
const PERSONAL_FIREFOX_PROFILE: &str = "rusty-teams-firefox-personal";
/// Windows has no managed Chromium profile: a WebView2 user data folder marks a Work install
/// from before the email-prompt cold start. Must match `WEBVIEW_FOLDER` in `crates/app`.
#[cfg(windows)]
const WORK_WEBVIEW_FOLDER: &str = "WebView2";

/// The on-disk traces that say "this machine ran the work path before the email prompt".
/// Linux and macOS keep one managed profile per browser engine, and a Firefox-only install
/// (`rusty-teams-firefox`) is as much an existing work install as a Chromium one. The names
/// carry the `--account` scope like the profiles the browser opens, so one account never
/// detects another's install (and the default account keeps the unscoped names).
#[cfg(windows)]
fn work_profile_markers(profile_root: &Path, _account: Option<&str>) -> Vec<PathBuf> {
    vec![profile_root.join(WORK_WEBVIEW_FOLDER)]
}

#[cfg(not(windows))]
fn work_profile_markers(profile_root: &Path, account: Option<&str>) -> Vec<PathBuf> {
    vec![
        profile_root.join(&*store::account::scoped_for(WORK_CHROME_PROFILE, account)),
        profile_root.join(&*store::account::scoped_for(WORK_FIREFOX_PROFILE, account)),
    ]
}

/// `--account personal` has the profile names of the default account's personal context (ADR 0030),
/// and `--account personal-x` those of account `x`: that work profile is not theirs alone to remove.
pub fn work_profile_is_shared(account: Option<&str>) -> bool {
    cfg!(not(windows))
        && account.is_some_and(|name| name == "personal" || name.starts_with("personal-"))
}

fn has_work_profile(profile_root: &Path, account: Option<&str>) -> bool {
    work_profile_markers(profile_root, account)
        .iter()
        .any(|marker| marker.is_dir())
}

fn skip_profile_detection_marker(context_path: &Path) -> PathBuf {
    context_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(SKIP_PROFILE_DETECTION_FILE)
}

/// Product path the window is running: work Teams or personal Teams Free.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TeamsContext {
    #[default]
    Work,
    Personal,
}

impl TeamsContext {
    pub fn chrome_profile_name(self) -> &'static str {
        match self {
            TeamsContext::Work => WORK_CHROME_PROFILE,
            TeamsContext::Personal => PERSONAL_CHROME_PROFILE,
        }
    }

    pub fn firefox_profile_name(self) -> &'static str {
        match self {
            TeamsContext::Work => WORK_FIREFOX_PROFILE,
            TeamsContext::Personal => PERSONAL_FIREFOX_PROFILE,
        }
    }

    pub fn database_file(self) -> &'static str {
        match self {
            TeamsContext::Work => "cache.sqlite3",
            TeamsContext::Personal => "cache-personal.sqlite3",
        }
    }

    pub fn image_directory(self) -> &'static str {
        match self {
            TeamsContext::Work => "images",
            TeamsContext::Personal => "images-personal",
        }
    }

    /// `None` for an empty tenant id: the claims are not known yet.
    pub fn from_tenant_id(tenant_id: &str) -> Option<TeamsContext> {
        if tenant_id.eq_ignore_ascii_case(session::CONSUMER_TENANT_ID) {
            Some(TeamsContext::Personal)
        } else if !tenant_id.is_empty() {
            Some(TeamsContext::Work)
        } else {
            None
        }
    }
}

/// Persisted choice for the next cold start. Multi-account is out of scope; only one slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AccountContext {
    pub context: TeamsContext,
    /// The email typed at the cold-start prompt. Empty when the context was adopted without one,
    /// and again once a work sign-in in the app's own browser (Linux, macOS) has finished.
    #[serde(default)]
    pub account_key: String,
    /// The consumer account name the work window signed in with when it handed off to the
    /// personal path. The personal startup checks it against the profile before syncing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personal_account: Option<String>,
}

impl AccountContext {
    /// The email typed at the cold-start prompt. `None` for a key that is no email.
    pub fn typed_email(&self) -> Option<&str> {
        let key = self.account_key.trim();
        key.contains('@').then_some(key)
    }

    /// Empties a typed email in the file at `path` and keeps the rest of the context. Once a
    /// sign-in has finished that email names nobody: the sign-in may have ended in another account.
    pub fn forget_typed_email(path: &Path) -> std::io::Result<()> {
        let mut account_context = AccountContext::load(path);
        if account_context.typed_email().is_none() {
            return Ok(());
        }
        account_context.account_key.clear();
        account_context.save(path)
    }

    pub fn path(account: &Account) -> Option<PathBuf> {
        account.data_local_dir().map(|root| root.join(CONTEXT_FILE))
    }

    /// The cache of this account, by the choice saved for it. Writes nothing: the app may run.
    pub fn saved_database(account: &Account) -> Option<PathBuf> {
        Some(saved_database_in(&account.data_local_dir()?))
    }

    /// `None` when no choice is saved, also not in the files of an interrupted save.
    pub fn load_saved(path: &Path) -> Option<AccountContext> {
        recover_interrupted_save(path);
        path.is_file().then(|| AccountContext::load(path))
    }

    pub fn load(path: &Path) -> AccountContext {
        recover_interrupted_save(path);
        if let Some(context) = read_context(path) {
            return context;
        }
        // Switch account asked for the email prompt. A leftover staging file must not
        // bring the previous choice back.
        if skip_profile_detection_marker(path).is_file() {
            return AccountContext::default();
        }
        read_context(&path.with_extension("json.tmp"))
            .or_else(|| read_context(&path.with_extension("json.bak")))
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        // Write beside the live file and rename, so an interrupted handoff cannot leave a
        // truncated context that the next start would read as default Work.
        if path.exists() && !path.is_file() {
            return Err(std::io::Error::other("account context path is not a file"));
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, bytes)?;
        if std::fs::rename(&tmp, path).is_err() {
            // Windows cannot rename over an existing file. Move the live file aside first so a
            // failed replace can put it back instead of leaving no context at all.
            let backup = path.with_extension("json.bak");
            if path.is_file() {
                std::fs::rename(path, &backup)?;
            }
            match std::fs::rename(&tmp, path) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&backup);
                }
                Err(error) => {
                    let _ = std::fs::rename(&backup, path);
                    return Err(error);
                }
            }
        }
        // A pending switch-account flag has served its purpose once a context is persisted.
        let _ = std::fs::remove_file(skip_profile_detection_marker(path));
        Ok(())
    }

    pub fn chrome_profile_name(&self) -> &'static str {
        self.context.chrome_profile_name()
    }

    pub fn firefox_profile_name(&self) -> &'static str {
        self.context.firefox_profile_name()
    }

    pub fn database_file_name(&self) -> String {
        self.context.database_file().to_owned()
    }
}

/// Force the next cold start onto the personal path (consumer token refused on work).
pub fn adopt_personal(account: &Account, account_key: impl Into<String>) -> AccountContext {
    let adopted = AccountContext {
        context: TeamsContext::Personal,
        account_key: account_key.into(),
        personal_account: None,
    };
    if let Some(path) = AccountContext::path(account) {
        let _ = adopted.save(&path);
    }
    adopted
}

/// Persist the personal path and propagate a failed write, so an automatic switch does not
/// relaunch into the unchanged work context when the state folder is unwritable.
///
/// `signed_in` names the account that the personal profile was last signed in with, so that the
/// start checks it. Without it the profile may sign in any account: the typed email can be
/// another alias than the name the page reports.
pub fn try_adopt_personal(
    account: &Account,
    account_key: impl Into<String>,
    signed_in: Option<String>,
) -> std::io::Result<AccountContext> {
    save_adopted(
        AccountContext::path(account).as_deref(),
        AccountContext {
            context: TeamsContext::Personal,
            account_key: account_key.into(),
            personal_account: signed_in,
        },
    )
}

/// Persist the personal path with the consumer account name the work window just signed in
/// with. Automatic handoffs always carry the account they expect the personal profile to use.
pub fn try_adopt_personal_handoff(
    account: &Account,
    personal_account: String,
) -> std::io::Result<AccountContext> {
    save_adopted(
        AccountContext::path(account).as_deref(),
        AccountContext {
            context: TeamsContext::Personal,
            account_key: String::new(),
            personal_account: Some(personal_account),
        },
    )
}

/// Force the next cold start onto the work path (explicit "switch account" choice, or a
/// typed email that does not start on the personal path). Reports a failed write.
pub fn try_adopt_work(
    account: &Account,
    account_key: impl Into<String>,
) -> std::io::Result<AccountContext> {
    save_adopted(
        AccountContext::path(account).as_deref(),
        AccountContext {
            context: TeamsContext::Work,
            account_key: account_key.into(),
            personal_account: None,
        },
    )
}

fn save_adopted(
    context_path: Option<&Path>,
    adopted: AccountContext,
) -> std::io::Result<AccountContext> {
    if let Some(path) = context_path {
        adopted.save(path)?;
    }
    Ok(adopted)
}

/// Deletes the persisted context, so the next cold start asks for an email again
/// ("switch account", ADR 0031).
pub fn clear(account: &Account) {
    if let Some(path) = AccountContext::path(account) {
        let _ = std::fs::remove_file(path);
    }
    clear_os_sso_refused(account);
}

/// Left in the data folder when the work WebView2 sign-in was refused a consumer token
/// (`AADSTS9002332`): the next start turns OS single sign-on off and drops the work profile, so
/// Microsoft's account picker shows instead of silently signing in the Windows account again.
pub const OS_SSO_REFUSED_FILE: &str = "os-sso-refused";
/// Content of the marker once the stale work profile was dropped: OS SSO stays off, but the
/// profile is not removed again on the next start.
const OS_SSO_PROFILE_DROPPED: &str = "profile dropped";

fn os_sso_refused_in(root: &Path) -> bool {
    root.join(OS_SSO_REFUSED_FILE).exists()
}

fn os_sso_profile_dropped_in(root: &Path) -> bool {
    std::fs::read_to_string(root.join(OS_SSO_REFUSED_FILE))
        .map(|text| text.trim() == OS_SSO_PROFILE_DROPPED)
        .unwrap_or(false)
}

fn mark_os_sso_refused_in(root: &Path) -> bool {
    let _ = std::fs::create_dir_all(root);
    std::fs::write(root.join(OS_SSO_REFUSED_FILE), []).is_ok()
}

fn mark_os_sso_profile_dropped_in(root: &Path) {
    let _ = std::fs::write(root.join(OS_SSO_REFUSED_FILE), OS_SSO_PROFILE_DROPPED);
}

fn clear_os_sso_refused_in(root: &Path) {
    let _ = std::fs::remove_file(root.join(OS_SSO_REFUSED_FILE));
}

pub fn os_sso_refused(account: &Account) -> bool {
    account
        .data_local_dir()
        .is_some_and(|root| os_sso_refused_in(&root))
}

/// The stale work profile was already dropped for this marker.
pub fn os_sso_profile_dropped(account: &Account) -> bool {
    account
        .data_local_dir()
        .is_some_and(|root| os_sso_profile_dropped_in(&root))
}

/// Returns false when the marker cannot be written: the caller must not retry forever.
pub fn mark_os_sso_refused(account: &Account) -> bool {
    account
        .data_local_dir()
        .is_some_and(|root| mark_os_sso_refused_in(&root))
}

pub fn mark_os_sso_profile_dropped(account: &Account) {
    if let Some(root) = account.data_local_dir() {
        mark_os_sso_profile_dropped_in(&root);
    }
}

/// Part of removing the work account for another email (ADR 0031): OS single sign-on would
/// fill the empty work profile with the Windows account, whatever was typed. The profile is gone
/// already, so the start after this one must not drop the new sign-in.
#[cfg(windows)]
pub fn turn_os_sso_off_until_online(account: &Account) -> std::io::Result<()> {
    let root = account
        .data_local_dir()
        .ok_or_else(|| std::io::Error::other("no data folder"))?;
    std::fs::write(root.join(OS_SSO_REFUSED_FILE), OS_SSO_PROFILE_DROPPED)
}

pub fn clear_os_sso_refused(account: &Account) {
    if let Some(root) = account.data_local_dir() {
        clear_os_sso_refused_in(&root);
    }
}

/// The user does not want the Windows account to sign in by itself. Unlike [`OS_SSO_REFUSED_FILE`]
/// it stays until the user changes it. A file, because the browser starts before the store opens.
const OS_SSO_OFF_FILE: &str = "os-sso-off";

fn os_sso_wanted_in(root: &Path) -> bool {
    !root.join(OS_SSO_OFF_FILE).exists()
}

fn set_os_sso_wanted_in(root: &Path, wanted: bool) -> std::io::Result<()> {
    let file = root.join(OS_SSO_OFF_FILE);
    if !wanted {
        std::fs::create_dir_all(root)?;
        return std::fs::write(file, []);
    }
    match std::fs::remove_file(file) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Whether the account of Windows may sign in by itself, as the user set it.
pub fn os_sso_wanted(account: &Account) -> bool {
    account
        .data_local_dir()
        .is_none_or(|root| os_sso_wanted_in(&root))
}

pub fn set_os_sso_wanted(account: &Account, wanted: bool) -> std::io::Result<()> {
    let root = account
        .data_local_dir()
        .ok_or_else(|| std::io::Error::other("no data folder"))?;
    set_os_sso_wanted_in(&root, wanted)
}

/// Clears the context and suppresses profile detection until a new context is saved. The flag
/// is written before the context is removed, so a failed write cannot leave the old
/// auto-adoption path active.
pub fn clear_and_skip_profile_detection(account: &Account) {
    if let Some(path) = AccountContext::path(account) {
        clear_and_skip_profile_detection_in(&path);
    }
}

fn clear_and_skip_profile_detection_in(context_path: &Path) {
    let marker = skip_profile_detection_marker(context_path);
    if let Some(parent) = marker.parent()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        app_base::diagnostics::record(format!(
            "switch account: cannot create state directory: {error}"
        ));
        return;
    }
    if let Err(error) = std::fs::write(&marker, b"") {
        app_base::diagnostics::record(format!("switch account: cannot mark profile skip: {error}"));
        return;
    }
    match std::fs::remove_file(context_path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            let _ = std::fs::remove_file(&marker);
            app_base::diagnostics::record(format!("switch account: cannot clear context: {error}"));
            return;
        }
    }
    // An interrupted replace leaves these beside the live file. Startup would otherwise
    // promote one of them and ignore the switch marker.
    let _ = std::fs::remove_file(context_path.with_extension("json.tmp"));
    let _ = std::fs::remove_file(context_path.with_extension("json.bak"));
    // A refusal still on record belongs to a work sign-in that never went through. Its profile
    // goes once more, or the account it holds would be refused again after every switch.
    if let Some(root) = context_path.parent()
        && os_sso_refused_in(root)
    {
        mark_os_sso_refused_in(root);
    }
}

/// Loads the persisted context if one is already on disk. Otherwise, if a Work browser profile
/// from before the email-prompt cold start (ADR 0031) is already on disk — the managed Chromium
/// or Firefox profile on Linux/macOS, the WebView2 user data folder on Windows — adopts Work
/// for it silently, so
/// existing installs keep working without being asked for an email. `None` only when neither is
/// present, so the caller shows the email prompt.
pub fn load_or_detect_existing(account: &Account) -> Option<AccountContext> {
    let context_path = AccountContext::path(account)?;
    #[cfg(windows)]
    let profile_root = account.data_local_dir();
    #[cfg(not(windows))]
    let profile_root = directories::BaseDirs::new().map(|dirs| dirs.data_dir().to_path_buf());
    load_or_detect_existing_in(&context_path, profile_root.as_deref(), account.name())
}

/// Cold start when the app does not open its own browser (`--endpoint`, ADR 0031).
///
/// There is no managed profile to migrate from, so a missing `account-context.json` assumes the
/// work path instead of asking for an email that an upgrade cannot answer. A persisted choice
/// still wins, and nothing is written.
pub fn load_or_assume_work_for_external_endpoint(account: &Account) -> AccountContext {
    match AccountContext::path(account) {
        Some(path) => load_or_assume_work_in(&path),
        None => AccountContext::default(),
    }
}

fn read_context(path: &Path) -> Option<AccountContext> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn recover_interrupted_save(path: &Path) {
    if path.is_file() || skip_profile_detection_marker(path).is_file() {
        return;
    }
    // A Windows replace moves the live file aside before the new one lands. If that stops
    // halfway, the next start would otherwise read a missing file as the default Work context.
    for candidate in [
        path.with_extension("json.tmp"),
        path.with_extension("json.bak"),
    ] {
        if read_context(&candidate).is_none() {
            continue;
        }
        let _ = std::fs::rename(&candidate, path);
        return;
    }
}

fn load_or_assume_work_in(context_path: &Path) -> AccountContext {
    if context_path.is_file()
        || context_path.with_extension("json.tmp").is_file()
        || context_path.with_extension("json.bak").is_file()
    {
        AccountContext::load(context_path)
    } else {
        AccountContext::default()
    }
}

fn load_or_detect_existing_in(
    context_path: &Path,
    profile_root: Option<&Path>,
    account: Option<&str>,
) -> Option<AccountContext> {
    if skip_profile_detection_marker(context_path).is_file() {
        return None;
    }
    if context_path.is_file()
        || context_path.with_extension("json.tmp").is_file()
        || context_path.with_extension("json.bak").is_file()
    {
        return Some(AccountContext::load(context_path));
    }
    let has_work_profile = profile_root
        .map(|root| has_work_profile(root, account))
        .unwrap_or(false);
    if !has_work_profile {
        return None;
    }
    let account = AccountContext {
        context: TeamsContext::Work,
        account_key: String::new(),
        personal_account: None,
    };
    let _ = account.save(context_path);
    Some(account)
}

fn saved_database_in(folder: &Path) -> PathBuf {
    let context = read_context(&folder.join(CONTEXT_FILE)).unwrap_or_default();
    folder.join(match context.context {
        TeamsContext::Personal => context.database_file_name(),
        TeamsContext::Work => Orgs::load(&folder.join(ORGS_FILE)).primary_database_file(),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_saved_choice_names_the_cache_of_an_account() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let work = AccountContext::default();
        assert_eq!(
            saved_database_in(root),
            root.join(work.database_file_name())
        );
        assert_eq!(std::fs::read_dir(root).unwrap().count(), 0, "only reads");

        let mut orgs = Orgs {
            primary_guest: Some("aaaa-01".into()),
            ..Default::default()
        };
        orgs.enter_guest("aaaa-01");
        orgs.save(&root.join(ORGS_FILE)).unwrap();
        assert_eq!(saved_database_in(root), root.join("cache-aaaa-01.sqlite3"));

        let personal = AccountContext {
            context: TeamsContext::Personal,
            ..Default::default()
        };
        personal.save(&root.join(CONTEXT_FILE)).unwrap();
        let database = saved_database_in(root);
        assert_eq!(database, root.join(personal.database_file_name()));
        assert_ne!(database, root.join(work.database_file_name()));
    }

    #[test]
    fn the_choice_against_the_windows_account_outlives_a_sign_in() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("data");
        assert!(os_sso_wanted_in(&root), "on until the user says otherwise");
        set_os_sso_wanted_in(&root, true).unwrap();
        set_os_sso_wanted_in(&root, false).unwrap();
        assert!(!os_sso_wanted_in(&root));

        clear_os_sso_refused_in(&root);
        assert!(!os_sso_wanted_in(&root), "a sign-in that works keeps it");
        set_os_sso_wanted_in(&root, true).unwrap();
        assert!(os_sso_wanted_in(&root));
    }

    #[test]
    fn the_os_sso_refusal_marker_round_trips_and_remembers_the_dropped_profile() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        assert!(!os_sso_refused_in(root));
        assert!(mark_os_sso_refused_in(root));
        assert!(os_sso_refused_in(root));
        assert!(!os_sso_profile_dropped_in(root));
        mark_os_sso_profile_dropped_in(root);
        assert!(os_sso_refused_in(root));
        assert!(os_sso_profile_dropped_in(root));
        clear_os_sso_refused_in(root);
        assert!(!os_sso_refused_in(root));
        assert!(!os_sso_profile_dropped_in(root));
    }

    #[cfg(not(windows))]
    #[test]
    fn a_firefox_only_install_is_an_existing_work_profile_too() {
        let temp = tempfile::tempdir().unwrap();
        let context_path = temp.path().join("state").join(CONTEXT_FILE);
        let profile_root = temp.path().join("profiles");
        std::fs::create_dir_all(profile_root.join(WORK_FIREFOX_PROFILE)).unwrap();

        let detected = load_or_detect_existing_in(&context_path, Some(&profile_root), None);
        assert_eq!(
            detected,
            Some(AccountContext {
                context: TeamsContext::Work,
                account_key: String::new(),
                personal_account: None,
            })
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn another_accounts_work_profile_is_detected_as_its_own_install() {
        let temp = tempfile::tempdir().unwrap();
        let context_path = temp.path().join("state").join(CONTEXT_FILE);
        let profile_root = temp.path().join("profiles");
        std::fs::create_dir_all(profile_root.join("rusty-teams-chrome-work")).unwrap();

        let detected = load_or_detect_existing_in(&context_path, Some(&profile_root), Some("work"));
        assert_eq!(
            detected.map(|account| account.context),
            Some(TeamsContext::Work)
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn an_account_named_like_a_personal_context_shares_its_work_profile() {
        use store::account::scoped_for;
        for (named, other) in [("personal", None), ("personal-x", Some("x"))] {
            assert_eq!(
                scoped_for(WORK_CHROME_PROFILE, Some(named)),
                scoped_for(PERSONAL_CHROME_PROFILE, other)
            );
            assert!(work_profile_is_shared(Some(named)));
        }
        assert!(!work_profile_is_shared(Some("personality")));
        assert!(!work_profile_is_shared(Some("x")));
        assert!(!work_profile_is_shared(None));
    }

    #[cfg(not(windows))]
    #[test]
    fn the_default_work_profile_does_not_mark_another_account_as_work() {
        let temp = tempfile::tempdir().unwrap();
        let context_path = temp.path().join("state").join(CONTEXT_FILE);
        let profile_root = temp.path().join("profiles");
        std::fs::create_dir_all(profile_root.join(WORK_CHROME_PROFILE)).unwrap();

        assert_eq!(
            load_or_detect_existing_in(&context_path, Some(&profile_root), Some("work")),
            None
        );
        assert!(!context_path.exists());
    }

    #[test]
    fn only_a_typed_email_is_read_back_from_the_account_key() {
        let keyed = |account_key: &str| AccountContext {
            context: TeamsContext::Work,
            account_key: account_key.to_owned(),
            personal_account: None,
        };
        assert_eq!(
            keyed(" ada@contoso.example ").typed_email(),
            Some("ada@contoso.example")
        );
        assert_eq!(keyed("").typed_email(), None);
        assert_eq!(keyed("abc").typed_email(), None);
    }

    #[test]
    fn a_finished_sign_in_forgets_the_typed_email_and_keeps_the_context() {
        let temp = tempfile::tempdir().unwrap();
        let context_path = temp.path().join(CONTEXT_FILE);

        AccountContext::forget_typed_email(&context_path).unwrap();
        assert!(!context_path.exists());

        let typed = AccountContext {
            context: TeamsContext::Personal,
            account_key: "ada@contoso.example".to_owned(),
            personal_account: None,
        };
        typed.save(&context_path).unwrap();
        AccountContext::forget_typed_email(&context_path).unwrap();
        assert_eq!(
            AccountContext::load(&context_path),
            AccountContext {
                context: TeamsContext::Personal,
                account_key: String::new(),
                personal_account: None,
            }
        );
    }

    #[test]
    fn an_external_endpoint_without_a_context_assumes_work_and_writes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let context_path = temp.path().join("state").join(CONTEXT_FILE);

        let account = load_or_assume_work_in(&context_path);
        assert_eq!(account.context, TeamsContext::Work);
        assert!(!context_path.exists());
    }

    #[test]
    fn an_external_endpoint_keeps_the_persisted_choice() {
        let temp = tempfile::tempdir().unwrap();
        let context_path = temp.path().join(CONTEXT_FILE);
        let account = AccountContext {
            context: TeamsContext::Personal,
            account_key: "abc".to_owned(),
            personal_account: None,
        };
        account.save(&context_path).unwrap();

        assert_eq!(load_or_assume_work_in(&context_path), account);
    }

    use super::*;

    #[test]
    fn personal_and_work_keep_separate_paths() {
        assert_ne!(
            TeamsContext::Work.chrome_profile_name(),
            TeamsContext::Personal.chrome_profile_name()
        );
        assert_ne!(
            TeamsContext::Work.database_file(),
            TeamsContext::Personal.database_file()
        );
        assert_ne!(
            TeamsContext::Work.image_directory(),
            TeamsContext::Personal.image_directory()
        );
    }

    #[test]
    fn consumer_tenant_maps_to_personal() {
        assert_eq!(
            TeamsContext::from_tenant_id(session::CONSUMER_TENANT_ID),
            Some(TeamsContext::Personal)
        );
        assert_eq!(
            TeamsContext::from_tenant_id("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"),
            Some(TeamsContext::Work)
        );
        assert_eq!(TeamsContext::from_tenant_id(""), None);
    }

    #[test]
    fn load_or_detect_existing_is_none_without_a_file_or_a_work_profile() {
        let temp = tempfile::tempdir().unwrap();
        let context_path = temp.path().join("state").join(CONTEXT_FILE);
        let profile_root = temp.path().join("profiles");
        assert_eq!(
            load_or_detect_existing_in(&context_path, Some(&profile_root), None),
            None
        );
    }

    #[test]
    fn load_or_detect_existing_loads_a_persisted_file_without_touching_the_profile_check() {
        let temp = tempfile::tempdir().unwrap();
        let context_path = temp.path().join(CONTEXT_FILE);
        let account = AccountContext {
            context: TeamsContext::Personal,
            account_key: "abc".to_owned(),
            personal_account: None,
        };
        account.save(&context_path).unwrap();
        assert_eq!(
            load_or_detect_existing_in(&context_path, None, None),
            Some(account)
        );
    }

    #[test]
    fn load_or_detect_existing_adopts_work_for_an_already_installed_browser_profile() {
        let temp = tempfile::tempdir().unwrap();
        let context_path = temp.path().join("state").join(CONTEXT_FILE);
        let profile_root = temp.path().join("profiles");
        std::fs::create_dir_all(&work_profile_markers(&profile_root, None)[0]).unwrap();

        let detected = load_or_detect_existing_in(&context_path, Some(&profile_root), None);
        assert_eq!(
            detected,
            Some(AccountContext {
                context: TeamsContext::Work,
                account_key: String::new(),
                personal_account: None,
            })
        );
        // Migrating an existing browser profile also persists the choice for next time.
        assert_eq!(
            AccountContext::load(&context_path).context,
            TeamsContext::Work
        );
    }

    #[test]
    fn switch_account_skips_profile_detection_until_a_context_is_saved() {
        let temp = tempfile::tempdir().unwrap();
        let context_path = temp.path().join("state").join(CONTEXT_FILE);
        let profile_root = temp.path().join("profiles");
        std::fs::create_dir_all(&work_profile_markers(&profile_root, None)[0]).unwrap();
        let skip_marker = skip_profile_detection_marker(&context_path);
        let state = context_path.parent().unwrap();

        clear_and_skip_profile_detection_in(&context_path);
        assert!(skip_marker.is_file());
        assert!(!os_sso_refused_in(state));
        mark_os_sso_profile_dropped_in(state);
        clear_and_skip_profile_detection_in(&context_path);
        assert!(os_sso_refused_in(state) && !os_sso_profile_dropped_in(state));
        assert_eq!(
            load_or_detect_existing_in(&context_path, Some(&profile_root), None),
            None
        );
        assert!(
            skip_marker.is_file(),
            "quitting at the prompt must keep the flag"
        );

        let account = AccountContext {
            context: TeamsContext::Work,
            account_key: "signed-in@example.invalid".to_owned(),
            personal_account: None,
        };
        account.save(&context_path).unwrap();
        assert!(!skip_marker.is_file());
        assert_eq!(
            load_or_detect_existing_in(&context_path, Some(&profile_root), None),
            Some(account)
        );
    }

    #[test]
    fn a_failed_adoption_reports_the_error_and_keeps_the_old_context() {
        let temp = tempfile::tempdir().unwrap();
        let context_path = temp.path().join("state").join(CONTEXT_FILE);
        let previous = AccountContext {
            context: TeamsContext::Work,
            account_key: "ada@contoso.example".to_owned(),
            personal_account: None,
        };
        previous.save(&context_path).unwrap();
        // A directory where the file should go makes the write fail without changing the old file.
        let failing = temp.path().join("blocked").join(CONTEXT_FILE);
        std::fs::create_dir_all(&failing).unwrap();

        let error = save_adopted(
            Some(&failing),
            AccountContext {
                context: TeamsContext::Personal,
                account_key: String::new(),
                personal_account: Some("ada@contoso.example".to_owned()),
            },
        )
        .unwrap_err();
        assert_ne!(error.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(AccountContext::load(&context_path), previous);

        let saved = save_adopted(
            Some(&context_path),
            AccountContext {
                context: TeamsContext::Personal,
                account_key: String::new(),
                personal_account: Some("ada@contoso.example".to_owned()),
            },
        )
        .unwrap();
        assert_eq!(AccountContext::load(&context_path), saved);
        assert_eq!(
            saved.personal_account.as_deref(),
            Some("ada@contoso.example")
        );
    }

    #[test]
    fn switch_account_does_not_revive_an_interrupted_replace() {
        let temp = tempfile::tempdir().unwrap();
        let context_path = temp.path().join("state").join(CONTEXT_FILE);
        let previous = AccountContext {
            context: TeamsContext::Personal,
            account_key: String::new(),
            personal_account: Some("ada@example.test".to_owned()),
        };
        previous.save(&context_path).unwrap();
        std::fs::rename(&context_path, context_path.with_extension("json.bak")).unwrap();

        clear_and_skip_profile_detection_in(&context_path);

        assert!(!context_path.with_extension("json.bak").is_file());
        assert_eq!(load_or_detect_existing_in(&context_path, None, None), None);
        assert_eq!(
            AccountContext::load(&context_path),
            AccountContext::default()
        );
    }

    #[test]
    fn an_interrupted_replace_keeps_the_saved_context() {
        let temp = tempfile::tempdir().unwrap();
        let context_path = temp.path().join(CONTEXT_FILE);
        let previous = AccountContext {
            context: TeamsContext::Personal,
            account_key: String::new(),
            personal_account: Some("ada@example.test".to_owned()),
        };
        previous.save(&context_path).unwrap();
        std::fs::rename(&context_path, context_path.with_extension("json.bak")).unwrap();

        assert_eq!(AccountContext::load(&context_path), previous);
        assert!(context_path.is_file());
        assert_eq!(
            load_or_detect_existing_in(&context_path, None, None),
            Some(previous)
        );
    }
}
