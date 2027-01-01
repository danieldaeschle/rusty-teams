//! The apps of a chat under "Manage apps", and removing one for everybody in it.

use std::future::Future;

use gpui_kit::Context;
use teams_core::{ChatApp, is_notes_chat};

use crate::account_context::TeamsContext;
use crate::app_state::{AppEvent, AppState};
use crate::data::is_one_on_one;

impl AppState {
    /// Guests may not remove apps, and a chat with a bot or with one person outside has none to
    /// manage.
    pub fn can_manage_apps(&self, chat_id: &str) -> bool {
        if self.mode.read_only
            || self.mode.context == TeamsContext::Personal
            || self.orgs.active_guest().is_some()
            || self.is_channel(chat_id)
            || is_notes_chat(chat_id)
        {
            return false;
        }
        let Some(chat) = self.sidebar.chats.iter().find(|chat| chat.id == chat_id) else {
            return true;
        };
        !is_one_on_one(chat)
            || self.one_on_one_partner(chat_id).is_some() && !self.chat_has_external_member(chat_id)
    }

    pub fn installed_apps(
        &self,
        chat_id: &str,
    ) -> impl Future<Output = Result<Vec<ChatApp>, String>> + Send + use<> {
        let (engine, chat_id) = (self.engine.clone(), chat_id.to_owned());
        let demo = self.mode.demo;
        async move {
            match engine {
                Some(engine) => {
                    let apps = engine.installed_apps(&chat_id).await;
                    apps.map_err(|error| error.to_string())
                }
                None if demo => Ok(crate::demo::meeting_apps()
                    .into_iter()
                    .map(|found| found.app)
                    .collect()),
                None => Err("not signed in yet".to_owned()),
            }
        }
    }

    pub fn remove_installed_app(
        &self,
        chat_id: &str,
        app: &ChatApp,
    ) -> impl Future<Output = Result<(), String>> + Send + use<> {
        let (engine, demo) = (self.engine.clone(), self.mode.demo);
        let (chat_id, app) = (chat_id.to_owned(), app.clone());
        async move {
            match engine {
                Some(engine) => {
                    let removed = engine.remove_app_from_chat(&chat_id, &app).await;
                    removed.map_err(|error| error.to_string())
                }
                None if demo => Ok(()),
                None => Err("not signed in yet".to_owned()),
            }
        }
    }

    /// Its tabs go with it, also the one that is open beside the meeting.
    pub fn installed_app_removed(&mut self, chat_id: &str, app_id: &str, cx: &mut Context<Self>) {
        cx.emit(AppEvent::Pins(chat_id.to_owned()));
        self.close_removed_meeting_app(chat_id, app_id, cx);
        self.refresh_meeting_apps(cx);
    }
}
