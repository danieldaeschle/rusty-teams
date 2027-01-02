//! Apps that become a tab at the top of a chat, after a page of the app asked what it shows.

use std::future::Future;

use app_base::task_dialog::sdk::TabSetup;
use gpui_kit::Context;
use teams_core::{AppTab, NewTab, TabTarget};

pub use teams_core::{ChatApp, TabApp};

use crate::app_page::{Opened, Place, page_of};
use crate::app_state::{AppState, Selection};
use crate::call::board::BoardPage;

impl AppState {
    /// Only chats: the apps of a channel belong to its team.
    pub fn offers_tab_apps(&self, conversation_id: &str) -> bool {
        self.hosts_app_pages()
            && !self.is_channel(conversation_id)
            && self.can_change_tabs(&Selection::Chat(conversation_id.to_owned()))
    }

    pub fn tab_apps(
        &self,
        chat_id: &str,
    ) -> impl Future<Output = Result<Vec<TabApp>, String>> + Send + use<> {
        let (engine, chat_id) = (self.engine.clone(), chat_id.to_owned());
        async move {
            let Some(engine) = engine else {
                return Ok(crate::demo::tab_apps());
            };
            let apps = engine.tab_apps(&chat_id).await;
            apps.map_err(|error| error.to_string())
        }
    }

    /// Everybody in the chat has the app then.
    pub fn add_tab_app(
        &self,
        chat_id: &str,
        found: &TabApp,
    ) -> impl Future<Output = Result<(), String>> + Send + use<> {
        let (engine, chat_id) = (self.engine.clone(), chat_id.to_owned());
        let missing = found.to_add.clone();
        async move {
            let Some((engine, definition)) = engine.zip(missing) else {
                return Ok(());
            };
            let added = engine.add_app_to_chat(&chat_id, &definition).await;
            added.map_err(|error| error.to_string())
        }
    }

    pub fn tab_setup_page(
        &self,
        chat_id: &str,
        found: TabApp,
    ) -> impl Future<Output = Option<BoardPage>> + Send + use<> {
        let (engine, chat_id) = (self.engine.clone(), chat_id.to_owned());
        let meeting = self.meeting_for_apps(&chat_id);
        async move {
            let engine = engine?;
            let tab = AppTab {
                entity_id: String::new(),
                content_url: found.setup_url,
                scopes: Vec::new(),
            };
            let opened = Opened {
                tab: &tab,
                sub_entity_id: None,
                place: Place::TabSetup(&chat_id),
                meeting,
            };
            let page = page_of(engine, &found.app, opened).await?;
            Some(BoardPage {
                html: page.html,
                context: page.context,
            })
        }
    }

    pub fn add_app_tab(
        &mut self,
        chat_id: &str,
        app: &TabApp,
        setup: TabSetup,
        cx: &mut Context<Self>,
    ) {
        self.add_app_tab_then(chat_id, app, setup, cx, |_, _| {});
    }

    pub(crate) fn add_app_tab_then(
        &mut self,
        chat_id: &str,
        app: &TabApp,
        setup: TabSetup,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        let name = setup.name.unwrap_or_else(|| app.app.name.clone());
        let tab = NewTab {
            name: self.free_tab_name(chat_id, &name),
            target: TabTarget::App {
                app_id: app.app.app_id.clone(),
                entity_id: setup.entity_id,
                content_url: setup.content_url,
                website_url: setup.website_url,
                remove_url: setup.remove_url,
            },
        };
        self.add_tab_then(chat_id, tab, cx, then);
    }
}
