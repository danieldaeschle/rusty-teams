//! "What can I do?" on a message of the user's own that a rule of the organization stopped.
use std::rc::Rc;

use app_ui_kit::spoken::{read_heading, read_text};
use chatsvc::policy_case::{PolicyCase, PolicyDecision};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::radio::Radio;
use gpui_kit::component::{Disableable as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app_state::AppHandle;
use crate::i18n::tr;
use crate::notice::short_error;
use crate::runtime;
use crate::theme;

pub const POLICY_CONFIRM_TAG: &str = "policy-confirm";
pub const POLICY_OVERRIDE_TAG: &str = "policy-override";
pub const POLICY_REPORT_TAG: &str = "policy-report";
pub const POLICY_REASON_TAG: &str = "policy-reason";
const DIALOG_WIDTH: f32 = 520.;
const OVERRIDE: usize = 0;
const REPORT: usize = 1;
/// Under the words of its radio button.
const REASON_INDENT: f32 = 24.;

/// Reads what the rule lets the sender do, then asks. Without a choice the help page opens.
pub(super) fn open_policy_dialog(
    conversation_id: String,
    message_id: String,
    learn_more: &'static str,
    window: &mut Window,
    cx: &mut App,
) {
    let state = cx.global::<AppHandle>().0.clone();
    let Some(engine) = state.update(cx, |state, cx| state.chat_action_engine(cx)) else {
        return;
    };
    let Some(engine) = engine else {
        return show(conversation_id, message_id, demo_case(), window, cx);
    };
    let ids = (conversation_id.clone(), message_id.clone());
    let read = runtime::spawn(async move { engine.policy_case(&ids.0, &ids.1).await });
    window
        .spawn(cx, async move |cx| {
            let answer = read.await;
            cx.update(|window, cx| match answer {
                Ok(Ok(Some(case))) => show(conversation_id, message_id, case, window, cx),
                Ok(Ok(None)) => app_ui_kit::render::hooks::open_link(learn_more, cx),
                Ok(Err(error)) => state.update(cx, |state, cx| {
                    state.raise_notice(short_error(&error), None, cx)
                }),
                Err(_) => {}
            })
            .ok();
        })
        .detach();
}

fn demo_case() -> PolicyCase {
    let tip = serde_json::json!({
        "generalText": "Card numbers must not leave the payment system.",
        "complianceUrl": "https://example.com/card-numbers",
        "matchedConditionDescriptions": ["Message contains sensitive information: Credit Card Number"],
    });
    let copy = serde_json::json!({
        "content": "",
        "properties": {"genericStreamMetadata": {"policyTip": tip}},
    });
    let violation = serde_json::json!({"state": 1, "verdictDetails": 4});
    PolicyCase::new(violation, &copy).expect("the demo case has a tip")
}

struct PolicyChoice {
    case: PolicyCase,
    picked: Option<usize>,
    reason: Entity<InputState>,
    _changed: Subscription,
}

impl PolicyChoice {
    fn new(case: PolicyCase, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let reason = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("message_row.policy.justification"))
        });
        let changed = cx.subscribe(&reason, |this: &mut Self, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.picked = Some(OVERRIDE);
            }
            cx.notify();
        });
        PolicyChoice {
            case,
            picked: None,
            reason,
            _changed: changed,
        }
    }

    fn decision(&self, cx: &App) -> Option<PolicyDecision> {
        if !self.case.may_override() {
            return self.case.may_report().then_some(PolicyDecision::Report);
        }
        if self.picked? == REPORT {
            return Some(PolicyDecision::Report);
        }
        let reason = self.reason.read(cx).value().trim().to_owned();
        let missing = self.case.needs_reason() && reason.is_empty();
        let reason = (!reason.is_empty()).then_some(reason);
        (!missing).then_some(PolicyDecision::Override { reason })
    }

    fn pick(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.picked = Some(index);
        if index == OVERRIDE && self.case.needs_reason() {
            self.reason
                .update(cx, |reason, cx| reason.focus(window, cx));
        }
        cx.notify();
    }

    fn choice(
        &self,
        index: usize,
        tag: &'static str,
        label: &str,
        cx: &mut Context<Self>,
    ) -> Radio {
        Radio::new(tag)
            .debug_selector(move || tag.into())
            .label(tr(label))
            .checked(self.picked == Some(index))
            .on_click(cx.listener(move |this, _, window, cx| this.pick(index, window, cx)))
    }

    fn choices(&self, cx: &mut Context<Self>) -> Div {
        let label = if self.case.flagged() {
            "message_row.policy.override_flagged"
        } else {
            "message_row.policy.override"
        };
        v_flex()
            .gap(px(8.))
            .child(self.choice(OVERRIDE, POLICY_OVERRIDE_TAG, label, cx))
            .when(self.case.needs_reason(), |choices| {
                choices.child(
                    div()
                        .debug_selector(|| POLICY_REASON_TAG.into())
                        .pl(px(REASON_INDENT))
                        .child(Input::new(&self.reason)),
                )
            })
            .child(self.choice(REPORT, POLICY_REPORT_TAG, report_choice(&self.case), cx))
    }
}

impl Render for PolicyChoice {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let case = &self.case;
        let help = case.help.clone().map(|help| {
            Button::new("policy-help")
                .link()
                .label(tr("message_row.policy.learn_more"))
                .on_click(move |_, _, cx| app_ui_kit::render::hooks::open_link(&help, cx))
        });
        let conditions = case.conditions.iter().enumerate();
        v_flex()
            .gap(px(12.))
            .text_size(theme::text_body())
            .children(conditions.map(|(index, condition)| {
                read_text(("policy-condition", index), format!("\u{2022} {condition}"))
            }))
            .children(case.text.clone().map(|text| read_text("policy-text", text)))
            .children(help.map(|help| div().flex().child(help)))
            .when(case.may_report(), |body| {
                body.child(
                    read_heading("policy-choices", tr("message_row.policy.what_you_can_do"))
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(read_text("policy-explanation", tr(explanation(case))))
            })
            .when(case.may_override(), |body| body.child(self.choices(cx)))
    }
}

fn explanation(case: &PolicyCase) -> &'static str {
    match (case.may_override(), case.report_releases(), case.flagged()) {
        (true, true, false) => "message_row.policy.may_override_report",
        (true, true, true) => "message_row.policy.may_override_report_flagged",
        (true, false, false) => "message_row.policy.may_override",
        (true, false, true) => "message_row.policy.may_override_flagged",
        (false, true, false) => "message_row.policy.may_report_send",
        (false, true, true) => "message_row.policy.may_report_unflag",
        (false, false, false) => "message_row.policy.may_report",
        (false, false, true) => "message_row.policy.may_report_flagged",
    }
}

fn report_choice(case: &PolicyCase) -> &'static str {
    match (case.report_releases(), case.flagged()) {
        (true, false) => "message_row.policy.override_report",
        (true, true) => "message_row.policy.override_report_flagged",
        (false, _) => "message_row.policy.report_wrong",
    }
}

fn confirm_label(case: &PolicyCase) -> &'static str {
    match (case.may_override(), case.report_releases(), case.flagged()) {
        (true, ..) => "message_row.policy.confirm",
        (false, true, false) => "message_row.policy.report_send",
        (false, true, true) => "message_row.policy.report_unflag",
        (false, false, _) => "message_row.policy.report",
    }
}

fn show(
    conversation_id: String,
    message_id: String,
    case: PolicyCase,
    window: &mut Window,
    cx: &mut App,
) {
    if window.has_active_dialog(cx) {
        return;
    }
    let title = if case.flagged() {
        "message_row.policy.dialog_flagged"
    } else {
        "message_row.policy.dialog_blocked"
    };
    let (label, acts) = (confirm_label(&case), case.may_report());
    let form = cx.new(|cx| PolicyChoice::new(case, window, cx));
    let confirm: Rc<dyn Fn(&mut Window, &mut App)> = {
        let form = form.clone();
        Rc::new(move |window, cx| {
            let choice = form.read(cx);
            if let Some(decision) = choice.decision(cx) {
                let case = choice.case.clone();
                window.close_dialog(cx);
                decide(&conversation_id, &message_id, case, decision, cx);
            }
        })
    };
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let ready = form.read(cx).decision(cx).is_some();
        let (on_enter, on_click) = (confirm.clone(), confirm.clone());
        dialog
            .title(tr(title))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .on_ok(move |_, window, cx| {
                on_enter(window, cx);
                false
            })
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("policy-cancel")
                            .label(tr("common.cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .when(acts, |footer| {
                        footer.child(
                            Button::new(POLICY_CONFIRM_TAG)
                                .debug_selector(|| POLICY_CONFIRM_TAG.into())
                                .primary()
                                .label(tr(label))
                                .disabled(!ready)
                                .on_click(move |_, window, cx| on_click(window, cx)),
                        )
                    }),
            )
    });
}

fn decide(
    conversation_id: &str,
    message_id: &str,
    case: PolicyCase,
    decision: PolicyDecision,
    cx: &mut App,
) {
    let (conversation, message) = (conversation_id.to_owned(), message_id.to_owned());
    let state = cx.global::<AppHandle>().0.clone();
    state.update(cx, |state, cx| {
        let Some(Some(engine)) = state.chat_action_engine(cx) else {
            return;
        };
        state.run_chat_action(
            tr(confirm_label(&case)),
            async move {
                engine
                    .decide_policy(&conversation, &message, &case, &decision)
                    .await
            },
            |_, _| {},
            |_, _| {},
            cx,
        );
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chatsvc::policy_case::PolicyDecision;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{
        AppContext as _, Context, IntoElement, Modifiers, Render, Styled as _, TestAppContext,
        Window, WindowOptions, div,
    };
    use store::Store;

    use super::{
        POLICY_OVERRIDE_TAG, POLICY_REPORT_TAG, PolicyChoice, demo_case, open_policy_dialog,
    };
    use crate::app_state::{AppHandle, AppState, Mode};

    #[gpui_kit::test]
    fn an_override_with_a_reason_waits_for_the_reason(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (window, form) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| PolicyChoice::new(demo_case(), window, cx))
            })
            .unwrap()
        });
        let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
        visual.run_until_parked();
        let decision = |visual: &gpui_kit::VisualTestContext| {
            form.read_with(visual, |form, cx| form.decision(cx))
        };
        assert_eq!(decision(&visual), None);
        let report = visual.debug_bounds(POLICY_REPORT_TAG).unwrap().center();
        visual.simulate_click(report, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(decision(&visual), Some(PolicyDecision::Report));
        let choice = visual.debug_bounds(POLICY_OVERRIDE_TAG).unwrap().center();
        visual.simulate_click(choice, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(decision(&visual), None, "the rule asks for a reason");
        // Picking it puts the caret into the field.
        visual.simulate_input("Test card");
        visual.run_until_parked();
        let reason = Some("Test card".to_owned());
        assert_eq!(decision(&visual), Some(PolicyDecision::Override { reason }));
    }

    #[gpui_kit::test]
    fn the_dialog_stays_until_something_is_chosen(cx: &mut TestAppContext) {
        struct Page;
        impl Render for Page {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full()
            }
        }
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let window = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store, mode));
            cx.set_global(AppHandle(app));
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| cx.new(|_| Page))
                .unwrap()
                .0
        });
        let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
        visual.update(|window, cx| {
            open_policy_dialog("chat".into(), "message".into(), "", window, cx)
        });
        // A second press while the first is still reading.
        visual.update(|window, cx| {
            open_policy_dialog("chat".into(), "message".into(), "", window, cx)
        });
        visual.run_until_parked();
        assert!(visual.update(|window, cx| window.has_active_dialog(cx)));
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        assert!(
            visual.update(|window, cx| window.has_active_dialog(cx)),
            "nothing is chosen yet"
        );
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        assert!(!visual.update(|window, cx| window.has_active_dialog(cx)));
    }
}
