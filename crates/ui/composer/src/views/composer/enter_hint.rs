//! The line below the box that says which key starts a new line. Teams shows it as soon as there is
//! text, and a click on the key opens the setting.

use app_base::ui_locale::active_language;
use app_ui_kit::spoken::SpokenControl as _;
use app_widgets::main_window;
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use state::settings_section::SettingsSection;
use teams_core::EnterKeyBehavior;

use super::{Composer, enter_behavior};
use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::theme;
use crate::views::shortcuts::display_keys;

pub const ENTER_HINT_TAG: &str = "composer/enter-hint";
pub const ENTER_HINT_KEY_TAG: &str = "composer/enter-hint/key";
/// As high as the space below the box of a chat, so that box does not move when the hint appears.
/// A reply inside a post has no such space and grows by this line.
pub(super) const ENTER_HINT_HEIGHT: f32 = 16.;
const KEY_PLACEHOLDER: &str = "%{key}";
const RIGHT_TO_LEFT_LANGUAGE: &str = "ar";

/// The key that starts a new line, as the shortcuts name it.
pub(super) fn new_line_keys(behavior: EnterKeyBehavior) -> &'static str {
    match behavior {
        EnterKeyBehavior::Send => "shift-enter",
        EnterKeyBehavior::NewLine => "enter",
    }
}

/// Settings open in the main window, and the composer can be in a window of its own. The second
/// step is deferred, so a main window reopened from the tray exists and listens by then.
fn open_chat_settings(app: Entity<AppState>, cx: &mut App) {
    main_window::show(cx);
    cx.defer(move |cx| {
        app.update(cx, |state, cx| {
            state.open_settings(SettingsSection::Chats, cx)
        });
    });
}

impl Composer {
    /// What plain Enter does now: the account setting, or a new line while the box is expanded.
    pub(super) fn current_enter_behavior(&self, cx: &App) -> EnterKeyBehavior {
        let app = self.app.read(cx);
        enter_behavior(
            app.account_chat_settings().enter_key,
            (self.format_bar_open() || self.post_layout()) && !app.markdown_mode,
        )
    }

    pub(super) fn render_enter_hint(&self, cx: &mut Context<Self>) -> Option<Div> {
        // In the rewrite panel Enter belongs to the prompt.
        if self.is_draft_blank(cx) || self.rewrite.open {
            return None;
        }
        let key = display_keys(new_line_keys(self.current_enter_behavior(cx)));
        let text = tr("composer.enter_hint");
        let (before, after) = text.split_once(KEY_PLACEHOLDER).unwrap_or(("", &text));
        // The drawn text around the key has no role, so the button says the whole sentence.
        let sentence = tr_with("composer.enter_hint", &[("key", &key)]);
        let right_to_left = active_language() == RIGHT_TO_LEFT_LANGUAGE;
        let app = self.app.clone();
        Some(
            h_flex()
                .debug_selector(|| ENTER_HINT_TAG.into())
                .w_full()
                // The interface is not mirrored: the line stays left, only its words change sides.
                .when(right_to_left, |line| {
                    line.flex_row_reverse().justify_start()
                })
                .h(px(ENTER_HINT_HEIGHT))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(theme::text_caption())
                .text_color(theme::text_muted())
                .child(before.to_owned())
                .child(
                    div()
                        .id("composer-enter-hint-key")
                        .button_named(sentence)
                        .debug_selector(|| ENTER_HINT_KEY_TAG.into())
                        .flex_none()
                        .cursor_pointer()
                        .text_color(theme::accent_text())
                        .hover(|key| key.underline())
                        .on_press(move |_, _, cx| open_chat_settings(app.clone(), cx))
                        .child(key),
                )
                .child(after.to_owned()),
        )
    }
}
