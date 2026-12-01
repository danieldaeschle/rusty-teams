//! Sign out from the account menu, as in Teams.
//!
//! The session lives in the sign-in browser profile (ADR 0003), and the account's chats, drafts
//! and local settings live in the cache databases. Neither can be removed while this process
//! holds them, so signing out leaves a marker file and restarts. The next start removes the
//! profile and the account's files before it opens anything, then shows the sign-in as on a
//! first start. During a call the app hangs up first, like quitting does.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use app_base::ui_locale::{tr, tr_with};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::*;

use crate::app_state::AppState;

/// Left in the data folder by a sign-out; the next start removes the account and then this file.
const MARKER_FILE: &str = "sign-out-pending";
/// Account files and folders in the data folder, besides the cache databases.
const ACCOUNT_ENTRIES: [&str; 3] = [app_base::orgs::ORGS_FILE, "images", "banners"];
/// Every org's cache: `cache.sqlite3`, `cache-<tenant id>.sqlite3` and their `-wal`/`-shm`.
const CACHE_PREFIX: &str = "cache";
const CACHE_EXTENSION: &str = ".sqlite3";
/// How long a sign-out waits for the call to end before it restarts anyway.
const HANG_UP_WAIT: Duration = Duration::from_secs(3);
const HANG_UP_POLL: Duration = Duration::from_millis(100);
/// Files of the previous process may stay locked a moment after it exits (WebView2 on Windows).
const REMOVE_WAIT: Duration = Duration::from_secs(10);
const REMOVE_POLL: Duration = Duration::from_millis(250);
#[cfg(any(target_os = "linux", target_os = "macos"))]
const BROWSER_STOP_WAIT: Duration = Duration::from_secs(8);

/// Asks before signing out; the dialog says what goes away and that a call ends.
pub fn confirm(state: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let state = state.clone();
    let in_call = state.read(cx).in_call();
    let app = [("app", app_base::APP_NAME)];
    let mut description = tr_with("sign_out.body", &app);
    if in_call {
        description = format!("{description}\n\n{}", tr("sign_out.in_call"));
    }
    window.open_alert_dialog(cx, move |alert, _, _| {
        let state = state.clone();
        let cancel = Button::new("sign-out-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let sign_out = Button::new("sign-out-confirm")
            .label(tr("status_menu.sign_out"))
            .danger()
            .on_click(move |_, window, cx| {
                window.close_dialog(cx);
                start(state.clone(), cx);
            });
        alert
            .title(tr("sign_out.title"))
            .description(description.clone())
            .footer(DialogFooter::new().child(cancel).child(sign_out))
            .on_ok(|_, _, _| false)
    });
}

/// Hangs up a running call and waits for it to end, removes the CalDAV passwords of this
/// account from the OS keyring, then restarts into the sign-out.
fn start(state: Entity<AppState>, cx: &mut App) {
    if state.read(cx).mode.demo {
        state.update(cx, |state, cx| {
            state.raise_notice(tr("sign_out.demo"), None, cx)
        });
        return;
    }
    if state.read(cx).in_call() {
        state.update(cx, |state, cx| state.hang_up_all(cx));
    }
    // The passwords sit in the keyring, outside the files the next start removes.
    let caldav_accounts: Vec<String> = state
        .read(cx)
        .calendar_accounts()
        .caldav_accounts
        .into_iter()
        .map(|account| account.id)
        .collect();
    let started = Instant::now();
    cx.spawn(async move |cx| {
        loop {
            let waiting = cx.update(|cx| {
                let state = state.read(cx);
                state.in_call() || state.call_reports_awaiting_diagnostics()
            });
            if !waiting || started.elapsed() >= HANG_UP_WAIT {
                break;
            }
            cx.background_executor().timer(HANG_UP_POLL).await;
        }
        let removed = cx.background_executor().spawn(async move {
            for account_id in caldav_accounts {
                if let Err(error) = crate::caldav_credentials::delete_password(&account_id) {
                    app_base::diagnostics::record(format!(
                        "sign-out: CalDAV password not removed: {error}"
                    ));
                }
            }
        });
        removed.await;
        cx.update(|cx| restart(&state, cx));
    })
    .detach();
}

fn restart(state: &Entity<AppState>, cx: &mut App) {
    let result = marker_path()
        .ok_or_else(|| std::io::Error::other("no data folder"))
        .and_then(|marker| {
            if let Some(parent) = marker.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&marker, b"")?;
            let spawned = std::env::current_exe().and_then(|exe| {
                std::process::Command::new(exe)
                    .args(app_base::start_flags::current_restart_arguments(None))
                    .env(
                        app_base::updater::RELAUNCH_ENV,
                        std::process::id().to_string(),
                    )
                    .spawn()
            });
            // Without the new process nobody would finish the sign-out, and the next manual
            // start would remove the account unasked: take the marker back.
            if spawned.is_err() {
                let _ = std::fs::remove_file(&marker);
            }
            spawned.map(|_| ())
        });
    match result {
        Ok(()) => cx.quit(),
        Err(error) => {
            app_base::diagnostics::record(format!("sign-out: restart failed: {error}"));
            let text = tr("notice.generic_detail").replace("%{detail}", &error.to_string());
            state.update(cx, |state, cx| state.raise_notice(text, None, cx));
        }
    }
}

fn marker_path() -> Option<PathBuf> {
    app_base::support::local_data_dir().map(|root| root.join(MARKER_FILE))
}

/// Runs at start, before the store, the orgs and the sign-in browser open: after a sign-out,
/// removes the session and the account's files. `webview_folder` is the WebView2 profile on
/// Windows; Linux and macOS find their sign-in browser profiles themselves.
pub fn finish_pending(webview_folder: Option<&Path>) {
    let Some(marker) = marker_path().filter(|marker| marker.exists()) else {
        return;
    };
    let Some(data_dir) = marker.parent() else {
        return;
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    stop_sign_in_browser();
    let mut targets = account_paths(data_dir);
    targets.extend(browser_profiles());
    targets.extend(webview_folder.map(Path::to_path_buf));
    let failed: Vec<String> = targets
        .iter()
        .filter_map(|path| {
            remove_with_retry(path)
                .err()
                .map(|error| format!("{}: {error}", path.display()))
        })
        .collect();
    if failed.is_empty() {
        app_base::diagnostics::record("sign-out: account removed from this device");
    } else {
        app_base::diagnostics::record(format!("sign-out: not removed: {}", failed.join("; ")));
    }
    // One attempt only: a marker left behind would remove the next sign-in on every start.
    let _ = std::fs::remove_file(&marker);
}

/// The account's files and folders in the data folder. Logs, crash reports and caches that
/// are not the account's (sounds, backgrounds) stay.
fn account_paths(data_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(data_dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_str().is_some_and(is_account_entry))
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    paths
}

fn is_account_entry(name: &str) -> bool {
    if ACCOUNT_ENTRIES.contains(&name) {
        return true;
    }
    let Some(rest) = name.strip_prefix(CACHE_PREFIX) else {
        return false;
    };
    let Some(index) = rest.find(CACHE_EXTENSION) else {
        return false;
    };
    let (org, suffix) = (&rest[..index], &rest[index + CACHE_EXTENSION.len()..]);
    (org.is_empty() || org.starts_with('-')) && matches!(suffix, "" | "-wal" | "-shm" | "-journal")
}

/// The managed sign-in browser profiles (Chromium and Firefox) and their mode files.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn browser_profiles() -> Vec<PathBuf> {
    let Ok(config) = browser::Config::detect() else {
        return Vec::new();
    };
    let Some(parent) = config.mode_file.parent() else {
        return Vec::new();
    };
    profile_paths(parent)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn browser_profiles() -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn profile_paths(parent: &Path) -> Vec<PathBuf> {
    [browser::PROFILE_NAME, browser::FIREFOX_PROFILE_NAME]
        .into_iter()
        .flat_map(|name| [parent.join(name), parent.join(format!("{name}.mode"))])
        .collect()
}

/// The previous process stops its browser when it quits. A browser still running on the
/// profile would keep the old session in memory and write it back, so stop it first.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn stop_sign_in_browser() {
    let Ok(browser) = browser::Browser::detect() else {
        return;
    };
    let _ = app_base::runtime::handle()
        .block_on(async move { tokio::time::timeout(BROWSER_STOP_WAIT, browser.stop()).await });
}

fn remove_with_retry(path: &Path) -> std::io::Result<()> {
    let deadline = Instant::now() + REMOVE_WAIT;
    loop {
        match remove(path) {
            Ok(()) => return Ok(()),
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(_) => std::thread::sleep(REMOVE_POLL),
        }
    }
}

fn remove(path: &Path) -> std::io::Result<()> {
    let result = match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(error) => Err(error),
    };
    match result {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::{account_paths, is_account_entry, remove};

    #[test]
    fn every_org_cache_and_its_journal_belong_to_the_account() {
        for name in [
            "cache.sqlite3",
            "cache.sqlite3-wal",
            "cache.sqlite3-shm",
            "cache-aaaa-01.sqlite3",
            "cache-aaaa-01.sqlite3-wal",
            "orgs.json",
            "images",
            "banners",
        ] {
            assert!(is_account_entry(name), "{name}");
        }
    }

    #[test]
    fn logs_and_shared_caches_stay() {
        for name in [
            "diagnostics.log",
            "crash.log",
            "native-dumps",
            "call-reports",
            "backgrounds",
            "agent-mcp",
            "cachex.sqlite3",
            "cache.sqlite3.bak",
            "sign-out-pending",
        ] {
            assert!(!is_account_entry(name), "{name}");
        }
    }

    #[test]
    fn lists_only_the_account_entries_of_the_folder() {
        let root = tempfile::tempdir().unwrap();
        for file in ["cache.sqlite3", "cache.sqlite3-wal", "diagnostics.log"] {
            std::fs::write(root.path().join(file), b"x").unwrap();
        }
        std::fs::create_dir(root.path().join("images")).unwrap();
        let names: Vec<String> = account_paths(root.path())
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["cache.sqlite3", "cache.sqlite3-wal", "images"]);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn both_browser_profiles_go_with_their_mode_files() {
        let names: Vec<String> = super::profile_paths(std::path::Path::new("/data"))
            .iter()
            .map(|path| path.display().to_string())
            .collect();
        assert_eq!(
            names,
            [
                "/data/rusty-teams-chrome",
                "/data/rusty-teams-chrome.mode",
                "/data/rusty-teams-firefox",
                "/data/rusty-teams-firefox.mode",
            ]
        );
    }

    #[test]
    fn removes_folders_and_files_and_ignores_missing_ones() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("profile");
        std::fs::create_dir_all(folder.join("Default")).unwrap();
        std::fs::write(folder.join("Default/Cookies"), b"x").unwrap();
        let file = root.path().join("orgs.json");
        std::fs::write(&file, b"{}").unwrap();
        remove(&folder).unwrap();
        remove(&file).unwrap();
        remove(&root.path().join("missing")).unwrap();
        assert!(!folder.exists() && !file.exists());
    }
}
