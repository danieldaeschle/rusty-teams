//! The replies a bot suggests with the newest message, as buttons above the composer.
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use teams_core::{Draft, SuggestedReply};

use super::ConversationView;
use crate::app_state::Selection;
use crate::i18n::tr;
use crate::outgoing::Outgoing;
use crate::rows::Row;
use crate::theme;

pub(super) const SUGGESTED_REPLIES_TAG: &str = "suggested-replies";

impl ConversationView {
    pub(super) fn suggested_replies(&self, cx: &App) -> Vec<SuggestedReply> {
        let in_chat = matches!(
            self.current.as_ref().map(|current| &current.selection),
            Some(Selection::Chat(_))
        );
        if !in_chat || self.draft_active || self.is_detached() || !self.pending.is_empty() {
            return Vec::new();
        }
        let state = self.app.read(cx);
        let Some(me) = state.directory.me.as_ref() else {
            return Vec::new();
        };
        let rows = self.rows.borrow();
        let newest = rows.iter().rev().find_map(|row| match row {
            Row::Message(message) => Some(message),
            _ => None,
        });
        newest
            .and_then(|message| message.bot_notes.as_ref())
            .map(|notes| notes.replies_of(&me.user_id).to_vec())
            .unwrap_or_default()
    }

    pub(super) fn render_suggested_replies(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let replies = self.suggested_replies(cx);
        if replies.is_empty() || self.write_lock(cx).is_some() {
            return None;
        }
        let buttons = replies.into_iter().enumerate().map(|(index, reply)| {
            div()
                .id(("suggested-reply", index))
                .debug_selector(move || format!("{SUGGESTED_REPLIES_TAG}/{index}"))
                .max_w_full()
                .px(px(12.))
                .py(px(5.))
                .rounded(px(14.))
                .bg(theme::surface())
                .hover(|button| button.bg(theme::row_hover()))
                .cursor_pointer()
                .text_size(theme::text_label())
                .text_color(theme::accent_text())
                .truncate()
                .child(reply.title.clone())
                .on_click(cx.listener(move |this, _, window, cx| {
                    let outgoing = Outgoing {
                        draft: Draft::plain(&reply.text),
                        ..Outgoing::from_markdown("")
                    };
                    this.send(outgoing, window, cx);
                }))
        });
        Some(
            v_flex()
                .debug_selector(|| SUGGESTED_REPLIES_TAG.into())
                .px(px(20.))
                .pb(px(8.))
                .gap(px(4.))
                .child(h_flex().flex_wrap().gap(px(8.)).children(buttons))
                .child(
                    div()
                        .text_size(theme::text_caption())
                        .text_color(theme::text_muted())
                        .child(tr("conversation.suggested_by_bot")),
                )
                .into_any_element(),
        )
    }
}
