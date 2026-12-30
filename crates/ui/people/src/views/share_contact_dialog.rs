use std::rc::Rc;

use app_ui_kit::spoken::read_text;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::{Disableable as _, WindowExt as _, v_flex};
use gpui_kit::*;

use super::new_chat::{NewChatDraft, Pick};
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;

const DIALOG_WIDTH: f32 = 480.;
const FIELD_RADIUS: f32 = 6.;
const GAP: f32 = 12.;

/// "Share someone's contact info" of the @ menu. `on_share` gets everyone picked.
pub fn open_share_contact(
    app: &Entity<AppState>,
    query: &str,
    on_share: impl Fn(Vec<Pick>, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let app = app.clone();
    let people = cx.new(|cx| NewChatDraft::new(app, window, cx).compact());
    if !query.trim().is_empty() {
        people.update(cx, |draft, cx| draft.search_for(query.trim(), window, cx));
    }
    let field = people.clone();
    let on_share = Rc::new(on_share);
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let (picked, on_share) = (people.clone(), on_share.clone());
        let nobody = people.read(cx).chips().is_empty();
        let footer = DialogFooter::new()
            .child(
                Button::new("share-contact-cancel")
                    .label(tr("common.cancel"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("share-contact-confirm")
                    .primary()
                    .label(tr("share_contact.share"))
                    .disabled(nobody)
                    .on_click(move |_, window, cx| {
                        let picks = picked.read(cx).chips().to_vec();
                        window.close_dialog(cx);
                        let on_share = on_share.clone();
                        // Closing gives the keyboard back to where it was, and only then does the
                        // compose box take it.
                        window.defer(cx, move |window, cx| on_share(picks, window, cx));
                    }),
            );
        dialog
            .title(tr("share_contact.title"))
            .w(px(DIALOG_WIDTH))
            .child(
                v_flex()
                    .debug_selector(|| "share-contact".into())
                    .gap(px(GAP))
                    .child(
                        div()
                            .rounded(px(FIELD_RADIUS))
                            .bg(theme::surface_raised())
                            .child(people.clone()),
                    )
                    .child(
                        read_text("share-contact-info", tr("share_contact.info"))
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted()),
                    ),
            )
            .on_ok(|_, _, _| false)
            .footer(footer)
    });
    window.defer(cx, move |window, cx| {
        field.update(cx, |draft, cx| draft.focus_query(window, cx));
    });
}
