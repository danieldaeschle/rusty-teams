//! Sign out from the account menu, as in Teams.
//!
//! The session lives in the sign-in browser profile (ADR 0003), and the account's chats, drafts
//! and local settings live in the cache databases. Neither can be removed while this process
//! holds them, so signing out leaves a marker file and restarts. The next start removes the
//! profile and the account's files before it opens anything, then shows the sign-in as on a
//! first start. During a call the app hangs up first, like quitting does.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use app_base::diagnostics::SessionDiagnostics;
use app_base::ui_locale::{tr, tr_with};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::*;
use store::account::Account;

use crate::app_state::AppState;

/// Left in the data folder by a sign-out; the next start removes the account and then this file.
/// Count-only, so an older build that parses the whole file as an integer still retries a full
/// wipe instead of treating leftover profile paths as attempt zero.
const MARKER_FILE: &str = "sign-out-pending";
/// Left beside the marker when the account is not the only one loaded: once its sign-out has
/// finished, the start closes it and takes it off the account list instead of asking to sign in.
const LEAVE_FILE: &str = "sign-out-leaves-list";
/// Leftover Flatpak/snap profile paths still to stop and erase. Older builds ignore this file.
const LEFTOVER_FILE: &str = "sign-out-pending-profiles";
/// Account files and folders in the data folder, besides the cache databases. Both contexts are
/// covered: a personal sign-in keeps its images and its `account-context.json` too.
const ACCOUNT_ENTRIES: [&str; 15] = [
    app_base::orgs::ORGS_FILE,
    state::account_context::CONTEXT_FILE,
    "account-context.json.tmp",
    "account-context.json.bak",
    state::account_context::OS_SSO_REFUSED_FILE,
    "images",
    "images-personal",
    "banners",
    crate::views::image_viewer::PICTURE_FOLDER,
    app_base::diagnostics::DIAGNOSTICS_FILE,
    "diagnostics.log.1",
    "diagnostics.log.2",
    app_base::support::CALL_REPORTS_DIR,
    app_base::support::CALL_DUMPS_DIR,
    app_base::support::SUPPORT_BUNDLES_DIR,
];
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

/// Asks before signing out the account of `state`, the one whose menu or settings row was used;
/// the dialog says what goes away and that a call ends. The restart quits the whole app, so a
/// call in any loaded account ends, but only this account is signed out.
pub fn confirm(state: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let unavailable = if state.read(cx).mode.demo {
        Some("sign_out.demo")
    } else if custom_session(std::env::args()) {
        Some("sign_out.custom_session")
    } else {
        None
    };
    if let Some(key) = unavailable {
        // Settings may ask for an account the window does not show: the window's shows it.
        let shown = crate::loaded_accounts::handle(cx)
            .and_then(|accounts| accounts.read(cx).shown(cx))
            .unwrap_or_else(|| state.clone());
        shown.update(cx, |state, cx| state.raise_notice(tr(key), None, cx));
        return;
    }
    let state = state.clone();
    let app = [("app", app_base::APP_NAME)];
    let mut description = tr_with("sign_out.body", &app);
    if call_to_end(&state, cx).is_some() {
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

fn custom_session(arguments: impl IntoIterator<Item = String>) -> bool {
    arguments
        .into_iter()
        .any(|argument| CUSTOM_SESSION_FLAGS.contains(&argument.as_str()))
}

/// The org whose call the sign-out's restart ends: `state`'s own, else any loaded org's, as
/// one call runs at a time across accounts.
fn call_to_end(state: &Entity<AppState>, cx: &App) -> Option<Entity<AppState>> {
    std::iter::once(state.clone())
        .chain(crate::loaded_accounts::all_states(cx))
        .find(|state| state.read(cx).in_call())
}

/// Hangs up a running call, in whichever account holds it, and waits for it to end, then
/// restarts into the sign-out of `state`'s account.
fn start(state: Entity<AppState>, cx: &mut App) {
    start_with(state, restart, cx);
}

fn start_with(state: Entity<AppState>, restart: fn(&Entity<AppState>, &mut App), cx: &mut App) {
    let Some(call) = call_to_end(&state, cx) else {
        restart(&state, cx);
        return;
    };
    call.update(cx, |call, cx| call.hang_up_all(cx));
    let started = Instant::now();
    cx.spawn(async move |cx| {
        loop {
            let waiting = cx.update(|cx| {
                let call = call.read(cx);
                call.in_call() || call.call_reports_awaiting_diagnostics()
            });
            if !waiting || started.elapsed() >= HANG_UP_WAIT {
                break;
            }
            cx.background_executor().timer(HANG_UP_POLL).await;
        }
        cx.update(|cx| restart(&state, cx));
    })
    .detach();
}

fn restart(state: &Entity<AppState>, cx: &mut App) {
    let result = state
        .read(cx)
        .account
        .data_local_dir()
        .ok_or_else(|| std::io::Error::other("no data folder"))
        .and_then(|folder| {
            std::fs::create_dir_all(&folder)?;
            let marker = folder.join(MARKER_FILE);
            std::fs::write(&marker, b"")?;
            let slot = crate::loaded_accounts::slot_of(state, cx);
            crate::loaded_accounts::forget_inactive_orgs(&slot, cx);
            let leaves = leave_list_after(state, &folder, cx).unwrap_or_else(|error| {
                let log = state.read(cx).diagnostics.clone();
                log.record(format!("sign-out: stays on the account list: {error}"));
                false
            });
            let mut arguments = app_base::start_flags::current_restart_arguments();
            if leaves && let Some(name) = slot.as_deref() {
                arguments = without_account(arguments, name);
            }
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
            if spawned.is_err() {
                let _ = std::fs::remove_file(&marker);
                let _ = std::fs::remove_file(folder.join(LEAVE_FILE));
            }
            spawned.map(|_| ())
        });
    match result {
        Ok(()) => cx.quit(),
        Err(error) => {
            let log = state.read(cx).diagnostics.clone();
            log.record(format!("sign-out: restart failed: {error}"));
            let text = tr("notice.generic_detail").replace("%{detail}", &error.to_string());
            state.update(cx, |state, cx| state.raise_notice(text, None, cx));
        }
    }
}

/// The account of `state` signs out while other accounts are loaded: it leaves the account list
/// once its sign-out has finished, and the next start shows another account. The last account
/// stays listed and asks to sign in again. True when it leaves.
fn leave_list_after(
    state: &Entity<AppState>,
    folder: &Path,
    cx: &mut App,
) -> std::io::Result<bool> {
    let slot = crate::loaded_accounts::slot_of(state, cx);
    if !crate::loaded_accounts::others_loaded(&slot, cx) {
        return Ok(false);
    }
    std::fs::write(folder.join(LEAVE_FILE), b"")?;
    crate::loaded_accounts::show_another_at_next_start(&slot, cx);
    Ok(true)
}

/// Signs the account with the data folder `folder` out on its next start, then takes it off the
/// account list, as a sign-out from among several accounts does: for an account closed while the
/// app runs, whose session cannot be removed while this process holds it.
pub fn sign_out_and_leave_in(folder: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    std::fs::write(folder.join(MARKER_FILE), b"")?;
    std::fs::write(folder.join(LEAVE_FILE), b"")
}

/// Whether the account with the data folder `folder` signed out from among several and that
/// sign-out has finished: it leaves the account list now. Asked once: the mark goes. A sign-out
/// that has not finished keeps it for the next start.
pub fn leaves_list_in(folder: &Path) -> bool {
    let leave = folder.join(LEAVE_FILE);
    if !leave.exists() || folder.join(MARKER_FILE).exists() || folder.join(LEFTOVER_FILE).exists() {
        return false;
    }
    let _ = std::fs::remove_file(leave);
    true
}

/// Takes the accounts whose sign-out from among several has finished off the start's `list`,
/// before any of them opens, and returns them. `folder_of` names an account's data folder. One
/// account always stays: the last one asks to sign in again. A shown account that goes leaves
/// the first one shown.
pub fn drop_signed_out(
    list: &mut app_base::accounts::Accounts,
    folder_of: impl Fn(&app_base::accounts::Slot) -> Option<PathBuf>,
) -> Vec<app_base::accounts::Slot> {
    let leaving: Vec<_> = list
        .slots
        .iter()
        .filter(|slot| folder_of(slot).is_some_and(|folder| leaves_list_in(&folder)))
        .cloned()
        .collect();
    let mut gone = Vec::new();
    for slot in leaving {
        if list.slots.len() > 1 && list.remove(&slot) {
            gone.push(slot);
        }
    }
    if !list.slots.contains(&list.shown)
        && let Some(first) = list.slots.first()
    {
        list.shown = first.clone();
    }
    gone
}

/// `arguments` without `--account name`: the restart after signing out that account from among
/// several must not open it again.
fn without_account(arguments: Vec<OsString>, name: &str) -> Vec<OsString> {
    let mut kept = Vec::with_capacity(arguments.len());
    let mut arguments = arguments.into_iter().peekable();
    while let Some(argument) = arguments.next() {
        if argument == store::account::ACCOUNT_FLAG
            && arguments.peek().is_some_and(|value| value == name)
        {
            arguments.next();
            continue;
        }
        if argument == format!("{}={name}", store::account::ACCOUNT_FLAG).as_str() {
            continue;
        }
        kept.push(argument);
    }
    kept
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
    let log = SessionDiagnostics::default();
    log.record(format!("sign-out: finishing, attempt {attempt}"));
    let successor = later_sign_in(marker.is_some(), data_dir);

    if leftover_file.is_some() && leftover.is_empty() && marker.is_none() {
        let failed =
            leftover_read_error.unwrap_or_else(|| "leftover profile list unreadable".to_owned());
        log.record(format!("sign-out: {failed}"));
        if attempt < MAX_ATTEMPTS {
            return Some("sign_out.incomplete");
        }
        if let Some(path) = leftover_path(account) {
            let _ = std::fs::remove_file(path);
        }
        return Some("sign_out.given_up");
    }

    let outcome = if successor {
        log.record("sign-out: leftover profiles skipped, a later sign-in is using this account");
        RemovalOutcome {
            errors: Vec::new(),
            remaining: Vec::new(),
            aborted: false,
        }
    } else if marker.is_none() {
        remove_remaining(&log, &leftover, data_dir)
    } else {
        remove_account(&log, account, data_dir, true)
    };

    let mut remaining = outcome.remaining;
    let mut errors = outcome.errors;
    if !outcome.aborted
        && !successor
        && parsed.remaining.is_empty()
        && leftover.is_empty()
        && let Some(path) = state::account_context::AccountContext::path(account)
        && path.exists()
    {
        errors.push(format!("{}: still present", logged_path(&path, data_dir)));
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
            log.record("sign-out: account removed from this device");
        }
        return None;
    }

    let failed = errors.join("; ");
    if attempt < MAX_ATTEMPTS {
        if !write_leftover(account, attempt, &leftover_remaining) {
            log.record(format!(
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
            log.record(format!("sign-out: tries again on the next start: {failed}"));
            return Some("sign_out.incomplete");
        }
    }
    if let Some(path) = leftover_path(account) {
        let _ = std::fs::remove_file(path);
    }
    if let Some(path) = &marker {
        let _ = std::fs::remove_file(path);
    }
    log.record(format!("sign-out: given up: {failed}"));
    Some("sign_out.given_up")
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
fn remove_account(
    log: &SessionDiagnostics,
    account: &Account,
    data_dir: &Path,
    stop_leftover: bool,
) -> RemovalOutcome {
    #[cfg(windows)]
    let _ = (account, stop_leftover);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let mut held_profiles = Vec::new();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let running = stop_sign_in_browsers(account);
        if !running.is_empty() {
            // A running browser keeps the old session and signs the app back in, so removing
            // the caches now would only lose them again: leave everything for the next start.
            return RemovalOutcome {
                // The process log outlives the account: its errors may name the profile.
                errors: running
                    .iter()
                    .map(|_| "sign-in browser still running".to_owned())
                    .collect(),
                remaining: Vec::new(),
                aborted: true,
            };
        }
        // A leftover Flatpak/snap holder defers only that profile. Account caches still go so a
        // later sign-in is not wiped when the sidecar retries the held profile alone.
        if stop_leftover {
            held_profiles = stop_leftover_profile_browsers(account);
        }
    }
    remove_calendar_credentials(log, &account_paths(data_dir));
    // Listed after the caches were read: opening one may have left its journal files.
    let mut targets = account_paths(data_dir);
    if let Some(path) = state::account_context::AccountContext::path(account)
        && !targets.iter().any(|target| target == &path)
    {
        targets.push(path);
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        targets.extend(browser_profiles(account));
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
    for (path, _) in held_profiles {
        errors.push("leftover profile browser still running".to_owned());
        if path.exists() {
            remaining.push(path);
        }
    }
    for (path, error) in remove_all(&targets, Instant::now() + REMOVE_WAIT) {
        errors.push(format!("{}: {error}", logged_path(&path, data_dir)));
        remaining.push(path);
    }
    RemovalOutcome {
        errors,
        remaining,
        aborted: false,
    }
}

/// Retries only the paths left in the marker: never re-lists account caches.
fn remove_remaining(
    log: &SessionDiagnostics,
    paths: &[PathBuf],
    data_dir: &Path,
) -> RemovalOutcome {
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
    remove_calendar_credentials(log, &targets);
    let mut errors = Vec::new();
    let mut remaining = Vec::new();
    for (path, _) in held {
        errors.push("leftover profile browser still running".to_owned());
        if path.exists() {
            remaining.push(path);
        }
    }
    for (path, error) in remove_all(&targets, Instant::now() + REMOVE_WAIT) {
        errors.push(format!("{}: {error}", logged_path(&path, data_dir)));
        remaining.push(path);
    }
    RemovalOutcome {
        errors,
        remaining,
        aborted: false,
    }
}

/// How the process log names a path that could not be removed: the log outlives the account,
/// so neither its folder nor its browser profile, whose names carry the account's name, shows.
fn logged_path(path: &Path, data_dir: &Path) -> String {
    match path.strip_prefix(data_dir) {
        Ok(inside) => inside.display().to_string(),
        Err(_) => "a sign-in browser profile".to_owned(),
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
fn remove_calendar_credentials(log: &SessionDiagnostics, targets: &[PathBuf]) {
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
    let keyring_log = log.clone();
    std::thread::spawn(move || {
        for accounts in accounts {
            for account in accounts.caldav_accounts {
                if let Err(error) = crate::caldav_credentials::delete_password(&account.id) {
                    keyring_log.record(format!("sign-out: CalDAV password not removed: {error}"));
                }
            }
            for account in accounts.google_accounts {
                if let Err(error) = store::delete_google_refresh_token(&account.id) {
                    keyring_log.record(format!(
                        "sign-out: Google refresh token not removed: {error}"
                    ));
                }
            }
        }
        let _ = sender.send(());
    });
    if receiver.recv_timeout(KEYRING_WAIT).is_err() {
        log.record("sign-out: the keyring did not answer, passwords may stay");
    }
}

/// The managed sign-in browser profiles of both contexts (Chromium and Firefox), their mode
/// files and the MCAS marker of the old tenant. A Flatpak or snap browser's profiles are in
/// its own data folder unless the app runs as a Flatpak too; every known one is cleared, since
/// the user may have switched browsers.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn browser_profiles(account: &Account) -> Vec<PathBuf> {
    use state::account_context::TeamsContext;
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
    for context in [TeamsContext::Work, TeamsContext::Personal] {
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
    profile_paths(account, parent, &extra_folders)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn profile_paths(account: &Account, parent: &Path, flatpak_folders: &[PathBuf]) -> Vec<PathBuf> {
    use state::account_context::TeamsContext;
    [
        TeamsContext::Work.chrome_profile_name(),
        TeamsContext::Work.firefox_profile_name(),
        TeamsContext::Personal.chrome_profile_name(),
        TeamsContext::Personal.firefox_profile_name(),
    ]
    .into_iter()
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
fn stop_sign_in_browsers(account: &Account) -> Vec<String> {
    use state::account_context::TeamsContext;
    let mut errors = Vec::new();
    for context in [TeamsContext::Work, TeamsContext::Personal] {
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
fn stop_leftover_profile_browsers(account: &Account) -> Vec<(PathBuf, String)> {
    use state::account_context::TeamsContext;
    let Some(base) = directories::BaseDirs::new() else {
        return Vec::new();
    };
    let mut folders = browser::flatpak_profile_folders(base.home_dir());
    folders.extend(browser::snap_profile_folders(base.home_dir()));
    let platform = browser::Platform::detect();
    let names = [
        TeamsContext::Work.firefox_profile_name(),
        TeamsContext::Personal.firefox_profile_name(),
        TeamsContext::Work.chrome_profile_name(),
        TeamsContext::Personal.chrome_profile_name(),
    ];
    let mut held = Vec::new();
    for folder in folders {
        for name in names {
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
    use std::ffi::OsString;
    use std::path::PathBuf;
    #[cfg(unix)]
    use std::time::Instant;

    use calling::CallCommand;
    use gpui_kit::{App, Entity, Global, TestAppContext};

    #[cfg(unix)]
    use super::remove_all;
    use super::{
        account_paths, attempts, custom_session, is_account_entry, later_sign_in,
        leftover_profiles, parse_marker, remove, split_outside_data_dir, successor_session_present,
    };
    use crate::app_state::{AppEvent, AppState};
    use crate::loaded_accounts::tests::{FIRST, SECOND, slot, start_call, two_accounts};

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
        ] {
            assert!(is_account_entry(name), "{name}");
        }
    }

    #[test]
    fn logs_and_shared_caches_stay() {
        for name in [
            "app.log",
            "crash.log",
            "native-dumps",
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
    fn the_account_logs_call_reports_and_support_bundles_go() {
        for name in [
            "diagnostics.log",
            "diagnostics.log.2",
            "call-reports",
            "call-dumps",
            "support-bundles",
        ] {
            assert!(is_account_entry(name), "{name}");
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
        assert_eq!(
            names,
            [
                "cache.sqlite3",
                "cache.sqlite3-wal",
                "diagnostics.log",
                "images"
            ]
        );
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

    struct Restarted(Entity<AppState>);

    impl Global for Restarted {}

    fn record_restart(state: &Entity<AppState>, cx: &mut App) {
        cx.set_global(Restarted(state.clone()));
    }

    fn restarted(cx: &mut TestAppContext) -> Option<Entity<AppState>> {
        cx.update(|cx| {
            cx.try_global::<Restarted>()
                .map(|restarted| restarted.0.clone())
        })
    }

    #[gpui_kit::test]
    fn signing_out_one_account_during_a_call_in_another_hangs_up_there_and_signs_out_this_one(
        cx: &mut TestAppContext,
    ) {
        let (_accounts, first, second) = two_accounts(cx);
        let mut control = start_call(&first, cx);
        cx.update(|cx| {
            assert_eq!(super::call_to_end(&second, cx), Some(first.clone()));
            super::start_with(second.clone(), record_restart, cx);
        });
        cx.run_until_parked();
        assert!(matches!(
            control.try_recv_command(),
            Some(CallCommand::Hangup)
        ));
        assert_eq!(restarted(cx), None, "waits for the call to end");

        cx.update(|cx| {
            first.update(cx, |state, cx| {
                state.call = None;
                cx.emit(AppEvent::Call);
            })
        });
        cx.executor().advance_clock(super::HANG_UP_POLL);
        cx.run_until_parked();
        let signed_out = restarted(cx).expect("the sign-out restarts");
        assert_eq!(signed_out, second);
        cx.update(|cx| {
            let slot = crate::loaded_accounts::slot_of(&signed_out, cx);
            assert_eq!(slot.as_deref(), Some(SECOND));
            assert_eq!(
                crate::loaded_accounts::slot_of(&first, cx).as_deref(),
                Some(FIRST)
            );
        });
    }

    #[gpui_kit::test]
    fn the_demo_tells_in_the_shown_account_that_a_sign_out_is_unavailable(cx: &mut TestAppContext) {
        let (_accounts, first, second) = two_accounts(cx);
        let window = cx.add_empty_window();
        window.update(|window, cx| super::confirm(&second, window, cx));
        cx.update(|cx| {
            assert!(
                first.read(cx).notice.is_some(),
                "the window's account tells"
            );
            assert!(second.read(cx).notice.is_none());
        });
    }

    #[gpui_kit::test]
    fn signing_out_without_a_call_restarts_at_once_for_that_account(cx: &mut TestAppContext) {
        let (_accounts, _first, second) = two_accounts(cx);
        cx.update(|cx| {
            assert_eq!(super::call_to_end(&second, cx), None);
            super::start_with(second.clone(), record_restart, cx);
        });
        assert_eq!(restarted(cx), Some(second));
    }

    #[test]
    fn a_signed_out_account_leaves_the_list_only_once_its_sign_out_finished() {
        let folder = tempfile::tempdir().unwrap();
        assert!(!super::leaves_list_in(folder.path()), "no sign-out");
        super::sign_out_and_leave_in(folder.path()).unwrap();
        assert!(!super::leaves_list_in(folder.path()), "not finished yet");
        std::fs::remove_file(folder.path().join(super::MARKER_FILE)).unwrap();
        assert!(super::leaves_list_in(folder.path()));
        assert!(!super::leaves_list_in(folder.path()), "asked once");
    }

    /// Account folders under `root`, the default account's as `default`.
    fn folder_of(root: &std::path::Path) -> impl Fn(&app_base::accounts::Slot) -> Option<PathBuf> {
        let root = root.to_owned();
        move |slot| Some(root.join(slot.as_deref().unwrap_or("default")))
    }

    fn signed_out(root: &std::path::Path, name: &str, finished: bool) {
        let folder = root.join(name);
        super::sign_out_and_leave_in(&folder).unwrap();
        if finished {
            std::fs::remove_file(folder.join(super::MARKER_FILE)).unwrap();
        }
    }

    #[test]
    fn the_start_drops_accounts_signed_out_from_among_several_before_any_opens() {
        let root = tempfile::tempdir().unwrap();
        let mut list = app_base::accounts::Accounts {
            slots: vec![
                None,
                slot("account-2"),
                slot("account-3"),
                slot("account-4"),
            ],
            shown: slot("account-3"),
            ..Default::default()
        };
        signed_out(root.path(), "account-2", false);
        signed_out(root.path(), "account-3", true);
        signed_out(root.path(), "account-4", true);
        let gone = super::drop_signed_out(&mut list, folder_of(root.path()));
        assert_eq!(gone, [slot("account-3"), slot("account-4")]);
        assert_eq!(list.slots, [None, slot("account-2")]);
        assert_eq!(list.shown, None, "the shown one went: the first shows");
        assert!(
            root.path()
                .join("account-2")
                .join(super::LEAVE_FILE)
                .exists(),
            "a sign-out not finished leaves at a later start"
        );
        // Asked once: the next start keeps the list as it is.
        assert!(super::drop_signed_out(&mut list, folder_of(root.path())).is_empty());
    }

    #[test]
    fn the_default_account_leaves_too_and_the_last_account_stays() {
        let root = tempfile::tempdir().unwrap();
        let mut list = app_base::accounts::Accounts {
            slots: vec![None, slot("work")],
            shown: slot("work"),
            ..Default::default()
        };
        signed_out(root.path(), "default", true);
        signed_out(root.path(), "work", true);
        let gone = super::drop_signed_out(&mut list, folder_of(root.path()));
        assert_eq!(gone, [None]);
        assert_eq!((list.slots, list.shown), (vec![slot("work")], slot("work")));
        assert!(
            !root.path().join("work").join(super::LEAVE_FILE).exists(),
            "the last account asks to sign in and leaves no later start"
        );
    }

    #[test]
    fn the_restart_after_leaving_does_not_ask_for_that_account_again() {
        let arguments =
            |values: &[&str]| -> Vec<OsString> { values.iter().map(OsString::from).collect() };
        assert_eq!(
            super::without_account(
                arguments(&["--demo-sync", "--account", "account-3", "--read-only"]),
                "account-3"
            ),
            arguments(&["--demo-sync", "--read-only"])
        );
        assert_eq!(
            super::without_account(arguments(&["--account=account-3"]), "account-3"),
            arguments(&[])
        );
        let other = arguments(&["--account", "work"]);
        assert_eq!(super::without_account(other.clone(), "account-3"), other);
    }

    #[gpui_kit::test]
    fn signing_out_one_of_several_accounts_leaves_the_list_and_another_shows_next(
        cx: &mut TestAppContext,
    ) {
        let list_folder = tempfile::tempdir().unwrap();
        let (_accounts, _first, second, path) =
            crate::loaded_accounts::tests::two_listed_accounts(list_folder.path(), cx);
        cx.update(|cx| crate::loaded_accounts::show_account(slot(SECOND), cx));
        cx.run_until_parked();
        assert_eq!(
            app_base::accounts::Accounts::load(&path).unwrap().shown,
            slot(SECOND)
        );
        let data = tempfile::tempdir().unwrap();
        let leaves = cx.update(|cx| super::leave_list_after(&second, data.path(), cx));
        assert!(leaves.unwrap());
        assert!(data.path().join(super::LEAVE_FILE).exists());
        let saved = app_base::accounts::Accounts::load(&path).unwrap();
        assert_eq!(saved.shown, slot(FIRST));
        assert_eq!(
            saved.slots,
            [slot(FIRST), slot(SECOND)],
            "until it is signed out"
        );
    }

    #[gpui_kit::test]
    fn signing_out_the_only_account_keeps_it_listed(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let accounts = cx.update(|cx| {
            crate::loaded_accounts::install(crate::loaded_accounts::OnExit::default(), cx)
        });
        let only = crate::loaded_accounts::tests::open(&accounts, FIRST, cx);
        let data = tempfile::tempdir().unwrap();
        let leaves = cx.update(|cx| super::leave_list_after(&only, data.path(), cx));
        assert!(!leaves.unwrap());
        assert!(!data.path().join(super::LEAVE_FILE).exists());
    }

    #[test]
    fn the_process_log_names_no_account_folder_or_profile() {
        let data = std::path::Path::new("/data/RustyTeams-account-2");
        assert_eq!(
            super::logged_path(&data.join("cache.sqlite3"), data),
            "cache.sqlite3"
        );
        assert_eq!(
            super::logged_path(
                std::path::Path::new("/home/joe/.local/share/rusty-teams-chrome-account-2"),
                data
            ),
            "a sign-in browser profile"
        );
    }
}
