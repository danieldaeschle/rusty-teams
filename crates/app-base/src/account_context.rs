//! Active Teams context for one signed-in Microsoft account (ADR 0031).
//!
//! Guest org switching remains a work-context detail via [`crate::orgs`].

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const CONTEXT_FILE: &str = "account-context.json";
const WORK_CHROME_PROFILE: &str = "rusty-teams-chrome";
const WORK_FIREFOX_PROFILE: &str = "rusty-teams-firefox";
const PERSONAL_CHROME_PROFILE: &str = "rusty-teams-chrome-personal";
const PERSONAL_FIREFOX_PROFILE: &str = "rusty-teams-firefox-personal";
/// Windows has no managed Chromium profile: a WebView2 user data folder marks a Work install
/// from before the email-prompt cold start. Must match `WEBVIEW_FOLDER` in `crates/app`.
#[cfg(windows)]
const WORK_WEBVIEW_FOLDER: &str = "WebView2";
/// The WebView2 user data folder of the personal context on Windows, beside the work one.
pub const PERSONAL_WEBVIEW_FOLDER: &str = "WebView2-personal";

/// The on-disk traces that say "this machine ran the work path before the email prompt
/// existed". The WebView2 folder sits in the account's own data folder already.
#[cfg(windows)]
fn work_profile_markers(profile_root: &Path, _account: Option<&str>) -> Vec<PathBuf> {
    vec![profile_root.join(WORK_WEBVIEW_FOLDER)]
}

/// The managed Chromium and the Firefox profile both mark a Work install, with the suffix of a
/// named account (`--account`).
#[cfg(not(windows))]
fn work_profile_markers(profile_root: &Path, account: Option<&str>) -> Vec<PathBuf> {
    [WORK_CHROME_PROFILE, WORK_FIREFOX_PROFILE]
        .into_iter()
        .map(|name| profile_root.join(&*store::account::scoped_for(name, account)))
        .collect()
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
    /// Opaque home-account key from MSAL when known; empty until first successful sign-in.
    #[serde(default)]
    pub account_key: String,
}

impl AccountContext {
    pub fn path() -> Option<PathBuf> {
        crate::support::local_data_dir().map(|root| root.join(CONTEXT_FILE))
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
        std::fs::write(path, bytes)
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

/// Persist context after login claims are known (consumer tenant → Personal).
pub fn adopt_from_tenant_id(
    tenant_id: &str,
    account_key: impl Into<String>,
) -> Option<AccountContext> {
    let context = TeamsContext::from_tenant_id(tenant_id)?;
    let account = AccountContext {
        context,
        account_key: account_key.into(),
    };
    if let Some(path) = AccountContext::path() {
        let _ = account.save(&path);
    }
    Some(account)
}

/// Force the next cold start onto the personal path (consumer token refused on work).
pub fn adopt_personal(account_key: impl Into<String>) -> AccountContext {
    let account = AccountContext {
        context: TeamsContext::Personal,
        account_key: account_key.into(),
    };
    if let Some(path) = AccountContext::path() {
        let _ = account.save(&path);
    }
    account
}

/// Force the next cold start onto the work path (explicit "switch account" choice, or a
/// `GetUserRealm.srf` answer that is not a consumer domain).
pub fn adopt_work(account_key: impl Into<String>) -> AccountContext {
    let account = AccountContext {
        context: TeamsContext::Work,
        account_key: account_key.into(),
    };
    if let Some(path) = AccountContext::path() {
        let _ = account.save(&path);
    }
    account
}

/// Deletes the persisted context, so the next cold start asks for an email again
/// ("switch account", ADR 0031).
pub fn clear() {
    if let Some(path) = AccountContext::path() {
        let _ = std::fs::remove_file(path);
    }
}

/// Loads the persisted context if one is already on disk. Otherwise, if a Work browser profile
/// from before the email-prompt cold start (ADR 0031) is already on disk — Chromium on
/// Linux/macOS, the WebView2 user data folder on Windows — adopts Work for it silently, so
/// existing installs keep working without being asked for an email. `None` only when neither is
/// present, so the caller shows the email prompt.
pub fn load_or_detect_existing() -> Option<AccountContext> {
    let context_path = AccountContext::path()?;
    #[cfg(windows)]
    let profile_root = crate::support::local_data_dir();
    #[cfg(not(windows))]
    let profile_root = directories::BaseDirs::new().map(|dirs| dirs.data_dir().to_path_buf());
    load_or_detect_existing_in(
        &context_path,
        profile_root.as_deref(),
        store::account::current(),
    )
}

fn load_or_detect_existing_in(
    context_path: &Path,
    profile_root: Option<&Path>,
    account: Option<&str>,
) -> Option<AccountContext> {
    if context_path.is_file() {
        return Some(AccountContext::load(context_path));
    }
    let has_work_profile = profile_root
        .map(|root| {
            work_profile_markers(root, account)
                .iter()
                .any(|marker| marker.is_dir())
        })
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

    #[cfg(not(windows))]
    #[test]
    fn a_firefox_or_account_profile_also_counts_as_an_existing_work_install() {
        for (account, profile) in [
            (None, WORK_FIREFOX_PROFILE),
            (Some("work"), "rusty-teams-chrome-work"),
            (Some("work"), "rusty-teams-firefox-work"),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let context_path = temp.path().join(CONTEXT_FILE);
            let profile_root = temp.path().join("profiles");
            std::fs::create_dir_all(profile_root.join(profile)).unwrap();
            assert_eq!(
                load_or_detect_existing_in(&context_path, Some(&profile_root), account)
                    .map(|account| account.context),
                Some(TeamsContext::Work),
                "{profile}"
            );
        }
        // The default account's profile is not a named account's install.
        let temp = tempfile::tempdir().unwrap();
        let profile_root = temp.path().join("profiles");
        std::fs::create_dir_all(profile_root.join(WORK_CHROME_PROFILE)).unwrap();
        assert_eq!(
            load_or_detect_existing_in(
                &temp.path().join(CONTEXT_FILE),
                Some(&profile_root),
                Some("work")
            ),
            None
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
}
