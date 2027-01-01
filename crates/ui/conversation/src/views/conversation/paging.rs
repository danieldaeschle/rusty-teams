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
    /// False while a tab, the new-chat page or the empty notes page takes the place of the rows.
    pub(super) fn shows_messages(&self) -> bool {
        self.current.is_some()
            && !self.draft_active
            && !self.shared_active()
            && !self.recap_active()
            && !self.storyline_active()
            && self.notes_space().is_none()
    }

    /// Scrolls the open message, thread or post list as the wheel would: an open
    /// reaction list closes, and reaching the loading row at either end loads more.
    /// Top is the top of the loaded rows, so one Home in a long chat shows the
    /// loading row and older history comes in from there.
    pub fn scroll_messages(&mut self, scroll: MessageScroll, cx: &mut Context<Self>) {
        if self.shared_active() {
            self.scroll_shared_messages(scroll, PAGE_OVERLAP, cx);
            return;
        }
        if self.shows_recap() {
            self.scroll_recap(scroll, PAGE_OVERLAP, cx);
            return;
        }
        if !self.shows_messages() {
            return;
        }
        self.close_reaction_details(cx);
        self.resume_older(cx);
        if scroll == MessageScroll::Bottom && self.is_detached() {
            self.leave_detached(cx);
            return;
        }
        let newest_on_top = self.feed_newest_first(cx);
        self.scroller.update(cx, |scroller, cx| match scroll {
            MessageScroll::PageUp => scroller.page_up(PAGE_OVERLAP, cx),
            MessageScroll::PageDown => scroller.page_down(PAGE_OVERLAP, cx),
            MessageScroll::Top => {
                // An empty list has no row to go to; there is nothing else to do.
                let _ = scroller.scroll_to_item(0, cx);
            }
            MessageScroll::Bottom => {
                scroller.scroll_to_end(cx);
                if newest_on_top {
                    scroller.stop_following();
                }
            }
        });
    }
}
