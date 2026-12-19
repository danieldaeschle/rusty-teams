//! Cold-start email prompt (ADR 0031).
//!
//! Shown instead of the splash when neither a persisted account context nor a migrated Work
//! Chrome profile exists yet (see [`app_base::account_context::load_or_detect_existing`]). The
//! email is used to ask Microsoft's `GetUserRealm.srf` whether it is a work/school or a
//! consumer account (`session::user_realm::lookup_realm`); the app then relaunches onto the
//! right path with no browser/backend ever started for the wrong one. On Linux and macOS a work
//! or school email also names the first sign-in, as the `login_hint` of the Teams start URL.
//!
//! An account added while the app runs ("Add another account") gets a Cancel button beside
//! Continue: it closes that account and shows the one shown before it.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::title_bar::{TITLE_BAR_HEIGHT, app_icon_image};
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;

const LOGO_SIZE: f32 = 64.;
const FORM_WIDTH: f32 = 320.;
const GAP: f32 = 12.;

pub struct ColdStartEmailPrompt {
    app: Entity<AppState>,
    input: Entity<InputState>,
    checking: bool,
    _subscription: Subscription,
}

impl ColdStartEmailPrompt {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx
            .new(|cx| InputState::new(window, cx).placeholder(tr("auth.email_prompt.placeholder")));
        input.update(cx, |state, cx| state.focus(window, cx));
        let subscription = cx.subscribe_in(&input, window, Self::on_input_event);
        ColdStartEmailPrompt {
            app,
            input,
            checking: false,
            _subscription: subscription,
        }
    }

    fn on_input_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { .. } => self.submit(window, cx),
            _ => {}
        }
    }

    fn email(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_owned()
    }

    fn submit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.checking {
            return;
        }
        let email = self.email(cx);
        if email.is_empty() {
            return;
        }
        self.checking = true;
        cx.notify();
        self.app
            .update(cx, |state, cx| state.submit_cold_start_email(email, cx));
        // The app relaunches once the realm lookup finishes; nothing more to drive here.
    }

    /// Only an account added while the app runs can be cancelled: a first run has no other.
    fn cancellable(&self, cx: &App) -> bool {
        self.app.read(cx).added_while_running
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.checking || !self.cancellable(cx) {
            return;
        }
        let slot = crate::loaded_accounts::slot_of(&self.app, cx);
        crate::loaded_accounts::close_account(slot, cx);
    }
}

impl Render for ColdStartEmailPrompt {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let checking = self.checking;
        let app_icon = crate::active_appearance::current(cx).app_icon;
        v_flex()
            .id("cold-start-email-prompt")
            .debug_selector(|| "shell/email-prompt".into())
            .occlude()
            .absolute()
            .top(px(TITLE_BAR_HEIGHT))
            .left_0()
            .right_0()
            .bottom_0()
            .items_center()
            .justify_center()
            .gap(px(GAP))
            .bg(theme::background())
            .child(img(app_icon_image(app_icon)).size(px(LOGO_SIZE)))
            .child(
                div()
                    .text_size(px(15.))
                    .text_color(theme::text())
                    .child(tr("auth.email_prompt.title")),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(theme::text_muted())
                    .max_w(px(FORM_WIDTH))
                    .child(tr("auth.email_prompt.hint")),
            )
            .child(
                div()
                    .w(px(FORM_WIDTH))
                    .child(Input::new(&self.input).disabled(checking)),
            )
            .child(
                h_flex()
                    .gap(px(GAP / 2.))
                    .when(self.cancellable(cx), |buttons| {
                        buttons.child(
                            Button::new("cold-start-email-cancel")
                                .label(tr("common.cancel"))
                                .disabled(checking)
                                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                        )
                    })
                    .child(
                        Button::new("cold-start-email-submit")
                            .primary()
                            .label(if checking {
                                tr("auth.email_prompt.checking")
                            } else {
                                tr("auth.email_prompt.continue")
                            })
                            .disabled(checking)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use app_base::accounts::Accounts;
    use gpui_kit::{AppContext as _, Entity, TestAppContext};

    use super::ColdStartEmailPrompt;
    use crate::app_state::AppState;
    use crate::loaded_accounts::tests::{FIRST, SECOND, slot, two_listed_accounts};

    fn prompt(state: &Entity<AppState>, cx: &mut TestAppContext) -> Entity<ColdStartEmailPrompt> {
        let prompt = cx.update(|cx| {
            crate::theme::apply(cx);
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ColdStartEmailPrompt::new(state.clone(), window, cx))
            })
            .expect("open the prompt")
            .1
        });
        cx.run_until_parked();
        prompt
    }

    #[gpui_kit::test]
    fn cancel_closes_an_account_added_while_running_and_shows_the_one_before(
        cx: &mut TestAppContext,
    ) {
        let folder = tempfile::tempdir().unwrap();
        let (accounts, first, second, path) = two_listed_accounts(folder.path(), cx);
        cx.update(|cx| crate::loaded_accounts::show_account(slot(SECOND), cx));
        cx.run_until_parked();

        // Opened at start: no Cancel, it has nothing to go back to.
        assert!(!cx.update(|cx| first.read(cx).added_while_running));
        let first_prompt = prompt(&first, cx);
        first_prompt.read_with(cx, |prompt, cx| assert!(!prompt.cancellable(cx)));
        cx.update(|cx| first_prompt.update(cx, |prompt, cx| prompt.cancel(cx)));
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(accounts.read(cx).homes(cx).len(), 2));

        let added = "cold-start-added";
        cx.update(|cx| crate::loaded_accounts::open_account(added, cx));
        cx.run_until_parked();
        let state = cx.update(|cx| accounts.read(cx).shown(cx).unwrap());
        assert!(cx.update(|cx| state.read(cx).added_while_running));
        assert_eq!(
            Accounts::load(&path).unwrap().slots,
            [slot(FIRST), slot(SECOND), slot(added)]
        );
        let prompt = prompt(&state, cx);
        prompt.read_with(cx, |prompt, cx| assert!(prompt.cancellable(cx)));

        cx.update(|cx| prompt.update(cx, |prompt, cx| prompt.cancel(cx)));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(accounts.read(cx).shown(cx), Some(second.clone()));
            assert_eq!(
                accounts.read(cx).homes(cx),
                vec![first.clone(), second.clone()]
            );
        });
        let saved = Accounts::load(&path).unwrap();
        assert_eq!(saved.slots, [slot(FIRST), slot(SECOND)]);
        assert_eq!(saved.shown, slot(SECOND));
    }
}
