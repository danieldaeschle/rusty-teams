use gpui_kit::*;

use super::ConversationView;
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
        let last_read_index = self
            .rows
            .borrow()
            .iter()
            .position(|row| matches!(row, Row::Message(message) if message.new_marker));
        let (top_item, scrolled_up) = {
            let scroller = self.scroller.read(cx);
            (scroller.top_item(), scroller.is_scrolled_up())
        };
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
}
