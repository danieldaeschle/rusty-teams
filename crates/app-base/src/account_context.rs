//! Active Teams context for one signed-in Microsoft account (ADR 0031).
//!
//! Guest org switching remains a work-context detail via [`crate::orgs`].

use std::path::{Path, PathBuf};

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

    pub fn load(path: &Path) -> AccountContext {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(path, bytes)?;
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
    };
    if let Some(path) = AccountContext::path(account) {
        let _ = adopted.save(&path);
    }
    adopted
}

/// Force the next cold start onto the work path (explicit "switch account" choice, or a
/// `GetUserRealm.srf` answer that is not a consumer domain).
pub fn adopt_work(account: &Account, account_key: impl Into<String>) -> AccountContext {
    let adopted = AccountContext {
        context: TeamsContext::Work,
        account_key: account_key.into(),
    };
    if let Some(path) = AccountContext::path(account) {
        let _ = adopted.save(&path);
    }
    adopted
}

/// The work account was removed from this device for another work account (ADR 0031), and
/// `email` is the one typed at the cold-start prompt when the marker still knew it.
///
/// "Switch account" removed the context before the question, so a context that is there now
/// was chosen at a prompt since, perhaps a personal one after a start that could not read the
/// marker. That choice stays, and the email of the older question is dropped.
pub fn after_work_account_removed(account: &Account, email: Option<&str>) {
    if let (Some(email), Some(path)) = (email, AccountContext::path(account))
        && !adopt_work_unless_chosen_in(&path, email)
    {
        crate::diagnostics::record(
            "switch account: a context was chosen since the question, the typed email is dropped",
        );
    }
}

/// Saves `email` as the work context unless a context was saved since. False when it was.
fn adopt_work_unless_chosen_in(context_path: &Path, email: &str) -> bool {
    if context_path.is_file() {
        return false;
    }
    let adopted = AccountContext {
        context: TeamsContext::Work,
        account_key: email.to_owned(),
    };
    let _ = adopted.save(context_path);
    true
}

/// Part of removing the work account for another work account (ADR 0031). The empty work
/// profile would sign the Windows account in through OS single sign-on whatever is typed, so
/// the work sign-ins run without it until `Online` and Microsoft's page asks for the account
/// (ADR 0034). The work profile went with the old account, so these starts must not drop the
/// new sign-in's profile once more. An error fails the removal, so the next start tries again.
#[cfg(windows)]
pub fn first_sign_in_without_os_sso(account: &Account) -> std::io::Result<()> {
    let root = account
        .data_local_dir()
        .ok_or_else(|| std::io::Error::other("no data folder"))?;
    first_sign_in_without_os_sso_in(&root)
}

/// `first_sign_in_without_os_sso` in one write. This start holds it in memory first: an
/// unwritten marker must not let the Windows account sign in before the next start retries.
#[cfg(any(windows, test))]
fn first_sign_in_without_os_sso_in(root: &Path) -> std::io::Result<()> {
    *os_sso_off_this_start() = Some(root.to_path_buf());
    std::fs::create_dir_all(root)?;
    std::fs::write(root.join(OS_SSO_REFUSED_FILE), OS_SSO_PROFILE_DROPPED)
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

/// The data folder whose work account this start removed for another work email: its sign-in
/// runs without OS single sign-on, with the profile already gone, whatever the marker says.
fn os_sso_off_this_start() -> std::sync::MutexGuard<'static, Option<PathBuf>> {
    static ROOT: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
    ROOT.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn off_this_start(root: &Path) -> bool {
    os_sso_off_this_start().as_deref() == Some(root)
}

fn os_sso_refused_in(root: &Path) -> bool {
    off_this_start(root) || root.join(OS_SSO_REFUSED_FILE).exists()
}

fn os_sso_profile_dropped_in(root: &Path) -> bool {
    off_this_start(root)
        || std::fs::read_to_string(root.join(OS_SSO_REFUSED_FILE))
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
    let mut off = os_sso_off_this_start();
    if off.as_deref() == Some(root) {
        *off = None;
    }
    drop(off);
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

pub fn clear_os_sso_refused(account: &Account) {
    if let Some(root) = account.data_local_dir() {
        clear_os_sso_refused_in(&root);
    }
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
        crate::diagnostics::record(format!(
            "switch account: cannot create state directory: {error}"
        ));
        return;
    }
    if let Err(error) = std::fs::write(&marker, b"") {
        crate::diagnostics::record(format!("switch account: cannot mark profile skip: {error}"));
        return;
    }
    match std::fs::remove_file(context_path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            let _ = std::fs::remove_file(&marker);
            crate::diagnostics::record(format!("switch account: cannot clear context: {error}"));
            return;
        }
    }
    // A refusal marker from the account switched away from would keep OS single sign-on off
    // and the work profile as it is, and a work profile that still holds a personal account
    // would then follow it into the personal path again at every start (ADR 0034).
    if let Some(root) = context_path.parent() {
        clear_os_sso_refused_in(root);
    }
}

const META_EMAIL: &str = "me_email";

/// The work account that is signed in on this device, when the work email `typed` at the
/// cold-start prompt names another one. "Switch account" keeps the work profile and the work
/// caches, and that profile signs its own account in again whatever was typed (issue #567).
///
/// The account is known by the `me_email` of the home org's cache: a guest org's cache may hold
/// the guest user's name instead. `None` when no cache knows an email, as on a first start.
/// `None` too unless Microsoft answered that `typed` is a work email: a failed lookup must not
/// end in a question about signing an account out.
pub fn other_signed_in_work_account(
    account: &Account,
    realm: session::RealmKind,
    typed: &str,
) -> Option<String> {
    other_signed_in_work_account_in(&account.data_local_dir()?, realm, typed)
}

fn other_signed_in_work_account_in(
    data_dir: &Path,
    realm: session::RealmKind,
    typed: &str,
) -> Option<String> {
    if realm != session::RealmKind::Work {
        return None;
    }
    let path = data_dir.join(TeamsContext::Work.database_file());
    if !path.is_file() {
        return None;
    }
    let cached = match store::Store::open(&path).and_then(|store| store.meta(META_EMAIL)) {
        Ok(cached) => cached?,
        Err(error) => {
            // Nothing can be compared: the start goes on as before this question existed.
            crate::diagnostics::record(format!(
                "switch account: cannot read the work cache: {error}"
            ));
            return None;
        }
    };
    let (cached, typed) = (cached.trim(), typed.trim());
    (!cached.is_empty() && !typed.is_empty() && cached.to_lowercase() != typed.to_lowercase())
        .then(|| cached.to_owned())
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

fn load_or_assume_work_in(context_path: &Path) -> AccountContext {
    if context_path.is_file() {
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
    if context_path.is_file() {
        return Some(AccountContext::load(context_path));
    }
    if skip_profile_detection_marker(context_path).is_file() {
        return None;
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
    };
    let _ = account.save(context_path);
    Some(account)
}

#[cfg(test)]
mod tests {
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

    #[test]
    fn the_email_of_the_question_does_not_replace_a_context_chosen_since() {
        let temp = tempfile::tempdir().unwrap();
        let context_path = temp.path().join("state").join(CONTEXT_FILE);

        assert!(adopt_work_unless_chosen_in(
            &context_path,
            "bob@contoso.example"
        ));
        assert_eq!(
            AccountContext::load(&context_path).typed_email(),
            Some("bob@contoso.example")
        );

        let personal = AccountContext {
            context: TeamsContext::Personal,
            account_key: "carol@outlook.example".to_owned(),
        };
        personal.save(&context_path).unwrap();
        assert!(!adopt_work_unless_chosen_in(
            &context_path,
            "bob@contoso.example"
        ));
        assert_eq!(AccountContext::load(&context_path), personal);
    }

    #[test]
    fn a_context_chosen_before_the_yes_gives_way_to_the_email() {
        let temp = tempfile::tempdir().unwrap();
        let context_path = temp.path().join("state").join(CONTEXT_FILE);
        // Chosen at a prompt held by a retry, then a yes for another work email.
        let personal = AccountContext {
            context: TeamsContext::Personal,
            account_key: "carol@outlook.example".to_owned(),
        };
        personal.save(&context_path).unwrap();
        clear_and_skip_profile_detection_in(&context_path);
        assert!(adopt_work_unless_chosen_in(
            &context_path,
            "bob@contoso.example"
        ));
        assert_eq!(
            AccountContext::load(&context_path).typed_email(),
            Some("bob@contoso.example")
        );
    }

    #[test]
    fn the_first_sign_in_for_another_work_account_runs_without_os_sso() {
        let temp = tempfile::tempdir().unwrap();
        // The data folder may be gone with the old account.
        let root = temp.path().join("data");
        first_sign_in_without_os_sso_in(&root).unwrap();
        assert!(os_sso_refused_in(&root));
        assert!(
            os_sso_profile_dropped_in(&root),
            "the start keeps the profile the new sign-in fills"
        );
        clear_os_sso_refused_in(&root);
        assert!(!os_sso_refused_in(&root), "`Online` turns it on again");

        // One test: the start holds a single data folder in memory. A file where the data
        // folder should be leaves the marker unwritten, and this start still signs in without.
        let root = temp.path().join("not-a-folder");
        std::fs::write(&root, "").unwrap();
        assert!(first_sign_in_without_os_sso_in(&root).is_err());
        assert!(os_sso_refused_in(&root) && os_sso_profile_dropped_in(&root));
        assert!(
            !os_sso_refused_in(temp.path()),
            "another account is not touched"
        );
        clear_os_sso_refused_in(&root);
        assert!(!os_sso_refused_in(&root));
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
        };
        typed.save(&context_path).unwrap();
        AccountContext::forget_typed_email(&context_path).unwrap();
        assert_eq!(
            AccountContext::load(&context_path),
            AccountContext {
                context: TeamsContext::Personal,
                account_key: String::new(),
            }
        );
    }

    #[test]
    fn only_another_email_than_the_cached_one_names_another_work_account() {
        let temp = tempfile::tempdir().unwrap();
        let work = session::RealmKind::Work;
        let other = |typed: &str| other_signed_in_work_account_in(temp.path(), work, typed);

        // No cache yet: a first start.
        assert_eq!(other("bob@contoso.example"), None);
        assert!(!temp.path().join("cache.sqlite3").exists());

        let cache = temp.path().join(TeamsContext::Work.database_file());
        let store = store::Store::open(&cache).unwrap();
        // A cache that was never signed in.
        assert_eq!(other("bob@contoso.example"), None);
        store.set_meta(META_EMAIL, " ").unwrap();
        assert_eq!(other("bob@contoso.example"), None);

        store.set_meta(META_EMAIL, "Ada@Contoso.example").unwrap();
        assert_eq!(other(" ada@contoso.example "), None);
        assert_eq!(other(""), None);
        assert_eq!(
            other("bob@contoso.example").as_deref(),
            Some("Ada@Contoso.example")
        );
        // Only Microsoft's answer "work" counts: a failed lookup answers "unknown".
        for realm in [session::RealmKind::Unknown, session::RealmKind::Personal] {
            assert_eq!(
                other_signed_in_work_account_in(temp.path(), realm, "bob@contoso.example"),
                None
            );
        }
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
        assert!(mark_os_sso_refused_in(state));

        clear_and_skip_profile_detection_in(&context_path);
        assert!(skip_marker.is_file());
        assert!(
            !os_sso_refused_in(state),
            "the old account's refusal does not hold for the next one"
        );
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
        };
        account.save(&context_path).unwrap();
        assert!(!skip_marker.is_file());
        assert_eq!(
            load_or_detect_existing_in(&context_path, Some(&profile_root), None),
            Some(account)
        );
    }
}
