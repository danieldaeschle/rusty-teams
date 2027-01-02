use gpui_kit::*;

use super::{ConversationView, JUMP_CONTEXT_MESSAGES, JUMP_SCAN_LIMIT};
use crate::i18n::tr;
use crate::read_state::{JumpTarget, jump_target};
use crate::rows::Row;
use crate::views::shortcuts::keys_for_label;

const JUMP_SHORTCUT_LABEL: &str = "Jump to last read or newest message";

pub(super) fn jump_to_newest_label() -> String {
    tr("conversation.jump_to_newest")
}

pub(super) fn jump_to_newest_tooltip() -> SharedString {
    let label = jump_to_newest_label();
    match keys_for_label(JUMP_SHORTCUT_LABEL) {
        Some(keys) => format!("{label} ({keys})").into(),
        None => label.into(),
    }
}

impl ConversationView {
    pub fn picks_cloud_files(&self, cx: &App) -> bool {
        std::iter::once(&self.composer)
            .chain(self.reply_composer())
            .any(|composer| composer.read(cx).picks_cloud_files())
    }

    pub fn jump_to_last_read_or_newest(&mut self, cx: &mut Context<Self>) {
        if self.current.is_none() || self.feed_newest_first(cx) {
            return;
        }
        if self.is_detached() {
            self.leave_detached(cx);
            return;
        }
        let last_read_index = self.last_read_index();
        let (top_item, scrolled_up) = {
            let scroller = self.scroller.read(cx);
            (scroller.top_item(), scroller.is_scrolled_up())
        };
        if last_read_index.is_none() && !scrolled_up && self.load_first_unread(cx) {
            if let Some(index) = self.last_read_index() {
                self.scroller
                    .update(cx, |scroller, cx| scroller.scroll_to_item(index, cx));
            }
            return;
        }
        let Some(target) = jump_target(last_read_index, top_item, scrolled_up) else {
            return;
        };
        self.scroller.update(cx, |scroller, cx| match target {
            JumpTarget::Newest => scroller.scroll_to_end(cx),
            JumpTarget::LastRead(index) => {
                scroller.scroll_to_item(index, cx);
            }
        });
    }

    fn last_read_index(&self) -> Option<usize> {
        let rows = self.rows.borrow();
        rows.iter()
            .position(|row| matches!(row, Row::Message(message) if message.new_marker))
    }

    /// False when the first unread message is loaded already or not in the cache.
    fn load_first_unread(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(current) = self.current.as_mut().filter(|current| !current.opening) else {
            return false;
        };
        let Some(unread_id) = &current.first_unread else {
            return false;
        };
        let store = &self.app.read(cx).store;
        let needed = store
            .messages_back_to(
                current.selection.conversation_id(),
                unread_id,
                JUMP_SCAN_LIMIT,
            )
            .unwrap_or_default();
        if needed <= current.loaded_count {
            return false;
        }
        current.loaded_limit = needed + JUMP_CONTEXT_MESSAGES;
        self.rebuild(false, cx);
        true
    }
}
