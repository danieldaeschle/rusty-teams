//! Cold-start email prompt (ADR 0031).
//!
//! Shown instead of the splash when neither a persisted account context nor a migrated Work
//! Chrome profile exists yet (see [`state::account_context::load_or_detect_existing`]). The
//! email is used to ask Microsoft's `GetUserRealm.srf` whether it is a work/school or a
//! consumer account (`session::user_realm::lookup_realm`); the app then relaunches onto the
//! right path with no browser/backend ever started for the wrong one. On Linux and macOS a work
//! or school email also names the first sign-in, as the `login_hint` of the Teams start URL.
//! An email that starts in the work window while another account is signed in there asks first: that
//! account has to be signed out, which removes its data from the device.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use state::account_context;

use super::title_bar::{TITLE_BAR_HEIGHT, app_icon_image};
use crate::active_locale::localized_input;
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;
use app_ui_kit::settings_rows::switch;

const LOGO_SIZE: f32 = 64.;
const FORM_WIDTH: f32 = 320.;
const GAP: f32 = 12.;

pub struct ColdStartEmailPrompt {
    app: Entity<AppState>,
    input: Entity<InputState>,
    checking: bool,
    /// Windows only: its account may sign in by itself, whatever email is typed.
    os_sso: bool,
    _subscription: Subscription,
    _account_change: Subscription,
}

impl ColdStartEmailPrompt {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = localized_input(|| tr("auth.email_prompt.placeholder"), window, cx);
        input.update(cx, |state, cx| state.focus(window, cx));
        let subscription = cx.subscribe_in(&input, window, Self::on_input_event);
        let account_change = cx.observe_in(&app, window, Self::on_app_changed);
        let os_sso = account_context::os_sso_wanted(&app.read(cx).account);
        ColdStartEmailPrompt {
            app,
            input,
            checking: false,
            os_sso,
            _subscription: subscription,
            _account_change: account_change,
        }
    }

    /// Asks before the typed email signs another account out. The form is free again at once, so
    /// a dialog closed without a yes leaves a prompt that takes another email.
    fn on_app_changed(
        &mut self,
        app: Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if app.read(cx).cold_start_account_change.is_none() {
            return;
        }
        let Some(change) = app.update(cx, |state, _| state.cold_start_account_change.take()) else {
            return;
        };
        self.checking = false;
        cx.notify();
        crate::sign_out::confirm_account_change(&app, change, window, cx);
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
        // The restart after the lookup would end the call of another account.
        if self.app.read(cx).call_elsewhere {
            self.app.update(cx, |state, cx| {
                state.raise_notice(tr("calls.notice.already_in_call"), None, cx)
            });
            return;
        }
        if cfg!(windows) {
            self.save_os_sso(cx);
        }
        self.checking = true;
        cx.notify();
        self.app
            .update(cx, |state, cx| state.submit_cold_start_email(email, cx));
        // The app relaunches once the realm lookup finishes, or asks through `on_app_changed`.
    }
}

impl ColdStartEmailPrompt {
    fn save_os_sso(&self, cx: &App) {
        let account = &self.app.read(cx).account;
        if let Err(error) = account_context::set_os_sso_wanted(account, self.os_sso) {
            app_base::diagnostics::record(format!("os sso: choice not saved: {error}"));
        }
    }

    fn os_sso_choice(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .id("cold-start-os-sso")
            .w(px(FORM_WIDTH))
            .gap(px(GAP))
            .items_center()
            .cursor_pointer()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(theme::text_label())
                    .text_color(theme::text())
                    .child(tr("settings.general.os_sso")),
            )
            .child(switch(self.os_sso))
            .on_click(cx.listener(|this, _, _, cx| {
                this.os_sso = !this.os_sso;
                cx.notify();
            }))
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
                    .text_size(theme::text_label())
                    .text_color(theme::text_muted())
                    .max_w(px(FORM_WIDTH))
                    .child(tr("auth.email_prompt.hint")),
            )
            .child(
                div()
                    .w(px(FORM_WIDTH))
                    .child(Input::new(&self.input).disabled(checking)),
            )
            .when(cfg!(windows), |form| form.child(self.os_sso_choice(cx)))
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
            )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext};
    use store::Store;

    use super::ColdStartEmailPrompt;
    use crate::app_state::{AppState, ColdStartAccountChange, Mode};

    #[gpui_kit::test]
    fn another_work_account_is_asked_about_and_the_form_takes_another_email(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.update(crate::theme::apply);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let prompt = Rc::new(RefCell::new(None));
        let (_, cx) = cx.add_window_view({
            let app = app.clone();
            let prompt = prompt.clone();
            move |window, cx| {
                let view = cx.new(|cx| ColdStartEmailPrompt::new(app, window, cx));
                *prompt.borrow_mut() = Some(view.clone());
                gpui_kit::base::Root::new(view, window, cx)
            }
        });
        let prompt = prompt.take().expect("prompt view");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));

        // As after a submitted work email of another account than the cached one.
        cx.update(|_, cx| {
            prompt.update(cx, |prompt, _| prompt.checking = true);
            app.update(cx, |state, cx| {
                state.cold_start_account_change = Some(ColdStartAccountChange {
                    typed: "bob@contoso.example".to_owned(),
                    signed_in: "ada@contoso.example".to_owned(),
                });
                cx.notify();
            });
        });
        cx.run_until_parked();

        assert!(
            cx.update(|window, cx| window.has_active_dialog(cx)),
            "the sign-out question shows"
        );
        cx.update(|_, cx| {
            assert!(!prompt.read(cx).checking, "the form takes another email");
            assert_eq!(app.read(cx).cold_start_account_change, None);
        });

        // A call of another account: the restart would end it.
        cx.update(|window, cx| {
            app.update(cx, |state, _| state.call_elsewhere = true);
            prompt.update(cx, |prompt, cx| {
                prompt.input.update(cx, |input, cx| {
                    input.set_value("bob@contoso.example", window, cx)
                });
                prompt.submit(window, cx);
                assert!(!prompt.checking);
            });
        });
    }
}
