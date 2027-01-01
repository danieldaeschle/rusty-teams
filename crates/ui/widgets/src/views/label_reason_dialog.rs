//! Asks why a meeting gets a less sensitive label, as Teams does when the organization wants it.
use std::rc::Rc;

use app_ui_kit::spoken::read_text;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::{Disableable as _, v_flex};
use gpui_kit::*;

use crate::i18n::tr;
use crate::theme;

pub const LABEL_REASON_CONFIRM_TAG: &str = "label-reason-confirm";
pub const LABEL_REASON_OTHER_TAG: &str = "label-reason-other";
const DIALOG_WIDTH: f32 = 440.;
/// The limit of the field in Teams.
const REASON_LIMIT: usize = 250;
const READY_REASONS: [&str; 2] = [
    "calls.options.label_reason_not_needed",
    "calls.options.label_reason_wrong",
];
const OTHER: usize = READY_REASONS.len();

struct LabelReason {
    picked: usize,
    other: Entity<InputState>,
    _changed: Subscription,
}

impl LabelReason {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let other = cx.new(|cx| {
            InputState::new(window, cx).validate(|text, _| text.chars().count() <= REASON_LIMIT)
        });
        LabelReason {
            picked: 0,
            _changed: cx.subscribe(&other, |_, _, _: &InputEvent, cx| cx.notify()),
            other,
        }
    }

    fn reason(&self, cx: &App) -> Option<String> {
        let reason = match READY_REASONS.get(self.picked) {
            Some(key) => tr(key),
            None => self.other.read(cx).value().trim().to_owned(),
        };
        (!reason.is_empty()).then_some(reason)
    }
}

impl Render for LabelReason {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap(px(12.))
            .text_size(theme::text_body())
            .child(read_text(
                "label-reason-text",
                tr("calls.options.label_reason_text"),
            ))
            .child(
                RadioGroup::vertical("label-reason")
                    .selected_index(Some(self.picked))
                    .children(READY_REASONS.map(|key| Radio::new(key).label(tr(key))))
                    .child(
                        Radio::new(LABEL_REASON_OTHER_TAG)
                            .debug_selector(|| LABEL_REASON_OTHER_TAG.into())
                            .label(tr("calls.options.label_reason_other")),
                    )
                    .on_change(cx.listener(|this, index: &usize, window, cx| {
                        this.picked = *index;
                        if this.picked == OTHER {
                            this.other.update(cx, |other, cx| other.focus(window, cx));
                        }
                        cx.notify();
                    })),
            )
            .child(
                Input::new(&self.other)
                    .aria_label(tr("calls.options.label_reason_other"))
                    .disabled(self.picked != OTHER),
            )
    }
}

pub fn ask_label_reason(
    window: &mut Window,
    cx: &mut App,
    on_reason: impl Fn(String, &mut Window, &mut App) + 'static,
) {
    let form = cx.new(|cx| LabelReason::new(window, cx));
    let confirm: Rc<dyn Fn(&mut Window, &mut App)> = {
        let form = form.clone();
        Rc::new(move |window, cx| {
            if let Some(reason) = form.read(cx).reason(cx) {
                window.close_dialog(cx);
                on_reason(reason, window, cx);
            }
        })
    };
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let ready = form.read(cx).reason(cx).is_some();
        let (on_enter, on_click) = (confirm.clone(), confirm.clone());
        dialog
            .title(tr("calls.options.label_reason_title"))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .on_ok(move |_, window, cx| {
                on_enter(window, cx);
                false
            })
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("label-reason-cancel")
                            .label(tr("common.cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new(LABEL_REASON_CONFIRM_TAG)
                            .debug_selector(|| LABEL_REASON_CONFIRM_TAG.into())
                            .primary()
                            .label(tr("calls.options.label_reason_confirm"))
                            .disabled(!ready)
                            .on_click(move |_, window, cx| on_click(window, cx)),
                    ),
            )
    });
}
