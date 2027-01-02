use std::rc::Rc;

use calling::{ShareKind, ShareSource};
use gpui_kit::component::{
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogFooter,
};
use gpui_kit::*;

use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};

pub const PRESENT_INSTEAD_TAG: &str = "call-share/present-instead";
pub const PRESENT_CANCEL_TAG: &str = "call-share/present-cancel";

/// What the user picked in the Share menu.
#[derive(Clone)]
pub enum ShareStart {
    Source(ShareSource),
    /// The system's own picker asks for the screen or window.
    Portal(ShareKind),
}

impl ShareStart {
    fn run(self, app: &Entity<AppState>, cx: &mut App) {
        app.update(cx, |state, cx| match self {
            ShareStart::Source(source) => state.start_call_share(source, cx),
            ShareStart::Portal(kind) => state.start_portal_share(kind, cx),
        });
    }
}

/// Starts the share, after a question if it takes the presentation from somebody else.
pub fn start_share(app: &Entity<AppState>, start: ShareStart, window: &mut Window, cx: &mut App) {
    let replaced = app.read(cx).call.as_ref().and_then(|call| {
        let mri = call.model.presenter_to_replace_mri()?.to_owned();
        Some((call.id, mri, call.model.presenter_to_replace()?))
    });
    let Some((call_id, presenter, name)) = replaced else {
        start.run(app, cx);
        return;
    };
    let detail = tr_with(
        "calls.chrome.present_instead_detail",
        &[("name", name.as_str())],
    );
    let app = app.clone();
    let confirm: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |window, cx| {
        window.close_dialog(cx);
        let now = app.read(cx).call.as_ref().map(|call| {
            let same = call.model.presenter_to_replace_mri() == Some(presenter.as_str());
            (call.id, same)
        });
        match now {
            Some((id, true)) if id == call_id => {
                start.clone().run(&app, cx);
            }
            // Somebody else presents by now, or nobody does.
            Some((id, false)) if id == call_id => start_share(&app, start.clone(), window, cx),
            // Another call is in front, and the user did not mean that one.
            _ => {}
        }
    });
    window.open_alert_dialog(cx, move |alert, _, _| {
        let on_click = confirm.clone();
        let on_enter = confirm.clone();
        let cancel = Button::new("present-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let present = Button::new("present-instead")
            .label(tr("calls.chrome.present_instead_confirm"))
            .primary()
            .on_click(move |_, window, cx| on_click(window, cx));
        alert
            .title(tr("calls.chrome.present_instead_title"))
            .description(detail.clone())
            .footer(
                DialogFooter::new()
                    .child(
                        div()
                            .debug_selector(|| PRESENT_CANCEL_TAG.into())
                            .child(cancel),
                    )
                    .child(
                        div()
                            .debug_selector(|| PRESENT_INSTEAD_TAG.into())
                            .child(present),
                    ),
            )
            .on_ok(move |_, window, cx| {
                // The Enter that opened the question can still be held.
                if !window.key_is_held() {
                    on_enter(window, cx);
                }
                // Already closed. A second close would take the next question away.
                false
            })
    });
}
