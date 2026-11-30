//! Quitting from the app menu (Cmd+Q) or the tray. During a call the app asks first,
//! unless the user turned that off in the dialog; without a call it quits right away.
//! "Hang up and quit" leaves the call the normal way, so the server drops us at once
//! instead of after a timeout, then quits.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use app_base::APP_NAME;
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
/// How long "Hang up and quit" waits for the call to end before it quits anyway.
const HANG_UP_WAIT: Duration = Duration::from_secs(3);
const HANG_UP_POLL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    QuitNow,
    Ask,
}

fn decide(in_call: bool, confirm: bool) -> Decision {
    if in_call && confirm {
        Decision::Ask
    } else {
        Decision::QuitNow
    }
}

fn load_confirm(store: &Store) -> bool {
    store.meta(CONFIRM_KEY).ok().flatten().as_deref() != Some("0")
}

fn save_confirm(store: &Store, confirm: bool) {
    if let Err(error) = store.set_meta(CONFIRM_KEY, if confirm { "1" } else { "0" }) {
        log::warn!("saving {CONFIRM_KEY} failed: {error}");
    }
}

/// Quits, or during a call shows the question in the main window first.
pub fn request(cx: &mut App) {
    let Some(state) = cx.try_global::<AppHandle>().map(|handle| handle.0.clone()) else {
        cx.quit();
        return;
    };
    let (in_call, confirm) = {
        let state = state.read(cx);
        (state.in_call(), load_confirm(&state.store))
    };
    match decide(in_call, confirm) {
        Decision::QuitNow => cx.quit(),
        Decision::Ask => {
            crate::main_window::show(cx);
            cx.defer(move |cx| ask(state, cx));
        }
    }
}

fn ask(state: Entity<AppState>, cx: &mut App) {
    let Some(window) = crate::main_window::current(cx) else {
        return;
    };
    let confirm = Rc::new(Cell::new(true));
    window
        .update(cx, move |_, window, cx| {
            window.open_dialog(cx, move |dialog: Dialog, _, cx| {
                build_dialog(dialog, state.clone(), confirm.clone(), cx)
            });
        })
        .ok();
}

fn build_dialog(
    dialog: Dialog,
    state: Entity<AppState>,
    confirm: Rc<Cell<bool>>,
    cx: &App,
) -> Dialog {
    let app_icon = crate::active_appearance::current(cx).app_icon;
    let app = [("app", APP_NAME)];
    let toggle_state = state.clone();
    let footer = DialogFooter::new()
        .child(
            // Cancel is the default; Escape closes the dialog the same way.
            Button::new("quit-cancel")
                .primary()
                .label(tr("common.cancel"))
                .on_click(|_, window, cx| window.close_dialog(cx)),
        )
        .child(
            Button::new("quit-hang-up")
                .danger()
                .label(tr("quit.hang_up_and_quit"))
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    hang_up_and_quit(state.clone(), cx);
                }),
        );
    dialog.w(px(DIALOG_WIDTH)).footer(footer).child(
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
                    .checked(confirm.get())
                    .on_click(move |checked: &bool, window, cx| {
                        confirm.set(*checked);
                        save_confirm(&toggle_state.read(cx).store, *checked);
                        window.refresh();
                    }),
            ),
    )
}

/// Leaves the call, waits until it has ended (or `HANG_UP_WAIT` passed), then quits.
fn hang_up_and_quit(state: Entity<AppState>, cx: &mut App) {
    state.update(cx, |state, cx| state.hang_up_all(cx));
    let started = Instant::now();
    cx.spawn(async move |cx| {
        loop {
            let ended = cx.update(|cx| !state.read(cx).in_call());
            if ended || started.elapsed() >= HANG_UP_WAIT {
                break;
            }
            cx.background_executor().timer(HANG_UP_POLL).await;
        }
        cx.update(|cx| cx.quit());
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use store::Store;

    use super::{Decision, decide, load_confirm, save_confirm};

    #[test]
    fn asks_only_during_a_call_with_the_setting_on() {
        assert_eq!(decide(true, true), Decision::Ask);
        assert_eq!(decide(true, false), Decision::QuitNow);
        assert_eq!(decide(false, true), Decision::QuitNow);
        assert_eq!(decide(false, false), Decision::QuitNow);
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
}
