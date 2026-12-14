use gpui_kit::*;

use super::ConversationView;

/// Part of the old view that stays in sight after Page Up or Page Down, so the
/// reader keeps their place.
const PAGE_OVERLAP: Pixels = px(48.);

/// The keys move by position, not by date: in a chat the top is the oldest
/// message, in a channel's post list it is the newest post.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageScroll {
    PageUp,
    PageDown,
    Top,
    Bottom,
}

impl ConversationView {
    /// Scrolls the open message, thread or post list as the wheel would: an open
    /// reaction list closes, and reaching the loading row at either end loads more.
    pub fn scroll_messages(&mut self, scroll: MessageScroll, cx: &mut Context<Self>) {
        if self.current.is_none()
            || self.draft_active
            || self.shared_active()
            || self.recap_active()
            || self.notes_space().is_some()
        {
            return;
        }
        self.close_reaction_details(cx);
        self.resume_older(cx);
        if scroll == MessageScroll::Bottom && self.is_detached() {
            self.leave_detached(cx);
            return;
        }
        self.scroller.update(cx, |scroller, cx| match scroll {
            MessageScroll::PageUp => scroller.page_up(PAGE_OVERLAP, cx),
            MessageScroll::PageDown => scroller.page_down(PAGE_OVERLAP, cx),
            MessageScroll::Top => {
                scroller.scroll_to_item(0, cx);
            }
            MessageScroll::Bottom => scroller.scroll_to_end(cx),
        });
    }
}
