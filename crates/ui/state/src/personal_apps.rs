//! The apps of the user in the app bar: the pinned ones, and the others under "More apps".

use app_base::ui_locale::tr;
use chatsvc::ChatApp;
pub use chatsvc::pins::APP_STORE_LINK;
use gpui_kit::Context;
use teams_core::BarApp;

use crate::app_page::personal_tab;
use crate::app_state::{AppEvent, AppState, Selection};
use crate::data::{card_image, existing_one_on_one};
use crate::runtime;

const META_RECENT: &str = "app_bar.recent_apps";
const MAX_RECENT: usize = 150;

#[derive(Debug, Clone, Default)]
pub struct PersonalApps {
    pub list: Vec<BarApp>,
    /// The admin lets people pin apps.
    pub can_pin: bool,
    /// Ids, the last used one first.
    recent: Vec<String>,
    /// Grows with each app that is opened. A list read before is old then.
    uses: usize,
    /// Changes on their way. A list read before the last one is saved is old.
    saving: usize,
}

impl PersonalApps {
    pub fn pinned(&self) -> impl Iterator<Item = &BarApp> {
        self.list.iter().filter(|app| app.pinned)
    }

    /// What "More apps" lists: the last used ones first, the others by name.
    pub fn others(&self, search: &str) -> Vec<&BarApp> {
        let search = search.trim().to_lowercase();
        let mut apps: Vec<&BarApp> = (self.list.iter())
            .filter(|app| !app.pinned && app.app.name.to_lowercase().contains(&search))
            .collect();
        apps.sort_by_key(|app| (self.use_rank(&app.app.app_id), app.app.name.to_lowercase()));
        apps
    }

    /// 0 for the last used app. An app that was not used comes last.
    pub fn use_rank(&self, app_id: &str) -> usize {
        let place = (self.recent.iter()).position(|id| id.eq_ignore_ascii_case(app_id));
        place.unwrap_or(usize::MAX)
    }

    fn get(&self, app_id: &str) -> Option<&BarApp> {
        self.list.iter().find(|app| app.app.app_id == app_id)
    }
}

pub fn app_details_link(app_id: &str) -> String {
    format!("https://teams.microsoft.com/l/app/{app_id}")
}

fn link_of(app: &ChatApp) -> String {
    let encoded = |part: &str| {
        percent_encoding::utf8_percent_encode(part, percent_encoding::NON_ALPHANUMERIC).to_string()
    };
    let page = personal_tab(app).map(|tab| encoded(&tab.entity_id));
    format!(
        "https://teams.microsoft.com/l/entity/{}/{}",
        encoded(&app.app_id),
        page.unwrap_or_default()
    )
}

impl AppState {
    pub(crate) fn refresh_personal_apps(&mut self, cx: &mut Context<Self>) {
        if self.orgs.active_guest().is_some() {
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let read = runtime::spawn(async move { engine.bar_apps().await });
        cx.spawn(async move |this, cx| {
            let Ok(read) = read.await else {
                return;
            };
            this.update(cx, |state, cx| match read {
                Ok(_) if state.personal_apps.saving > 0 => {}
                Ok((list, can_pin)) => state.show_personal_apps(list, can_pin, cx),
                Err(error) => {
                    (state.diagnostics).record_debug(format!("personal apps not read: {error}"));
                    state.account_settings_failed = true;
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn show_personal_apps(&mut self, list: Vec<BarApp>, can_pin: bool, cx: &mut Context<Self>) {
        let icons = list
            .iter()
            .flat_map(|app| [app.outline_url.as_deref(), app.app.icon_url.as_deref()])
            .flatten()
            .filter(|url| teams_core::is_account_image_url(url))
            .map(card_image)
            .collect();
        self.personal_apps = PersonalApps {
            list,
            can_pin: can_pin && !self.mode.read_only,
            recent: self.saved_last_used_apps(),
            uses: self.personal_apps.uses,
            saving: self.personal_apps.saving,
        };
        self.request_images(icons, cx);
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    }

    /// The order of the last used apps, which Teams keeps for all devices.
    pub(crate) fn refresh_last_used_apps(&mut self, cx: &mut Context<Self>) {
        if self.orgs.active_guest().is_some() {
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let uses = self.personal_apps.uses;
        let read = runtime::spawn(async move { engine.last_used_apps().await });
        cx.spawn(async move |this, cx| {
            let Ok(read) = read.await else {
                return;
            };
            this.update(cx, |state, cx| match read {
                Ok(_) if state.personal_apps.uses != uses => {}
                Ok(recent) => {
                    state.personal_apps.recent = recent;
                    state.save_last_used_apps();
                    cx.emit(AppEvent::Sidebar);
                    cx.notify();
                }
                Err(error) => {
                    (state.diagnostics).record_debug(format!("last used apps not read: {error}"));
                }
            })
            .ok();
        })
        .detach();
    }

    /// The app stands first under "More apps" and in the apps of a meeting then, in Teams too.
    pub(crate) fn note_app_use(&mut self, app_id: &str) {
        if self.personal_apps.recent.is_empty() {
            self.personal_apps.recent = self.saved_last_used_apps();
        }
        let apps = &mut self.personal_apps;
        apps.uses += 1;
        apps.recent.retain(|id| !id.eq_ignore_ascii_case(app_id));
        apps.recent.insert(0, app_id.to_owned());
        self.save_last_used_apps();
        let may_write = !self.mode.read_only && self.orgs.active_guest().is_none();
        let Some(engine) = self.engine.clone().filter(|_| may_write) else {
            return;
        };
        let (app_id, log) = (app_id.to_owned(), self.diagnostics.clone());
        drop(runtime::spawn(async move {
            if let Err(error) = engine.note_app_use(&app_id).await {
                log.record_debug(format!("use of an app not noted: {error}"));
            }
        }));
    }

    fn saved_last_used_apps(&self) -> Vec<String> {
        let saved = self.store.meta(META_RECENT).ok().flatten();
        let saved = saved.unwrap_or_default();
        saved.lines().map(str::to_owned).collect()
    }

    fn save_last_used_apps(&mut self) {
        let recent = &mut self.personal_apps.recent;
        recent.truncate(MAX_RECENT);
        if let Err(error) = self.store.set_meta(META_RECENT, &recent.join("\n")) {
            (self.diagnostics).record_debug(format!("recent apps not saved: {error}"));
        }
    }

    /// The page of the app in place of the chats. An app that only has a bot opens the chat with it.
    pub fn open_personal_app(&mut self, app_id: &str, cx: &mut Context<Self>) {
        let covered = self.document.is_some()
            || self.search_page.is_some()
            || self.organization.is_some()
            || self.contacts.open;
        if !covered && self.open_bar_app() == Some(app_id) {
            return;
        }
        let Some(app) = self.personal_apps.get(app_id).map(|app| app.app.clone()) else {
            return;
        };
        self.note_app_use(app_id);
        if personal_tab(&app).is_none()
            && let Some(chat) = self.chat_with_bot(&app)
        {
            self.select(Selection::Chat(chat), cx);
            cx.emit(AppEvent::ShowConversation);
            return;
        }
        let link = link_of(&app);
        if self.open_app_link(&link, cx)
            && let Some(page) = &mut self.app_page
        {
            page.whole_window = true;
        }
    }

    fn chat_with_bot(&self, app: &ChatApp) -> Option<String> {
        let me = self.directory.me.as_ref();
        let chats = &self.sidebar.chats;
        app.bot_ids.iter().find_map(|bot| {
            let bot = if bot.starts_with("28:") {
                bot.clone()
            } else {
                format!("28:{bot}")
            };
            existing_one_on_one(chats, me, &bot).map(|chat| chat.id.clone())
        })
    }

    /// The id of the app whose page stands in place of the chats.
    pub fn open_bar_app(&self) -> Option<&str> {
        let page = self.app_page.as_ref().filter(|page| page.whole_window)?;
        Some(page.link.app_id())
    }

    pub fn pin_app(&mut self, app_id: &str, pinned: bool, cx: &mut Context<Self>) {
        let last = (self.rail_order.as_deref().unwrap_or("calls").split(','))
            .filter_map(|key| {
                ["activity", "chat", "teams", "calendar", "calls"]
                    .into_iter()
                    .find(|it| *it == key)
            })
            .next_back();
        let list = &mut self.personal_apps.list;
        let Some(at) = list.iter().position(|app| app.app.app_id == app_id) else {
            return;
        };
        let mut app = list.remove(at);
        app.pinned = pinned;
        app.after = last.filter(|_| pinned);
        // Behind the pinned ones, whose order is the one of the bar.
        let end = list.iter().filter(|app| app.pinned).count();
        list.insert(end, app);
        let app_id = app_id.to_owned();
        self.save_bar_apps(
            move |engine| async move { engine.pin_app(&app_id, pinned).await },
            cx,
        );
    }

    /// Past the nearest of the entries on that side: ids of apps and keys of the parts of Teams.
    pub fn move_bar_app(
        &mut self,
        app_id: &str,
        beside: Vec<String>,
        up: bool,
        cx: &mut Context<Self>,
    ) {
        let app_id = app_id.to_owned();
        self.save_bar_apps(
            move |engine| async move { engine.move_pinned_app(&app_id, &beside, up).await },
            cx,
        );
    }

    /// Reads the list again afterwards, also when the change failed.
    fn save_bar_apps<Saved>(
        &mut self,
        save: impl FnOnce(std::sync::Arc<crate::backend::Engine>) -> Saved,
        cx: &mut Context<Self>,
    ) where
        Saved: Future<Output = teams_core::Result<()>> + Send + 'static,
    {
        cx.emit(AppEvent::Sidebar);
        cx.notify();
        let Some(engine) = self.engine.clone().filter(|_| !self.mode.read_only) else {
            return;
        };
        self.personal_apps.saving += 1;
        let write = runtime::spawn(save(engine));
        cx.spawn(async move |this, cx| {
            let saved = write.await;
            this.update(cx, |state, cx| {
                state.personal_apps.saving -= 1;
                if let Ok(Err(error)) = saved {
                    (state.diagnostics).record_debug(format!("app bar not saved: {error}"));
                    state.raise_notice(tr("state.team.change_failed"), None, cx);
                }
                state.refresh_personal_apps(cx);
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};
    use store::Store;
    use teams_core::AppTab;

    use super::*;
    use crate::app_page::AppLink;
    use crate::app_state::Mode;

    fn app(id: &str, name: &str, pinned: bool) -> BarApp {
        BarApp {
            app: ChatApp {
                app_id: id.into(),
                name: name.into(),
                short_description: None,
                bot_ids: Vec::new(),
                icon_url: None,
                accent_color: None,
                web_application_resource: None,
                valid_domains: Vec::new(),
                tabs: vec![AppTab {
                    entity_id: "my page".into(),
                    content_url: "https://a.example/".into(),
                    scopes: vec!["personal".into()],
                }],
                commands: Vec::new(),
            },
            outline_url: None,
            pinned,
            after: pinned.then_some("chat"),
        }
    }

    #[gpui_kit::test]
    fn more_apps_lists_the_last_used_ones_first_and_what_was_typed(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store.set_meta(META_RECENT, "c").unwrap();
        let state = cx.new(|_| AppState::new(store, Mode::default()));
        state.update(cx, |state, cx| {
            let list = vec![
                app("p", "Pinned", true),
                app("a", "Alpha", false),
                app("b", "beta", false),
                app("c", "Gamma", false),
            ];
            state.show_personal_apps(list, true, cx);
            let names = |state: &AppState, search: &str| -> Vec<String> {
                let apps = state.personal_apps.others(search);
                apps.iter().map(|app| app.app.name.clone()).collect()
            };
            assert_eq!(names(state, ""), ["Gamma", "Alpha", "beta"]);
            assert_eq!(names(state, " BE"), ["beta"]);
            state.note_app_use("B");
            assert_eq!(names(state, ""), ["beta", "Gamma", "Alpha"]);
            assert_eq!(state.saved_last_used_apps(), ["B", "c"]);

            state.pin_app("b", true, cx);
            assert_eq!(names(state, ""), ["Gamma", "Alpha"]);
            let pinned: Vec<&str> = (state.personal_apps.pinned())
                .map(|app| app.app.app_id.as_str())
                .collect();
            assert_eq!(pinned, ["p", "b"]);
            state.pin_app("p", false, cx);
            assert_eq!(names(state, "pinned"), ["Pinned"]);
        });
    }

    #[test]
    fn the_link_of_an_app_names_its_first_page() {
        let link = link_of(&app("app-1", "App", false).app);
        let parsed = AppLink::parse(&link).unwrap();
        assert_eq!(parsed.app_id(), "app-1");
        assert!(link.ends_with("/my%20page"));
    }
}
