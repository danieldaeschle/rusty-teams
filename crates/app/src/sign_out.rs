//! Sign out from the account menu, as in Teams.
//!
//! The session lives in the sign-in browser profile (ADR 0003), and the account's chats, drafts
//! and local settings live in the cache databases. Neither can be removed while this process
//! holds them, so signing out leaves a marker file and restarts. The next start removes the
//! profile and the account's files before it opens anything, then shows the sign-in as on a
//! first start. During a call the app hangs up first, like quitting does.
//!
//! The cold-start prompt asks for a sign-out too when an email starts in the work window and
//! another account is signed in there (ADR 0031). That one removes the work account alone and then signs in with
//! the typed email.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use app_base::ui_locale::{tr, tr_with};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::*;
use state::account_context::{AccountContext, TeamsContext};
use state::work_sign_out::{WORK_SIGN_OUT_FILE, WorkSignOut};
use store::account::Account;

use crate::app_state::{AppState, ColdStartAccountChange};

/// Left in the data folder by a sign-out; the next start removes the account and then this file.
/// Count-only, so an older build that parses the whole file as an integer still retries a full
/// wipe instead of treating leftover profile paths as attempt zero.
const MARKER_FILE: &str = "sign-out-pending";
/// Leftover Flatpak/snap profile paths still to stop and erase. Older builds ignore this file.
const LEFTOVER_FILE: &str = "sign-out-pending-profiles";
/// Account files and folders in the data folder, besides the cache databases. Both contexts are
/// covered: a personal sign-in keeps its images and its `account-context.json` too.
const ACCOUNT_ENTRIES: [&str; 11] = [
    app_base::orgs::ORGS_FILE,
    state::account_context::CONTEXT_FILE,
    "account-context.json.tmp",
    "account-context.json.bak",
    state::account_context::OS_SSO_REFUSED_FILE,
    "images",
    "images-personal",
    "banners",
    crate::views::image_viewer::PICTURE_FOLDER,
    crate::views::image_viewer::PERSONAL_PICTURE_FOLDER,
    // An email typed before must not sign in after both contexts are gone.
    WORK_SIGN_OUT_FILE,
];
/// The entries of [`ACCOUNT_ENTRIES`] that go with the work account alone. `images` is the
/// picture cache of both contexts: what the personal one had in it loads again.
const WORK_ENTRIES: [&str; 4] = [
    app_base::orgs::ORGS_FILE,
    "images",
    "banners",
    crate::views::image_viewer::PICTURE_FOLDER,
];
#[cfg(any(target_os = "linux", target_os = "macos"))]
const BOTH_CONTEXTS: &[TeamsContext] = &[TeamsContext::Work, TeamsContext::Personal];
#[cfg(any(target_os = "linux", target_os = "macos"))]
const WORK_ALONE: &[TeamsContext] = &[TeamsContext::Work];
/// The WebView2 profiles of both contexts, in the data folder (Windows has no managed
/// Chromium profile). Must match `WEBVIEW_FOLDER` in `crates/app/src/main.rs`.
#[cfg(windows)]
const WEBVIEW_FOLDERS: [&str; 2] = ["WebView2", "WebView2-personal"];
/// Every org's cache: `cache.sqlite3`, `cache-<tenant id>.sqlite3` and their `-wal`/`-shm`.
const CACHE_PREFIX: &str = "cache";
const CACHE_EXTENSION: &str = ".sqlite3";
/// Start flags that point the app at a session or cache other than the default ones, which a
/// sign-out does not know how to remove.
const CUSTOM_SESSION_FLAGS: [&str; 2] = ["--database", "--endpoint"];
/// How long a sign-out waits for the call to end before it restarts anyway.
const HANG_UP_WAIT: Duration = Duration::from_secs(3);
const HANG_UP_POLL: Duration = Duration::from_millis(100);
/// Files of the previous process may stay locked a moment after it exits (WebView2 on Windows).
/// One budget for all files, so a locked folder cannot hold the start for long.
const REMOVE_WAIT: Duration = Duration::from_secs(10);
const REMOVE_POLL: Duration = Duration::from_millis(250);
/// The OS keyring may wait on an unlock prompt; the start does not wait longer than this.
const KEYRING_WAIT: Duration = Duration::from_secs(5);
/// A start that cannot finish the sign-out tries again on the next start, at most this often,
/// so a file that never goes does not remove every new sign-in after it.
const MAX_ATTEMPTS: u32 = 3;
/// The browser gets this long to close by itself before it is killed.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const BROWSER_CLOSE_WAIT: Duration = Duration::from_secs(4);
/// Close, kill, wait for the port and the profile lock: the whole stop.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const BROWSER_STOP_WAIT: Duration = Duration::from_secs(15);

/// Asks before signing out; the dialog says what goes away and that a call ends.
pub fn confirm(state: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    confirm_with(state, None, window, cx);
}

/// Asks before the email typed at the cold-start prompt replaces the account that is signed
/// in on this device. The personal context stays signed in either way.
pub fn confirm_account_change(
    state: &Entity<AppState>,
    change: ColdStartAccountChange,
    window: &mut Window,
    cx: &mut App,
) {
    confirm_with(state, Some(change), window, cx);
}

fn confirm_with(
    state: &Entity<AppState>,
    change: Option<ColdStartAccountChange>,
    window: &mut Window,
    cx: &mut App,
) {
    let unavailable = if state.read(cx).mode.demo {
        Some("sign_out.demo")
    } else if custom_session(std::env::args()) {
        Some("sign_out.custom_session")
    } else {
        None
    };
    if let Some(key) = unavailable {
        state.update(cx, |state, cx| state.raise_notice(tr(key), None, cx));
        return;
    }
    let state = crate::loaded_orgs::call_or_shown(cx).unwrap_or_else(|| state.clone());
    let app = [("app", app_base::APP_NAME)];
    let mut description = tr_with("sign_out.body", &app);
    if let Some(change) = &change {
        let accounts = [
            ("signed_in", change.signed_in.as_str()),
            ("typed", change.typed.as_str()),
        ];
        let other_account = tr_with("sign_out.other_account", &accounts);
        description = format!("{other_account}\n\n{description}");
    }
    if state.read(cx).in_call() {
        description = format!("{description}\n\n{}", tr("sign_out.in_call"));
    }
    let next_email = change.map(|change| change.typed);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let state = state.clone();
        let next_email = next_email.clone();
        let cancel = Button::new("sign-out-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let sign_out = Button::new("sign-out-confirm")
            .label(tr("status_menu.sign_out"))
            .danger()
            .on_click(move |_, window, cx| {
                window.close_dialog(cx);
                start(state.clone(), next_email.clone(), cx);
            });
        alert
            .title(tr("sign_out.title"))
            .description(description.clone())
            .footer(DialogFooter::new().child(cancel).child(sign_out))
            .on_ok(|_, _, _| false)
    });
}

fn custom_session(arguments: impl IntoIterator<Item = String>) -> bool {
    arguments
        .into_iter()
        .any(|argument| CUSTOM_SESSION_FLAGS.contains(&argument.as_str()))
}

/// Hangs up a running call and waits for it to end, then restarts into the sign-out. With
/// `next_email` that is the one of the work account alone, and the next start signs in with it.
fn start(state: Entity<AppState>, next_email: Option<String>, cx: &mut App) {
    if !state.read(cx).in_call() {
        restart(&state, next_email.as_deref(), cx);
        return;
    }
    state.update(cx, |state, cx| state.hang_up_all(cx));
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
        cx.update(|cx| restart(&state, next_email.as_deref(), cx));
    })
    .detach();
}

fn restart(state: &Entity<AppState>, next_email: Option<&str>, cx: &mut App) {
    let arguments = match next_email {
        Some(_) => state.read(cx).context_switch_arguments(false, true),
        None => app_base::start_flags::current_restart_arguments(),
    };
    let folder = state
        .read(cx)
        .account
        .data_local_dir()
        .ok_or_else(|| std::io::Error::other("no data folder"));
    let request = folder.and_then(|folder| leave_request(&folder, next_email));
    let result = request.and_then(|(marker, earlier)| {
        let spawned = std::env::current_exe().and_then(|exe| {
            std::process::Command::new(exe)
                .args(arguments)
                .env(
                    app_base::updater::RELAUNCH_ENV,
                    std::process::id().to_string(),
                )
                .spawn()
        });
        // Without the new process nobody would finish the sign-out, and the next manual
        // start would remove the account unasked: take the marker back.
        spawned
            .map(|_| ())
            .map_err(|error| match take_back(&marker, earlier) {
                Ok(()) => error,
                Err(kept) => {
                    std::io::Error::other(format!("{error}; {}: {kept}", marker.display()))
                }
            })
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

/// Leaves what the next start has to do in the data folder. Returns the file that says so and the
/// request of an earlier, unfinished account change that it replaced.
fn leave_request(
    folder: &Path,
    next_email: Option<&str>,
) -> std::io::Result<(PathBuf, Option<Vec<u8>>)> {
    std::fs::create_dir_all(folder)?;
    if let Some(email) = next_email {
        let work_file = folder.join(WORK_SIGN_OUT_FILE);
        let earlier = std::fs::read(&work_file).ok();
        WorkSignOut::new(email).save(&work_file)?;
        return Ok((work_file, earlier));
    }
    let marker = folder.join(MARKER_FILE);
    std::fs::write(&marker, b"")?;
    Ok((marker, None))
}

fn take_back(marker: &Path, earlier: Option<Vec<u8>>) -> std::io::Result<()> {
    match earlier {
        Some(earlier) => std::fs::write(marker, earlier),
        None => std::fs::remove_file(marker),
    }
}

fn marker_path(account: &Account) -> Option<PathBuf> {
    account
        .data_local_dir()
        .map(|folder| folder.join(MARKER_FILE))
}

fn leftover_path(account: &Account) -> Option<PathBuf> {
    account
        .data_local_dir()
        .map(|folder| folder.join(LEFTOVER_FILE))
}

/// Runs at start, before the store, the orgs and the sign-in browser open: after a sign-out,
/// removes the session and the account's files of both contexts. Linux and macOS find their
/// sign-in browser profiles themselves, Windows the WebView2 folders.
///
/// Account-file retries stay in the count-only marker. Leftover snap/Flatpak profiles stay in
/// a sidecar so an older build cannot replay them as a full wipe. Returns the text key of the
/// notice the window shows then.
pub fn finish_pending(account: &Account) -> Option<&'static str> {
    let marker = marker_path(account).filter(|path| path.exists());
    let leftover_file = leftover_path(account).filter(|path| path.exists());
    let (marker, leftover_file) = match (marker, leftover_file) {
        (None, None) => return None,
        pair => pair,
    };
    let data_dir = marker
        .as_ref()
        .or(leftover_file.as_ref())
        .and_then(|path| path.parent())?;
    let marker_text = marker
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default();
    let leftover_read = leftover_file
        .as_ref()
        .map(|path| std::fs::read_to_string(path));
    let (leftover_text, leftover_read_error) = match leftover_read {
        Some(Ok(text)) => (text, None),
        Some(Err(error)) => (String::new(), Some(error.to_string())),
        None => (String::new(), None),
    };
    let parsed = parse_marker(&marker_text);
    let leftover = leftover_profiles(&leftover_text, &parsed.remaining, data_dir);
    let attempt = parsed.attempts.max(parse_marker(&leftover_text).attempts) + 1;
    app_base::diagnostics::record(format!("sign-out: finishing, attempt {attempt}"));
    let successor = later_sign_in(marker.is_some(), data_dir);

    if leftover_file.is_some() && leftover.is_empty() && marker.is_none() {
        let failed =
            leftover_read_error.unwrap_or_else(|| "leftover profile list unreadable".to_owned());
        app_base::diagnostics::record(format!("sign-out: {failed}"));
        if attempt < MAX_ATTEMPTS {
            return Some("sign_out.incomplete");
        }
        if let Some(path) = leftover_path(account) {
            let _ = std::fs::remove_file(path);
        }
        return Some("sign_out.given_up");
    }

    let outcome = if successor {
        app_base::diagnostics::record(
            "sign-out: leftover profiles skipped, a later sign-in is using this account",
        );
        RemovalOutcome {
            errors: Vec::new(),
            remaining: Vec::new(),
            aborted: false,
        }
    } else if marker.is_none() {
        remove_remaining(&leftover)
    } else {
        remove_account(account, data_dir, true)
    };

    let mut remaining = outcome.remaining;
    let mut errors = outcome.errors;
    if !outcome.aborted
        && !successor
        && parsed.remaining.is_empty()
        && leftover.is_empty()
        && let Some(path) = AccountContext::path(account)
        && path.exists()
    {
        errors.push(format!("{}: still present", path.display()));
        if !remaining.iter().any(|entry| entry == &path) {
            remaining.push(path);
        }
    }

    let (account_remaining, mut leftover_remaining) = split_outside_data_dir(remaining, data_dir);
    if outcome.aborted {
        leftover_remaining.extend(leftover);
        leftover_remaining.sort();
        leftover_remaining.dedup();
    }
    let needs_account_retry = !successor && (outcome.aborted || !account_remaining.is_empty());
    let needs_leftover_retry = !successor && !leftover_remaining.is_empty();

    if !needs_account_retry && !needs_leftover_retry {
        if let Some(path) = leftover_path(account) {
            let _ = std::fs::remove_file(path);
        }
        if let Some(path) = &marker {
            let _ = std::fs::remove_file(path);
        }
        if !successor {
            state::account_context::clear_and_skip_profile_detection(account);
            app_base::diagnostics::record("sign-out: account removed from this device");
        }
        return None;
    }

    let failed = errors.join("; ");
    if attempt < MAX_ATTEMPTS {
        if !write_leftover(account, attempt, &leftover_remaining) {
            app_base::diagnostics::record(format!(
                "sign-out: leftover list not saved, marker kept: {failed}"
            ));
            return Some("sign_out.incomplete");
        }
        let marker_ok = match (needs_account_retry, marker_path(account)) {
            (true, Some(path)) => std::fs::write(&path, attempt.to_string()).is_ok(),
            (false, Some(path)) => {
                let _ = std::fs::remove_file(&path);
                true
            }
            _ => true,
        };
        if marker_ok {
            app_base::diagnostics::record(format!(
                "sign-out: tries again on the next start: {failed}"
            ));
            return Some("sign_out.incomplete");
        }
    }
    if let Some(path) = leftover_path(account) {
        let _ = std::fs::remove_file(path);
    }
    if let Some(path) = &marker {
        let _ = std::fs::remove_file(path);
    }
    app_base::diagnostics::record(format!("sign-out: given up: {failed}"));
    Some("sign_out.given_up")
}

/// Runs after [`finish_pending`] found nothing left to do: removes the work account that another
/// email replaces, then saves that email for this start to sign in with.
pub fn finish_account_change(account: &Account) -> Option<&'static str> {
    let request = WorkSignOut::path(account)?;
    let context_path = AccountContext::path(account)?;
    finish_account_change_with(&request, &context_path, || {
        remove_work_account(account, request.parent().unwrap_or(Path::new(".")))
    })
}

/// A context saved since the request is the later choice. A work one means a later work sign-in
/// owns the files, so the request is void. A personal one is not touched by the removal and
/// stays, and the email typed before it no longer signs in.
fn finish_account_change_with(
    request: &Path,
    context_path: &Path,
    remove: impl FnOnce() -> Vec<String>,
) -> Option<&'static str> {
    let pending = WorkSignOut::load(request).transpose()?;
    let drop_request = || {
        if let Err(error) = std::fs::remove_file(request) {
            app_base::diagnostics::record(format!("account change: request stays: {error}"));
        }
    };
    let context = AccountContext::load_saved(context_path).map(|saved| saved.context);
    if context == Some(TeamsContext::Work) {
        app_base::diagnostics::record("account change: skipped, a later sign-in owns the files");
        drop_request();
        return None;
    }
    let pending = match pending {
        Ok(pending) => pending,
        Err(error) => {
            // Nothing says what was confirmed. The prompt asks again.
            app_base::diagnostics::record(format!("account change: request unreadable: {error}"));
            drop_request();
            return Some("sign_out.given_up");
        }
    };
    if pending.attempts >= MAX_ATTEMPTS {
        // Given up before, only the file could not go.
        drop_request();
        return None;
    }
    let attempts = pending.attempts + 1;
    app_base::diagnostics::record(format!("account change: finishing, attempt {attempts}"));
    let mut failed = remove();
    if failed.is_empty() && context.is_none() && !pending.email.is_empty() {
        let next = AccountContext {
            context: TeamsContext::Work,
            account_key: pending.email.clone(),
            personal_account: None,
        };
        if let Err(error) = next.save(context_path) {
            failed.push(format!("{}: {error}", context_path.display()));
        }
    }
    if failed.is_empty() {
        app_base::diagnostics::record("account change: work account removed from this device");
        drop_request();
        return None;
    }
    let failed = failed.join("; ");
    let email = if context.is_none() {
        pending.email
    } else {
        String::new()
    };
    let retry = WorkSignOut { email, attempts };
    if retry.save(request).is_ok() && attempts < MAX_ATTEMPTS {
        app_base::diagnostics::record(format!(
            "account change: tries again on the next start: {failed}"
        ));
        return Some("sign_out.incomplete");
    }
    drop_request();
    app_base::diagnostics::record(format!("account change: given up: {failed}"));
    Some("sign_out.given_up")
}

/// Removes the session and the files of the work context. Returns what could not be removed.
fn remove_work_account(account: &Account, data_dir: &Path) -> Vec<String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let profiles = {
        let mut running = stop_sign_in_browsers(account, WORK_ALONE);
        running.extend(
            stop_leftover_profile_browsers(account, WORK_ALONE)
                .into_iter()
                .map(|(path, error)| format!("{}: {error}", path.display())),
        );
        if !running.is_empty() {
            return running;
        }
        browser_profiles(account, WORK_ALONE)
    };
    #[cfg(windows)]
    let profiles = [data_dir.join(WEBVIEW_FOLDERS[0])];
    let deadline = Instant::now() + REMOVE_WAIT;
    remove_work_files(&profiles, data_dir, deadline, || {
        #[cfg(windows)]
        state::account_context::turn_os_sso_off_until_online(account)?;
        Ok(())
    })
}

/// The profiles go first and the home cache last: as long as anything of the old account is there,
/// that cache says whose it is and the prompt asks again. `profiles_gone` runs after the profiles.
fn remove_work_files(
    profiles: &[PathBuf],
    data_dir: &Path,
    deadline: Instant,
    profiles_gone: impl FnOnce() -> std::io::Result<()>,
) -> Vec<String> {
    let left = |targets: &[PathBuf]| -> Vec<String> {
        remove_all(targets, deadline)
            .into_iter()
            .map(|(path, error)| format!("{}: {error}", path.display()))
            .collect()
    };
    let failed = left(profiles);
    if !failed.is_empty() {
        return failed;
    }
    let listed = profiles_gone()
        .and_then(|()| work_paths(data_dir))
        .and_then(|paths| {
            remove_calendar_credentials(&paths);
            // Listed again: opening a cache may have left its journal files.
            work_paths(data_dir)
        });
    let paths = match listed {
        Ok(paths) => paths,
        // Unlisted, the old account's cache would meet the new sign-in.
        Err(error) => return vec![format!("{}: {error}", data_dir.display())],
    };
    let (home, others): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|path| {
        path.file_name().is_some_and(|name| {
            name.to_string_lossy()
                .starts_with(app_base::orgs::HOME_DATABASE)
        })
    });
    let failed = left(&others);
    if failed.is_empty() {
        left(&home)
    } else {
        failed
    }
}

/// First line is the attempt count; further lines are absolute paths still to remove.
struct ParsedMarker {
    attempts: u32,
    remaining: Vec<PathBuf>,
}

fn parse_marker(marker_text: &str) -> ParsedMarker {
    let mut lines = marker_text.lines();
    let first = lines.next().unwrap_or("").trim();
    let attempts = if first.is_empty() {
        0
    } else {
        first.parse().unwrap_or(0)
    };
    let remaining = if first.is_empty() || first.parse::<u32>().is_ok() {
        lines
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
            .collect()
    } else {
        Vec::new()
    };
    ParsedMarker {
        attempts,
        remaining,
    }
}

fn format_marker(attempts: u32, remaining: &[PathBuf]) -> String {
    let mut text = attempts.to_string();
    for path in remaining {
        text.push('\n');
        text.push_str(&path.to_string_lossy());
    }
    text
}

fn leftover_profiles(
    leftover_text: &str,
    marker_remaining: &[PathBuf],
    data_dir: &Path,
) -> Vec<PathBuf> {
    let mut paths = parse_marker(leftover_text).remaining;
    paths.extend(
        marker_remaining
            .iter()
            .filter(|path| !path.starts_with(data_dir))
            .cloned(),
    );
    paths.sort();
    paths.dedup();
    paths
}

fn split_outside_data_dir(
    remaining: Vec<PathBuf>,
    data_dir: &Path,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    remaining
        .into_iter()
        .partition(|path| path.starts_with(data_dir))
}

/// With the marker still there the saved context is the one of the account to remove.
fn later_sign_in(account_pending: bool, data_dir: &Path) -> bool {
    !account_pending && successor_session_present(data_dir)
}

fn successor_session_present(data_dir: &Path) -> bool {
    data_dir.join(state::account_context::CONTEXT_FILE).exists()
}

fn write_leftover(account: &Account, attempts: u32, remaining: &[PathBuf]) -> bool {
    let Some(path) = leftover_path(account) else {
        return remaining.is_empty();
    };
    if remaining.is_empty() {
        let _ = std::fs::remove_file(&path);
        return true;
    }
    std::fs::write(&path, format_marker(attempts, remaining)).is_ok()
}

fn attempts(marker_text: &str) -> u32 {
    parse_marker(marker_text).attempts
}

/// What a wipe left behind: diagnostics and the absolute paths the next start must retry.
struct RemovalOutcome {
    errors: Vec<String>,
    remaining: Vec<PathBuf>,
    /// Current browser still running: nothing was removed, next start is a full wipe.
    aborted: bool,
}

/// Removes the session and the account's files of both contexts.
fn remove_account(account: &Account, data_dir: &Path, stop_leftover: bool) -> RemovalOutcome {
    #[cfg(windows)]
    let _ = (account, stop_leftover);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let mut held_profiles = Vec::new();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let running = stop_sign_in_browsers(account, BOTH_CONTEXTS);
        if !running.is_empty() {
            // A running browser keeps the old session and signs the app back in, so removing
            // the caches now would only lose them again: leave everything for the next start.
            return RemovalOutcome {
                errors: running
                    .into_iter()
                    .map(|error| format!("sign-in browser still running: {error}"))
                    .collect(),
                remaining: Vec::new(),
                aborted: true,
            };
        }
        // A leftover Flatpak/snap holder defers only that profile. Account caches still go so a
        // later sign-in is not wiped when the sidecar retries the held profile alone.
        if stop_leftover {
            held_profiles = stop_leftover_profile_browsers(account, BOTH_CONTEXTS);
        }
    }
    remove_calendar_credentials(&account_paths(data_dir));
    // Listed after the caches were read: opening one may have left its journal files.
    let mut targets = account_paths(data_dir);
    if let Some(path) = AccountContext::path(account)
        && !targets.iter().any(|target| target == &path)
    {
        targets.push(path);
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        targets.extend(browser_profiles(account, BOTH_CONTEXTS));
        targets.retain(|path| !held_profiles.iter().any(|(held, _)| held == path));
        if !stop_leftover {
            targets.retain(|path| path.starts_with(data_dir));
        }
    }
    #[cfg(windows)]
    targets.extend(WEBVIEW_FOLDERS.map(|name| data_dir.join(name)));
    let mut errors = Vec::new();
    let mut remaining = Vec::new();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    for (path, error) in held_profiles {
        errors.push(format!(
            "leftover profile browser still running ({}): {error}",
            path.display()
        ));
        if path.exists() {
            remaining.push(path);
        }
    }
    for (path, error) in remove_all(&targets, Instant::now() + REMOVE_WAIT) {
        errors.push(format!("{}: {error}", path.display()));
        remaining.push(path);
    }
    RemovalOutcome {
        errors,
        remaining,
        aborted: false,
    }
}

/// Retries only the paths left in the marker: never re-lists account caches.
fn remove_remaining(paths: &[PathBuf]) -> RemovalOutcome {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let held = {
        let platform = browser::Platform::detect();
        let mut held = Vec::new();
        for path in paths {
            if !path.is_dir() {
                continue;
            }
            if let Err(error) = browser::stop_browsers_holding(platform, &path.to_string_lossy()) {
                held.push((path.clone(), error.to_string()));
            }
        }
        held
    };
    #[cfg(windows)]
    let held: Vec<(PathBuf, String)> = Vec::new();
    let targets: Vec<PathBuf> = paths
        .iter()
        .filter(|path| !held.iter().any(|(held, _)| held == *path))
        .cloned()
        .collect();
    // Credentials only when a cache path is still listed.
    remove_calendar_credentials(&targets);
    let mut errors = Vec::new();
    let mut remaining = Vec::new();
    for (path, error) in held {
        errors.push(format!(
            "leftover profile browser still running ({}): {error}",
            path.display()
        ));
        if path.exists() {
            remaining.push(path);
        }
    }
    for (path, error) in remove_all(&targets, Instant::now() + REMOVE_WAIT) {
        errors.push(format!("{}: {error}", path.display()));
        remaining.push(path);
    }
    RemovalOutcome {
        errors,
        remaining,
        aborted: false,
    }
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

/// The account's files and folders that go with the work account alone.
fn work_paths(data_dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(data_dir)? {
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(is_work_entry) {
            paths.push(entry.path());
        }
    }
    paths.sort();
    Ok(paths)
}

fn is_work_entry(name: &str) -> bool {
    WORK_ENTRIES.contains(&name)
        || (cache_suffix(name).is_some()
            && !name.starts_with(TeamsContext::Personal.database_file()))
}

fn is_account_entry(name: &str) -> bool {
    ACCOUNT_ENTRIES.contains(&name) || cache_suffix(name).is_some()
}

/// For an org cache file, what follows `.sqlite3`: empty for the database itself.
fn cache_suffix(name: &str) -> Option<&str> {
    let rest = name.strip_prefix(CACHE_PREFIX)?;
    let index = rest.find(CACHE_EXTENSION)?;
    let (org, suffix) = (&rest[..index], &rest[index + CACHE_EXTENSION.len()..]);
    ((org.is_empty() || org.starts_with('-'))
        && matches!(suffix, "" | "-wal" | "-shm" | "-journal"))
    .then_some(suffix)
}

/// Calendar credentials sit in the OS keyring, outside the files, for every org.
fn remove_calendar_credentials(targets: &[PathBuf]) {
    let accounts: Vec<store::CalendarAccounts> = targets
        .iter()
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .and_then(cache_suffix)
                == Some("")
        })
        .filter_map(|path| store::Store::open(path).ok())
        .filter_map(|store| store.meta(store::CALENDAR_ACCOUNTS_KEY).ok().flatten())
        .filter_map(|json| store::CalendarAccounts::from_json(&json).ok())
        .collect();
    if accounts.is_empty() {
        return;
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for accounts in accounts {
            for account in accounts.caldav_accounts {
                if let Err(error) = crate::caldav_credentials::delete_password(&account.id) {
                    app_base::diagnostics::record(format!(
                        "sign-out: CalDAV password not removed: {error}"
                    ));
                }
            }
            for account in accounts.google_accounts {
                if let Err(error) = store::delete_google_refresh_token(&account.id) {
                    app_base::diagnostics::record(format!(
                        "sign-out: Google refresh token not removed: {error}"
                    ));
                }
            }
        }
        let _ = sender.send(());
    });
    if receiver.recv_timeout(KEYRING_WAIT).is_err() {
        app_base::diagnostics::record("sign-out: the keyring did not answer, passwords may stay");
    }
}

/// The managed sign-in browser profiles of `contexts` (Chromium and Firefox), their mode
/// files and the MCAS marker of the old tenant. A Flatpak or snap browser's profiles are in
/// its own data folder unless the app runs as a Flatpak too; every known one is cleared, since
/// the user may have switched browsers.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn browser_profiles(account: &Account, contexts: &[TeamsContext]) -> Vec<PathBuf> {
    let Some(config) = crate::linux_browser::account_browser_config(account, TeamsContext::Work)
    else {
        return Vec::new();
    };
    let Some(parent) = config.mode_file.parent() else {
        return Vec::new();
    };
    let mut extra_folders = directories::BaseDirs::new()
        .map(|base| {
            let mut folders = browser::flatpak_profile_folders(base.home_dir());
            folders.extend(browser::snap_profile_folders(base.home_dir()));
            folders
        })
        .unwrap_or_default();
    // Always erase the profile folder the current Work/Personal selection would open, even when
    // `~/snap` cannot be listed and that snap name is outside the fixed inventory.
    for &context in contexts {
        let Some(config) = crate::linux_browser::account_browser_config(account, context) else {
            continue;
        };
        let Some(profile_parent) = Path::new(&config.profile).parent() else {
            continue;
        };
        if profile_parent != parent
            && !extra_folders
                .iter()
                .any(|folder| folder.as_path() == profile_parent)
        {
            extra_folders.push(profile_parent.to_path_buf());
        }
    }
    profile_paths(account, contexts, parent, &extra_folders)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn profile_names(contexts: &[TeamsContext]) -> impl Iterator<Item = &'static str> {
    contexts.iter().flat_map(|context| {
        [
            context.chrome_profile_name(),
            context.firefox_profile_name(),
        ]
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn profile_paths(
    account: &Account,
    contexts: &[TeamsContext],
    parent: &Path,
    flatpak_folders: &[PathBuf],
) -> Vec<PathBuf> {
    profile_names(contexts)
        .map(|name| account.scoped(name).into_owned())
        .flat_map(|name| {
            let mut paths = vec![
                parent.join(&name),
                parent.join(format!("{name}.mode")),
                parent.join(format!("{name}.mcas")),
            ];
            paths.extend(flatpak_folders.iter().map(|folder| folder.join(&name)));
            paths
        })
        .collect()
}

/// The previous process stops its browser when it quits. A browser still running on the
/// profile would keep the old session in memory and write it back, so it is stopped first,
/// and killed when it does not close.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn stop_sign_in_browsers(account: &Account, contexts: &[TeamsContext]) -> Vec<String> {
    let mut errors = Vec::new();
    for &context in contexts {
        let Some(config) = crate::linux_browser::account_browser_config(account, context) else {
            continue;
        };
        let launcher = std::sync::Arc::new(browser::SystemLauncher::new(config.clone()));
        let timeouts = browser::Timeouts {
            stop: BROWSER_CLOSE_WAIT,
            ..browser::Timeouts::default()
        };
        let browser = browser::Browser::with_launcher(config, launcher, timeouts);
        let result = app_base::runtime::handle().block_on(async move {
            match tokio::time::timeout(BROWSER_STOP_WAIT, browser.stop_or_kill()).await {
                Ok(result) => result.map_err(|error| error.to_string()),
                Err(_) => Err("timed out".to_owned()),
            }
        });
        if let Err(error) = result {
            errors.push(error);
        }
    }
    errors
}

/// Stops a browser still holding a Flatpak or snap profile that the current selection no longer
/// names. Returns each profile that stayed alive so sign-out can skip deleting it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn stop_leftover_profile_browsers(
    account: &Account,
    contexts: &[TeamsContext],
) -> Vec<(PathBuf, String)> {
    let Some(base) = directories::BaseDirs::new() else {
        return Vec::new();
    };
    let mut folders = browser::flatpak_profile_folders(base.home_dir());
    folders.extend(browser::snap_profile_folders(base.home_dir()));
    let platform = browser::Platform::detect();
    let mut held = Vec::new();
    for folder in folders {
        for name in profile_names(contexts) {
            let path = folder.join(account.scoped(name).into_owned());
            if !path.is_dir() {
                continue;
            }
            if let Err(error) = browser::stop_browsers_holding(platform, &path.to_string_lossy()) {
                held.push((path, error.to_string()));
            }
        }
    }
    held
}

/// Removes every path, retrying the ones that fail until `deadline`. Returns what is left.
fn remove_all(targets: &[PathBuf], deadline: Instant) -> Vec<(PathBuf, std::io::Error)> {
    let mut remaining: Vec<PathBuf> = targets.to_vec();
    loop {
        let failed: Vec<(PathBuf, std::io::Error)> = remaining
            .into_iter()
            .filter_map(|path| remove(&path).err().map(|error| (path, error)))
            .collect();
        if failed.is_empty() || Instant::now() >= deadline {
            return failed;
        }
        std::thread::sleep(REMOVE_POLL);
        remaining = failed.into_iter().map(|(path, _)| path).collect();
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
    use std::time::Instant;

    #[cfg(unix)]
    use super::remove_all;
    use super::{
        account_paths, attempts, custom_session, is_account_entry, later_sign_in,
        leftover_profiles, parse_marker, remove, split_outside_data_dir, successor_session_present,
    };
    use std::path::PathBuf;

    #[test]
    fn counts_the_starts_that_tried() {
        assert_eq!(attempts(""), 0);
        assert_eq!(attempts("2\n"), 2);
        assert_eq!(attempts("junk"), 0);
    }

    #[test]
    fn an_empty_or_count_only_marker_means_a_full_wipe() {
        let empty = parse_marker("");
        assert_eq!(empty.attempts, 0);
        assert!(empty.remaining.is_empty());
        let count = parse_marker("2\n");
        assert_eq!(count.attempts, 2);
        assert!(count.remaining.is_empty());
    }

    #[test]
    fn leftover_profiles_stay_out_of_the_count_only_marker() {
        let data_dir = PathBuf::from("/home/joe/.local/share/RustyTeams");
        let profile = PathBuf::from("/home/joe/snap/firefox/common/rusty-teams-firefox");
        let cache = data_dir.join("cache.sqlite3");
        let (account, leftover) =
            split_outside_data_dir(vec![cache.clone(), profile.clone()], &data_dir);
        assert_eq!(account, [cache]);
        assert_eq!(leftover, [profile.clone()]);
        let from_sidecar =
            leftover_profiles(&format!("1\n{}\n", profile.display()), &[], &data_dir);
        assert_eq!(from_sidecar, [profile.clone()]);
        let from_old_marker = leftover_profiles("", &[profile.clone()], &data_dir);
        assert_eq!(from_old_marker, [profile]);
    }

    #[test]
    fn a_saved_account_context_counts_as_a_successor_session() {
        let root = tempfile::tempdir().unwrap();
        assert!(!successor_session_present(root.path()));
        std::fs::write(root.path().join("cache.sqlite3"), b"x").unwrap();
        assert!(!successor_session_present(root.path()));
        std::fs::write(root.path().join("account-context.json"), b"{}").unwrap();
        assert!(successor_session_present(root.path()));
    }

    #[test]
    fn a_pending_sign_out_removes_the_account_that_saved_a_context() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("account-context.json"), b"{}").unwrap();
        assert!(!later_sign_in(true, root.path()));
        assert!(later_sign_in(false, root.path()));
    }

    #[test]
    fn every_org_cache_and_its_journal_belong_to_the_account() {
        for name in [
            "cache.sqlite3",
            "cache.sqlite3-wal",
            "cache.sqlite3-shm",
            "cache-aaaa-01.sqlite3",
            "cache-aaaa-01.sqlite3-wal",
            "cache-personal.sqlite3",
            "cache-personal.sqlite3-shm",
            "cache-personal-work.sqlite3",
            "orgs.json",
            "account-context.json",
            "account-context.json.tmp",
            "account-context.json.bak",
            "images",
            "images-personal",
            "banners",
            "opened-pictures",
            "opened-pictures-personal",
            "sign-out-pending-work",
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
            "sign-out-pending-profiles",
            "cache.opened-pictures",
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

    #[test]
    fn a_custom_cache_or_session_cannot_sign_out() {
        let arguments = |values: &[&str]| -> Vec<String> {
            values.iter().map(|value| (*value).to_owned()).collect()
        };
        assert!(custom_session(arguments(&[
            "teams",
            "--database",
            "/tmp/x"
        ])));
        assert!(custom_session(arguments(&["teams", "--endpoint", "x"])));
        assert!(!custom_session(arguments(&["teams", "--channels-tab"])));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn both_contexts_go_with_their_browser_profiles_and_mode_and_tenant_files() {
        let names: Vec<String> = super::profile_paths(
            &store::account::Account::default(),
            super::BOTH_CONTEXTS,
            std::path::Path::new("/data"),
            &[],
        )
        .iter()
        .map(|path| path.display().to_string())
        .collect();
        let mut expected = Vec::new();
        for name in [
            "rusty-teams-chrome",
            "rusty-teams-firefox",
            "rusty-teams-chrome-personal",
            "rusty-teams-firefox-personal",
        ] {
            expected.extend([
                format!("/data/{name}"),
                format!("/data/{name}.mode"),
                format!("/data/{name}.mcas"),
            ]);
        }
        assert_eq!(names, expected);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn flatpak_browser_profiles_go_too() {
        let folders = browser::flatpak_profile_folders(std::path::Path::new("/home/joe"));
        let paths = super::profile_paths(
            &store::account::Account::default(),
            super::BOTH_CONTEXTS,
            std::path::Path::new("/data"),
            &folders,
        );
        for profile in [
            "/home/joe/.var/app/org.chromium.Chromium/data/rusty-teams-chrome",
            "/home/joe/.var/app/org.mozilla.firefox/data/rusty-teams-firefox",
            "/home/joe/.var/app/org.mozilla.firefox/data/rusty-teams-firefox-personal",
        ] {
            assert!(
                paths.contains(&std::path::PathBuf::from(profile)),
                "{profile} is not removed"
            );
        }
        assert!(
            !paths
                .iter()
                .any(|path| path.starts_with("/home/joe/.var") && path.extension().is_some()),
            "mode and MCAS files stay next to the host profiles"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn snap_browser_profiles_go_too() {
        let folders = browser::snap_profile_folders(std::path::Path::new("/home/joe"));
        let paths = super::profile_paths(
            &store::account::Account::default(),
            super::BOTH_CONTEXTS,
            std::path::Path::new("/data"),
            &folders,
        );
        for profile in [
            "/home/joe/snap/firefox/common/rusty-teams-firefox",
            "/home/joe/snap/firefox/common/rusty-teams-firefox-personal",
        ] {
            assert!(
                paths.contains(&std::path::PathBuf::from(profile)),
                "{profile} is not removed"
            );
        }
        assert!(
            !paths
                .iter()
                .any(|path| path.starts_with("/home/joe/snap") && path.extension().is_some()),
            "mode and MCAS files stay next to the host profiles"
        );
    }

    #[test]
    fn another_work_email_takes_the_files_of_the_work_account_alone() {
        let work = [
            "banners",
            "cache-aaaa-01.sqlite3",
            "cache.sqlite3",
            "cache.sqlite3-wal",
            "images",
            "opened-pictures",
            "orgs.json",
        ];
        let stays = [
            "account-context.json",
            "cache-personal.sqlite3",
            "cache-personal.sqlite3-wal",
            "diagnostics.log",
            "images-personal",
            "opened-pictures-personal",
            "sign-out-pending-work",
        ];
        let root = tempfile::tempdir().unwrap();
        for name in work.iter().chain(&stays) {
            std::fs::write(root.path().join(name), b"x").unwrap();
        }
        let names: Vec<String> = super::work_paths(root.path())
            .unwrap()
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, work);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn another_work_email_takes_the_work_browser_profiles_alone() {
        let paths = super::profile_paths(
            &store::account::Account::default(),
            super::WORK_ALONE,
            std::path::Path::new("/data"),
            &[],
        );
        assert!(paths.contains(&PathBuf::from("/data/rusty-teams-chrome")));
        assert!(paths.contains(&PathBuf::from("/data/rusty-teams-firefox")));
        assert!(
            !paths
                .iter()
                .any(|path| path.to_string_lossy().contains("personal"))
        );
    }

    use state::account_context::{AccountContext, TeamsContext};
    use state::work_sign_out::WorkSignOut;

    /// A data folder where another work email was confirmed.
    struct Change {
        folder: tempfile::TempDir,
    }

    impl Change {
        fn new(attempts: u32) -> Change {
            let change = Change {
                folder: tempfile::tempdir().unwrap(),
            };
            WorkSignOut {
                attempts,
                ..WorkSignOut::new("bob@contoso.example")
            }
            .save(&change.request())
            .unwrap();
            change
        }

        fn request(&self) -> PathBuf {
            self.folder.path().join("sign-out-pending-work")
        }

        fn context_path(&self) -> PathBuf {
            self.folder.path().join("account-context.json")
        }

        fn save_context(&self, context: TeamsContext, email: &str) {
            let context = AccountContext {
                context,
                account_key: email.to_owned(),
                personal_account: None,
            };
            context.save(&self.context_path()).unwrap();
        }

        /// The notice of a start, and whether it removed anything. `left` could not be removed.
        fn start(&self, left: &[&str]) -> (Option<&'static str>, bool) {
            let mut removed = false;
            let notice =
                super::finish_account_change_with(&self.request(), &self.context_path(), || {
                    removed = true;
                    left.iter().map(|path| (*path).to_owned()).collect()
                });
            (notice, removed)
        }

        fn signs_in_with(&self) -> Option<(TeamsContext, String)> {
            let path = self.context_path();
            path.is_file().then(|| {
                let context = AccountContext::load(&path);
                (context.context, context.account_key)
            })
        }
    }

    #[test]
    fn the_typed_email_signs_in_once_the_work_account_is_gone() {
        let bob = Some((TeamsContext::Work, "bob@contoso.example".to_owned()));
        let change = Change::new(0);
        assert_eq!(
            change.start(&["cache"]),
            (Some("sign_out.incomplete"), true)
        );
        assert_eq!(
            change.signs_in_with(),
            None,
            "it must not meet the old account"
        );
        assert_eq!(change.start(&[]), (None, true));
        assert_eq!(change.signs_in_with(), bob);
        assert!(!change.request().exists());
        assert_eq!(change.start(&[]), (None, false));
    }

    #[test]
    fn the_third_start_gives_up_and_the_prompt_asks_again() {
        let change = Change::new(2);
        assert_eq!(change.start(&["cache"]), (Some("sign_out.given_up"), true));
        assert!(!change.request().exists());
        assert_eq!(change.signs_in_with(), None);
    }

    #[test]
    fn a_request_that_was_given_up_removes_nothing_any_more() {
        let change = Change::new(3);
        assert_eq!(change.start(&[]), (None, false));
        assert_eq!(change.signs_in_with(), None);
        assert!(!change.request().exists());
    }

    #[test]
    fn a_later_sign_in_counts_even_when_its_save_was_interrupted() {
        let change = Change::new(1);
        change.save_context(TeamsContext::Work, "");
        let backup = change.context_path().with_extension("json.bak");
        std::fs::rename(change.context_path(), backup).unwrap();
        assert_eq!(change.start(&[]), (None, false));
    }

    #[test]
    fn a_context_that_cannot_be_saved_counts_as_a_failed_start() {
        let change = Change::new(1);
        std::fs::create_dir(change.context_path()).unwrap();
        assert_eq!(change.start(&[]), (Some("sign_out.incomplete"), true));
        assert_eq!(change.start(&[]).0, Some("sign_out.given_up"));
        assert!(!change.request().exists());
    }

    #[test]
    fn a_request_never_removes_a_later_work_sign_in() {
        let change = Change::new(1);
        change.save_context(TeamsContext::Work, "");
        assert_eq!(change.start(&[]), (None, false));
        assert!(!change.request().exists());

        // One that can be neither read nor deleted is as harmless.
        std::fs::create_dir(change.request()).unwrap();
        assert_eq!(change.start(&[]), (None, false));
    }

    #[test]
    fn a_personal_account_chosen_since_stays_while_the_work_account_goes() {
        let change = Change::new(1);
        change.save_context(TeamsContext::Personal, "ada@example.test");
        assert_eq!(change.start(&[]), (None, true));
        assert_eq!(
            change.signs_in_with(),
            Some((TeamsContext::Personal, "ada@example.test".to_owned()))
        );
    }

    #[test]
    fn a_personal_choice_forgets_the_work_email_typed_before() {
        let change = Change::new(0);
        change.save_context(TeamsContext::Personal, "ada@example.test");
        assert_eq!(
            change.start(&["cache"]),
            (Some("sign_out.incomplete"), true)
        );
        std::fs::remove_file(change.context_path()).unwrap();
        assert_eq!(change.start(&[]), (None, true));
        assert_eq!(change.signs_in_with(), None, "the prompt asks");
    }

    #[cfg(unix)]
    #[test]
    fn the_home_cache_stays_while_anything_else_cannot_be_removed() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().unwrap();
        let locked = root.path().join("locked");
        let data = root.path().join("data");
        std::fs::create_dir_all(locked.join("profile")).unwrap();
        std::fs::create_dir(&data).unwrap();
        std::fs::write(data.join("cache.sqlite3"), b"x").unwrap();
        let profiles = [locked.join("profile")];
        let set_mode = |mode| {
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        set_mode(0o500);
        let failed = super::remove_work_files(&profiles, &data, Instant::now(), || Ok(()));
        set_mode(0o700);
        assert_eq!(failed.len(), 1);
        assert!(data.join("cache.sqlite3").exists());
        let images = data.join("images");
        std::fs::create_dir(&images).unwrap();
        std::fs::write(images.join("photo"), b"x").unwrap();
        std::fs::set_permissions(&images, std::fs::Permissions::from_mode(0o500)).unwrap();
        let failed = super::remove_work_files(&profiles, &data, Instant::now(), || Ok(()));
        std::fs::set_permissions(&images, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(failed.len(), 1);
        assert!(data.join("cache.sqlite3").exists());
        let failed = super::remove_work_files(&profiles, &data, Instant::now(), || Ok(()));
        assert!(failed.is_empty() && !data.join("cache.sqlite3").exists());
    }

    #[test]
    fn a_folder_that_cannot_be_listed_is_not_a_finished_removal() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("missing");
        let failed = super::remove_work_files(&[], &missing, Instant::now(), || Ok(()));
        assert_eq!(failed.len(), 1);
    }

    #[test]
    fn a_broken_request_removes_nothing() {
        let change = Change::new(0);
        std::fs::write(change.request(), "{").unwrap();
        assert_eq!(change.start(&[]), (Some("sign_out.given_up"), false));
        assert!(!change.request().exists());
    }

    #[test]
    fn signing_out_of_everything_forgets_the_email_typed_before() {
        let folder = tempfile::tempdir().unwrap();
        let (work, _) = super::leave_request(folder.path(), Some("bob@contoso.example")).unwrap();
        assert!(work.is_file() && !folder.path().join("sign-out-pending").exists());
        let (both, _) = super::leave_request(folder.path(), None).unwrap();
        assert!(both.is_file());
        assert!(account_paths(folder.path()).contains(&work));
    }

    #[test]
    fn a_failed_restart_keeps_the_request_of_an_earlier_change() {
        let change = Change::new(1);
        let before = std::fs::read(change.request()).unwrap();
        let ask = || super::leave_request(change.folder.path(), Some("eve@contoso.example"));
        let (request, earlier) = ask().unwrap();
        super::take_back(&request, earlier).unwrap();
        assert_eq!(std::fs::read(&request).unwrap(), before);
        std::fs::remove_file(&request).unwrap();
        let (request, earlier) = ask().unwrap();
        super::take_back(&request, earlier).unwrap();
        assert!(!request.exists());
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

    #[cfg(unix)]
    #[test]
    fn reports_what_could_not_be_removed() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().unwrap();
        let locked = root.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        let inside = locked.join("cache.sqlite3");
        std::fs::write(&inside, b"x").unwrap();
        let free = root.path().join("orgs.json");
        std::fs::write(&free, b"{}").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        let left = remove_all(&[inside.clone(), free.clone()], Instant::now());
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!free.exists());
        let left: Vec<_> = left.into_iter().map(|(path, _)| path).collect();
        assert_eq!(left, [inside]);
    }
}
