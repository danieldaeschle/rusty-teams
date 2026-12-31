//! The name this meeting shows for you: how it reads and the dialog that changes it.

use app_ui_kit::spoken::{read_news, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, WindowExt as _, v_flex};
use gpui_kit::*;

use super::widgets::icon;
use crate::app_state::AppState;
use crate::call::{CallModel, is_meeting_name};
use crate::i18n::tr;
use crate::notice::truncated;
use crate::theme;

const NAME_LIMIT: usize = 100;
const MARK_SIZE: f32 = 11.;
pub const EDITED_MARK: &str = "call-edited-mark";
const LEARN_MORE: &str = "https://aka.ms/edit-participant-name-documentation";

/// "You", or the name you chose for this meeting.
pub(super) fn own_name(model: &CallModel, limit: usize) -> String {
    let you = tr("common.you");
    match &model.own_renamed {
        Some(name) => format!("{} ({you})", truncated(name, limit)),
        None => you,
    }
}

/// What is read for a name: Teams' "(Edited)" after one that was changed.
pub(super) fn spoken_name(name: &str, renamed: bool) -> String {
    if !renamed {
        return name.to_owned();
    }
    format!("{name} ({})", tr("calls.people.edited"))
}

/// A small pencil after a changed name, where Teams writes "(Edited)".
pub(super) fn edited_mark(id: impl Into<SharedString>, color: Hsla) -> impl IntoElement {
    div()
        .id(id.into())
        .flex_none()
        .debug_selector(|| EDITED_MARK.into())
        .tooltip(|window, cx| Tooltip::new(tr("calls.people.edited")).build(window, cx))
        .child(icon(IconName::Pencil, MARK_SIZE, color))
}

pub(super) fn rename_item(app: &Entity<AppState>) -> PopupMenuItem {
    let app = app.clone();
    PopupMenuItem::new(tr("calls.organizer.rename"))
        .icon(IconName::Pencil)
        .on_click(move |_, window, cx| open_rename_dialog(&app, window, cx))
}

fn open_rename_dialog(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let state = app.read(cx);
    let changed = (state.call.as_ref()).and_then(|call| call.model.own_renamed.clone());
    let own = (state.directory.me.as_ref()).map(|me| me.display_name.clone());
    let current = changed.or(own).unwrap_or_default();
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(current.clone())
            .placeholder(tr("calls.organizer.rename_new"))
            .validate(|text, _| text.chars().count() <= NAME_LIMIT)
    });
    let (app, field) = (app.clone(), input.clone());
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        // Like Teams, the name it starts with is taken as it is.
        let start = current.clone();
        let fits = move |name: &str| name == start || is_meeting_name(name);
        let valid = fits(&field.read(cx).value());
        let (app, name) = (app.clone(), field.clone());
        let save = move |window: &mut Window, cx: &mut App| {
            let name = name.read(cx).value().trim().to_owned();
            if fits(&name) {
                app.update(cx, |state, cx| state.rename_self_in_call(name, cx));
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
                        read_text("rename-note", tr("calls.organizer.rename_note"))
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted()),
                    )
                    .child(
                        div().flex().child(
                            Button::new("rename-learn-more")
                                .link()
                                .label(tr("calls.organizer.rename_learn_more"))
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
