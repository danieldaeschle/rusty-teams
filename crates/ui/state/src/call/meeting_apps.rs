//! The apps of the meeting's chat that have a page for the side panel of the call.

use app_base::open_link::open_url;
use app_base::ui_locale::tr_with;
use gpui_kit::Context;
pub use teams_core::MeetingApp;

use crate::account_context::TeamsContext;
use crate::app_page::{HostedPage, Opened, Place, page_of};
use crate::app_state::{AppEvent, AppState};
use crate::data::card_image;
use crate::runtime;

const CHANNEL_THREAD: &str = "@thread.tacv2";

#[derive(Default)]
pub struct MeetingApps {
    /// The chat that `found` is from.
    chat_id: Option<String>,
    pub found: Vec<MeetingApp>,
    pub loading: bool,
    pub open: Option<OpenMeetingApp>,
    opened: u64,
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

    fn show_meeting_apps(&mut self, found: Vec<MeetingApp>, cx: &mut Context<Self>) {
        self.request_app_icons(found.iter().map(|found| &found.app), cx);
        self.meeting_apps.found = found;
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
        if (self.meeting_apps.open.as_ref()).is_some_and(|open| open.app.id == id) {
            return;
        }
        let app = self.meeting_apps.found.iter().find(|app| app.id == id);
        let Some((app, chat_id)) = app.cloned().zip(self.meeting_apps_chat()) else {
            return;
        };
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
        let preparing = runtime::spawn(async move {
            if let Some(definition) = to_add {
                engine.add_app_to_chat(&chat_id, &definition).await?;
            }
            let place = Opened {
                tab: &app.page,
                sub_entity_id: None,
                place: Place::Meeting(&chat_id),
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
