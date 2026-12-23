//! Release check for every install kind. A Linux copy under `~/.local` asks, then
//! downloads and swaps. Windows downloads quietly from the shell poll. Every other
//! release build opens the release page and leaves the binary in place. Flatpak and
//! a build without a release tag stay quiet. Settings > General uses `updates.enabled`.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use app_base::release_feed::{self, AvailableUpdate, TaggedRelease, UpdateFetchError};
use app_ui_kit::render::{layout_blocks, render_blocks, strip_image_placeholders};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{WindowExt as _, v_flex};
use gpui_kit::*;

use crate::app_state::AppHandle;
use crate::i18n::{tr, tr_args};
use crate::theme;
use crate::updater;

const ENABLED_META_KEY: &str = "updates.enabled";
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
    Notice(TaggedRelease),
    Failed {
        error: String,
        retry: Option<AvailableUpdate>,
    },
}

struct LinuxUpdates {
    stage: Stage,
    dialog_window: Option<WindowId>,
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

/// Flatpak updates through the package. A build without a release tag does not look.
pub fn checks_releases() -> bool {
    if app_base::updater::updates_disabled() {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let flatpak = std::env::var_os("FLATPAK_ID");
        if flatpak.is_some_and(|id| !id.is_empty()) {
            return false;
        }
    }
    app_base::version::release_tag().is_some()
}

/// Linux under `~/.local` replaces itself after the user agrees. Windows does that
/// quietly from the shell poll, so this module does not download there.
fn installed_release() -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    {
        crate::linux_install::updatable_release()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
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
fn staged_update(running_tag: &str) -> Option<String> {
    let paths = updater::current_paths()?;
    if !updater::check(&paths) {
        return None;
    }
    let tag = std::fs::read_to_string(&paths.version_file).ok()?;
    let tag = tag.trim();
    if release_feed::is_newer(tag, running_tag) {
        return Some(tag.to_owned());
    }
    // Same or older than this build, e.g. after installing a release by hand.
    let _ = std::fs::remove_file(&paths.version_file);
    let _ = std::fs::remove_file(&paths.update_exe);
    None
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
        && let Some(tag) = staged_update(running_tag)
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
        Stage::Downloading { .. } | Stage::Ready(_) => {
            open_dialog(cx);
            return;
        }
        Stage::Idle | Stage::Offer(_) | Stage::Notice(_) | Stage::Failed { .. } => {}
    }
    if manual {
        notice(tr("install.update_checking"), cx);
    }
    let find = release_feed::find_update(running_tag, cx);
    cx.spawn(async move |cx| {
        let found = find.await;
        cx.update(|cx| match found {
            Ok(Some(update)) if manual || declined(cx).as_deref() != Some(&update.tag) => {
                offer(update, cx)
            }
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
    let fetch = release_feed::fetch_update(running_tag, paths, cx);
    cx.spawn(async move |cx| {
        let found = fetch.await;
        cx.update(|cx| match found {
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
    let find = release_feed::find_release(running_tag, cx);
    cx.spawn(async move |cx| {
        let found = find.await;
        cx.update(|cx| match found {
            Ok(Some(update)) if manual || declined(cx).as_deref() != Some(&update.tag) => {
                set_stage(Stage::Notice(update), cx);
                show_when_window_is_open(cx);
            }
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
/// closed into the tray.
fn show_when_window_is_open(cx: &mut App) {
    cx.spawn(async move |cx| {
        while cx.update(|cx| crate::main_window::current(cx).is_none()) {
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
        cx.update(|cx| {
            match result {
                Ok(()) => set_stage(Stage::Ready(update.tag), cx),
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
    let Some(paths) = updater::current_paths() else {
        return;
    };
    let open_link = cx
        .try_global::<AppHandle>()
        .and_then(|handle| handle.0.read(cx).pending_link_to_keep().map(str::to_owned));
    match updater::install_and_relaunch(&paths, open_link.as_deref()) {
        Ok(()) => cx.quit(),
        Err(error) => set_stage(Stage::Failed { error, retry: None }, cx),
    }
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
    let opened = window.update(cx, |_, window, cx| {
        window.open_dialog(cx, |dialog: Dialog, _, cx| build_dialog(dialog, cx));
    });
    if opened.is_err() {
        cx.global_mut::<LinuxUpdates>().dialog_window = None;
    }
}

fn close_dialog(window: &mut Window, cx: &mut App) {
    if cx.has_global::<LinuxUpdates>() {
        cx.global_mut::<LinuxUpdates>().dialog_window = None;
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

fn build_dialog(dialog: Dialog, cx: &App) -> Dialog {
    let running = app_base::version::release_tag().unwrap_or_default();
    let (title, body, notes, footer) = match stage(cx) {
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
        Stage::Notice(TaggedRelease { tag, notes }) => {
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
        Stage::Ready(tag) => (
            tr("install.update_ready_title"),
            tr_args("install.update_ready_body", &args("version", tag)),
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
                        .label(tr("install.restart_now"))
                        .on_click(|_, _, cx| restart(cx)),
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
        Stage::Idle => (String::new(), String::new(), None, DialogFooter::new()),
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
    let content = v_flex()
        .gap(px(8.))
        .text_color(theme::text())
        .child(body)
        .children(notes_el);
    // Only the buttons close it, so the stage and the open flag stay in step.
    dialog
        .title(title)
        .w(px(DIALOG_WIDTH))
        .keyboard(false)
        .overlay_closable(false)
        .close_button(false)
        .child(content)
        .footer(footer)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::percent;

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
}
