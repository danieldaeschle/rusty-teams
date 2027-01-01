//! The apps of the meeting's chat that have a page for the side panel of the call.

use app_base::open_link::open_url;
use app_base::task_dialog::sdk::TabSetup;
use app_base::ui_locale::tr_with;
use calling::{CallCommand, StageApp};
use chrono::{DateTime, SecondsFormat, Utc};
use gpui_kit::Context;
use serde_json::{Value, json};
use teams_core::{AppTab, AppsInMeeting, TabApp};
pub use teams_core::{MeetingApp, OfferedApp};

use crate::account_context::TeamsContext;
use crate::app_page::{HostedPage, Opened, Place, page_of};
use crate::app_state::{AppEvent, AppState};
use crate::data::card_image;
use crate::runtime;

use super::stage_share::ToStage;

const CHANNEL_THREAD: &str = "@thread.tacv2";

#[derive(Default)]
pub struct MeetingApps {
    /// The chat that `found` is from.
    chat_id: Option<String>,
    pub found: Vec<MeetingApp>,
    /// Apps of the chat that first ask what they show.
    pub to_set_up: Vec<TabApp>,
    pub loading: bool,
    /// What the organization offers for meetings, by name.
    pub offers: Vec<OfferedApp>,
    pub loading_offers: bool,
    pub open: Option<OpenMeetingApp>,
    opened: u64,
    pub(super) to_stage: Option<ToStage>,
}

/// The app in the side panel.
#[derive(Clone)]
pub struct OpenMeetingApp {
    /// Changes with every page that opens.
    pub id: u64,
    pub app: MeetingApp,
    chat_id: String,
    /// `None` while it is prepared.
    pub page: Option<HostedPage>,
}

impl AppState {
    /// The chat of the running meeting. A meeting in a channel has none of its own.
    fn meeting_apps_chat(&self) -> Option<String> {
        let call = self.call.as_ref()?;
        let can_show = self.mode.context != TeamsContext::Personal;
        let in_meeting = call.model.kind == super::CallKind::Meeting && call.model.is_live();
        (can_show && in_meeting)
            .then(|| call.chat_thread().map(str::to_owned))
            .flatten()
            .filter(|id| !id.contains(CHANNEL_THREAD))
    }

    /// What Teams tells an app in the running meeting of this chat, if the app may know it.
    pub fn meeting_for_apps(&self, chat_id: &str) -> Option<Value> {
        let call = self.call.as_ref()?;
        if self.meeting_apps_chat().as_deref() != Some(chat_id) {
            return None;
        }
        let target = call.meeting_target.as_ref();
        let link = call.explicit_join_url.as_deref();
        let info = self.build_meeting_info(link, target, Some(chat_id));
        let time = |at: DateTime<Utc>| at.to_rfc3339_opts(SecondsFormat::Secs, true);
        let mut details = json!({"id": "", "title": call.model.title});
        let known = [
            ("scheduledStartTime", info.start.map(time)),
            ("scheduledEndTime", info.end.map(time)),
            ("joinUrl", info.join_url),
        ];
        for (name, value) in known {
            if let Some(value) = value {
                details[name] = value.into();
            }
        }
        let organizer = target.map_or_else(
            || json!({}),
            |target| json!({"id": target.organizer_id, "tenantId": target.tenant_id}),
        );
        Some(json!({
            "details": details,
            "conversation": {"id": chat_id},
            "organizer": organizer,
        }))
    }

    /// The chat of the running meeting, when the user can manage its apps.
    pub fn meeting_to_manage_apps_of(&self) -> Option<String> {
        self.meeting_apps_chat()
            .filter(|chat_id| self.can_manage_apps(chat_id))
    }

    pub fn can_show_meeting_apps(&self) -> bool {
        self.meeting_apps_chat().is_some()
    }

    /// Asks once for each meeting, so that the apps are there when the menu opens.
    pub(super) fn look_for_meeting_apps(&mut self, cx: &mut Context<Self>) {
        let chat_id = self.meeting_apps_chat();
        if chat_id.is_some() && chat_id != self.meeting_apps.chat_id {
            self.refresh_meeting_apps(cx);
        }
    }

    /// Somebody can have added an app since the last look.
    pub fn refresh_meeting_apps(&mut self, cx: &mut Context<Self>) {
        let Some(chat_id) = self.meeting_apps_chat() else {
            return;
        };
        if self.engine.is_none() && !self.mode.demo {
            return;
        }
        let apps = &mut self.meeting_apps;
        if apps.chat_id.as_ref() != Some(&chat_id) {
            apps.found.clear();
            apps.to_set_up.clear();
            apps.offers.clear();
            apps.loading_offers = false;
            apps.chat_id = Some(chat_id.clone());
            apps.loading = false;
        }
        if self.mode.demo {
            self.meeting_apps.found = crate::demo::meeting_apps();
            return cx.notify();
        }
        let Some(engine) = self.engine.clone().filter(|_| !self.meeting_apps.loading) else {
            return;
        };
        self.meeting_apps.loading = true;
        cx.notify();
        let asked = chat_id.clone();
        let loading = runtime::spawn(async move { engine.meeting_apps(&asked).await });
        cx.spawn(async move |this, cx| {
            let found = loading.await;
            this.update(cx, |state, cx| {
                if state.meeting_apps.chat_id.as_ref() != Some(&chat_id) {
                    return;
                }
                state.meeting_apps.loading = false;
                match found {
                    Ok(Ok(found)) => state.show_meeting_apps(found, cx),
                    Ok(Err(error)) => log::warn!("meeting apps: {error}"),
                    Err(error) => log::warn!("meeting apps: {error}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn show_meeting_apps(&mut self, found: AppsInMeeting, cx: &mut Context<Self>) {
        let AppsInMeeting { ready, to_set_up } = found;
        let ready_apps = ready.iter().map(|found| &found.app);
        let apps = ready_apps.chain(to_set_up.iter().map(|found| &found.app));
        self.request_app_icons(apps, cx);
        self.meeting_apps.found = ready;
        self.meeting_apps.to_set_up = match self.meeting_to_add_apps_to() {
            Some(_) => to_set_up,
            None => Vec::new(),
        };
    }

    /// The chat of the running meeting, when the user can add an app to it here.
    pub fn meeting_to_add_apps_to(&self) -> Option<String> {
        self.meeting_apps_chat()
            .filter(|chat_id| self.offers_tab_apps(chat_id))
    }

    /// The list is long, so it is read only when somebody opens the menu.
    pub fn load_meeting_offers(&mut self, cx: &mut Context<Self>) {
        let Some(chat_id) = self.meeting_to_add_apps_to() else {
            return;
        };
        let apps = &mut self.meeting_apps;
        if apps.loading_offers || !apps.offers.is_empty() {
            return;
        }
        if self.mode.demo {
            apps.offers = crate::demo::meeting_offers();
            return cx.notify();
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        apps.loading_offers = true;
        let loading = runtime::spawn(async move {
            let offers = engine.meeting_catalog().await;
            offers.map(<[OfferedApp]>::to_vec)
        });
        cx.spawn(async move |this, cx| {
            let offers = loading.await;
            this.update(cx, |state, cx| {
                if state.meeting_apps.chat_id.as_ref() != Some(&chat_id) {
                    return;
                }
                state.meeting_apps.loading_offers = false;
                match offers {
                    Ok(Ok(offers)) => {
                        state.request_app_icons(offers.iter().map(|offer| &offer.found.app), cx);
                        state.meeting_apps.offers = offers;
                    }
                    Ok(Err(error)) => log::warn!("the apps for meetings: {error}"),
                    Err(error) => log::warn!("the apps for meetings: {error}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The app said what its tab shows: the chat gets the tab, and it opens beside the meeting.
    pub fn add_meeting_app_tab(
        &mut self,
        chat_id: &str,
        found: &TabApp,
        setup: TabSetup,
        cx: &mut Context<Self>,
    ) {
        let name = setup.name.clone().unwrap_or_else(|| found.app.name.clone());
        let app = MeetingApp {
            id: format!("{}/new", found.app.app_id),
            name,
            app: found.app.clone(),
            page: AppTab {
                entity_id: setup.entity_id.clone().unwrap_or_default(),
                content_url: setup.content_url.clone(),
                scopes: Vec::new(),
            },
            goes_on_stage: false,
            to_add: None,
        };
        self.note_app_use(&found.app.app_id);
        let meeting = chat_id.to_owned();
        self.add_app_tab_then(chat_id, found, setup, cx, move |state, cx| {
            if state.meeting_apps_chat().as_ref() == Some(&meeting) {
                state.show_meeting_app(app, meeting, cx);
            }
        });
    }

    pub fn request_app_icons<'a>(
        &mut self,
        apps: impl Iterator<Item = &'a teams_core::ChatApp>,
        cx: &mut Context<Self>,
    ) {
        let icons = apps
            .filter_map(|app| app.icon_url.as_deref())
            .filter(|url| teams_core::is_account_image_url(url))
            .map(card_image)
            .collect();
        self.request_images(icons, cx);
    }

    /// The app that is open already stays as it is, with what was typed into it.
    pub fn open_meeting_app(&mut self, id: &str, cx: &mut Context<Self>) {
        let app = self.meeting_apps.found.iter().find(|app| app.id == id);
        let Some((app, chat_id)) = app.cloned().zip(self.meeting_apps_chat()) else {
            return;
        };
        let is_open = |open: &OpenMeetingApp| {
            let (open, page) = (&open.app, &app.page);
            open.app.app_id.eq_ignore_ascii_case(&app.app.app_id)
                && open.page.entity_id == page.entity_id
                && open.page.content_url == page.content_url
        };
        if self.meeting_apps.open.as_ref().is_some_and(is_open) {
            return;
        }
        self.note_app_use(&app.app.app_id);
        self.show_meeting_app(app, chat_id, cx);
    }

    /// The app in the side panel, when it can be shown to everybody.
    pub fn app_for_stage(&self) -> Option<StageApp> {
        let call = self.call.as_ref()?;
        let open = &self.meeting_apps.open.as_ref()?.app;
        // A tab that was just added is known to the list only.
        let same = |app: &&MeetingApp| {
            app.app.app_id.eq_ignore_ascii_case(&open.app.app_id)
                && app.page.content_url == open.page.content_url
        };
        let listed = self.meeting_apps.found.iter().find(same);
        let fits = open.goes_on_stage || listed.is_some_and(|app| app.goes_on_stage);
        (fits && call.model.can_share_app()).then(|| StageApp {
            app_id: open.app.app_id.clone(),
            name: open.name.clone(),
            url: open.page.content_url.clone(),
        })
    }

    pub fn is_on_stage(&self, app: &StageApp) -> bool {
        let own = self
            .call
            .as_ref()
            .and_then(|call| call.model.own_board.as_ref());
        own.is_some_and(|own| {
            own.app_id.as_ref() == Some(&app.app_id) && own.url.as_ref() == Some(&app.url)
        })
    }

    pub fn share_meeting_app(&mut self, _cx: &mut Context<Self>) {
        if let Some(app) = self.app_for_stage() {
            self.send_call_command(CallCommand::ShareApp(app));
        }
    }

    fn show_meeting_app(&mut self, app: MeetingApp, chat_id: String, cx: &mut Context<Self>) {
        if !self.mode.demo && !self.hosts_app_pages() {
            return open_url(cx, &tab_link(&chat_id, &app));
        }
        if let Some(call) = self.call.as_mut() {
            call.chat_open = false;
            call.people_open = false;
            call.transcript_open = false;
            call.meeting_info_open = false;
        }
        self.transcript_panel = None;
        self.breakout_panel = None;
        self.meeting_apps.opened += 1;
        let id = self.meeting_apps.opened;
        self.meeting_apps.open = Some(OpenMeetingApp {
            id,
            app: app.clone(),
            chat_id: chat_id.clone(),
            page: None,
        });
        cx.emit(AppEvent::Call);
        cx.notify();
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let to_add = app.to_add.clone().filter(|_| !self.mode.read_only);
        let name = app.name.clone();
        let meeting = self.meeting_for_apps(&chat_id);
        let preparing = runtime::spawn(async move {
            if let Some(definition) = to_add {
                engine.add_app_to_chat(&chat_id, &definition).await?;
            }
            let place = Opened {
                tab: &app.page,
                sub_entity_id: None,
                place: Place::Meeting(&chat_id),
                meeting,
            };
            teams_core::Result::Ok(page_of(engine, &app.app, place).await)
        });
        cx.spawn(async move |this, cx| {
            let page = match preparing.await {
                Ok(Ok(page)) => page,
                Ok(Err(error)) => {
                    this.update(cx, |state, cx| {
                        state.meeting_app_not_added(id, &name, &error, cx)
                    })
                    .ok();
                    return;
                }
                Err(_) => None,
            };
            this.update(cx, |state, cx| match page {
                Some(page) => {
                    state.refresh_meeting_apps(cx);
                    let open = state.meeting_apps.open.as_mut();
                    if let Some(open) = open.filter(|open| open.id == id) {
                        open.page = Some(page);
                        cx.notify();
                    }
                }
                None => state.give_meeting_app_to_browser(id, cx),
            })
            .ok();
        })
        .detach();
    }

    fn meeting_app_not_added(
        &mut self,
        id: u64,
        name: &str,
        error: &teams_core::Error,
        cx: &mut Context<Self>,
    ) {
        self.diagnostics
            .record(format!("calls: app not added to the meeting: {error}"));
        self.raise_notice(tr_with("rail.app_not_added", &[("app", name)]), None, cx);
        let open = self.meeting_apps.open.as_ref();
        if open.is_some_and(|open| open.id == id) {
            self.close_meeting_app(cx);
        }
    }

    pub(crate) fn close_removed_meeting_app(
        &mut self,
        chat_id: &str,
        app_id: &str,
        cx: &mut Context<Self>,
    ) {
        let open = self.meeting_apps.open.as_ref();
        if open.is_some_and(|open| {
            open.chat_id == chat_id && open.app.app.app_id.eq_ignore_ascii_case(app_id)
        }) {
            self.close_meeting_app(cx);
        }
    }

    pub fn close_meeting_app(&mut self, cx: &mut Context<Self>) {
        if self.meeting_apps.open.take().is_some() {
            cx.emit(AppEvent::Call);
            cx.notify();
        }
    }

    /// The page cannot be shown here: Teams in the browser opens the tab in the meeting's chat.
    pub fn give_meeting_app_to_browser(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(open) = (self.meeting_apps.open).take_if(|open| open.id == id) else {
            return;
        };
        cx.emit(AppEvent::Call);
        cx.notify();
        open_url(cx, &tab_link(&open.chat_id, &open.app));
    }
}

fn tab_link(chat_id: &str, app: &MeetingApp) -> String {
    chatsvc::pins::entity_tab_link(chat_id, &app.app.app_id, &app.page.entity_id)
}
