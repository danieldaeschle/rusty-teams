//! "Workflows" in the menu of a chat or channel: the templates, and the page that sets one up.

use gpui_kit::*;
use teams_core::{
    ChatApp, DialogLength, WORKFLOWS_APPS, WorkflowPlace, WorkflowTemplate, WorkflowTemplates,
    is_notes_chat, workflow_web_link,
};

use crate::app_state::AppState;
use crate::card_state::CardScope;
use crate::runtime;
use crate::task_dialog::{UrlDialog, open_url_dialog};

const PAGE_WIDTH: u32 = 800;
const PAGE_HEIGHT: u32 = 454;

/// The page opens in the app only when the app can sign it in. Everything else opens on the web.
fn hosting_app(apps: Vec<ChatApp>, page_url: &str) -> Option<ChatApp> {
    apps.into_iter().find(|app| {
        WORKFLOWS_APPS.contains(&app.app_id.as_str())
            && app.allows_task_url(page_url)
            && app.own_sso_resource(page_url).is_some()
    })
}

fn page_dialog(app: ChatApp, place: &WorkflowPlace, url: String, title: String) -> UrlDialog {
    UrlDialog {
        title,
        fallback_url: workflow_web_link(&url),
        width: DialogLength::Pixels(PAGE_WIDTH),
        height: DialogLength::Pixels(PAGE_HEIGHT),
        app_id: app.app_id.clone(),
        bot_id: app.bot_ids.first().cloned().unwrap_or_default(),
        scope: CardScope::message(place.conversation_id(), "", 0),
        web_application_resource: app.own_sso_resource(&url),
        url,
        valid_domains: app.valid_domains.clone(),
        recipient: None,
        app_name: Some(app.name.clone()),
        app_icon: app.icon_url,
        purpose: Default::default(),
    }
}

impl AppState {
    /// As Teams: every chat but the notes, and channels where the team lets the user add apps
    /// like this.
    pub fn can_set_up_workflows(&self, conversation_id: &str) -> bool {
        if self.mode.read_only
            || self.directory.personal_account
            || self.personal_session.is_some()
            || self.mode.context == crate::account_context::TeamsContext::Personal
            || self.orgs.active_guest().is_some()
        {
            return false;
        }
        match self.channel_team_id(conversation_id) {
            Some(team_id) => self.team_rights(&team_id).add_workflow,
            None => !is_notes_chat(conversation_id),
        }
    }

    pub fn workflow_place(&self, conversation_id: &str) -> WorkflowPlace {
        // A channel shared into a team belongs to another one.
        let host = || self.store.channel_host(conversation_id).ok().flatten();
        match self.channel_team_id(conversation_id) {
            Some(team_id) => WorkflowPlace::Channel {
                channel_id: conversation_id.to_owned(),
                group_id: Some(host().unwrap_or(team_id)),
            },
            None => WorkflowPlace::Chat {
                chat_id: conversation_id.to_owned(),
            },
        }
    }

    /// `None` when they could not be read.
    pub fn workflow_templates(
        &self,
        place: WorkflowPlace,
        cx: &mut Context<Self>,
    ) -> Task<Option<WorkflowTemplates>> {
        if self.mode.demo {
            return Task::ready(Some(crate::demo::workflow_templates()));
        }
        let Some(engine) = self.engine.clone() else {
            return Task::ready(None);
        };
        let receiver = runtime::spawn(async move { engine.workflow_templates(&place).await });
        cx.spawn(async move |this, cx| {
            let loaded = receiver.await.ok()?;
            if let Err(error) = &loaded {
                let line = format!("workflows: templates failed: {error}");
                this.read_with(cx, |state, _| state.diagnostics.record(&line))
                    .ok();
            }
            loaded.ok()
        })
    }

    pub fn open_workflow_template(
        &mut self,
        place: WorkflowPlace,
        template: &WorkflowTemplate,
        cx: &mut Context<Self>,
    ) {
        let Some(url) = place.page_url(template) else {
            return;
        };
        let title = template.title.clone();
        let Some(engine) = self.engine.clone() else {
            app_base::open_link::open_url(cx, &workflow_web_link(&url));
            return;
        };
        let receiver = runtime::spawn(async move { engine.user_apps().await.map(<[_]>::to_vec) });
        cx.spawn(async move |this, cx| {
            let apps = receiver.await.ok().and_then(Result::ok).unwrap_or_default();
            this.update(cx, |state, cx| match hosting_app(apps, &url) {
                Some(app) => state.show_url_dialog(page_dialog(app, &place, url, title), cx),
                None => app_base::open_link::open_url(cx, &workflow_web_link(&url)),
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn show_url_dialog(&mut self, dialog: UrlDialog, cx: &mut Context<Self>) {
        #[cfg(windows)]
        open_url_dialog(
            dialog,
            self.task_dialog_host.clone(),
            self.engine.clone(),
            self.url_dialog_window,
            cx.entity(),
            cx,
        );
        #[cfg(not(windows))]
        open_url_dialog(dialog, self.engine.clone(), cx);
    }
}

#[cfg(test)]
mod tests {
    use teams_core::{ChatApp, WORKFLOWS_APPS};

    use super::hosting_app;

    fn app(id: &str, resource: Option<&str>) -> ChatApp {
        ChatApp {
            app_id: id.into(),
            name: "Workflows".into(),
            short_description: None,
            bot_ids: Vec::new(),
            icon_url: None,
            accent_color: None,
            web_application_resource: resource.map(str::to_owned),
            valid_domains: vec!["flow.example".into()],
            tabs: Vec::new(),
            commands: Vec::new(),
        }
    }

    #[test]
    fn only_a_page_the_app_can_sign_in_opens_here() {
        let page = "https://flow.example/new";
        let own = app(WORKFLOWS_APPS[0], Some("api://flow.example/app"));
        assert_eq!(hosting_app(vec![own.clone()], page), Some(own.clone()));
        assert_eq!(hosting_app(vec![own], "https://other.example/new"), None);
        assert_eq!(hosting_app(vec![app(WORKFLOWS_APPS[0], None)], page), None);
        let other = app("other", Some("api://flow.example/app"));
        assert_eq!(hosting_app(vec![other], page), None);
    }
}
