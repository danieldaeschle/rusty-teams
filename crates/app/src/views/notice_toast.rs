use std::collections::HashMap;

use app_ui_kit::copied::CopyButton;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::*;

use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::notice::{Notice, error_details};

struct NoticeToast;
struct UpdateFailedToast;

/// The notice whose toast each window has, with its org. The views of an org the user left draw no
/// more, so the ones of the next org take its toast away.
#[derive(Default)]
struct ToastInWindow(HashMap<WindowId, ShownNotice>);

impl Global for ToastInWindow {}

type ShownNotice = (EntityId, u64);

fn toast_key((app, notice): ShownNotice) -> SharedString {
    format!("{}-{notice}", app.as_u64()).into()
}

/// Mirrors `AppState::notice` as a toast bottom right; the state keeps the 6 s lifetime.
#[derive(Default)]
pub struct NoticeToasts {
    shown: Option<ShownNotice>,
    update_failure: Option<String>,
}

fn toast_placement() -> Anchor {
    Anchor::BottomRight
}

impl NoticeToasts {
    pub fn sync(
        &mut self,
        app: &Entity<AppState>,
        notice: Option<&Notice>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let current = notice.map(|notice| (app.entity_id(), notice.id));
        let window_id = window.window_handle().window_id();
        let toasts = &mut cx.default_global::<ToastInWindow>().0;
        let in_window = toasts.get(&window_id).copied();
        if current == self.shown && current == in_window {
            return;
        }
        self.shown = current;
        match current {
            Some(current) => toasts.insert(window_id, current),
            None => toasts.remove(&window_id),
        };
        if let Some(previous) = in_window.filter(|previous| Some(*previous) != current) {
            window.defer(cx, move |window, cx| {
                window.remove_notification1::<NoticeToast>(toast_key(previous), cx)
            });
        }
        let Some(notice) = notice else {
            return;
        };
        let key = (app.entity_id(), notice.id);
        let mut toast = Notification::new()
            .id1::<NoticeToast>(toast_key(key))
            .placement(toast_placement())
            .message(notice.text.clone())
            .autohide(false);
        if let Some(action) = notice.action.as_ref() {
            let label = SharedString::from(action.label.clone());
            let app = app.clone();
            toast = toast.action(move |_, _, _| {
                let app = app.clone();
                Button::new("notice-toast-action")
                    .primary()
                    .label(label.clone())
                    .on_click(move |_, _, cx| {
                        app.update(cx, |state, cx| state.run_notice_action(cx))
                    })
            });
        } else if let Some(details) = error_details(&notice.text) {
            let copy = CopyButton::new(format!("notice-toast-copy-{}", notice.id), details);
            let news = copy.clone();
            toast = toast.content(move |toast, _, _| {
                let news = (!toast.is_closing()).then(|| news.news());
                div().absolute().children(news.flatten()).into_any_element()
            });
            toast = toast.action(move |_, _, _| {
                let copy = copy.clone();
                Button::new("notice-toast-copy")
                    .label(copy.label(tr("common.copy")))
                    .accessibility_label(tr("common.copy"))
                    .on_click(move |_, _, cx| copy.copy(cx))
            });
        }
        let dismiss = app.clone();
        let notice_id = notice.id;
        toast = toast.on_close(move |window, cx| {
            // Another org's views took it away, and the notice waits for the user to come back.
            let window_id = window.window_handle().window_id();
            if cx.default_global::<ToastInWindow>().0.get(&window_id) != Some(&key) {
                return;
            }
            dismiss.update(cx, |state, cx| {
                if state
                    .notice
                    .as_ref()
                    .is_some_and(|notice| notice.id == notice_id)
                {
                    state.dismiss_notice(cx);
                }
            })
        });
        window.defer(cx, move |window, cx| window.push_notification(toast, cx));
    }

    pub fn update_failed(&mut self, message: Option<&str>, window: &mut Window, cx: &mut App) {
        if message == self.update_failure.as_deref() {
            return;
        }
        self.update_failure = message.map(str::to_owned);
        let Some(message) = message else {
            return;
        };
        let toast = Notification::error(tr_with(
            "notice_toast.update_failed",
            &[("message", message)],
        ))
        .id::<UpdateFailedToast>()
        .placement(toast_placement());
        window.defer(cx, move |window, cx| window.push_notification(toast, cx));
    }
}
