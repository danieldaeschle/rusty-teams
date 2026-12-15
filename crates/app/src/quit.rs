//! Quitting from the app menu (Cmd+Q), the tray, or by closing the main window when
//! that quits. During a call the app asks first, unless the user turned that off in
//! the dialog; without a call it quits right away. "Hang up and quit" leaves the
//! call the normal way, so the server drops us at once instead of after a timeout,
//! then quits. On macOS the Dock menu, a `quit` Apple Event and log out take the same
//! path through `mac_terminate`.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use app_base::ui_locale::{tr, tr_with};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::{WindowExt as _, h_flex, v_flex};
use gpui_kit::*;
use store::Store;

use crate::app_state::{AppHandle, AppState};
use crate::theme;
use crate::views::title_bar::app_icon_image;

/// Local setting (Teams has no such setting): ask before quitting during a call.
const CONFIRM_KEY: &str = "confirm_quit_in_call";
const DIALOG_WIDTH: f32 = 420.;
const ICON_SIZE: f32 = 56.;
/// How long "Hang up and quit" waits for the call to end and its report to get the
/// engine diagnostics before it quits anyway.
const HANG_UP_WAIT: Duration = Duration::from_secs(3);
const HANG_UP_POLL: Duration = Duration::from_millis(100);

/// Where a quit stands. Keeps a second Cmd+Q from stacking a second dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    #[default]
    Idle,
    Asking,
    HangingUp,
}

#[derive(Default)]
struct QuitPhase(Phase);

impl Global for QuitPhase {}

/// Where a quit came from, and so where its question shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitFrom {
    /// Cmd+Q, the menu, closing a window: the window the user is in.
    ActiveWindow,
    /// The tray: the app is not in front, so the main window, raised.
    MainWindow,
}

/// The window that shows the open question. `None` until the question opens; every
/// phase change clears it, so it never names the window of an earlier question.
#[derive(Default)]
struct QuitDialog(Option<AnyWindowHandle>);

impl Global for QuitDialog {}

/// Which window shows the question: for a quit from the active window, that window
/// when it is a normal app window (main, call or pop-out); else the main window.
/// `active` carries whether the window can be minimized; toasts and call overlays
/// cannot and never get the dialog.
fn dialog_window<W: Copy>(from: QuitFrom, active: Option<(W, bool)>, main: Option<W>) -> Option<W> {
    match (from, active) {
        (QuitFrom::ActiveWindow, Some((window, true))) => Some(window),
        _ => main,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    QuitNow,
    Ask,
    /// The dialog is already open: bring it to the front.
    ShowDialog,
    /// "Hang up and quit" is running; the app quits on its own.
    Wait,
}

fn step(phase: Phase, in_call: bool, confirm: bool) -> Step {
    match phase {
        Phase::Asking => Step::ShowDialog,
        Phase::HangingUp => Step::Wait,
        Phase::Idle if in_call && confirm => Step::Ask,
        Phase::Idle => Step::QuitNow,
    }
}

pub(crate) fn load_confirm(store: &Store) -> bool {
    store.meta(CONFIRM_KEY).ok().flatten().as_deref() != Some("0")
}

pub(crate) fn save_confirm(store: &Store, confirm: bool) {
    if let Err(error) = store.set_meta(CONFIRM_KEY, if confirm { "1" } else { "0" }) {
        log::warn!("saving {CONFIRM_KEY} failed: {error}");
    }
}

/// The checkbox of one open dialog. Its value is kept only by "Hang up and quit";
/// Cancel and Escape drop it.
#[derive(Clone)]
struct Prompt {
    confirm: Rc<Cell<bool>>,
}

impl Prompt {
    fn new() -> Self {
        Self {
            confirm: Rc::new(Cell::new(true)),
        }
    }

    fn set_confirm(&self, confirm: bool) {
        self.confirm.set(confirm);
    }

    fn accept(&self, store: &Store) {
        save_confirm(store, self.confirm.get());
    }
}

fn app_state(cx: &App) -> Option<Entity<AppState>> {
    crate::loaded_accounts::call_or_shown(cx)
        .or_else(|| cx.try_global::<AppHandle>().map(|handle| handle.0.clone()))
}

fn phase(cx: &App) -> Phase {
    cx.try_global::<QuitPhase>()
        .map(|phase| phase.0)
        .unwrap_or_default()
}

fn set_phase(phase: Phase, cx: &mut App) {
    cx.set_global(QuitPhase(phase));
    cx.set_global(QuitDialog::default());
}

/// Where the question of a quit stands while the phase is `Asking`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Question {
    /// Asked for, not on screen yet (its window may still be opening).
    Opening,
    Shown,
    /// Went away without an answer: its window closed (into the tray, or the call
    /// window when the call ended), which runs no dialog callback.
    Gone,
}

fn question(cx: &mut App) -> Question {
    if dialog_window_handle(cx).is_none() {
        Question::Opening
    } else if dialog_open(cx) {
        Question::Shown
    } else {
        Question::Gone
    }
}

/// The answer a quit macOS waits for gets now: `Some(true)` quit, `Some(false)` keep
/// the app open, `None` not yet. Without a call the user's quit goes ahead; a question
/// that went away while the call goes on keeps the app open, as Cancel does. While
/// the question shows or opens the user answers it; a hang-up answers when it ends.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn waiting_answer(phase: Phase, in_call: bool, question: Question) -> Option<bool> {
    match phase {
        Phase::HangingUp => None,
        _ if !in_call => Some(true),
        Phase::Asking if question == Question::Gone => Some(false),
        Phase::Asking | Phase::Idle => None,
    }
}

/// Answers a quit macOS waits for (Dock menu, Apple Event, log out) once nothing is
/// left to ask. The one place that answers it when the question did not; called
/// when the call state changes and when a window closes.
#[cfg(target_os = "macos")]
pub(crate) fn settle(cx: &mut App) {
    if !app_base::app_quit::waiting() {
        return;
    }
    let in_call = app_state(cx).is_some_and(|state| state.read(cx).in_call());
    let phase = phase(cx);
    let question = if phase == Phase::Asking {
        question(cx)
    } else {
        Question::Opening
    };
    match waiting_answer(phase, in_call, question) {
        Some(true) => {
            log::info!("quit macOS waits for: no call left, quitting");
            quit_now(cx);
        }
        Some(false) => {
            log::info!("quit macOS waits for: the question went away, keeping the app open");
            cancel(cx);
        }
        None => {}
    }
}

/// Ends a quit. A quit macOS started (Dock menu, Apple Event, log out) waits for an
/// answer: give it, and AppKit quits. Else quit.
fn quit_now(cx: &mut App) {
    #[cfg(target_os = "macos")]
    if crate::mac_terminate::reply(true, cx) {
        return;
    }
    cx.quit();
}

/// The user kept the app open, or the question could not show.
fn cancel(cx: &mut App) {
    set_phase(Phase::Idle, cx);
    #[cfg(target_os = "macos")]
    crate::mac_terminate::reply(false, cx);
}

fn current_step(cx: &App) -> Step {
    let Some(state) = app_state(cx) else {
        return step(phase(cx), false, false);
    };
    let state = state.read(cx);
    step(phase(cx), state.in_call(), load_confirm(&state.store))
}

/// True when a quit now would not quit right away (question, or hang-up running).
/// Callers that would otherwise quit themselves call [`request`] instead.
pub fn would_ask(cx: &App) -> bool {
    current_step(cx) != Step::QuitNow
}

/// Quits, or during a call shows the question first, in the window `from` names.
/// Deferred, so it runs outside the update of the window the request came from.
pub fn request(from: QuitFrom, cx: &mut App) {
    cx.defer(move |cx| request_now(from, cx));
}

fn request_now(from: QuitFrom, cx: &mut App) {
    // The question went away without an answer: drop it and ask afresh. A quit macOS
    // waits for now belongs to this request (`settle` answered the gone question's own
    // when its window closed), so it is not answered here.
    if phase(cx) == Phase::Asking && question(cx) == Question::Gone {
        set_phase(Phase::Idle, cx);
    }
    match current_step(cx) {
        Step::QuitNow => quit_now(cx),
        Step::Ask => {
            let Some(state) = app_state(cx) else {
                quit_now(cx);
                return;
            };
            set_phase(Phase::Asking, cx);
            let main = crate::main_window::current(cx);
            let active = match from {
                QuitFrom::ActiveWindow => active_window(cx),
                QuitFrom::MainWindow => None,
            };
            match dialog_window(from, active, main) {
                Some(window) if Some(window) != main => {
                    // Bring the window and the app forward so the question is seen.
                    window
                        .update(cx, |_, window, _| window.activate_window())
                        .ok();
                    cx.activate(true);
                    cx.defer(move |cx| ask(state, Some(window), cx));
                }
                // The main window may be closed into the tray: open it first.
                _ => {
                    crate::main_window::show(cx);
                    cx.defer(move |cx| {
                        let main = crate::main_window::current(cx);
                        ask(state, main, cx);
                    });
                }
            }
        }
        Step::ShowDialog => show_dialog_window(cx),
        Step::Wait => {}
    }
}

/// The window in front and whether it is a normal (minimizable) app window.
fn active_window(cx: &mut App) -> Option<(AnyWindowHandle, bool)> {
    let window = cx.active_window()?;
    window
        .update(cx, |_, window, _| window.is_minimizable())
        .ok()
        .map(|normal| (window, normal))
}

fn dialog_window_handle(cx: &App) -> Option<AnyWindowHandle> {
    cx.try_global::<QuitDialog>().and_then(|dialog| dialog.0)
}

fn show_dialog_window(cx: &mut App) {
    match dialog_window_handle(cx) {
        Some(window) if Some(window) != crate::main_window::current(cx) => {
            window
                .update(cx, |_, window, _| window.activate_window())
                .ok();
        }
        _ => crate::main_window::show(cx),
    }
}

/// Whether the question is still on screen. It goes away without a callback when its
/// window closes (into the tray, or a call window when the call ends).
fn dialog_open(cx: &mut App) -> bool {
    dialog_window_handle(cx)
        .and_then(|window| {
            window
                .update(cx, |_, window, cx| window.has_active_dialog(cx))
                .ok()
        })
        .unwrap_or(false)
}

fn ask(state: Entity<AppState>, window: Option<AnyWindowHandle>, cx: &mut App) {
    // The quit moved on while the window opened (log out hangs up, or it was settled).
    if phase(cx) != Phase::Asking {
        return;
    }
    let Some(window) = window else {
        cancel(cx);
        return;
    };
    cx.set_global(QuitDialog(Some(window)));
    let prompt = Prompt::new();
    let opened = window.update(cx, move |_, window, cx| {
        window.open_dialog(cx, move |dialog: Dialog, _, cx| {
            build_dialog(dialog, state.clone(), prompt.clone(), cx)
        });
    });
    if opened.is_err() {
        cancel(cx);
    }
}

fn build_dialog(dialog: Dialog, state: Entity<AppState>, prompt: Prompt, cx: &App) -> Dialog {
    let app_icon = crate::active_appearance::current(cx).app_icon;
    let name = app_base::app_name();
    let app = [("app", name.as_ref())];
    let accepted = prompt.clone();
    let footer = DialogFooter::new()
        .child(
            // Cancel is the default; Escape closes the dialog the same way.
            Button::new("quit-cancel")
                .primary()
                .label(tr("common.cancel"))
                .on_click(|_, window, cx| {
                    // A log out may have started the hang-up meanwhile: it answers.
                    if phase(cx) == Phase::Asking {
                        cancel(cx);
                    }
                    window.close_dialog(cx);
                }),
        )
        .child(
            Button::new("quit-hang-up")
                .danger()
                .label(tr("quit.hang_up_and_quit"))
                .on_click(move |_, window, cx| {
                    // A log out may have started the hang-up meanwhile: it quits.
                    if phase(cx) != Phase::Asking {
                        window.close_dialog(cx);
                        return;
                    }
                    accepted.accept(&state.read(cx).store);
                    set_phase(Phase::HangingUp, cx);
                    window.close_dialog(cx);
                    hang_up_and_quit(state.clone(), cx);
                }),
        );
    dialog
        .w(px(DIALOG_WIDTH))
        // Escape, Enter and the close button end here; Cancel resets it itself.
        .on_close(|_, _, cx| {
            if phase(cx) == Phase::Asking {
                cancel(cx);
            }
        })
        .footer(footer)
        .child(
            v_flex()
                .gap(px(12.))
                .text_color(theme::text())
                .child(
                    h_flex().justify_center().child(
                        img(app_icon_image(app_icon))
                            .size(px(ICON_SIZE))
                            .flex_none(),
                    ),
                )
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr_with("quit.title", &app)),
                )
                .child(tr("quit.body"))
                .child(
                    Checkbox::new("quit-confirm")
                        .label(tr("quit.always_ask"))
                        .checked(prompt.confirm.get())
                        .on_click(move |checked: &bool, window, _| {
                            prompt.set_confirm(*checked);
                            window.refresh();
                        }),
                ),
        )
}

/// "Hang up and quit" may quit: the call has ended and no call report still waits
/// for the engine diagnostics (they come after the teardown), or `HANG_UP_WAIT` passed.
fn hang_up_done(in_call: bool, report_waits: bool, waited: Duration) -> bool {
    (!in_call && !report_waits) || waited >= HANG_UP_WAIT
}

/// Leaves the call, waits until it has ended and its report is complete (or
/// `HANG_UP_WAIT` passed), then quits.
fn hang_up_and_quit(state: Entity<AppState>, cx: &mut App) {
    state.update(cx, |state, cx| state.hang_up_all(cx));
    let started = Instant::now();
    cx.spawn(async move |cx| {
        loop {
            let (in_call, report_waits) = cx.update(|cx| {
                let state = state.read(cx);
                (state.in_call(), state.call_reports_awaiting_diagnostics())
            });
            if hang_up_done(in_call, report_waits, started.elapsed()) {
                break;
            }
            cx.background_executor().timer(HANG_UP_POLL).await;
        }
        cx.update(quit_now);
    })
    .detach();
}

/// Log out, restart or shutdown during a call: no question, leave the call, then quit.
/// An open question goes away, and one still opening never shows (`ask` checks the
/// phase); a hang-up already running quits on its own. This also covers a log out
/// that arrives while a Dock quit still waits for its answer: the hang-up sends the
/// one yes AppKit waits for (see `mac_terminate::should_terminate`).
#[cfg(target_os = "macos")]
pub(crate) fn hang_up_for_system(cx: &mut App) {
    if phase(cx) == Phase::HangingUp {
        return;
    }
    let Some(state) = app_state(cx) else {
        quit_now(cx);
        return;
    };
    let dialog = dialog_window_handle(cx).filter(|_| phase(cx) == Phase::Asking);
    set_phase(Phase::HangingUp, cx);
    if let Some(window) = dialog {
        window
            .update(cx, |_, window, cx| window.close_dialog(cx))
            .ok();
    }
    hang_up_and_quit(state, cx);
}

#[cfg(test)]
mod tests {
    use store::Store;

    use std::time::Duration;

    use super::{
        HANG_UP_WAIT, Phase, Prompt, Question, QuitFrom, Step, dialog_window, hang_up_done,
        load_confirm, save_confirm, step, waiting_answer,
    };

    #[test]
    fn a_tray_quit_always_asks_in_the_main_window() {
        const MAIN: u8 = 1;
        const CALL: u8 = 2;
        assert_eq!(
            dialog_window(QuitFrom::MainWindow, Some((CALL, true)), Some(MAIN)),
            Some(MAIN)
        );
        assert_eq!(
            dialog_window(QuitFrom::MainWindow, None, Some(MAIN)),
            Some(MAIN)
        );
    }

    #[test]
    fn the_question_shows_in_the_window_in_front() {
        const MAIN: u8 = 1;
        const CALL: u8 = 2;
        const TOAST: u8 = 3;
        assert_eq!(
            dialog_window(QuitFrom::ActiveWindow, Some((CALL, true)), Some(MAIN)),
            Some(CALL)
        );
        assert_eq!(
            dialog_window(QuitFrom::ActiveWindow, Some((MAIN, true)), Some(MAIN)),
            Some(MAIN)
        );
        assert_eq!(
            dialog_window(QuitFrom::ActiveWindow, Some((TOAST, false)), Some(MAIN)),
            Some(MAIN)
        );
        assert_eq!(
            dialog_window(QuitFrom::ActiveWindow, None, Some(MAIN)),
            Some(MAIN)
        );
        assert_eq!(
            dialog_window(QuitFrom::ActiveWindow, Some((CALL, true)), None),
            Some(CALL)
        );
        assert_eq!(
            dialog_window::<u8>(QuitFrom::ActiveWindow, None, None),
            None
        );
    }

    #[test]
    fn asks_only_during_a_call_with_the_setting_on() {
        assert_eq!(step(Phase::Idle, true, true), Step::Ask);
        assert_eq!(step(Phase::Idle, true, false), Step::QuitNow);
        assert_eq!(step(Phase::Idle, false, true), Step::QuitNow);
        assert_eq!(step(Phase::Idle, false, false), Step::QuitNow);
    }

    #[test]
    fn a_second_quit_does_not_stack_a_second_dialog() {
        assert_eq!(step(Phase::Asking, true, true), Step::ShowDialog);
        assert_eq!(step(Phase::HangingUp, true, true), Step::Wait);
        assert_eq!(step(Phase::HangingUp, false, true), Step::Wait);
    }

    #[test]
    fn hang_up_and_quit_waits_for_the_end_and_the_report() {
        let early = Duration::from_millis(100);
        assert!(!hang_up_done(true, false, early), "call still running");
        assert!(
            !hang_up_done(false, true, early),
            "call ended, report still waits for its diagnostics"
        );
        assert!(hang_up_done(false, false, early));
        assert!(
            hang_up_done(true, true, HANG_UP_WAIT),
            "never longer than the wait"
        );
    }

    #[test]
    fn the_question_is_on_until_turned_off() {
        let store = Store::open_in_memory().unwrap();
        assert!(load_confirm(&store));
        save_confirm(&store, false);
        assert!(!load_confirm(&store));
        save_confirm(&store, true);
        assert!(load_confirm(&store));
    }

    #[test]
    fn the_checkbox_is_kept_only_by_hang_up_and_quit() {
        let store = Store::open_in_memory().unwrap();
        let cancelled = Prompt::new();
        cancelled.set_confirm(false);
        assert!(load_confirm(&store), "unticking alone changes nothing");
        let accepted = Prompt::new();
        accepted.set_confirm(false);
        accepted.accept(&store);
        assert!(!load_confirm(&store));
    }

    #[test]
    fn a_waiting_quit_goes_ahead_once_the_call_has_ended() {
        for question in [Question::Opening, Question::Shown, Question::Gone] {
            assert_eq!(waiting_answer(Phase::Asking, false, question), Some(true));
        }
        assert_eq!(
            waiting_answer(Phase::Idle, false, Question::Opening),
            Some(true)
        );
    }

    #[test]
    fn a_waiting_quit_is_cancelled_when_its_question_went_away_during_the_call() {
        assert_eq!(
            waiting_answer(Phase::Asking, true, Question::Gone),
            Some(false)
        );
    }

    #[test]
    fn a_waiting_quit_waits_while_its_question_opens_or_shows() {
        assert_eq!(waiting_answer(Phase::Asking, true, Question::Opening), None);
        assert_eq!(waiting_answer(Phase::Asking, true, Question::Shown), None);
        assert_eq!(
            waiting_answer(Phase::Idle, true, Question::Opening),
            None,
            "the question is on its way"
        );
    }

    #[test]
    fn a_waiting_quit_is_answered_by_the_hang_up_itself() {
        assert_eq!(waiting_answer(Phase::HangingUp, true, Question::Gone), None);
        assert_eq!(
            waiting_answer(Phase::HangingUp, false, Question::Gone),
            None
        );
    }
}
