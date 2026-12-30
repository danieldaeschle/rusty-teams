//! Messages that arrive in the conversation in front have no notification: a screen reader says them.
use std::time::Duration;

use app_ui_kit::spoken::announcement;
use gpui_kit::*;

use super::ConversationView;
use crate::app_state::MessagesInFront;

/// A screen reader reads the text after it was told about it, so it stays for a while.
const KEPT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct NewMessages {
    pub read_aloud: bool,
    said: Vec<MessagesInFront>,
}

impl NewMessages {
    pub(super) fn elements(&self) -> impl Iterator<Item = impl IntoElement> {
        self.said.iter().map(|messages| {
            let id = ElementId::Name(format!("new-message-{}", messages.newest_id).into());
            announcement(id, messages.words.clone())
        })
    }

    /// What leaves the screen would be said again when it comes back.
    pub(super) fn forget_all(&mut self) {
        self.said.clear();
    }

    fn forget(&mut self, newest_id: &str) {
        self.said.retain(|messages| messages.newest_id != newest_id);
    }
}

impl ConversationView {
    pub(super) fn say_new_messages(&mut self, messages: &MessagesInFront, cx: &mut Context<Self>) {
        if !self.says_messages_of(&messages.conversation_id) {
            return;
        }
        self.new_messages.said.push(messages.clone());
        cx.notify();
        let newest_id = messages.newest_id.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(KEPT).await;
            this.update(cx, |this, cx| {
                this.new_messages.forget(&newest_id);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The same conversation can be open in a window behind this one, and in the pane beside it.
    fn says_messages_of(&self, conversation_id: &str) -> bool {
        self.new_messages.read_aloud
            && self.window_active
            && !self.covered
            && !self.in_pane
            && self.conversation_id().as_deref() == Some(conversation_id)
    }
}
