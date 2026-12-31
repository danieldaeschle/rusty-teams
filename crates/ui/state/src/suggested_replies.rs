//! The answers Teams suggests for the latest message of a chat.

use chrono::{DateTime, Utc};
use gpui_kit::Context;
use teams_core::{SuggestedReplies, Suggestion};

use crate::app_state::{AppEvent, AppState};
use crate::runtime;

impl AppState {
    /// Whether the organization has them: without them Teams shows no switch either.
    pub fn has_suggested_replies(&self) -> bool {
        self.mode.demo || self.engine.is_some() && self.suggests_replies
    }

    pub fn suggested_replies(
        &self,
        chat_id: &str,
        newest: &str,
        edited_at: Option<DateTime<Utc>>,
    ) -> Vec<Suggestion> {
        if !self.has_suggested_replies() || !self.account_chat_settings().suggested_replies {
            return Vec::new();
        }
        self.suggested_replies
            .get(chat_id)
            .map(|replies| {
                let one_on_one = self.one_on_one_partner(chat_id).is_some();
                replies.answering(newest, edited_at, one_on_one)
            })
            .unwrap_or_default()
    }

    pub fn refresh_suggested_replies(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        if self.sidebar.chats.iter().all(|chat| chat.id != chat_id) {
            return;
        }
        if self.mode.demo {
            if let Some(replies) = crate::demo::suggested_replies(&self.store, chat_id) {
                self.keep_suggested_replies(chat_id, replies, cx);
            }
            return;
        }
        let Some(engine) = self.engine.clone().filter(|_| self.suggests_replies) else {
            return;
        };
        let chat_id = chat_id.to_owned();
        let asked = chat_id.clone();
        let read = runtime::spawn(async move { engine.suggested_replies(&asked).await });
        cx.spawn(async move |this, cx| {
            let Ok(answer) = read.await else {
                return;
            };
            this.update(cx, |state, cx| match answer {
                Ok(replies) => state.keep_suggested_replies(&chat_id, replies, cx),
                Err(error) => state
                    .diagnostics
                    .record_debug(format!("suggested replies not read: {error}")),
            })
            .ok();
        })
        .detach();
    }

    pub fn keep_suggested_replies(
        &mut self,
        chat_id: &str,
        replies: SuggestedReplies,
        cx: &mut Context<Self>,
    ) {
        let before = self
            .suggested_replies
            .insert(chat_id.to_owned(), replies.clone());
        if before.unwrap_or_default() != replies {
            cx.emit(AppEvent::SuggestedReplies(chat_id.to_owned()));
        }
    }
}
