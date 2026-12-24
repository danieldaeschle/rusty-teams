//! The page with all results of a search, in place of the chat list and the conversation.

use gpui_kit::Context;

use crate::app_state::{AppEvent, AppState};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchTab {
    All,
    Messages,
    Files,
    People,
    Channels,
    GroupChats,
}

impl SearchTab {
    pub const ALL: [SearchTab; 6] = [
        SearchTab::All,
        SearchTab::Messages,
        SearchTab::Files,
        SearchTab::People,
        SearchTab::Channels,
        SearchTab::GroupChats,
    ];

    pub fn label(self) -> String {
        app_base::ui_locale::tr(match self {
            SearchTab::All => "search_page.all",
            SearchTab::Messages => "search_page.messages",
            SearchTab::Files => "switcher.group_files",
            SearchTab::People => "switcher.group_people",
            SearchTab::Channels => "switcher.group_channels",
            SearchTab::GroupChats => "switcher.group_group_chats",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPage {
    pub query: String,
    pub tab: SearchTab,
}

impl AppState {
    pub fn open_search_page(&mut self, query: &str, tab: SearchTab, cx: &mut Context<Self>) {
        self.cancel_prejoin(cx);
        self.new_chat = false;
        self.quick_view = None;
        self.manage_team = None;
        self.search_page = Some(SearchPage {
            query: query.trim().to_owned(),
            tab,
        });
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    }

    pub fn show_search_tab(&mut self, tab: SearchTab, cx: &mut Context<Self>) {
        if let Some(page) = &mut self.search_page {
            page.tab = tab;
            cx.notify();
        }
    }

    pub fn close_search_page(&mut self, cx: &mut Context<Self>) {
        if self.search_page.take().is_some() {
            cx.emit(AppEvent::Sidebar);
            cx.notify();
        }
    }
}
