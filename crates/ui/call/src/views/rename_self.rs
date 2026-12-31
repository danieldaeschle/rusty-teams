//! The name this meeting shows for you: how it reads and the dialog that changes it.

use app_ui_kit::spoken::read_news;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::{Disableable as _, WindowExt as _, v_flex};
use gpui_kit::*;

use crate::app_state::AppState;
use crate::call::{CallModel, is_meeting_name};
use crate::i18n::tr;
use crate::notice::truncated;
use crate::theme;

const NAME_LIMIT: usize = 100;
const LEARN_MORE: &str = "https://aka.ms/edit-participant-name-documentation";

/// "You", or the name you chose for this meeting.
pub(super) fn own_name(model: &CallModel, limit: usize) -> String {
    let you = tr("common.you");
    match &model.own_renamed {
        Some(name) => {
            let name = truncated(name, limit);
            format!("{name} ({}) ({you})", tr("calls.people.edited"))
        }
        None => you,
    }
}

pub(super) fn rename_item(app: &Entity<AppState>) -> PopupMenuItem {
    let app = app.clone();
    PopupMenuItem::new(tr("calls.organizer.rename"))
        .icon(gpui_kit::assets::IconName::Pencil)
        .on_click(move |_, window, cx| open_rename_dialog(&app, window, cx))
}

fn open_rename_dialog(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let state = app.read(cx);
    let changed = (state.call.as_ref()).and_then(|call| call.model.own_renamed.clone());
    let own = (state.directory.me.as_ref()).map(|me| me.display_name.clone());
    let current = changed.or(own).unwrap_or_default();
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(current)
            .placeholder(tr("calls.organizer.rename_new"))
            .validate(|text, _| text.chars().count() <= NAME_LIMIT)
    });
    let (app, field) = (app.clone(), input.clone());
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let valid = is_meeting_name(&field.read(cx).value());
        let (app, name) = (app.clone(), field.clone());
        let save = move |window: &mut Window, cx: &mut App| {
            let name = name.read(cx).value().trim().to_owned();
            if is_meeting_name(&name) {
                app.update(cx, |state, _| state.rename_self_in_call(name));
                window.close_dialog(cx);
            }
        };
        let on_enter = save.clone();
        let label = tr("calls.organizer.rename_label");
        dialog
            .title(tr("calls.organizer.rename"))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                            .child(tr("calls.organizer.rename_note")),
                    )
                    .child(
                        div().flex().child(
                            Button::new("rename-learn-more")
                                .link()
                                .label(tr("message_row.policy.learn_more"))
                                .on_click(|_, _, cx| {
                                    app_ui_kit::render::hooks::open_link(LEARN_MORE, cx)
                                }),
                        ),
                    )
                    .child(
                        div()
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                            .child(label.clone()),
                    )
                    .child(Input::new(&field).aria_label(label))
                    .children((!valid).then(|| {
                        read_news("rename-invalid", tr("calls.organizer.rename_invalid"))
                            .text_size(theme::text_small())
                            .text_color(theme::red_soft())
                    })),
            )
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("rename-cancel")
                            .label(tr("common.cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("rename-save")
                            .label(tr("common.save"))
                            .primary()
                            .disabled(!valid)
                            .on_click(move |_, window, cx| save(window, cx)),
                    ),
            )
            .on_ok(move |_, window, cx| {
                on_enter(window, cx);
                false
            })
    });
    input.update(cx, |input, cx| {
        input.focus(window, cx);
        input.select_all(window, cx);
    });
}
