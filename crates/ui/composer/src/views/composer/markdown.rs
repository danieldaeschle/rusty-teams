//! Writing in Markdown: the switch between Markdown and rich text, and the preview of the message.

use gpui_kit::component::input::InputContent;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, h_flex};
use gpui_kit::*;

use super::upload::{image_id, image_token};
use super::{Composer, OBJECT_MARK, changed_span, enter_starts_line};
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::rows::{Delivery, MessageRow};
use crate::theme;

pub const COMPOSER_PREVIEW_TAG: &str = "composer/preview";
pub const PREVIEW_SWITCH_TAG: &str = "composer/preview-switch";
const PREVIEW_MAX_HEIGHT: f32 = 320.;

/// Draws a message as it stands in the chat.
pub type MessageLook = fn(&MessageRow, Place, &AppState, &App) -> AnyElement;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Chat,
    /// A post or a reply on a card of a channel.
    Card,
}

impl Composer {
    /// The chat owns the drawing of messages, so it hands it over.
    pub fn set_message_look(&mut self, look: MessageLook) {
        self.message_look = Some(look);
    }

    pub(super) fn set_markdown_mode(&mut self, on: bool, cx: &mut Context<Self>) {
        self.app
            .update(cx, |state, cx| state.set_markdown_mode(on, cx));
    }

    /// The mode is one for all chats, so another window or the settings can change it too.
    pub(super) fn follow_markdown_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on = self.app.read(cx).markdown_mode;
        if std::mem::replace(&mut self.writes_markdown, on) == on {
            return;
        }
        self.previewing = false;
        if !on && !self.is_draft_blank(cx) {
            self.format_typed_markdown(window, cx);
        }
        cx.notify();
    }

    /// In rich text the Markdown would be sent as it is typed. Undo brings it back.
    fn format_typed_markdown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A word that an IME still composes belongs to the draft too.
        self.on_change(window, cx);
        let raw = self.draft.text().to_owned();
        let tokens = self.input.read(cx).tokens().to_vec();
        let placed: Vec<_> = tokens
            .iter()
            .filter_map(|span| {
                let mut input = self.mention_inputs.get(span.token().id().as_ref())?.clone();
                input.text = span.token().text().strip_prefix('@')?.to_owned();
                Some((input, span.range()))
            })
            .collect();
        let typed = self.typed_span(&raw);
        let Some((mut formatted, mentions)) = self.draft.markdown_with_mentions(&placed, typed)
        else {
            return;
        };
        // The next word goes on behind the space or in the line that is there.
        let space = &raw[raw.trim_end().len()..];
        if !formatted.text().ends_with(space) {
            let kept = formatted.text().trim_end().len();
            formatted.replace(kept..formatted.text().len(), space);
        }
        formatted.take_edits();
        if formatted == self.draft {
            return;
        }
        let in_cell = self.cell_has_focus(window, cx);
        let (start, old_end, new_end) = changed_span(&raw, formatted.text());
        self.shift_anchors(start, old_end, new_end);
        let loading = std::mem::take(&mut self.pending_anchors);
        self.history.truncate(self.history_index + 1);
        let history = std::mem::take(&mut self.history);

        let text = formatted.text();
        let images = tokens.iter().filter_map(|span| image_id(span.token()));
        let mut content = InputContent::new(text.to_owned());
        for ((offset, _), id) in text.match_indices(OBJECT_MARK).zip(images) {
            let range = offset..offset + OBJECT_MARK.len_utf8();
            if let Ok(next) = content.clone().with_token(range, image_token(id)) {
                content = next;
            }
        }
        let content = self.with_mention_tokens(content, &formatted, &mentions);
        self.load_draft(formatted, content, window, cx);
        self.history.splice(0..0, history);
        self.history_index = self.history.len() - 1;
        self.pending_anchors = loading;
        self.close_popup();
        if in_cell {
            self.focus(window, cx);
        }
        self.schedule_draft_save(cx);
    }

    pub(super) fn render_preview_switch(&self, cx: &mut Context<Self>) -> Option<Div> {
        self.message_look?;
        if !self.app.read(cx).markdown_mode {
            return None;
        }
        let label = tr("composer.preview_message");
        Some(
            h_flex()
                .w_full()
                .justify_end()
                .px(px(12.))
                .pt(px(8.))
                .gap(px(8.))
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .child(label.clone())
                .child(
                    div().debug_selector(|| PREVIEW_SWITCH_TAG.into()).child(
                        Switch::new("composer-preview-switch")
                            .checked(self.previewing)
                            .disabled(!self.previewing && !self.can_preview(cx))
                            .accessibility_label(label)
                            .on_click(cx.listener(|this, checked: &bool, window, cx| {
                                this.preview(*checked, window, cx)
                            })),
                    ),
                ),
        )
    }

    fn can_preview(&self, cx: &App) -> bool {
        !self.is_draft_blank(cx) || !self.live_image_ids(cx).is_empty()
    }

    fn preview(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if on {
            self.on_change(window, cx);
            self.close_popup();
            self.previewing = true;
            // The box is not drawn now and must not take keys.
            self.preview_focus.focus(window, cx);
            cx.notify();
        } else {
            self.focus(window, cx);
        }
    }

    fn preview_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keys = &event.keystroke;
        match keys.key.as_str() {
            "escape" => self.preview(false, window, cx),
            "enter"
                if !event.is_held
                    && !keys.modifiers.shift
                    && !enter_starts_line(
                        self.current_enter_behavior(cx),
                        false,
                        keys.modifiers.secondary(),
                    )
                    && self.can_send(cx) =>
            {
                self.submit_current(window, cx)
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The message as it will stand in the chat, in place of the box.
    pub(super) fn render_preview(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let look = self.message_look.filter(|_| self.previewing)?;
        let mut row = crate::pending_rows::pending_row(
            "composer-preview".to_owned(),
            self.conversation_id.clone().unwrap_or_default(),
            None,
            chrono::Utc::now(),
            &self.compose(cx),
            Delivery::Delivered,
        );
        // The box shows these beside the text.
        row.files.clear();
        row.adaptive_cards.clear();
        row.link_preview = None;
        row.meeting_link = None;
        row.subject = None;
        row.banner = None;
        row.importance = Default::default();
        let place = if self.inline || self.post_subject.is_some() {
            Place::Card
        } else {
            Place::Chat
        };
        Some(
            div()
                .id("composer-preview")
                .debug_selector(|| COMPOSER_PREVIEW_TAG.into())
                .track_focus(&self.preview_focus)
                .on_key_down(cx.listener(Self::preview_key))
                .w_full()
                .max_h(px(PREVIEW_MAX_HEIGHT))
                .overflow_y_scroll()
                .px(px(8.))
                .py(px(6.))
                .child(look(&row, place, self.app.read(cx), cx))
                .into_any_element(),
        )
    }
}
