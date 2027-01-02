use app_ui_kit::spoken::{read_news, read_text};
use chatsvc::CalendarEvent;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::{Disableable as _, WindowExt as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::new_chat::NewChatDraft;
use crate::app_state::AppState;
use crate::call::Invitee;
use crate::i18n::tr;
use crate::theme;

const DIALOG_WIDTH: f32 = 480.;
const FIELD_GAP: f32 = 12.;
const LABEL_SIZE: f32 = 12.;
const NOTE_MIN_ROWS: usize = 3;
const NOTE_MAX_ROWS: usize = 6;

struct ForwardForm {
    state: Entity<AppState>,
    event: CalendarEvent,
    series: bool,
    people: Entity<NewChatDraft>,
    note: Entity<TextareaState>,
    error: Option<String>,
    sending: bool,
}

impl ForwardForm {
    fn new(
        state: Entity<AppState>,
        event: CalendarEvent,
        series: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let people_state = state.clone();
        let people = cx.new(|cx| {
            NewChatDraft::new(people_state, window, cx)
                .compact()
                .invite_by_email()
        });
        let note = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(NOTE_MIN_ROWS, NOTE_MAX_ROWS)
                .placeholder(tr("calendar.forward.note_placeholder"))
        });
        ForwardForm {
            state,
            event,
            series,
            people,
            note,
            error: None,
            sending: false,
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sending {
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
        if people.is_empty() {
            self.error = Some(tr("calendar.forward.err_no_people"));
            cx.notify();
            return;
        }
        let comment = self.note.read(cx).value().trim().to_owned();
        self.error = None;
        self.sending = true;
        let (event, series) = (self.event.clone(), self.series);
        let forwarded = self.state.update(cx, |state, _| {
            state.forward_event(&event, series, people, comment)
        });
        cx.notify();
        let dialog_id = window.top_dialog(cx);
        cx.spawn_in(window, async move |this, cx| {
            let outcome = forwarded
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

impl Render for ForwardForm {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .debug_selector(|| "forward-meeting".into())
            .gap(px(FIELD_GAP))
            .child(
                read_text("forward-subject", self.event.subject.clone())
                    .text_color(theme::text_soft()),
            )
            .child(
                div()
                    .debug_selector(|| "forward-meeting/people".into())
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme::border())
                    .child(self.people.clone()),
            )
            .child(Textarea::new(&self.note))
            .when_some(self.error.clone(), |form, error| {
                form.child(
                    read_news("forward-problem", error)
                        .text_size(px(LABEL_SIZE))
                        .text_color(theme::red_soft()),
                )
            })
    }
}

pub fn open_forward_meeting(
    state: Entity<AppState>,
    event: CalendarEvent,
    series: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let form = cx.new(|cx| ForwardForm::new(state, event, series, window, cx));
    open_form(form, window, cx);
}

fn open_form(form: Entity<ForwardForm>, window: &mut Window, cx: &mut App) {
    let (people, series) = (form.read(cx).people.clone(), form.read(cx).series);
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let submit_form = form.clone();
        let sending = form.read(cx).sending;
        let footer = DialogFooter::new()
            .child(
                Button::new("forward-cancel")
                    .label(tr("common.cancel"))
                    .disabled(sending)
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("forward-send")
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
            .title(tr(if series {
                "calendar.forward.series_title"
            } else {
                "calendar.forward.title"
            }))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .on_ok(|_, _, _| false)
            // Closing does not stop what is on its way, and a failure would be lost.
            .on_cancel(move |_, _, _| !sending)
            .footer(footer)
    });
    window.defer(cx, move |window, cx| {
        people.update(cx, |draft, cx| draft.focus_query(window, cx));
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chatsvc::CalendarEvent;
    use gpui_kit::{
        AppContext as _, Modifiers, TestAppContext, VisualTestContext, WindowOptions, point, px,
    };

    use super::{ForwardForm, open_form};
    use crate::app_state::AppState;

    #[gpui_kit::test]
    fn the_dialog_stays_open_until_teams_has_answered(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| cx.set_reduce_motion(true));
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let (handle, _) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|_| gpui_kit::Empty)
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        let form = visual.update(|window, cx| {
            let app = cx.new(|_| AppState::new(store, Default::default()));
            let event = CalendarEvent::default();
            let form = cx.new(|cx| ForwardForm::new(app, event, false, window, cx));
            open_form(form.clone(), window, cx);
            form
        });
        for sending in [true, false] {
            visual.update(|window, cx| {
                form.update(cx, |form, _| form.sending = sending);
                window.refresh();
            });
            visual.run_until_parked();
            visual.simulate_keystrokes("escape");
            if sending {
                visual.simulate_click(point(px(5.), px(200.)), Modifiers::default());
            }
            visual.run_until_parked();
            assert_eq!(visual.debug_bounds("forward-meeting").is_some(), sending);
        }
    }
}
