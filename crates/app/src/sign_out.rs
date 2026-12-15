//! Sign out from the account menu, as in Teams.
//!
//! The session lives in the sign-in browser profile (ADR 0003), and the account's chats, drafts
//! and local settings live in the cache databases. Neither can be removed while this process
//! holds them, so signing out leaves a marker file and restarts. The next start removes the
//! profile and the account's files before it opens anything, then shows the sign-in as on a
//! first start. During a call the app hangs up first, like quitting does.
//!
//! The cold-start prompt asks for the same sign-out when another work email than the signed-in
//! account's was typed (ADR 0031). That one removes the work account alone and then signs in
//! with the typed email.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use app_base::ui_locale::{tr, tr_with};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::*;
use store::account::Account;

use crate::app_state::{AppState, ColdStartAccountChange};

/// Left in the data folder by a sign-out; the next start removes the account and then this file.
const MARKER_FILE: &str = "sign-out-pending";
/// First word of the marker of a sign-out that removes the work account alone. The attempt
/// number follows it.
const WORK_ONLY: &str = "work";
/// First word of that marker before its first start. The work email the start signs in with
/// follows it.
const NEXT_EMAIL: &str = "work-email";
/// The entries of [`ACCOUNT_ENTRIES`] that go with the work account. `images` is the picture
/// cache of both contexts: what the personal context had in it loads again.
const WORK_ENTRIES: [&str; 4] = [
    app_base::orgs::ORGS_FILE,
    app_base::account_context::OS_SSO_REFUSED_FILE,
    "images",
    "banners",
];
#[cfg(any(target_os = "linux", target_os = "macos"))]
const BOTH_CONTEXTS: [app_base::account_context::TeamsContext; 2] = [
    app_base::account_context::TeamsContext::Work,
    app_base::account_context::TeamsContext::Personal,
];
/// Account files and folders in the data folder, besides the cache databases. Both contexts are
/// covered: a personal sign-in keeps its images and its `account-context.json` too.
const ACCOUNT_ENTRIES: [&str; 7] = [
    app_base::orgs::ORGS_FILE,
    app_base::account_context::CONTEXT_FILE,
    app_base::account_context::OS_SSO_REFUSED_FILE,
    "images",
    "images-personal",
    "banners",
    crate::views::image_viewer::PICTURE_FOLDER,
];
/// The WebView2 profiles of both contexts, in the data folder (Windows has no managed
/// Chromium profile). Must match `WEBVIEW_FOLDER` in `crates/app/src/main.rs`.
#[cfg(any(windows, test))]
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
/// How long the marker of a finished sign-out may stay locked before the start gives up on it.
const RETIRE_WAIT: Duration = Duration::from_secs(2);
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

/// Asks before the work email typed at the cold-start prompt replaces the account that is
/// signed in on this device. A yes signs that account out, and the next start signs in with the
/// typed email. Without a yes nothing changes and the prompt takes another email. The personal
/// context stays signed in either way.
pub fn confirm_account_change(
    state: &Entity<AppState>,
    change: ColdStartAccountChange,
    window: &mut Window,
    cx: &mut App,
) {
    if custom_session(std::env::args()) {
        state.update(cx, |state, cx| {
            state.adopt_cold_start_work_email(&change.typed, cx)
        });
        return;
    }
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
        description = format!(
            "{}\n\n{description}",
            tr_with("sign_out.other_account", &accounts)
        );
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

/// Hangs up a running call and waits for it to end, then restarts into the sign-out.
/// `next_email` is the work email the next start signs in with; without one it asks.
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
    let result = marker_path(&state.read(cx).account)
        .ok_or_else(|| std::io::Error::other("no data folder"))
        .and_then(|marker| {
            if let Some(parent) = marker.parent() {
                std::fs::create_dir_all(parent)?;
            }
            // The email travels in the marker and nowhere else: saved as the account context
            // now, it would meet the old session if this restart or the removal failed.
            // A marker that is there but cannot be read may ask for both contexts: it must not
            // be narrowed, so this sign-out waits for it.
            let unfinished = match std::fs::read_to_string(&marker) {
                Ok(text) => Some(text),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            };
            let pending = Pending::after(unfinished.as_deref(), next_email);
            write_marker(&marker, &pending)?;
            // A context saved before this yes, as at a prompt held by a retry, is an older
            // choice: the typed email must not give way to it once the removal is done.
            if pending.next_email.is_some() {
                app_base::account_context::clear_and_skip_profile_detection(
                    &state.read(cx).account,
                );
            }
            // For the typed work email the restart takes the account alone, as the prompt's own
            // relaunch does: `--personal` would put the personal context in its place.
            let arguments = match pending.next_email {
                Some(_) => store::account::process()
                    .arguments()
                    .into_iter()
                    .map(Into::into)
                    .collect(),
                None => app_base::start_flags::current_restart_arguments(),
            };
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
            // start would remove the account unasked: take the marker back, or put back the one
            // of a sign-out that had not finished.
            if spawned.is_err() {
                let _ = match &unfinished {
                    Some(text) => write_marker(&marker, &Pending::read(text)),
                    None => std::fs::remove_file(&marker),
                };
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

fn marker_path(account: &Account) -> Option<PathBuf> {
    account
        .data_local_dir()
        .map(|folder| folder.join(MARKER_FILE))
}

/// What the start's [`finish_pending`] did.
#[derive(Debug, Default)]
pub struct Finished {
    /// The text key of the notice the window shows.
    pub notice: Option<&'static str>,
    /// A later start retries the sign-out. This one asks for an email instead of signing in:
    /// that retry would remove a sign-in made now.
    pub left_to_retry: bool,
}

/// Whether the marker asks a later start to retry, after the start's `notice`. A sign-out
/// given up is not retried, whatever stays on disk, and a marker that cannot be read does not
/// hold the prompt either, or one that stays unreadable would hold it at every start.
fn left_to_retry(marker: &Path, notice: Option<&str>) -> bool {
    notice != Some("sign_out.given_up")
        && std::fs::read_to_string(marker)
            .is_ok_and(|text| Pending::read(&text).attempts < MAX_ATTEMPTS)
}

/// Runs at start, before the store, the orgs and the sign-in browser open: after a sign-out,
/// removes the session and the account's files of both contexts, or of the work context alone
/// when the marker says so. Linux and macOS find their sign-in browser profiles themselves,
/// Windows the WebView2 folders.
///
/// When something cannot be removed the marker stays, so the next start tries again (up to
/// [`MAX_ATTEMPTS`] starts).
pub fn finish_pending(account: &Account) -> Finished {
    let Some(marker) = marker_path(account).filter(|marker| marker.exists()) else {
        return Finished::default();
    };
    let Some(data_dir) = marker.parent() else {
        return Finished::default();
    };
    let notice = finish_pending_with(
        &marker,
        |work_only| remove_account(account, data_dir, work_only),
        |email| app_base::account_context::after_work_account_removed(account, email),
    );
    Finished {
        notice,
        left_to_retry: left_to_retry(&marker, notice),
    }
}

/// The marker's part of [`finish_pending`]. `remove` removes the account, or its work context
/// alone, and returns what it could not remove. `work_removed` runs once the work context alone
/// is gone, with the work email the start signs in with when the marker still knew it.
fn finish_pending_with(
    marker: &Path,
    remove: impl FnOnce(bool) -> Vec<String>,
    work_removed: impl FnOnce(Option<&str>),
) -> Option<&'static str> {
    let text = match read_marker(marker) {
        Ok(text) => text,
        Err(error) => {
            // Unread, the marker could ask for less than both contexts: remove nothing.
            app_base::diagnostics::record(format!(
                "sign-out: marker unreadable, nothing removed: {error}"
            ));
            return Some("sign_out.incomplete");
        }
    };
    let pending = Pending::read(&text);
    if pending.attempts >= MAX_ATTEMPTS {
        // Only a marker that outlived a finished or a given-up removal counts this far:
        // removing again would take the sign-in made since.
        let _ = retire(marker);
        app_base::diagnostics::record("sign-out: given up, the marker outlived its removal");
        return Some("sign_out.given_up");
    }
    let attempt = pending.attempts.saturating_add(1);
    app_base::diagnostics::record(format!("sign-out: finishing, attempt {attempt}"));
    let failed = remove(pending.work_only);
    if failed.is_empty() {
        app_base::diagnostics::record("sign-out: account removed from this device");
        // A marker that stays removes the next sign-in at the start after it. It counts this
        // start then, so [`MAX_ATTEMPTS`] ends that, and loses the email: kept, the next start
        // would sign in with it.
        let retired = retire_or_count(marker, pending.work_only, attempt);
        if !pending.work_only {
            return retired.err().map(|_| "sign_out.incomplete");
        }
        // The email is saved only here and only once the marker is gone. Earlier it could meet
        // the old account's session or cache.
        let email = pending.next_email.as_deref().filter(|_| retired.is_ok());
        work_removed(email);
        return retired.err().map(|_| "sign_out.incomplete");
    }
    let failed = failed.join("; ");
    let retry = Pending {
        attempts: attempt,
        work_only: pending.work_only,
        next_email: None,
    };
    if attempt < MAX_ATTEMPTS && write_marker(marker, &retry).is_ok() {
        app_base::diagnostics::record(format!("sign-out: tries again on the next start: {failed}"));
        return Some("sign_out.incomplete");
    }
    let _ = retire_or_count(marker, pending.work_only, MAX_ATTEMPTS);
    app_base::diagnostics::record(format!("sign-out: given up: {failed}"));
    Some("sign_out.given_up")
}

/// Removes the marker. One that stays is written again with `attempts` starts counted and
/// without the email, so [`MAX_ATTEMPTS`] still ends it.
fn retire_or_count(marker: &Path, work_only: bool, attempts: u32) -> std::io::Result<()> {
    retire_or_count_with(marker, work_only, attempts, retire)
}

fn retire_or_count_with(
    marker: &Path,
    work_only: bool,
    attempts: u32,
    retire: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let retired = retire(marker);
    if let Err(error) = &retired {
        app_base::diagnostics::record(format!("sign-out: marker not removed: {error}"));
        let counted = Pending {
            attempts,
            work_only,
            next_email: None,
        };
        if let Err(error) = write_marker(marker, &counted) {
            app_base::diagnostics::record(format!("sign-out: marker not counted: {error}"));
        }
    }
    retired
}

fn attempts(marker_text: &str) -> u32 {
    marker_text.trim().parse().unwrap_or(0)
}

/// Reads the marker, retrying a moment: a scanner may hold it at start. Unread, the start would
/// sign in, and the next one would remove that sign-in.
fn read_marker(marker: &Path) -> std::io::Result<String> {
    let deadline = Instant::now() + RETIRE_WAIT;
    loop {
        match std::fs::read_to_string(marker) {
            Err(error)
                if error.kind() != std::io::ErrorKind::NotFound && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            read => return read,
        }
    }
}

/// Removes the marker, retrying a moment as the account's own files are: a scanner may still
/// hold it after the read.
fn retire(marker: &Path) -> std::io::Result<()> {
    match remove_all(&[marker.to_path_buf()], Instant::now() + RETIRE_WAIT).pop() {
        Some((_, error)) => Err(error),
        None => Ok(()),
    }
}

/// Writes the marker whole or not at all: a marker cut short would ask the next start for
/// another removal than the one confirmed.
fn write_marker(marker: &Path, pending: &Pending) -> std::io::Result<()> {
    let staged = marker.with_extension("new");
    std::fs::write(&staged, pending.text())?;
    std::fs::rename(&staged, marker).inspect_err(|_| {
        let _ = std::fs::remove_file(&staged);
    })
}

/// What the marker asks of the next start. An ordinary sign-out leaves it empty, and a start
/// that could not finish writes the number of its attempt. The sign-out for another work email
/// writes `work-email <email>`, and `work <attempt>` once a start could not finish. Asked again
/// after such a start it writes `work-email <email> <attempt>`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Pending {
    /// The starts that already tried.
    attempts: u32,
    /// Only the work account goes. The personal context stays signed in.
    work_only: bool,
    /// The work email the start signs in with once the work account is gone. Only the first
    /// start has it: one that could not finish asks for an email, like any sign-out.
    next_email: Option<String>,
}

impl Pending {
    fn first(next_email: Option<&str>) -> Pending {
        Pending {
            attempts: 0,
            work_only: next_email.is_some(),
            next_email: next_email.map(str::to_owned),
        }
    }

    /// What a confirmed sign-out leaves for the next start, `unfinished` being the text of a
    /// marker that is still there. A sign-out of both contexts that has not finished stays
    /// one: the question for another work email must not narrow it to the work account.
    /// The starts that tried count on, or a sign-out that keeps failing would never be given
    /// up while each start asks again.
    fn after(unfinished: Option<&str>, next_email: Option<&str>) -> Pending {
        match unfinished.map(Pending::read) {
            // One past the limit is given up and asks for nothing any more.
            Some(pending) if !pending.work_only && pending.attempts < MAX_ATTEMPTS => Pending {
                attempts: pending.attempts,
                ..Pending::first(None)
            },
            Some(pending) if pending.attempts < MAX_ATTEMPTS && next_email.is_some() => Pending {
                attempts: pending.attempts,
                ..Pending::first(next_email)
            },
            _ => Pending::first(next_email),
        }
    }

    /// The same sign-out without the email it signs in with.
    fn work_only(self) -> Pending {
        Pending {
            work_only: true,
            next_email: None,
            ..self
        }
    }

    /// Only an empty marker or a bare attempt number signs out both contexts. Text that is
    /// neither, as from a write cut short, removes the work context alone: the narrower
    /// removal loses nothing that was not confirmed.
    fn read(marker_text: &str) -> Pending {
        let text = marker_text.trim();
        let (word, rest) = text.split_once(' ').unwrap_or((text, ""));
        match word {
            NEXT_EMAIL => {
                let (email, tried) = rest.trim().split_once(' ').unwrap_or((rest.trim(), ""));
                Pending {
                    attempts: attempts(tried),
                    work_only: true,
                    next_email: Some(email.to_owned()).filter(|email| !email.is_empty()),
                }
            }
            WORK_ONLY => Pending {
                attempts: attempts(rest),
                work_only: true,
                next_email: None,
            },
            _ if text.is_empty() || text.parse::<u32>().is_ok() => Pending {
                attempts: attempts(text),
                work_only: false,
                next_email: None,
            },
            _ => Pending::first(None).work_only(),
        }
    }

    fn text(&self) -> String {
        match (&self.next_email, self.work_only) {
            (Some(email), _) if self.attempts == 0 => format!("{NEXT_EMAIL} {email}"),
            (Some(email), _) => format!("{NEXT_EMAIL} {email} {}", self.attempts),
            (None, true) => format!("{WORK_ONLY} {}", self.attempts),
            (None, false) if self.attempts == 0 => String::new(),
            (None, false) => self.attempts.to_string(),
        }
    }
}

/// Removes the session and the account's files: of both contexts, or with `work_only` those of
/// the work context alone. Returns what could not be removed.
fn remove_account(account: &Account, data_dir: &Path, work_only: bool) -> Vec<String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let contexts: &[app_base::account_context::TeamsContext] = if work_only {
        &[app_base::account_context::TeamsContext::Work]
    } else {
        &BOTH_CONTEXTS
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let running = stop_sign_in_browsers(account, contexts);
        if !running.is_empty() {
            // A running browser keeps the old session and signs the app back in, so removing
            // the caches now would only lose them again: leave everything for the next start.
            return running
                .into_iter()
                .map(|error| format!("sign-in browser still running: {error}"))
                .collect();
        }
    }
    let listed = |data_dir: &Path| {
        removed_paths(data_dir, work_only)
            .map_err(|error| vec![format!("{}: cannot list: {error}", data_dir.display())])
    };
    match listed(data_dir) {
        Ok(paths) => remove_calendar_credentials(&paths),
        Err(failed) => return failed,
    }
    // Listed after the caches were read: opening one may have left its journal files.
    let mut targets = match listed(data_dir) {
        Ok(paths) => paths,
        Err(failed) => return failed,
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    targets.extend(browser_profiles(account, contexts));
    #[cfg(windows)]
    targets.extend(webview_paths(data_dir, work_only));
    #[allow(unused_mut)]
    let mut failed: Vec<String> = remove_all(&targets, Instant::now() + REMOVE_WAIT)
        .into_iter()
        .map(|(path, error)| format!("{}: {error}", path.display()))
        .collect();
    // Part of the removal: unwritten, OS single sign-on would sign the Windows account in after
    // the start that asks for the email relaunches. The next start tries again.
    #[cfg(windows)]
    if work_only
        && let Err(error) = app_base::account_context::first_sign_in_without_os_sso(account)
    {
        failed.push(format!("OS single sign-on not turned off: {error}"));
    }
    failed
}

/// The WebView2 profiles a sign-out removes: both, or with `work_only` the work one.
#[cfg(any(windows, test))]
fn webview_paths(data_dir: &Path, work_only: bool) -> Vec<PathBuf> {
    // The work folder is the first of the two.
    WEBVIEW_FOLDERS
        .iter()
        .take(if work_only { 1 } else { WEBVIEW_FOLDERS.len() })
        .map(|name| data_dir.join(name))
        .collect()
}

/// The account's files and folders in the data folder. Logs, crash reports and caches that
/// are not the account's (sounds, backgrounds) stay. A folder that cannot be listed is an
/// error, not an empty folder: a cache left unlisted would meet the next sign-in.
fn account_paths(data_dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(data_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(is_account_entry) {
            paths.push(entry.path());
        }
    }
    paths.sort();
    Ok(paths)
}

/// What a sign-out removes from the data folder: the account's files and folders, or with
/// `work_only` those of the work context.
fn removed_paths(data_dir: &Path, work_only: bool) -> std::io::Result<Vec<PathBuf>> {
    let mut paths = account_paths(data_dir)?;
    if work_only {
        paths.retain(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_work_entry)
        });
    }
    Ok(paths)
}

/// The personal cache, `account-context.json` and the unused `images-personal` are not the work
/// context's.
fn is_work_entry(name: &str) -> bool {
    let personal_cache = app_base::account_context::TeamsContext::Personal.database_file();
    WORK_ENTRIES.contains(&name)
        || (cache_suffix(name).is_some() && !name.starts_with(personal_cache))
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
/// files and the MCAS marker of the old tenant. A Flatpak browser's profiles are in its own
/// data folder unless the app runs as a Flatpak too; every known one is cleared, since the user
/// may have switched browsers.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn browser_profiles(
    account: &Account,
    contexts: &[app_base::account_context::TeamsContext],
) -> Vec<PathBuf> {
    let Some(config) = crate::linux_browser::account_browser_config(
        account,
        app_base::account_context::TeamsContext::Work,
    ) else {
        return Vec::new();
    };
    let Some(parent) = config.mode_file.parent() else {
        return Vec::new();
    };
    let flatpak_folders = directories::BaseDirs::new()
        .map(|base| browser::flatpak_profile_folders(base.home_dir()))
        .unwrap_or_default();
    profile_paths(account, contexts, parent, &flatpak_folders)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn profile_paths(
    account: &Account,
    contexts: &[app_base::account_context::TeamsContext],
    parent: &Path,
    flatpak_folders: &[PathBuf],
) -> Vec<PathBuf> {
    contexts
        .iter()
        .flat_map(|context| {
            [
                context.chrome_profile_name(),
                context.firefox_profile_name(),
            ]
        })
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
fn stop_sign_in_browsers(
    account: &Account,
    contexts: &[app_base::account_context::TeamsContext],
) -> Vec<String> {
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
    #[cfg(unix)]
    use std::time::Instant;

    #[cfg(unix)]
    use super::remove_all;
    use super::{account_paths, attempts, custom_session, is_account_entry, remove};

    #[test]
    fn counts_the_starts_that_tried() {
        assert_eq!(attempts(""), 0);
        assert_eq!(attempts("2\n"), 2);
        assert_eq!(attempts("junk"), 0);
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
            "diagnostics.log",
            "crash.log",
            "native-dumps",
            "call-reports",
            "backgrounds",
            "agent-mcp",
            "cachex.sqlite3",
            "cache.sqlite3.bak",
            "sign-out-pending",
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
            .unwrap()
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
            &super::BOTH_CONTEXTS,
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
            &super::BOTH_CONTEXTS,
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

    #[test]
    fn another_work_email_takes_the_work_account_and_leaves_the_personal_context() {
        for name in [
            "cache.sqlite3",
            "cache.sqlite3-wal",
            "cache-aaaa-01.sqlite3",
            "cache-aaaa-01.sqlite3-shm",
            "orgs.json",
            "os-sso-refused",
            "images",
            "banners",
        ] {
            assert!(super::is_work_entry(name), "{name}");
        }
        for name in [
            "cache-personal.sqlite3",
            "cache-personal.sqlite3-wal",
            "images-personal",
            "account-context.json",
            "diagnostics.log",
        ] {
            assert!(!super::is_work_entry(name), "{name}");
        }

        let root = tempfile::tempdir().unwrap();
        for name in [
            "account-context.json",
            "cache-personal.sqlite3",
            "cache.sqlite3",
            "orgs.json",
        ] {
            std::fs::write(root.path().join(name), b"x").unwrap();
        }
        let names = |work_only| -> Vec<String> {
            super::removed_paths(root.path(), work_only)
                .unwrap()
                .iter()
                .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(names(true), ["cache.sqlite3", "orgs.json"]);
        assert_eq!(
            names(false),
            [
                "account-context.json",
                "cache-personal.sqlite3",
                "cache.sqlite3",
                "orgs.json"
            ]
        );
    }

    #[test]
    fn another_work_email_takes_only_the_work_webview_profile() {
        let data = std::path::Path::new("data");
        assert_eq!(
            super::webview_paths(data, true),
            [data.join("WebView2")],
            "the personal session stays"
        );
        assert_eq!(
            super::webview_paths(data, false),
            [data.join("WebView2"), data.join("WebView2-personal")]
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn another_work_email_takes_only_the_work_browser_profiles() {
        let paths = super::profile_paths(
            &store::account::Account::default(),
            &[app_base::account_context::TeamsContext::Work],
            std::path::Path::new("/data"),
            &[],
        );
        assert!(paths.contains(&std::path::PathBuf::from("/data/rusty-teams-chrome")));
        assert!(paths.contains(&std::path::PathBuf::from("/data/rusty-teams-firefox")));
        assert!(
            !paths
                .iter()
                .any(|path| path.display().to_string().contains("personal")),
            "the personal session stays"
        );
    }

    #[test]
    fn the_marker_says_what_the_next_start_removes_and_signs_in_with() {
        use super::Pending;
        let plain = Pending::first(None);
        assert_eq!(plain.text(), "");
        assert_eq!(Pending::read(""), plain);
        // A sign-out that could not finish, as written before this marker had words.
        let retried = Pending::read("2\n");
        assert_eq!((retried.attempts, retried.work_only), (2, false));
        assert_eq!(retried.text(), "2");

        let first = Pending::first(Some("bob@contoso.example"));
        assert_eq!(first.text(), "work-email bob@contoso.example");
        assert_eq!(Pending::read(&first.text()), first);
        assert!(first.work_only);

        let again = Pending::read("work 1");
        assert_eq!(
            (again.attempts, again.work_only, again.next_email.clone()),
            (1, true, None)
        );
        assert_eq!(again.text(), "work 1");
        // A marker cut short, or text no version wrote, stays with the work context: only an
        // empty marker or a bare attempt number removes both.
        for cut in [
            "work-email",
            "work-email ",
            "work",
            "work-e",
            "w",
            "2 x",
            "junk",
        ] {
            let pending = Pending::read(cut);
            assert!(pending.work_only && pending.next_email.is_none(), "{cut}");
        }
    }

    #[test]
    fn the_marker_is_written_whole() {
        use super::Pending;
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("sign-out-pending");
        std::fs::write(&marker, "1").unwrap();
        let pending = Pending::first(Some("bob@contoso.example"));
        super::write_marker(&marker, &pending).unwrap();
        assert_eq!(
            Pending::read(&std::fs::read_to_string(&marker).unwrap()),
            pending
        );
        let names: Vec<_> = std::fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["sign-out-pending"], "no staged copy is left");
    }

    #[test]
    fn an_unfinished_sign_out_of_both_contexts_is_not_narrowed_to_the_work_account() {
        use super::Pending;
        let email = Some("bob@contoso.example");
        // No marker, or one of an earlier question: the work account alone.
        // A full sign-out past the limit, its marker kept by a lock, was given up: it does not
        // widen the question to the personal context.
        // The starts that already tried count on.
        for (unfinished, asked) in [
            (None, "work-email bob@contoso.example"),
            (Some("work 1"), "work-email bob@contoso.example 1"),
            (Some("work 2"), "work-email bob@contoso.example 2"),
            (
                Some("work-email ada@contoso.example 1"),
                "work-email bob@contoso.example 1",
            ),
            (Some("3"), "work-email bob@contoso.example"),
            (Some("work 3"), "work-email bob@contoso.example"),
        ] {
            assert_eq!(
                Pending::after(unfinished, email).text(),
                asked,
                "{unfinished:?}"
            );
        }
        // The ordinary sign-out that could not finish still removes both contexts.
        for (unfinished, asked) in [("", ""), ("1", "1"), ("2", "2")] {
            let pending = Pending::after(Some(unfinished), email);
            assert!(
                !pending.work_only && pending.next_email.is_none(),
                "{unfinished}"
            );
            assert_eq!(pending.text(), asked);
        }
        assert_eq!(Pending::after(None, None).text(), "");
        assert_eq!(Pending::after(Some("work 1"), None).text(), "");
    }

    fn finished(
        marker_text: &str,
        left: &[&str],
    ) -> (
        Option<&'static str>,
        Option<String>,
        Option<bool>,
        Option<Option<String>>,
    ) {
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("sign-out-pending");
        std::fs::write(&marker, marker_text).unwrap();
        let removed = std::cell::Cell::new(None);
        // Outer `Some`: the work context alone went. Inner: the email the start signs in with.
        let work_removed = std::cell::RefCell::new(None);
        let notice = super::finish_pending_with(
            &marker,
            |work_only| {
                removed.set(Some(work_only));
                left.iter().map(|path| (*path).to_owned()).collect()
            },
            |email| *work_removed.borrow_mut() = Some(email.map(str::to_owned)),
        );
        (
            notice,
            std::fs::read_to_string(&marker).ok(),
            removed.get(),
            work_removed.into_inner(),
        )
    }

    #[test]
    fn only_a_finished_removal_signs_in_with_the_typed_email() {
        let email = Some(Some("bob@contoso.example".to_owned()));
        assert_eq!(
            finished("work-email bob@contoso.example", &[]),
            (None, None, Some(true), email)
        );
        // Something of the old account is left: the email must not meet it.
        assert_eq!(
            finished("work-email bob@contoso.example", &["cache.sqlite3"]),
            (
                Some("sign_out.incomplete"),
                Some("work 1".to_owned()),
                Some(true),
                None
            )
        );
        // The retry stays with the work account and asks for an email afterwards. It still
        // reports the work account gone, without an email to save.
        // Asked again after two starts that could not finish: the third is the last.
        assert_eq!(
            finished("work-email bob@contoso.example 1", &["cache.sqlite3"]),
            (
                Some("sign_out.incomplete"),
                Some("work 2".to_owned()),
                Some(true),
                None
            )
        );
        assert_eq!(
            finished("work-email bob@contoso.example 2", &["cache.sqlite3"]),
            (Some("sign_out.given_up"), None, Some(true), None)
        );
        assert_eq!(
            finished("work-email bob@contoso.example 2", &[]),
            (
                None,
                None,
                Some(true),
                Some(Some("bob@contoso.example".to_owned()))
            )
        );
        assert_eq!(
            finished("work 1", &[]),
            (None, None, Some(true), Some(None))
        );
        assert_eq!(
            finished("work 2", &["cache.sqlite3"]),
            (Some("sign_out.given_up"), None, Some(true), None)
        );
    }

    #[test]
    fn an_unreadable_marker_removes_nothing() {
        let root = tempfile::tempdir().unwrap();
        // A folder in its place cannot be read as text.
        let marker = root.path().join("sign-out-pending");
        std::fs::create_dir(&marker).unwrap();
        let notice = super::finish_pending_with(
            &marker,
            |_| panic!("nothing is removed"),
            |_| panic!("no work removal is reported"),
        );
        assert_eq!(notice, Some("sign_out.incomplete"));
        assert!(marker.exists(), "the next start tries again");
    }

    #[test]
    fn an_ordinary_sign_out_removes_both_contexts_and_asks_for_an_email() {
        assert_eq!(finished("", &[]), (None, None, Some(false), None));
        assert_eq!(
            finished("", &["cache.sqlite3"]),
            (
                Some("sign_out.incomplete"),
                Some("1".to_owned()),
                Some(false),
                None
            )
        );
        assert_eq!(
            finished("2", &["cache.sqlite3"]),
            (Some("sign_out.given_up"), None, Some(false), None)
        );
    }

    #[test]
    fn a_start_with_a_sign_out_left_to_retry_does_not_sign_in() {
        use super::left_to_retry;
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("sign-out-pending");
        let incomplete = Some("sign_out.incomplete");
        for text in [
            "1",
            "2",
            "work 1",
            "work 2",
            "work-email bob@contoso.example 1",
        ] {
            std::fs::write(&marker, text).unwrap();
            assert!(left_to_retry(&marker, incomplete), "{text}");
            // Given up, even with its marker kept by a lock: nothing removes a sign-in now.
            assert!(!left_to_retry(&marker, Some("sign_out.given_up")), "{text}");
        }
        for text in ["3", "work 3"] {
            std::fs::write(&marker, text).unwrap();
            assert!(!left_to_retry(&marker, incomplete), "{text}");
        }
        std::fs::remove_file(&marker).unwrap();
        assert!(!left_to_retry(&marker, None), "finished");
        // A marker that cannot be read would hold every start.
        std::fs::create_dir(&marker).unwrap();
        assert!(!left_to_retry(&marker, incomplete), "unreadable");
    }

    #[cfg(windows)]
    #[test]
    fn a_marker_held_a_moment_is_still_read() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("sign-out-pending");
        std::fs::write(&marker, "work 1").unwrap();
        // Shared with nobody, as a scanner may open it.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&marker)
            .unwrap();
        assert!(std::fs::read_to_string(&marker).is_err());
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(held);
        });
        assert_eq!(super::read_marker(&marker).unwrap(), "work 1");
        release.join().unwrap();
    }

    #[test]
    fn a_marker_that_stays_is_counted_without_the_email() {
        use super::{MAX_ATTEMPTS, retire_or_count_with};
        use std::path::Path;
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("sign-out-pending");
        let stays = |_: &Path| Err(std::io::Error::other("locked"));
        for (text, work_only, attempts, counted) in [
            ("work-email bob@contoso.example", true, 1, "work 1"),
            ("", false, 1, "1"),
            ("work 2", true, MAX_ATTEMPTS, "work 3"),
            ("2", false, MAX_ATTEMPTS, "3"),
        ] {
            std::fs::write(&marker, text).unwrap();
            assert!(retire_or_count_with(&marker, work_only, attempts, stays).is_err());
            assert_eq!(std::fs::read_to_string(&marker).unwrap(), counted, "{text}");
        }
    }

    #[test]
    fn a_marker_that_outlived_the_removal_stops_at_the_limit() {
        // Only a finished or given-up removal whose marker could not be removed counts to the
        // limit. The next start removes nothing more: that would be the sign-in made since.
        for marker in ["work 3", "3"] {
            assert_eq!(
                finished(marker, &[]),
                (Some("sign_out.given_up"), None, None, None),
                "{marker}"
            );
        }
    }

    #[test]
    fn a_folder_that_cannot_be_listed_is_not_taken_for_an_empty_one() {
        let root = tempfile::tempdir().unwrap();
        assert!(
            account_paths(&root.path().join("missing"))
                .unwrap()
                .is_empty()
        );
        // A file where the data folder should be cannot be listed.
        let file = root.path().join("data");
        std::fs::write(&file, b"x").unwrap();
        assert!(account_paths(&file).is_err());
        assert!(super::removed_paths(&file, true).is_err());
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
