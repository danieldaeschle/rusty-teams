//! The apps that stand in the side panel of a meeting.

use chatsvc::cards::{PanelApp, TabApp};
use chatsvc::pins::AppTabPage;
use chatsvc::{AppTab, ChatApp};
use serde_json::Value;

use crate::engine::SyncEngine;
use crate::error::Result;
use crate::remote::Remote;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingApp {
    /// Stays the same while the meeting's chat keeps the tab.
    pub id: String,
    pub name: String,
    pub app: ChatApp,
    pub page: AppTab,
    /// The app is only allowed in the chat: [`SyncEngine::add_app_to_chat`] comes before the page.
    pub to_add: Option<Value>,
}

/// The tabs that people added come first, in their order, then the pages that apps bring along.
fn meeting_apps(apps: Vec<PanelApp>, tabs: Vec<AppTabPage>) -> Vec<MeetingApp> {
    let added = tabs.into_iter().filter_map(|tab| {
        let found = apps.iter().find(|found| {
            found.shows_added_tabs && found.app.app_id.eq_ignore_ascii_case(&tab.app_id)
        })?;
        Some(MeetingApp {
            id: tab.id,
            name: tab.name,
            app: found.app.clone(),
            to_add: found.to_add.clone(),
            page: AppTab {
                entity_id: tab.entity_id,
                content_url: tab.content_url,
                scopes: Vec::new(),
            },
        })
    });
    let mut found: Vec<MeetingApp> = added.collect();
    for found_app in &apps {
        let app = &found_app.app;
        for page in &found_app.own_pages {
            let is_same =
                |other: &MeetingApp| other.app == *app && other.page.entity_id == page.entity_id;
            if !found.iter().any(is_same) {
                found.push(MeetingApp {
                    id: format!("{}/{}", app.app_id, page.entity_id),
                    name: app.name.clone(),
                    app: app.clone(),
                    page: page.clone(),
                    to_add: found_app.to_add.clone(),
                });
            }
        }
    }
    found
}

impl<R: Remote> SyncEngine<R> {
    pub async fn meeting_apps(&self, chat_id: &str) -> Result<Vec<MeetingApp>> {
        let (apps, tabs) = tokio::try_join!(
            self.remote.panel_apps(chat_id),
            self.remote.app_tabs(chat_id)
        )?;
        Ok(meeting_apps(apps, tabs))
    }

    /// The apps that can become a tab of the chat.
    pub async fn tab_apps(&self, chat_id: &str) -> Result<Vec<TabApp>> {
        self.remote.tab_apps(chat_id).await
    }

    /// Everybody in the chat has the app then.
    pub async fn add_app_to_chat(&self, chat_id: &str, definition: &Value) -> Result<()> {
        self.remote.add_app(chat_id, definition).await
    }
}

#[cfg(test)]
mod tests {
    use chatsvc::cards::{PanelApp, parse_panel_apps};
    use chatsvc::pins::AppTabPage;
    use serde_json::json;

    fn apps() -> Vec<PanelApp> {
        let page = json!({
            "entityId": "panel", "contentUrl": "https://agenda.example/", "scopes": ["GroupChat"],
            "context": ["MeetingSidePanel", "MeetingChatTab"],
        });
        let definitions = json!([
            {"id": "polls", "name": "Polls", "galleryTabs": [
                {"scopes": ["GroupChat"], "context": ["MeetingSidePanel"]}]},
            {"id": "agenda", "name": "Agenda", "staticTabs": [page]},
        ]);
        parse_panel_apps(&json!({"value": {"definitions": definitions}})).unwrap()
    }

    fn tab(id: &str, app_id: &str) -> AppTabPage {
        AppTabPage {
            id: id.into(),
            name: format!("Tab {id}"),
            app_id: app_id.into(),
            entity_id: id.into(),
            content_url: "https://polls.example/1".into(),
        }
    }

    #[test]
    fn added_tabs_come_before_the_pages_an_app_brings_along() {
        let tabs = vec![tab("t1", "polls"), tab("t2", "wiki"), tab("t3", "POLLS")];
        let found = super::meeting_apps(apps(), tabs);
        let found: Vec<(&str, &str)> = (found.iter())
            .map(|app| (app.id.as_str(), app.name.as_str()))
            .collect();
        let expected = [
            ("t1", "Tab t1"),
            ("t3", "Tab t3"),
            ("agenda/panel", "Agenda"),
        ];
        assert_eq!(found, expected);
    }
}
