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
    Meetings,
    Images,
}

impl SearchTab {
    pub const ALL: [SearchTab; 8] = [
        SearchTab::All,
        SearchTab::Messages,
        SearchTab::Files,
        SearchTab::People,
        SearchTab::Channels,
        SearchTab::GroupChats,
        SearchTab::Meetings,
        SearchTab::Images,
    ];

    pub fn label(self) -> String {
        app_base::ui_locale::tr(match self {
            SearchTab::All => "search_page.all",
            SearchTab::Messages => "search_page.messages",
            SearchTab::Files => "switcher.group_files",
            SearchTab::People => "switcher.group_people",
            SearchTab::Channels => "switcher.group_channels",
            SearchTab::GroupChats => "switcher.group_group_chats",
            SearchTab::Meetings => "switcher.group_meetings",
            SearchTab::Images => "search_page.images",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPage {
    pub query: String,
    pub tab: SearchTab,
    /// User id and name of the person whose messages it shows first.
    pub from: Option<(String, String)>,
}

impl SearchPage {
    /// What the search field shows while the page is open.
    pub fn label(&self) -> Option<String> {
        match &self.from {
            _ if !self.query.is_empty() => Some(self.query.clone()),
            Some((_, name)) => Some(format!("from:{name}")),
            None => None,
        }
    }
}

impl AppState {
    pub fn open_search_page(&mut self, query: &str, tab: SearchTab, cx: &mut Context<Self>) {
        let query = query.trim().to_owned();
        self.show_search_page(
            SearchPage {
                query,
                tab,
                from: None,
            },
            cx,
        );
    }

    /// Every message of a person.
    pub fn open_messages_from(&mut self, user_id: &str, name: &str, cx: &mut Context<Self>) {
        self.show_search_page(
            SearchPage {
                query: String::new(),
                tab: SearchTab::Messages,
                from: Some((user_id.to_owned(), name.to_owned())),
            },
            cx,
        );
    }

    fn show_search_page(&mut self, page: SearchPage, cx: &mut Context<Self>) {
        if let Some(pending) = &self.prejoin {
            self.cancel_prejoin(pending.id, cx);
        }
        self.new_chat = false;
        self.quick_view = None;
        self.manage_team = None;
        self.join_teams = None;
        self.document = None;
        self.organization = None;
        self.all_teams = None;
        self.contacts.open = false;
        self.search_page = Some(page);
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    }

    /// Without a query the search field names the person whose messages the page shows.
    pub fn set_search_person(&mut self, from: Option<(String, String)>, cx: &mut Context<Self>) {
        if let Some(page) = &mut self.search_page {
            page.from = from;
            cx.notify();
        }
    }

    /// Other words for the open search. Its tab and filters stay.
    pub fn set_search_query(&mut self, query: String, cx: &mut Context<Self>) {
        if let Some(page) = &mut self.search_page {
            page.query = query;
            cx.notify();
        }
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
