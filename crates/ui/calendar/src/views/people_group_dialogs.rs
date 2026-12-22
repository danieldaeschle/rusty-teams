//! Name of a new or existing calendar group, and the question before one is deleted.

use chatsvc::outlook_people_calendars::PeopleGroup;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{WindowExt as _, v_flex};
use gpui_kit::*;

use crate::CalendarState;
use crate::i18n::{tr, tr_with};

const DIALOG_WIDTH: f32 = 400.;

struct GroupNameForm {
    state: Entity<CalendarState>,
    /// `None` makes a new group.
    group: Option<String>,
    name: Entity<InputState>,
    _enter: Subscription,
}

impl GroupNameForm {
    /// Saves the name; `false` while there is none.
    fn submit(&mut self, cx: &mut Context<Self>) -> bool {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return false;
        }
        self.state.update(cx, |state, cx| match &self.group {
            Some(group) => state.rename_people_group(group, &name, cx),
            None => state.create_people_group(&name, cx),
        });
        true
    }
}

impl Render for GroupNameForm {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex().child(Input::new(&self.name))
    }
}

pub fn open_group_name(
    state: Entity<CalendarState>,
    group: Option<&PeopleGroup>,
    window: &mut Window,
    cx: &mut App,
) {
    let current = group.map(|group| group.name.clone()).unwrap_or_default();
    let (title, confirm) = if group.is_some() {
        ("calendar.view.rename_group", "common.save")
    } else {
        ("calendar.view.new_group", "common.create")
    };
    let group = group.map(|group| group.guid.clone());
    let form = cx.new(|cx| {
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("calendar.view.group_name"))
                .default_value(current)
        });
        let enter = cx.subscribe_in(
            &name,
            window,
            |form: &mut GroupNameForm, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) && form.submit(cx) {
                    window.close_dialog(cx);
                }
            },
        );
        GroupNameForm {
            state,
            group,
            name,
            _enter: enter,
        }
    });
    let field = form.read(cx).name.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, _| {
        let submit = form.clone();
        let footer = DialogFooter::new()
            .child(
                Button::new("calendar-group-name-cancel")
                    .label(tr("common.cancel"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("calendar-group-name-confirm")
                    .primary()
                    .label(tr(confirm))
                    .on_click(move |_, window, cx| {
                        if submit.update(cx, |form, cx| form.submit(cx)) {
                            window.close_dialog(cx);
                        }
                    }),
            );
        dialog
            .title(tr(title))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .footer(footer)
            // The field's Enter submits, and an empty name keeps the dialog open.
            .on_ok(|_, _, _| false)
    });
    window.defer(cx, move |window, cx| {
        field.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    });
}

pub fn confirm_delete_group(
    state: Entity<CalendarState>,
    group: &PeopleGroup,
    window: &mut Window,
    cx: &mut App,
) {
    let (guid, name) = (group.guid.clone(), group.name.clone());
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (state, guid) = (state.clone(), guid.clone());
        let cancel = Button::new("calendar-group-delete-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let delete = Button::new("calendar-group-delete-confirm")
            .label(tr("common.delete"))
            .primary()
            .on_click(move |_, window, cx| {
                state.update(cx, |state, cx| state.delete_people_group(&guid, cx));
                window.close_dialog(cx);
            });
        alert
            .title(tr("calendar.view.delete_group"))
            .description(tr_with(
                "calendar.view.delete_group_text",
                &[("name", name.as_str())],
            ))
            .footer(DialogFooter::new().child(cancel).child(delete))
            .on_ok(|_, _, _| false)
    });
}
