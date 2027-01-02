//! "Add from directory": search people of the organisation and put their calendars on the list.

use app_people::views::new_chat::NewChatDraft;
use app_ui_kit::spoken::{read_news, read_text};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::{Disableable as _, WindowExt as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::CalendarState;
use crate::app_state::AppState;
use crate::call::schedule::Invitee;
use crate::i18n::tr;
use crate::theme;

const DIALOG_WIDTH: f32 = 480.;

struct AddPersonForm {
    calendar: Entity<CalendarState>,
    people: Entity<NewChatDraft>,
    error: Option<String>,
    saving: bool,
    _people_changed: Subscription,
}

impl AddPersonForm {
    fn new(
        state: Entity<AppState>,
        calendar: Entity<CalendarState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let people = cx.new(|cx| NewChatDraft::new(state, window, cx).compact());
        let people_changed = cx.observe(&people, |_, _, cx| cx.notify());
        AddPersonForm {
            calendar,
            people,
            error: None,
            saving: false,
            _people_changed: people_changed,
        }
    }

    fn can_add(&self, cx: &App) -> bool {
        !self.saving && !self.people.read(cx).chips().is_empty()
    }

    /// The people are fixed while they are being added: a later pick would be lost.
    fn set_saving(&mut self, saving: bool, cx: &mut Context<Self>) {
        self.saving = saving;
        self.people
            .update(cx, |people, cx| people.set_locked(saving, cx));
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_add(cx) {
            return;
        }
        let people: Vec<Invitee> = self
            .people
            .read(cx)
            .chips()
            .iter()
            .map(|pick| Invitee {
                user_id: pick.user_id.clone(),
                name: pick.name.clone(),
                mail: pick.mail.clone(),
            })
            .collect();
        self.error = None;
        self.set_saving(true, cx);
        let added = self
            .calendar
            .update(cx, |state, cx| state.add_people_calendars(people, cx));
        cx.notify();
        let dialog_id = window.top_dialog(cx);
        cx.spawn_in(window, async move |this, cx| {
            let outcome = added
                .await
                .unwrap_or_else(|_| Err(tr("calendar.dialog.request_cancelled")));
            this.update_in(cx, |form, window, cx| {
                form.set_saving(false, cx);
                cx.notify();
                match outcome {
                    Ok(()) => window.close_dialog_id(dialog_id, cx),
                    Err(message) => form.error = Some(message),
                }
            })
            .ok();
        })
        .detach();
    }
}

impl Render for AddPersonForm {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .debug_selector(|| "add-person-calendar".into())
            .gap(px(12.))
            .child(
                read_text(
                    "add-person-hint",
                    tr("calendar.view.add_from_directory_hint"),
                )
                .text_size(theme::text_label())
                .text_color(theme::text_soft()),
            )
            .child(
                div()
                    .rounded(px(6.))
                    .bg(theme::surface_raised())
                    .when(self.saving, |people| people.opacity(0.6))
                    .child(self.people.clone()),
            )
            .when_some(self.error.clone(), |form, error| {
                form.child(
                    read_news("add-person-problem", error)
                        .text_size(theme::text_small())
                        .text_color(theme::red_soft()),
                )
            })
    }
}

pub fn open_add_from_directory(
    state: Entity<AppState>,
    calendar: Entity<CalendarState>,
    window: &mut Window,
    cx: &mut App,
) {
    let form = cx.new(|cx| AddPersonForm::new(state, calendar, window, cx));
    let people = form.read(cx).people.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let submit_form = form.clone();
        let can_add = form.read(cx).can_add(cx);
        let saving = form.read(cx).saving;
        let footer = DialogFooter::new()
            .child(
                Button::new("add-person-calendar-cancel")
                    .label(tr("common.cancel"))
                    .disabled(saving)
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("add-person-calendar-confirm")
                    .primary()
                    .label(tr("common.add"))
                    .loading(saving)
                    .disabled(!can_add)
                    .on_click(move |_, window, cx| {
                        submit_form.update(cx, |form, cx| form.submit(window, cx));
                    }),
            );
        dialog
            .title(tr("calendar.view.add_from_directory"))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .on_ok(|_, _, _| false)
            // Closing does not stop what is on its way, and a failure would be lost.
            .on_cancel(move |_, _, _| !saving)
            .footer(footer)
    });
    window.defer(cx, move |window, cx| {
        people.update(cx, |draft, cx| draft.focus_query(window, cx));
    });
}
