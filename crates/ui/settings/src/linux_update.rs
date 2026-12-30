//! Release check for every install kind. A Linux copy under `~/.local` asks, then
//! downloads and swaps. Windows downloads quietly from the shell poll. Every other
//! release build — including the single-file Flatpak bundle — opens the release page
//! and leaves the binary in place. A build without a release tag stays quiet.
//! Settings > General uses `updates.enabled` and `updates.nightly`.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use app_base::release_feed::{self, AvailableUpdate, TaggedRelease, UpdateFetchError};
use app_ui_kit::render::{layout_blocks, render_blocks, strip_image_placeholders};
use app_ui_kit::spoken::{announcement, read_news, read_text};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, WindowExt as _, v_flex};
use gpui_kit::*;

use crate::app_state::AppHandle;
use crate::i18n::{tr, tr_args};
use crate::theme;
use crate::updater;
use crate::views::app_hooks;

const ENABLED_META_KEY: &str = "updates.enabled";
const NIGHTLY_META_KEY: &str = "updates.nightly";
/// How often an offer waits for a main window closed into the tray to come back.
const WINDOW_WAIT: Duration = Duration::from_secs(30);
/// How often the progress dialog redraws while downloading.
const PROGRESS_REDRAW: Duration = Duration::from_millis(250);
const DIALOG_WIDTH: f32 = 460.;
const NOTES_MAX_HEIGHT: f32 = 220.;

#[derive(Clone)]
enum Stage {
    Idle,
    Offer(AvailableUpdate),
    Downloading {
        update: AvailableUpdate,
        progress: Arc<AtomicU64>,
    },
    Ready(String),
    Installing,
    Notice(TaggedRelease),
    Failed {
        error: String,
        retry: Option<AvailableUpdate>,
    },
}

struct LinuxUpdates {
    stage: Stage,
    dialog_window: Option<WindowId>,
    dialog_focus: Option<FocusHandle>,
    /// "Not now" holds for this run only; the next start asks again.
    declined: Option<String>,
}

impl Global for LinuxUpdates {}

fn stage(cx: &App) -> Stage {
    cx.try_global::<LinuxUpdates>()
        .map(|updates| updates.stage.clone())
        .unwrap_or(Stage::Idle)
}

fn set_stage(stage: Stage, cx: &mut App) {
    if cx.has_global::<LinuxUpdates>() {
        cx.global_mut::<LinuxUpdates>().stage = stage;
    }
    cx.refresh_windows();
}

fn with_store<R>(cx: &App, read: impl FnOnce(&store::Store) -> R) -> Option<R> {
    cx.try_global::<AppHandle>()
        .map(|handle| read(&handle.0.read(cx).store))
}

/// The periodic check; on by default.
pub fn enabled(cx: &App) -> bool {
    with_store(cx, |store| {
        store.meta(ENABLED_META_KEY).ok().flatten().as_deref() != Some("0")
    })
    .unwrap_or(true)
}

pub fn set_enabled(enabled: bool, cx: &mut App) {
    with_store(cx, |store| {
        let _ = store.set_meta(ENABLED_META_KEY, if enabled { "1" } else { "0" });
    });
    cx.refresh_windows();
}

/// Whether the running build itself is a nightly / pre-release tag.
pub fn running_prerelease() -> bool {
    app_base::version::release_tag().is_some_and(release_feed::is_prerelease_tag)
}

fn nightly_from_store(stored: Option<&str>, running_prerelease: bool) -> bool {
    match stored {
        Some("1") => true,
        Some("0") => false,
        _ => running_prerelease,
    }
}

/// Whether release checks also include nightly and pre-release builds.
/// Uses the shared channel preference beside the staging directory so multiple
/// accounts sharing one executable stay in sync; falls back to the account store
/// and finally to the running build (`true` on nightly, `false` on stable).
pub fn nightly(cx: &App) -> bool {
    if let Some(shared) =
        updater::current_paths().and_then(|paths| release_feed::read_nightly_preference(&paths))
    {
        return shared;
    }
    let default = running_prerelease();
    with_store(cx, |store| {
        let stored = store.meta(NIGHTLY_META_KEY).ok().flatten();
        nightly_from_store(stored.as_deref(), default)
    })
    .unwrap_or(default)
}

/// Removes an already-staged pre-release update from disk when the user opts out of nightlies.
pub fn clear_staged_prerelease() {
    if let Some(paths) = updater::current_paths() {
        release_feed::discard_unallowed_staged(&paths, false);
    }
}

fn tag_allowed_for_preference(tag: &str, prerelease: bool, include_nightlies: bool) -> bool {
    include_nightlies || (!prerelease && !release_feed::is_prerelease_tag(tag))
}

fn tag_allowed(tag: &str, prerelease: bool, cx: &App) -> bool {
    tag_allowed_for_preference(tag, prerelease, nightly(cx))
}

fn is_tracked_dialog_focused(window: &Window, cx: &App) -> bool {
    let Some(updates) = cx.try_global::<LinuxUpdates>() else {
        return false;
    };
    updates.dialog_window == Some(window.window_handle().window_id())
        && updates
            .dialog_focus
            .as_ref()
            .is_some_and(|focus_handle| focus_handle.contains_focused(window, cx))
}

fn close_tracked_dialog(cx: &mut App) {
    let tracked = cx
        .try_global::<LinuxUpdates>()
        .and_then(|updates| updates.dialog_window);
    let Some(window_id) = tracked else {
        return;
    };
    if let Some(window) = crate::main_window::current(cx)
        && window.window_id() == window_id
    {
        let _ = window.update(cx, |_, window, cx| {
            if is_tracked_dialog_focused(window, cx) {
                close_dialog(window, cx);
            }
        });
    } else if cx.has_global::<LinuxUpdates>() {
        cx.global_mut::<LinuxUpdates>().dialog_window = None;
        cx.global_mut::<LinuxUpdates>().dialog_focus = None;
    }
}

fn update_allowed(update: &AvailableUpdate, cx: &App) -> bool {
    nightly(cx) || !update.prerelease
}

/// After a download: an update staged as a pre-release while the user has nightlies off is
/// deleted, even when its tag has no pre-release suffix. Returns whether it was.
pub fn discard_unallowed_staged(cx: &App) -> bool {
    !nightly(cx)
        && updater::current_paths()
            .is_some_and(|paths| release_feed::discard_unallowed_staged(&paths, false))
}

pub fn set_nightly(enabled: bool, cx: &mut App) {
    if let Some(paths) = updater::current_paths() {
        release_feed::write_nightly_preference(&paths, enabled);
    }
    with_store(cx, |store| {
        let _ = store.set_meta(NIGHTLY_META_KEY, if enabled { "1" } else { "0" });
    });
    if !enabled {
        let staged_prerelease = updater::current_paths()
            .is_some_and(|paths| release_feed::staged_is_prerelease(&paths));
        clear_staged_prerelease();
        let drop_stage = match stage(cx) {
            Stage::Offer(update) => update.prerelease,
            Stage::Notice(release) => {
                release.prerelease || release_feed::is_prerelease_tag(&release.tag)
            }
            Stage::Ready(tag) => staged_prerelease || release_feed::is_prerelease_tag(&tag),
            _ => false,
        };
        if drop_stage {
            set_stage(Stage::Idle, cx);
            close_tracked_dialog(cx);
        }
    }
    cx.refresh_windows();
}

/// A build without a release tag (or with updates disabled) does not look.
/// Single-file Flatpak bundles have no repository URL for `flatpak update`, so
/// they check releases and open the release page instead of self-updating.
pub fn checks_releases() -> bool {
    if app_base::updater::updates_disabled() {
        return false;
    }
    app_base::version::release_tag().is_some()
}

/// Linux under `~/.local` and writable macOS `.app` bundles replace themselves after the
/// user agrees. Windows does that quietly from the shell poll, so this module does not
/// download there.
fn installed_release() -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    {
        crate::linux_install::updatable_release()
    }
    #[cfg(target_os = "macos")]
    {
        updater::self_update_allowed().then(app_base::version::running_release)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// Whether any loaded org has a call, not only the shown one.
fn in_call(cx: &App) -> bool {
    app_hooks::loaded_orgs(cx)
        .iter()
        .any(|state| state.read(cx).in_call())
}

/// Lets the installer, which runs in the background, ask right before the swap whether a call
/// began meanwhile.
pub fn ask_before_restart(cx: &mut App) -> impl FnOnce() -> bool + Send + 'static {
    let (ask, asked) = futures_channel::oneshot::channel::<()>();
    let (answer, answered) = std::sync::mpsc::channel();
    cx.spawn(async move |cx| {
        if asked.await.is_ok() {
            answer.send(cx.update(|cx| !in_call(cx))).ok();
        }
    })
    .detach();
    move || ask.send(()).is_ok() && answered.recv().unwrap_or(false)
}

fn declined(cx: &App) -> Option<String> {
    cx.try_global::<LinuxUpdates>()
        .and_then(|updates| updates.declined.clone())
}

fn decline(tag: &str, cx: &mut App) {
    if cx.has_global::<LinuxUpdates>() {
        cx.global_mut::<LinuxUpdates>().declined = Some(tag.to_owned());
    }
}

/// A newer release a previous run downloaded but did not install ("Later").
fn staged_update(running_tag: &str, include_prereleases: bool) -> Option<String> {
    let paths = updater::current_paths()?;
    if !updater::check(&paths) {
        return None;
    }
    release_feed::staged_update(&paths, running_tag, include_prereleases)
}

fn args(name: &str, value: impl Into<String>) -> HashMap<String, String> {
    HashMap::from([(name.to_owned(), value.into())])
}

fn notice(text: String, cx: &mut App) {
    if let Some(handle) = cx.try_global::<AppHandle>() {
        handle
            .0
            .clone()
            .update(cx, |state, cx| state.raise_notice(text, None, cx));
    }
}

fn ensure_state(cx: &mut App) {
    if !cx.has_global::<LinuxUpdates>() {
        cx.set_global(LinuxUpdates {
            stage: Stage::Idle,
            dialog_window: None,
            dialog_focus: None,
            declined: None,
        });
    }
}

/// Starts the periodic check. Windows keeps its own quiet poll.
pub fn start(cx: &mut App) {
    if !checks_releases() || (cfg!(windows) && app_base::release_signature::required()) {
        return;
    }
    ensure_state(cx);
    if let Some(running_tag) = installed_release()
        && let Some(tag) = staged_update(running_tag, nightly(cx))
    {
        set_stage(Stage::Ready(tag), cx);
        show_when_window_is_open(cx);
    }
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(release_feed::FIRST_CHECK_DELAY)
            .await;
        loop {
            let waiting = cx.update(|cx| matches!(stage(cx), Stage::Ready(_)));
            if !waiting && cx.update(|cx| enabled(cx)) {
                cx.update(|cx| check(false, cx));
            }
            cx.background_executor()
                .timer(release_feed::CHECK_INTERVAL)
                .await;
        }
    })
    .detach();
}

/// Looks for a newer release. `manual` (Settings > Check now) also offers a version
/// declined with "Not now" in this run and reports "up to date" and errors.
pub fn check(manual: bool, cx: &mut App) {
    if !checks_releases() {
        return;
    }
    if !app_base::release_signature::required() {
        check_notice(manual, cx);
        return;
    }
    if cfg!(windows) {
        check_windows(manual, cx);
        return;
    }
    let Some(running_tag) = installed_release() else {
        check_notice(manual, cx);
        return;
    };
    ensure_state(cx);
    match stage(cx) {
        Stage::Downloading { .. } | Stage::Ready(_) | Stage::Installing => {
            open_dialog(cx);
            return;
        }
        Stage::Idle | Stage::Offer(_) | Stage::Notice(_) | Stage::Failed { .. } => {}
    }
    if manual {
        notice(tr("install.update_checking"), cx);
    }
    let find = release_feed::find_update(running_tag, nightly(cx), cx);
    cx.spawn(async move |cx| {
        let found = find.await;
        cx.update(|cx| match found {
            Ok(Some(update))
                if update_allowed(&update, cx)
                    && (manual || declined(cx).as_deref() != Some(&update.tag)) =>
            {
                offer(update, cx)
            }
            Ok(Some(_)) if manual => notice(tr("install.up_to_date"), cx),
            Ok(Some(_)) => {}
            Ok(None) if manual => notice(tr("install.up_to_date"), cx),
            Ok(None) => {}
            Err(error) if manual => {
                notice(tr_args("install.update_failed", &args("detail", error)), cx)
            }
            Err(error) => log::warn!("update check failed: {error}"),
        });
    })
    .detach();
}

fn check_windows(manual: bool, cx: &mut App) {
    if !manual && !enabled(cx) {
        return;
    }
    let Some(running_tag) = app_base::version::release_tag() else {
        return;
    };
    let Some(paths) = updater::current_paths() else {
        return;
    };
    if manual {
        notice(tr("install.update_checking"), cx);
    }
    let fetch = release_feed::fetch_update(running_tag, nightly(cx), paths, cx);
    cx.spawn(async move |cx| {
        let found = fetch.await;
        cx.update(|cx| match found {
            Ok(Some(_)) if discard_unallowed_staged(cx) => {
                if manual {
                    notice(tr("install.up_to_date"), cx);
                }
            }
            Ok(Some(tag)) if manual => notice(
                tr_args("install.update_ready_body", &args("version", tag)),
                cx,
            ),
            Ok(_) if manual => notice(tr("install.up_to_date"), cx),
            Ok(_) => {}
            Err(UpdateFetchError::Download(error)) if manual => notice(
                tr_args("install.download_failed", &args("detail", error)),
                cx,
            ),
            Err(UpdateFetchError::Check(error)) if manual => {
                notice(tr_args("install.update_failed", &args("detail", error)), cx)
            }
            Err(error) => log::warn!("update check failed: {error}"),
        });
    })
    .detach();
}

fn check_notice(manual: bool, cx: &mut App) {
    let Some(running_tag) = app_base::version::release_tag() else {
        return;
    };
    ensure_state(cx);
    if matches!(stage(cx), Stage::Notice(_)) {
        open_dialog(cx);
        return;
    }
    if manual {
        notice(tr("install.update_checking"), cx);
    }
    let find = release_feed::find_release(running_tag, nightly(cx), cx);
    cx.spawn(async move |cx| {
        let found = find.await;
        cx.update(|cx| match found {
            Ok(Some(update))
                if tag_allowed(&update.tag, update.prerelease, cx)
                    && (manual || declined(cx).as_deref() != Some(&update.tag)) =>
            {
                set_stage(Stage::Notice(update), cx);
                show_when_window_is_open(cx);
            }
            Ok(Some(_)) if manual => notice(tr("install.up_to_date"), cx),
            Ok(Some(_)) => {}
            Ok(None) if manual => notice(tr("install.up_to_date"), cx),
            Ok(None) => {}
            Err(error) if manual => {
                notice(tr_args("install.update_failed", &args("detail", error)), cx)
            }
            Err(error) => log::warn!("update check failed: {error}"),
        });
    })
    .detach();
}

fn offer(update: AvailableUpdate, cx: &mut App) {
    set_stage(Stage::Offer(update), cx);
    show_when_window_is_open(cx);
}

/// Opens the dialog for the current stage, waiting for the main window if it is
/// closed into the tray and waiting for any active call to end.
fn show_when_window_is_open(cx: &mut App) {
    cx.spawn(async move |cx| {
        while cx.update(|cx| crate::main_window::current(cx).is_none() || in_call(cx)) {
            cx.background_executor().timer(WINDOW_WAIT).await;
        }
        cx.update(|cx| {
            if matches!(
                stage(cx),
                Stage::Offer(_) | Stage::Ready(_) | Stage::Notice(_)
            ) {
                open_dialog(cx);
            }
        });
    })
    .detach();
}

fn download(update: AvailableUpdate, cx: &mut App) {
    let Some(paths) = updater::current_paths() else {
        return;
    };
    let progress = Arc::new(AtomicU64::new(0));
    set_stage(
        Stage::Downloading {
            update: update.clone(),
            progress: progress.clone(),
        },
        cx,
    );
    let check_paths = paths.clone();
    let verify_paths = paths.clone();
    let task = release_feed::download_update(update.clone(), paths, progress, cx);
    cx.spawn(async move |cx| {
        let redraw = cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(PROGRESS_REDRAW).await;
                cx.update(|cx| cx.refresh_windows());
            }
        });
        let result = task.await;
        drop(redraw);
        let staged_valid = if result.is_ok() {
            cx.background_spawn(async move { updater::check(&verify_paths) })
                .await
        } else {
            false
        };
        cx.update(|cx| {
            match result {
                Ok(()) => {
                    let discarded = discard_unallowed_staged(cx);
                    if discarded || !tag_allowed(&update.tag, update.prerelease, cx) {
                        if !discarded {
                            release_feed::remove_staged(&check_paths);
                        }
                        set_stage(Stage::Idle, cx);
                        close_tracked_dialog(cx);
                        return;
                    }
                    if !staged_valid
                        || !check_paths.update_exe.exists()
                        || !check_paths.version_file.exists()
                    {
                        set_stage(Stage::Idle, cx);
                        close_tracked_dialog(cx);
                        return;
                    }
                    set_stage(Stage::Ready(update.tag), cx);
                }
                Err(error) => {
                    log::warn!("update download failed: {error}");
                    set_stage(
                        Stage::Failed {
                            error,
                            retry: Some(update),
                        },
                        cx,
                    );
                }
            }
            open_dialog(cx);
        });
    })
    .detach();
}

fn restart(cx: &mut App) {
    if in_call(cx) || matches!(stage(cx), Stage::Installing) {
        return;
    }
    let Some(paths) = updater::current_paths() else {
        return;
    };
    set_stage(Stage::Installing, cx);
    let include_prereleases = nightly(cx);
    let running_tag = app_base::version::release_tag();
    let open_link = cx
        .try_global::<AppHandle>()
        .and_then(|handle| handle.0.read(cx).pending_link_to_keep().map(str::to_owned));
    let may_restart = ask_before_restart(cx);
    cx.spawn(async move |cx| {
        let result = cx
            .background_spawn(async move {
                release_feed::install_allowed_staged(
                    &paths,
                    running_tag,
                    include_prereleases,
                    open_link.as_deref(),
                    may_restart,
                )
            })
            .await;
        cx.update(|cx| match result {
            Ok(true) => cx.quit(),
            Ok(false) => {
                set_stage(Stage::Idle, cx);
                close_tracked_dialog(cx);
            }
            Err(error) => set_stage(Stage::Failed { error, retry: None }, cx),
        });
    })
    .detach();
}

/// Opens the update dialog on the main window unless it is already open. It redraws
/// from the current stage, so one dialog walks through offer, progress and restart.
fn open_dialog(cx: &mut App) {
    let Some(window) = crate::main_window::current(cx) else {
        return;
    };
    if !cx.has_global::<LinuxUpdates>()
        || cx.global::<LinuxUpdates>().dialog_window == Some(window.window_id())
    {
        return;
    }
    cx.global_mut::<LinuxUpdates>().dialog_window = Some(window.window_id());
    cx.global_mut::<LinuxUpdates>().dialog_focus = None;
    let opened = window.update(cx, |_, window, cx| {
        window.open_dialog(cx, |dialog: Dialog, window, cx| {
            build_dialog(dialog, window, cx)
        });
        window.focused(cx)
    });
    match opened {
        Ok(focus_handle) => cx.global_mut::<LinuxUpdates>().dialog_focus = focus_handle,
        Err(_) => {
            cx.global_mut::<LinuxUpdates>().dialog_window = None;
            cx.global_mut::<LinuxUpdates>().dialog_focus = None;
        }
    }
}

fn close_dialog(window: &mut Window, cx: &mut App) {
    if cx.has_global::<LinuxUpdates>() {
        cx.global_mut::<LinuxUpdates>().dialog_window = None;
        cx.global_mut::<LinuxUpdates>().dialog_focus = None;
    }
    window.close_dialog(cx);
}

fn percent(progress: &AtomicU64, size: u64) -> u64 {
    (progress.load(Ordering::Relaxed) * 100)
        .checked_div(size)
        .unwrap_or(0)
        .min(100)
}

/// Our release notes fold the full list away with HTML, which Markdown shows as text.
fn readable_notes(notes: &str) -> String {
    let lines = notes.lines().filter_map(|line| match line.trim() {
        "<details>" | "</details>" => None,
        trimmed => match trimmed
            .strip_prefix("<summary>")
            .and_then(|rest| rest.strip_suffix("</summary>"))
        {
            Some(summary) => Some(format!("## {summary}")),
            None => Some(line.to_owned()),
        },
    });
    lines.collect::<Vec<_>>().join("\n")
}

fn failure_message(error: String, downloading: bool) -> String {
    let key = if downloading {
        "install.download_failed"
    } else {
        "install.failed"
    };
    tr_args(key, &args("detail", error))
}

/// Said once while something runs that ends by itself.
fn progress_words(stage: &Stage) -> Option<String> {
    match stage {
        Stage::Downloading { update, .. } => {
            let version = args("version", update.tag.clone());
            Some(tr_args("install.update_started", &version))
        }
        Stage::Installing => Some(tr("settings.mcp.installing")),
        _ => None,
    }
}

fn build_dialog(dialog: Dialog, window: &mut Window, cx: &mut App) -> Dialog {
    let running = app_base::version::release_tag().unwrap_or_default();
    let current_stage = stage(cx);
    let is_idle = matches!(current_stage, Stage::Idle);
    let progress = progress_words(&current_stage);
    let (title, body, notes, footer) = match current_stage {
        Stage::Offer(update) => {
            let mut text_args = args("version", update.tag.clone());
            text_args.insert("current".to_owned(), running.to_owned());
            let tag = update.tag.clone();
            let notes = update.notes.clone();
            (
                tr("install.update_available_title"),
                tr_args("install.update_available_body", &text_args),
                notes,
                DialogFooter::new()
                    .child(
                        Button::new("update-not-now")
                            .label(tr("install.not_now"))
                            .on_click(move |_, window, cx| {
                                decline(&tag, cx);
                                set_stage(Stage::Idle, cx);
                                close_dialog(window, cx);
                            }),
                    )
                    .child(
                        Button::new("update-start")
                            .primary()
                            .label(tr("install.update_now"))
                            .on_click(move |_, _, cx| download(update.clone(), cx)),
                    ),
            )
        }
        Stage::Downloading { update, progress } => {
            let mut text_args = args("version", update.tag.clone());
            text_args.insert(
                "percent".to_owned(),
                percent(&progress, update.asset.size).to_string(),
            );
            (
                tr("install.update_available_title"),
                tr_args("install.update_downloading", &text_args),
                None,
                DialogFooter::new().child(
                    Button::new("update-hide")
                        .label(tr("install.hide"))
                        .on_click(|_, window, cx| close_dialog(window, cx)),
                ),
            )
        }
        Stage::Notice(TaggedRelease { tag, notes, .. }) => {
            let mut text_args = args("version", tag.clone());
            text_args.insert("current".to_owned(), running.to_owned());
            let open = tag.clone();
            (
                tr("install.update_available_title"),
                tr_args("install.update_available_body", &text_args),
                notes,
                DialogFooter::new()
                    .child(
                        Button::new("update-not-now")
                            .label(tr("install.not_now"))
                            .on_click(move |_, window, cx| {
                                decline(&tag, cx);
                                set_stage(Stage::Idle, cx);
                                close_dialog(window, cx);
                            }),
                    )
                    .child(
                        Button::new("update-open-release")
                            .primary()
                            .label(tr("install.open_release"))
                            .on_click(move |_, window, cx| {
                                let url = release_feed::release_page_url(&open);
                                decline(&open, cx);
                                set_stage(Stage::Idle, cx);
                                close_dialog(window, cx);
                                app_base::open_link::open_url(cx, &url);
                            }),
                    ),
            )
        }
        Stage::Ready(tag) => {
            let body_key = if cfg!(target_os = "macos") {
                "install.update_ready_body_macos"
            } else {
                "install.update_ready_body"
            };
            (
                tr("install.update_ready_title"),
                tr_args(body_key, &args("version", tag)),
                None,
                DialogFooter::new()
                    .child(
                        Button::new("update-later")
                            .label(tr("install.later"))
                            .on_click(|_, window, cx| close_dialog(window, cx)),
                    )
                    .child(
                        Button::new("update-restart")
                            .primary()
                            .disabled(in_call(cx))
                            .label(tr("install.restart_now"))
                            .on_click(|_, _, cx| restart(cx)),
                    ),
            )
        }
        Stage::Installing => (
            tr("install.update_ready_title"),
            tr("install.update_ready_title"),
            None,
            DialogFooter::new().child(
                Button::new("update-restart")
                    .primary()
                    .disabled(true)
                    .label(tr("install.restart_now")),
            ),
        ),
        Stage::Failed { error, retry } => {
            let body = failure_message(error, retry.is_some());
            let mut footer = DialogFooter::new().child(
                Button::new("update-close")
                    .label(tr("common.close"))
                    .on_click(|_, window, cx| {
                        set_stage(Stage::Idle, cx);
                        close_dialog(window, cx);
                    }),
            );
            if let Some(update) = retry {
                footer = footer.child(
                    Button::new("update-retry")
                        .primary()
                        .label(tr("common.retry"))
                        .on_click(move |_, _, cx| download(update.clone(), cx)),
                );
            }
            (tr("install.update_available_title"), body, None, footer)
        }
        Stage::Idle => {
            if is_tracked_dialog_focused(window, cx) {
                window.defer(cx, |window, cx| {
                    if matches!(stage(cx), Stage::Idle) && is_tracked_dialog_focused(window, cx) {
                        close_dialog(window, cx);
                    }
                });
            }
            (
                String::new(),
                String::new(),
                None,
                DialogFooter::new().child(
                    Button::new("update-close")
                        .label(tr("common.close"))
                        .on_click(|_, window, cx| close_dialog(window, cx)),
                ),
            )
        }
    };
    let notes_el = notes.map(|text| {
        let html = teams_core::Draft::from_markdown(&readable_notes(&text)).to_html();
        let blocks = strip_image_placeholders(layout_blocks(&teams_core::html_to_spans(&html)));
        div()
            .mt(px(4.))
            .max_h(px(NOTES_MAX_HEIGHT))
            .p(px(10.))
            .rounded(px(6.))
            .bg(theme::surface())
            .text_sm()
            .overflow_y_scrollbar()
            .child(render_blocks(&blocks, "update-notes", false, cx))
    });
    // The dialog stays open from stage to stage. Not every percent of the download is said.
    let body = match progress.is_some() {
        true => read_text("update-body", body),
        false => read_news("update-news", body),
    };
    let content = v_flex()
        .gap(px(8.))
        .text_color(theme::text())
        .child(body)
        .children(progress.map(|words| announcement("update-progress", words)))
        .children(notes_el);
    // Only the buttons close an active stage, so the stage and the open flag stay in step.
    dialog
        .title(title)
        .w(px(DIALOG_WIDTH))
        .keyboard(is_idle)
        .overlay_closable(false)
        .close_button(is_idle)
        .child(content)
        .footer(footer)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use app_base::release_feed::{AvailableUpdate, ReleaseAsset};

    use super::{Stage, nightly_from_store, percent, progress_words, tag_allowed_for_preference};

    #[test]
    fn stable_tagged_prerelease_is_rejected_when_nightlies_are_off() {
        assert!(!tag_allowed_for_preference("v0.3.0", true, false));
        assert!(!tag_allowed_for_preference(
            "v0.3.0-nightly.1",
            false,
            false
        ));
        assert!(tag_allowed_for_preference("v0.3.0", false, false));
        assert!(tag_allowed_for_preference("v0.3.0", true, true));
        assert!(tag_allowed_for_preference("v0.3.0-nightly.1", false, true));
    }

    #[test]
    fn download_failure_identifies_the_download_and_keeps_the_cause() {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        assert_eq!(
            super::failure_message("decode: reset".into(), true),
            "Update download failed: decode: reset"
        );
        assert_eq!(
            super::failure_message("permission denied".into(), false),
            "Could not install: permission denied"
        );
        assert_eq!(
            super::tr_args("install.update_failed", &super::args("detail", "timeout")),
            "Update check failed: timeout"
        );
    }

    #[test]
    fn a_download_is_said_once_and_not_every_percent() {
        let _english = crate::i18n::locale_test_lock();
        let update = AvailableUpdate {
            tag: "v1.0.0".into(),
            asset: ReleaseAsset {
                name: String::new(),
                browser_download_url: String::new(),
                size: 100,
                digest: None,
            },
            signature_url: None,
            notes: None,
            tag_signature_url: None,
            prerelease: false,
        };
        let at = |bytes| Stage::Downloading {
            update: update.clone(),
            progress: Arc::new(AtomicU64::new(bytes)),
        };
        assert_eq!(
            progress_words(&at(0)).as_deref(),
            Some("Downloading v1.0.0...")
        );
        assert_eq!(progress_words(&at(0)), progress_words(&at(40)));
        assert_eq!(
            progress_words(&Stage::Installing).as_deref(),
            Some("Installing...")
        );
        assert_eq!(progress_words(&Stage::Offer(update)), None);
    }

    #[test]
    fn release_notes_show_no_markup() {
        let notes = "## Highlights\n\n- One **bold** point\n\n<details>\n<summary>All changes</summary>\n\n### New\n\n- **App:** A thing ([#1](https://example.com/1))\n\n</details>";
        let draft = teams_core::Draft::from_markdown(&super::readable_notes(notes));
        let html = draft.to_html();
        for markup in ["#", "**", "&lt;", "details", "summary"] {
            let text = draft.text().replace("#1", "");
            assert!(!text.contains(markup), "{markup}: {text}");
        }
        assert!(
            html.contains("All changes") && html.contains("https://example.com/1"),
            "{html}"
        );
    }

    #[test]
    fn percent_is_clamped_and_safe_without_a_size() {
        let progress = AtomicU64::new(50);
        assert_eq!(percent(&progress, 200), 25);
        assert_eq!(percent(&progress, 0), 0);
        progress.store(500, Ordering::Relaxed);
        assert_eq!(percent(&progress, 200), 100);
    }

    #[test]
    fn nightly_preference_defaults_to_running_build_and_honors_override() {
        assert!(!nightly_from_store(None, false));
        assert!(nightly_from_store(None, true));
        assert!(nightly_from_store(Some("1"), false));
        assert!(!nightly_from_store(Some("0"), true));
        assert!(nightly_from_store(Some("unexpected"), true));
    }
}
