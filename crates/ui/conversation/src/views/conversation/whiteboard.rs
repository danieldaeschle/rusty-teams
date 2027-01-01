//! The Whiteboard tab of a meeting chat.

use app_base::open_link::open_url;
use app_base::task_dialog::sdk::is_whiteboard_page;
use app_ui_kit::spinner::spinner;
use app_viewers::views::web_board::{WebBoard, WebBoardEvent};
use gpui_kit::*;
use state::call::board::{ChatBoard, shared_board_page};

use super::ConversationView;
use crate::app_state::Selection;
use crate::i18n::tr;
use crate::runtime;
use crate::theme;
use crate::views::channel_tabs::ChannelPane;

#[derive(Default)]
pub(super) struct BoardPane {
    lookup: Option<Task<()>>,
    found: Option<ChatBoard>,
    shown: Option<(Entity<WebBoard>, Subscription)>,
}

impl BoardPane {
    pub(super) fn clear(&mut self) {
        *self = BoardPane::default();
    }

    /// The page goes, its address stays.
    pub(super) fn clear_shown(&mut self) {
        self.shown = None;
    }
}

impl ConversationView {
    pub(super) fn board_active(&self) -> bool {
        self.pane == ChannelPane::Whiteboard && self.in_chat()
    }

    /// A tab with a web page takes the place of the messages.
    pub(super) fn web_tab_active(&self) -> bool {
        self.board_active() || self.storyline_active()
    }

    pub(super) fn has_board_tab(&self, cx: &App) -> bool {
        (self.board_chat()).is_some_and(|chat_id| self.app.read(cx).can_show_board_tab(chat_id))
    }

    fn board_chat(&self) -> Option<&str> {
        match self.current.as_ref().map(|current| &current.selection) {
            Some(Selection::Chat(chat_id)) => Some(chat_id),
            _ => None,
        }
    }

    pub(super) fn open_board_pane(&mut self, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        if state.mode.demo {
            return;
        }
        let Some(chat_id) = self.board_chat() else {
            return;
        };
        let lookup = runtime::spawn(state.find_chat_board(chat_id));
        self.board.lookup = Some(cx.spawn(async move |this, cx| {
            let found = lookup.await.ok().flatten();
            this.update(cx, |this, cx| this.show_board(found, cx)).ok();
        }));
    }

    fn show_board(&mut self, found: Option<ChatBoard>, cx: &mut Context<Self>) {
        let Some(found) = found else {
            self.app.update(cx, |state, cx| {
                state.raise_notice(tr("calls.notice.whiteboard_open_failed"), None, cx)
            });
            self.select_pane(ChannelPane::Posts, cx);
            return;
        };
        let inside = self.app.read(cx).web_pages.is_some() && is_whiteboard_page(&found.board.url);
        self.board.found = Some(found);
        if !inside {
            self.leave_board_for_browser(cx);
        }
        cx.notify();
    }

    fn leave_board_for_browser(&mut self, cx: &mut Context<Self>) {
        if let Some(found) = &self.board.found {
            open_url(cx, &found.browser_url());
        }
        self.select_pane(ChannelPane::Posts, cx);
    }

    fn sync_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.board.shown.is_some() {
            return;
        }
        let Some(board) = self.board.found.as_ref().map(|found| found.board.clone()) else {
            return;
        };
        let app = self.app.clone();
        let engine = app.read(cx).engine.clone();
        let page = async move { shared_board_page(engine?, &board, None).await };
        let page = cx.new(|cx| WebBoard::new(app, page, window, cx));
        let events = cx.subscribe(&page, |this, _, event, cx| match event {
            WebBoardEvent::Ready | WebBoardEvent::Setup(_) => {}
            WebBoardEvent::Address { url, .. } => this.keep_board_address(url.clone()),
            WebBoardEvent::Failed => this.leave_board_for_browser(cx),
        });
        self.board.shown = Some((page, events));
    }

    fn keep_board_address(&mut self, url: String) {
        if let Some(found) = &mut self.board.found {
            found.board.url = url.clone();
            runtime::spawn(found.clone().keep_address(url));
        }
    }

    pub(super) fn render_board(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.sync_board(window, cx);
        let pane = div().size_full().bg(theme::surface());
        match &self.board.shown {
            Some((page, _)) => pane.child(page.clone()),
            None => (pane.flex().items_center().justify_center())
                .children(self.board.lookup.is_some().then(|| spinner(28.))),
        }
        .into_any_element()
    }
}
