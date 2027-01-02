//! "Report this message": the reason, then the report to the organization and Microsoft.
use std::rc::Rc;

use app_ui_kit::spoken::read_news;
use chatsvc::message_report::{MAX_EXPLANATION, ReportReason};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::{Disableable as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::runtime;
use crate::theme;

pub const REPORT_SEND_TAG: &str = "report-send";
const DIALOG_WIDTH: f32 = 520.;
/// Under the words of its radio button.
const EXPLANATION_INDENT: f32 = 24.;

struct ReportForm {
    /// Of the window that asks: a popped out chat can belong to another organization.
    app: Entity<AppState>,
    conversation_id: String,
    message_id: String,
    reasons: Vec<ReportReason>,
    picked: Option<ReportReason>,
    explanation: Entity<InputState>,
    _typed: Subscription,
    sending: bool,
    sent: bool,
    failed: bool,
}

fn reason_key(reason: ReportReason) -> &'static str {
    match reason {
        ReportReason::Inappropriate => "message_report.inappropriate",
        ReportReason::SecurityRisk => "message_report.security_risk",
        ReportReason::NotASecurityRisk => "message_report.not_a_security_risk",
    }
}

/// Who gets to see what.
fn privacy_key(reason: ReportReason) -> &'static str {
    match reason {
        ReportReason::Inappropriate => "message_report.inappropriate_privacy",
        ReportReason::SecurityRisk => "message_report.security_risk_privacy",
        ReportReason::NotASecurityRisk => "message_report.not_a_security_risk_privacy",
    }
}

impl ReportForm {
    fn pick(&mut self, reason: ReportReason, window: &mut Window, cx: &mut Context<Self>) {
        self.picked = Some(reason);
        if reason == ReportReason::NotASecurityRisk {
            self.explanation
                .update(cx, |explanation, cx| explanation.focus(window, cx));
        }
        cx.notify();
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reason) = self.picked.filter(|_| !self.sending && !self.sent) else {
            return;
        };
        let state = self.app.clone();
        let Some(engine) = state.update(cx, |state, cx| state.chat_action_engine(cx)) else {
            return;
        };
        self.sending = true;
        self.failed = false;
        cx.notify();
        let explanation = self.explanation.read(cx).value().trim().to_owned();
        let (conversation, message) = (self.conversation_id.clone(), self.message_id.clone());
        let sent = runtime::spawn(async move {
            match engine {
                Some(engine) => {
                    engine
                        .report_message(&conversation, &message, reason, &explanation)
                        .await
                }
                None => Ok(()),
            }
        });
        let dialog_id = window.top_dialog(cx);
        cx.spawn_in(window, async move |this, cx| {
            let sent = matches!(sent.await, Ok(Ok(())));
            if sent {
                state.update(cx, |state, cx| {
                    state.raise_notice(tr("message_report.sent"), None, cx)
                });
            }
            // A closed dialog has nothing left to show, but a report that failed must not pass
            // for a sent one.
            let open = this.update_in(cx, |this, window, cx| {
                this.sending = false;
                this.failed = !sent;
                this.sent = sent;
                if sent {
                    window.close_dialog_id(dialog_id, cx);
                }
                cx.notify();
            });
            if open.is_err() && !sent {
                state.update(cx, |state, cx| {
                    state.raise_notice(tr("message_report.failed"), None, cx)
                });
            }
        })
        .detach();
    }
}

impl Render for ReportForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let picked = self
            .reasons
            .iter()
            .position(|reason| Some(*reason) == self.picked);
        let typed = self.explanation.read(cx).value().chars().count();
        v_flex()
            .gap(px(12.))
            .text_size(theme::text_body())
            .child(
                RadioGroup::vertical("report-reasons")
                    .selected_index(picked)
                    .on_click(cx.listener(|this, index: &usize, window, cx| {
                        if let Some(reason) = this.reasons.get(*index).copied() {
                            this.pick(reason, window, cx);
                        }
                    }))
                    .children(self.reasons.iter().map(|&reason| {
                        Radio::new(reason_key(reason))
                            .debug_selector(move || reason_key(reason).into())
                            .label(tr(reason_key(reason)))
                    })),
            )
            .when(
                self.picked == Some(ReportReason::NotASecurityRisk),
                |form| {
                    form.child(
                        div()
                            .pl(px(EXPLANATION_INDENT))
                            .child(Input::new(&self.explanation))
                            .child(
                                div()
                                    .text_size(theme::text_small())
                                    .text_color(theme::text_muted())
                                    .child(tr_with(
                                        "message_report.length",
                                        &[
                                            ("current", &typed.to_string()),
                                            ("max", &MAX_EXPLANATION.to_string()),
                                        ],
                                    )),
                            ),
                    )
                },
            )
            .children(self.picked.map(|reason| {
                read_news("report-privacy", tr(privacy_key(reason)))
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
            }))
            .when(self.failed, |form| {
                form.child(
                    read_news("report-problem", tr("message_report.failed"))
                        .text_size(theme::text_small())
                        .text_color(theme::red_soft()),
                )
            })
    }
}

pub(super) fn open_report_dialog(
    app: Entity<AppState>,
    conversation_id: String,
    message_id: String,
    reasons: Vec<ReportReason>,
    window: &mut Window,
    cx: &mut App,
) {
    let explanation = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(tr("message_report.explanation"))
            .validate(|text, _| text.chars().count() <= MAX_EXPLANATION)
    });
    let form = cx.new(|cx| ReportForm {
        app,
        conversation_id,
        message_id,
        picked: match reasons[..] {
            [only] => Some(only),
            _ => None,
        },
        reasons,
        _typed: cx.observe(&explanation, |_, _, cx| cx.notify()),
        explanation,
        sending: false,
        sent: false,
        failed: false,
    });
    let send: Rc<dyn Fn(&mut Window, &mut App)> = {
        let form = form.clone();
        Rc::new(move |window, cx| form.update(cx, |form, cx| form.send(window, cx)))
    };
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let (ready, sending) = {
            let form = form.read(cx);
            (form.picked.is_some() && !form.sent, form.sending)
        };
        let on_click = send.clone();
        dialog
            .title(tr("message_menu.report"))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            // Enter on a reason picks nothing, so it must not send the one picked before.
            .on_ok(|_, _, _| false)
            // Closing does not stop a report that is on its way.
            .on_cancel(move |_, _, _| !sending)
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("report-cancel")
                            .label(tr("common.cancel"))
                            .disabled(sending)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new(REPORT_SEND_TAG)
                            .debug_selector(|| REPORT_SEND_TAG.into())
                            .primary()
                            .label(tr("message_report.send"))
                            // Not disabled while it sends: that would take the keyboard out of
                            // the dialog.
                            .loading(sending)
                            .disabled(!ready)
                            .on_click(move |_, window, cx| on_click(window, cx)),
                    ),
            )
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chatsvc::message_report::{ReportReason, ReportRights, ReportedMessage};
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{
        AppContext as _, Context, IntoElement, Modifiers, Render, Styled as _, TestAppContext,
        Window, WindowOptions, div,
    };
    use store::Store;

    use super::{REPORT_SEND_TAG, open_report_dialog, reason_key};
    use crate::app_state::{AppHandle, AppState, Mode};

    #[gpui_kit::test]
    fn a_report_needs_a_reason_and_closes_the_dialog(cx: &mut TestAppContext) {
        struct Page;
        impl Render for Page {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full()
            }
        }
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let (window, app) = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store, mode));
            cx.set_global(AppHandle(app.clone()));
            let window =
                gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| cx.new(|_| Page));
            (window.unwrap().0, app)
        });
        let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
        let reasons = ReportRights::all().reasons(ReportedMessage {
            own: false,
            in_chat: true,
            link_warning: false,
        });
        visual.update(|window, cx| {
            open_report_dialog(app.clone(), "chat".into(), "42".into(), reasons, window, cx)
        });
        visual.run_until_parked();
        let is_open = |visual: &mut gpui_kit::VisualTestContext| {
            visual.update(|window, cx| window.has_active_dialog(cx))
        };
        let press = |visual: &mut gpui_kit::VisualTestContext, tag| {
            // The dialog slides in, so the place of a button is only right once it stands still.
            std::thread::sleep(std::time::Duration::from_millis(400));
            visual.update(|window, _| window.refresh());
            visual.run_until_parked();
            let at = visual.debug_bounds(tag).unwrap().center();
            visual.simulate_click(at, Modifiers::default());
            visual.run_until_parked();
        };
        press(&mut visual, REPORT_SEND_TAG);
        assert!(is_open(&mut visual), "no reason is picked yet");
        press(&mut visual, reason_key(ReportReason::SecurityRisk));
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(100));
        visual.run_until_parked();
        assert!(is_open(&mut visual), "only the button sends");
        press(&mut visual, REPORT_SEND_TAG);
        for _ in 0..50 {
            visual.run_until_parked();
            if !is_open(&mut visual) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("the dialog stays after the report");
    }
}
