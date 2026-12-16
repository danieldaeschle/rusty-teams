//! Cold-start email prompt (ADR 0031).
//!
//! Shown instead of the splash when neither a persisted account context nor a migrated Work
//! Chrome profile exists yet (see [`app_base::account_context::load_or_detect_existing`]). The
//! email is used to ask Microsoft's `GetUserRealm.srf` whether it is a work/school or a
//! consumer account (`session::user_realm::lookup_realm`); the app then relaunches onto the
//! right path with no browser/backend ever started for the wrong one. On Linux and macOS a work
//! or school email also names the first sign-in, as the `login_hint` of the Teams start URL.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, v_flex};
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
