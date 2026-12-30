use std::rc::Rc;

use calling::{MeetingTarget, OptionWrite};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::label_reason_dialog::ask_label_reason;
use super::meeting_options::{EditOptions, meeting_options_body};
use crate::app_state::AppState;
use crate::call::OptionsDialog;
use crate::i18n::tr;

const DIALOG_WIDTH: f32 = 460.;

struct MeetingOptionsForm {
    state: Entity<AppState>,
    target: MeetingTarget,
    dialog: OptionsDialog,
}

impl MeetingOptionsForm {
    /// Without `changes` it loads the options, else it saves them and closes.
    fn request(&mut self, changes: Vec<OptionWrite>, window: &mut Window, cx: &mut Context<Self>) {
        let saving = !changes.is_empty();
        let answer = (self.state.read(cx)).event_meeting_options(self.target.clone(), changes);
        cx.spawn_in(window, async move |this, cx| {
            let outcome = answer
                .await
                .unwrap_or_else(|_| Err(tr("calendar.dialog.request_cancelled")));
            this.update_in(cx, |form, window, cx| {
                if !saving {
                    let state = form.state.read(cx);
                    form.dialog
                        .loaded(outcome.map(|options| state.with_option_names(options)));
                } else if form.dialog.saved(outcome) {
                    window.close_dialog(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let policy = self.state.read(cx).sensitivity_labels.policy;
        if policy.lowering_needs_reason && self.dialog.label_reason_missing() {
            let form = cx.entity();
            ask_label_reason(window, cx, move |reason, window, cx| {
                form.update(cx, |form, cx| {
                    form.dialog.set_label_reason(reason);
                    form.save(window, cx);
                })
            });
            return;
        }
        if let Some(changes) = self.dialog.begin_save() {
            self.request(changes, window, cx);
        }
    }
}

impl Render for MeetingOptionsForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let form = cx.entity();
        let edit_options: EditOptions = Rc::new(move |edit, cx| {
            form.update(cx, |form, cx| {
                if let Some(draft) = form.dialog.draft.as_mut() {
                    edit(draft);
                    cx.notify();
                }
            })
        });
        div()
            .debug_selector(|| "meeting-options".into())
            .child(meeting_options_body(&edit_options, &self.dialog))
    }
}

pub fn open_meeting_options(
    state: Entity<AppState>,
    target: MeetingTarget,
    window: &mut Window,
    cx: &mut App,
) {
    state.update(cx, |state, cx| state.load_sensitivity_labels(cx));
    let form = cx.new(|_| MeetingOptionsForm {
        state,
        target,
        dialog: OptionsDialog::loading(),
    });
    form.update(cx, |form, cx| form.request(Vec::new(), window, cx));
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let save_form = form.clone();
        let options = &form.read(cx).dialog;
        let can_save = options.can_save();
        let footer = DialogFooter::new()
            .child(
                Button::new("meeting-options-cancel")
                    .label(tr("common.cancel"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("meeting-options-save")
                    .primary()
                    .label(if options.saving {
                        tr("calls.options.saving")
                    } else {
                        tr("common.save")
                    })
                    .when(!can_save, |button| button.opacity(0.4))
                    .on_click(move |_, window, cx| {
                        save_form.update(cx, |form, cx| form.save(window, cx));
                    }),
            );
        dialog
            .title(tr("calls.options.title"))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .on_ok(|_, _, _| false)
            .footer(footer)
    });
}
