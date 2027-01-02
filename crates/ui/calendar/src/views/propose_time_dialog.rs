//! "Propose new time": answers a meeting as tentative or declined, with another time for the
//! organizer to look at.

use app_ui_kit::form_field::labeled;
use app_ui_kit::spoken::read_news;
use chatsvc::{CalendarEvent, Reply};
use chrono::Local;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::date_picker::{DatePicker, DatePickerState};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::radio::Radio;
use gpui_kit::component::time_field::{TimeField, TimeFieldState};
use gpui_kit::component::{Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::new_meeting_dialog::{DATE_FIELD_WIDTH, TIME_FIELD_WIDTH};
use super::widgets::{date_field, time_field};
use crate::app_state::AppState;
use crate::calendar;
use crate::event_change::proposed_time;
use crate::i18n::tr;
use crate::theme;

const DIALOG_WIDTH: f32 = 480.;
const FIELD_GAP: f32 = 12.;
const LABEL_SIZE: f32 = 12.;
const NOTE_MIN_ROWS: usize = 3;
const NOTE_MAX_ROWS: usize = 6;
/// Graph takes a proposal only with one of these two answers.
const ANSWERS: [(&str, Reply, &str); 2] = [
    (
        "propose-tentative",
        Reply::Tentative,
        "calendar.actions.tentative_and_propose",
    ),
    (
        "propose-decline",
        Reply::Decline,
        "calendar.actions.decline_and_propose",
    ),
];

struct ProposeForm {
    state: Entity<AppState>,
    event: CalendarEvent,
    reply: Reply,
    date: Entity<DatePickerState>,
    start: Entity<TimeFieldState>,
    end: Entity<TimeFieldState>,
    note: Entity<TextareaState>,
    error: Option<String>,
    sending: bool,
}

impl ProposeForm {
    fn new(
        state: Entity<AppState>,
        event: CalendarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let start_moment = event.start.with_timezone(&Local).naive_local();
        let end_moment = event.end.with_timezone(&Local).naive_local();
        let date = date_field(Some(start_moment.date()), window, cx);
        let start = time_field(start_moment.time(), window, cx);
        let end = time_field(end_moment.time(), window, cx);
        let note = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(NOTE_MIN_ROWS, NOTE_MAX_ROWS)
                .placeholder(tr("calendar.peek.message_placeholder"))
        });
        ProposeForm {
            state,
            event,
            reply: Reply::Tentative,
            date,
            start,
            end,
            note,
            error: None,
            sending: false,
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sending {
            return;
        }
        let time = match proposed_time(
            self.date.read(cx).date().start(),
            self.start.read(cx).time(),
            self.end.read(cx).time(),
            &Local,
        ) {
            Ok(time) => time,
            Err(message) => {
                self.error = Some(message);
                cx.notify();
                return;
            }
        };
        let comment = self.note.read(cx).value().trim().to_owned();
        self.error = None;
        self.sending = true;
        let (event, reply) = (self.event.clone(), self.reply);
        let proposed = calendar(&self.state, cx).update(cx, |calendar, cx| {
            calendar.propose_new_time(&event, reply, time, comment, cx)
        });
        cx.notify();
        let dialog_id = window.top_dialog(cx);
        cx.spawn_in(window, async move |this, cx| {
            let outcome = proposed
                .await
                .unwrap_or_else(|_| Err(tr("calendar.dialog.request_cancelled")));
            this.update_in(cx, |form, window, cx| {
                form.sending = false;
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

impl Render for ProposeForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let time = |label: &str, field: &Entity<TimeFieldState>| {
            div()
                .w(px(TIME_FIELD_WIDTH))
                .child(labeled(&tr(label), TimeField::new(field)))
        };
        v_flex()
            .debug_selector(|| "propose-time".into())
            .gap(px(FIELD_GAP))
            .child(
                div()
                    .text_color(theme::text_soft())
                    .child(self.event.subject.clone()),
            )
            .child(
                h_flex()
                    .gap(px(8.))
                    .items_end()
                    .child(div().w(px(DATE_FIELD_WIDTH)).child(labeled(
                        &tr("calls.meeting.date"),
                        DatePicker::new(&self.date).cleanable(false),
                    )))
                    .child(time("calls.meeting.start", &self.start))
                    .child(time("calls.meeting.end", &self.end)),
            )
            .children(ANSWERS.map(|(id, reply, label)| {
                Radio::new(id)
                    .label(tr(label))
                    .checked(self.reply == reply)
                    .on_click(cx.listener(move |form, _, _, cx| {
                        form.reply = reply;
                        cx.notify();
                    }))
            }))
            .child(Textarea::new(&self.note))
            .when_some(self.error.clone(), |form, error| {
                form.child(
                    read_news("propose-problem", error)
                        .text_size(px(LABEL_SIZE))
                        .text_color(theme::red_soft()),
                )
            })
    }
}

pub fn open_propose_time(
    state: Entity<AppState>,
    event: CalendarEvent,
    window: &mut Window,
    cx: &mut App,
) {
    let form = cx.new(|cx| ProposeForm::new(state, event, window, cx));
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let submit_form = form.clone();
        let sending = form.read(cx).sending;
        let footer = DialogFooter::new()
            .child(
                Button::new("propose-cancel")
                    .label(tr("common.cancel"))
                    .disabled(sending)
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("propose-send")
                    .primary()
                    .label(if sending {
                        tr("common.sending")
                    } else {
                        tr("common.send")
                    })
                    .on_click(move |_, window, cx| {
                        submit_form.update(cx, |form, cx| form.submit(window, cx));
                    }),
            );
        dialog
            .title(tr("calendar.actions.propose_time"))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .on_ok(|_, _, _| false)
            // Closing does not stop what is on its way, and a failure would be lost.
            .on_cancel(move |_, _, _| !sending)
            .footer(footer)
    });
}
