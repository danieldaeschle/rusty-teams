//! The page of an app that an Activity entry leads to, shown beside the list as in Teams.

use std::borrow::Cow;
use std::sync::Arc;

use app_base::open_link::open_url;
use app_base::task_dialog::sdk::{HOST_NAME, HostContext, HostPage, MeetingAccess, meeting_id};
use gpui_kit::Context;
use serde_json::Value;
use teams_core::{ChatApp, DialogIdentity};
use url::Url;

use crate::app_state::{AppEvent, AppState};
use crate::backend::Engine;
use crate::runtime;
use crate::task_dialog::fetch_identity;

const TEAMS_LINK_HOSTS: [&str; 3] = [
    "teams.microsoft.com",
    "teams.cloud.microsoft",
    "teams.live.com",
];
const PERSONAL_SCOPE: &str = "personal";
const TEAM_SITE: &str = "{teamSiteDomain}";
const MY_SITE: &str = "{mySiteDomain}";
const SHAREPOINT_DOMAINS: &str = "{sharePointDomains}";

/// A Teams link to a page of an app: `/l/entity/<app>/<page>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppLink {
    pub url: String,
    app_id: String,
    entity_id: Option<String>,
    sub_entity_id: Option<String>,
}

impl AppLink {
    pub fn app_id(&self) -> &str {
        &self.app_id
    }

    /// `None` for any other link, also for the tab of an app in a chat or channel.
    pub fn parse(link: &str) -> Option<AppLink> {
        let url = teams_link(link)?;
        let mut path = url.path_segments()?;
        if (path.next()?, path.next()?) != ("l", "entity") {
            return None;
        }
        let app_id = decoded(path.next()?).filter(|id| !id.is_empty())?;
        let entity_id = path.next().and_then(decoded).filter(|id| !id.is_empty());
        let context: Value = url
            .query_pairs()
            .find(|(key, _)| key == "context")
            .and_then(|(_, context)| serde_json::from_str(&context).ok())
            .unwrap_or_default();
        let part = |key: &str| {
            let value = context[key].as_str().filter(|value| !value.is_empty());
            value.map(str::to_owned)
        };
        if part("channelId").is_some() || part("chatId").is_some() {
            return None;
        }
        Some(AppLink {
            app_id,
            entity_id,
            sub_entity_id: part("subEntityId").or_else(|| part("subPageId")),
            url: link.to_owned(),
        })
    }
}

/// The recording that a link to a meeting recap names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecapLink {
    pub chat_id: String,
    pub drive_item_id: Option<String>,
}

impl RecapLink {
    pub fn parse(link: &str) -> Option<RecapLink> {
        let url = teams_link(link)?;
        if url.path().trim_end_matches('/') != "/l/meetingrecap" {
            return None;
        }
        let part = |name: &str| {
            let found = url.query_pairs().find(|(key, _)| key == name)?;
            Some(found.1.into_owned()).filter(|value| !value.is_empty())
        };
        Some(RecapLink {
            chat_id: part("threadId")?,
            drive_item_id: part("driveItemId"),
        })
    }
}

fn teams_link(link: &str) -> Option<Url> {
    let url = Url::parse(link).ok()?;
    let host = url.host_str()?;
    (url.scheme() == "https" && TEAMS_LINK_HOSTS.contains(&host)).then_some(url)
}

fn decoded(segment: &str) -> Option<String> {
    let text = percent_encoding::percent_decode_str(segment).decode_utf8();
    text.ok().map(|text| text.into_owned())
}

/// The page inside our host page, with what the app may ask about.
#[derive(Clone)]
pub struct HostedPage {
    pub name: String,
    pub icon: Option<String>,
    pub html: String,
    pub context: HostContext,
}

/// What stands beside the Activity list.
#[derive(Clone)]
pub struct AppPage {
    /// Changes with every page that opens.
    pub id: u64,
    pub link: AppLink,
    /// Opened from the app bar: no list beside it.
    pub whole_window: bool,
    /// `None` while the app is looked up.
    pub page: Option<HostedPage>,
}

/// Teams' names for the parts of an address that the client fills in.
struct Places<'a> {
    identity: &'a DialogIdentity,
    session_id: &'a str,
    dark: bool,
    entity_id: &'a str,
    sub_entity_id: &'a str,
    place: Place<'a>,
    /// `contoso-my.sharepoint.com`
    my_site: Option<&'a str>,
}

impl Places<'_> {
    fn team_site(&self) -> Option<String> {
        let (tenant, domain) = self.my_site?.split_once('.')?;
        Some(format!("{}.{domain}", tenant.strip_suffix("-my")?))
    }

    fn fill_hosts(&self, text: &str) -> String {
        // Some manifests of Microsoft carry invisible characters inside the braces.
        let text = text.replace('\u{200b}', "");
        text.replace(TEAM_SITE, &self.team_site().unwrap_or_default())
            .replace(MY_SITE, self.my_site.unwrap_or_default())
    }

    /// A part without a value here goes out empty.
    fn fill(&self, address: &str) -> String {
        let address = self.fill_hosts(address);
        let mut filled = String::with_capacity(address.len());
        let mut rest = address.as_str();
        while let Some(start) = rest.find('{') {
            let Some(length) = rest[start..].find('}') else {
                break;
            };
            filled.push_str(&rest[..start]);
            let name = &rest[start + 1..start + length];
            // OneDrive has JSON in its address.
            if name.is_empty()
                || !name
                    .chars()
                    .all(|it| it.is_ascii_alphanumeric() || it == '.')
            {
                filled.push('{');
                rest = &rest[start + 1..];
                continue;
            }
            let value = self.value(name);
            filled.extend(url::form_urlencoded::byte_serialize(value.as_bytes()));
            rest = &rest[start + length + 1..];
        }
        filled + rest
    }

    fn value(&self, name: &str) -> Cow<'_, str> {
        let value = match name {
            "locale" | "app.locale" => "en-us",
            "theme" | "app.theme" if self.dark => "dark",
            "theme" | "app.theme" => "default",
            "ringId" | "app.host.ringId" => "general",
            "hostClientType" | "app.host.clientType" => "web",
            "hostName" | "app.host.name" => HOST_NAME,
            "tid" | "user.tenant.id" => &self.identity.tenant_id,
            "userObjectId" | "user.id" => &self.identity.user_id,
            "sessionId" | "appSessionId" | "app.sessionId" | "app.host.sessionId" => {
                self.session_id
            }
            "entityId" | "page.id" => self.entity_id,
            "subEntityId" | "page.subPageId" => self.sub_entity_id,
            "chatId" | "chat.id" => self.place.chat_id().unwrap_or_default(),
            "frameContext" | "page.frameContext" => self.place.frame(),
            "meetingId" | "meeting.id" => {
                let meeting = self.place.chat_id().map(meeting_id);
                return meeting.unwrap_or_default().into();
            }
            _ => "",
        };
        value.into()
    }

    fn allows(&self, app: &ChatApp, address: &str) -> bool {
        let domains: Vec<String> = app
            .valid_domains
            .iter()
            .flat_map(|domain| match domain.as_str() {
                SHAREPOINT_DOMAINS => vec![
                    self.team_site().unwrap_or_default(),
                    self.my_site.unwrap_or_default().to_owned(),
                ],
                domain => vec![self.fill_hosts(domain)],
            })
            .collect();
        chatsvc::cards::task_url_allowed(&domains, address)
    }
}

fn needs_sharepoint(app: &ChatApp, address: &str) -> bool {
    address.contains(TEAM_SITE)
        || address.contains(MY_SITE)
        || app.valid_domains.iter().any(|it| it == SHAREPOINT_DOMAINS)
}

/// The page the link names, or else the first one that the app shows outside chats and channels.
fn tab_of<'a>(app: &'a ChatApp, entity_id: Option<&str>) -> Option<&'a teams_core::AppTab> {
    let mut personal = app.tabs.iter().filter(|tab| {
        let mut scopes = tab.scopes.iter();
        scopes.any(|scope| scope.eq_ignore_ascii_case(PERSONAL_SCOPE))
    });
    let named = personal
        .clone()
        .find(|tab| Some(tab.entity_id.as_str()) == entity_id);
    named.or_else(|| personal.next())
}

/// The page that the app opens with.
pub fn personal_tab(app: &ChatApp) -> Option<&teams_core::AppTab> {
    tab_of(app, None)
}

/// A page of an app and where it stands.
pub(crate) struct Opened<'a> {
    pub tab: &'a teams_core::AppTab,
    pub sub_entity_id: Option<&'a str>,
    pub place: Place<'a>,
    /// The running meeting of the chat, for an app that may know about it.
    pub meeting: Option<Value>,
}

#[derive(Clone, Copy)]
pub(crate) enum Place<'a> {
    Alone,
    /// Beside the call, with the chat of the meeting.
    Meeting(&'a str),
    /// In front of everybody in the meeting of this chat.
    Stage(&'a str),
    /// The page asks what a new tab of this chat shows.
    TabSetup(&'a str),
}

impl<'a> Place<'a> {
    fn chat_id(self) -> Option<&'a str> {
        match self {
            Place::Alone => None,
            Place::Meeting(chat_id) | Place::Stage(chat_id) | Place::TabSetup(chat_id) => {
                Some(chat_id)
            }
        }
    }

    fn frame(self) -> &'static str {
        match self {
            Place::Alone => "",
            Place::Meeting(_) => "sidePanel",
            Place::Stage(_) => "meetingStage",
            Place::TabSetup(_) => "settings",
        }
    }
}

async fn hosted_page(engine: Arc<Engine>, link: &AppLink) -> Option<HostedPage> {
    let apps = match engine.user_apps().await {
        Ok(apps) => apps,
        Err(error) => {
            log::warn!("app page: {error}");
            return None;
        }
    };
    let app = apps
        .iter()
        .find(|app| app.app_id.eq_ignore_ascii_case(&link.app_id))?;
    let opened = Opened {
        tab: tab_of(app, link.entity_id.as_deref())?,
        sub_entity_id: link.sub_entity_id.as_deref(),
        place: Place::Alone,
        meeting: None,
    };
    page_of(engine.clone(), app, opened).await
}

pub(crate) async fn page_of(
    engine: Arc<Engine>,
    app: &ChatApp,
    opened: Opened<'_>,
) -> Option<HostedPage> {
    let Opened { tab, .. } = opened;
    let chat_id = opened.place.chat_id().unwrap_or_default();
    let meeting = match opened.meeting {
        None => MeetingAccess::None,
        Some(mut told) if engine.app_may_read_meeting(chat_id, &app.app_id).await => {
            if let Some(kind) = engine.meeting_type(chat_id).await {
                told["details"]["type"] = kind.into();
            }
            MeetingAccess::Details(told)
        }
        Some(_) => MeetingAccess::Denied,
    };
    let in_meeting = matches!(opened.place, Place::Meeting(_) | Place::Stage(_));
    let live_share = in_meeting && engine.app_may_live_share(chat_id, &app.app_id).await;
    let may_go_on_stage = in_meeting && engine.app_may_go_on_stage(chat_id, &app.app_id).await;
    let my_site = if needs_sharepoint(app, &tab.content_url) {
        engine.my_site_host().await.ok()
    } else {
        None
    };
    let identity = fetch_identity(Some(engine.clone())).await;
    let session_id = uuid::Uuid::new_v4().to_string();
    let background = crate::theme::background_hex();
    let places = Places {
        identity: &identity,
        session_id: &session_id,
        dark: crate::theme::custom::is_dark(background),
        entity_id: &tab.entity_id,
        sub_entity_id: opened.sub_entity_id.unwrap_or_default(),
        place: opened.place,
        my_site: my_site.as_deref(),
    };
    let address = places.fill(&tab.content_url);
    if !places.allows(app, &address) {
        log::warn!("app page: refused a page outside the app's domains");
        return None;
    }
    let resource = app.web_application_resource.as_deref();
    let resource = match resource.filter(|resource| resource.starts_with("https://")) {
        Some(resource) => Some(places.fill_hosts(resource)),
        None => app.own_sso_resource(&address),
    };
    let html = HostPage {
        task_url: &address,
        background,
        token_acquirer_script: &session::token_acquirer_script(),
    }
    .html();
    let dark = places.dark;
    Some(HostedPage {
        name: app.name.clone(),
        icon: app.icon_url.clone(),
        html,
        context: HostContext {
            user_id: identity.user_id,
            user_display_name: identity.display_name,
            tenant_id: identity.tenant_id,
            conversation_id: chat_id.to_owned(),
            app_id: app.app_id.clone(),
            session_id,
            dark,
            web_application_resource: resource,
            page_host: Url::parse(&address)
                .ok()
                .and_then(|page| page.host_str().map(str::to_owned)),
            tab: Some(tab.entity_id.clone()),
            sub_entity_id: opened.sub_entity_id.map(str::to_owned),
            in_meeting,
            on_stage: matches!(opened.place, Place::Stage(_)),
            sets_up_tab: matches!(opened.place, Place::TabSetup(_)),
            meeting,
            live_share,
            may_go_on_stage,
        },
    })
}

impl AppState {
    /// The page would sign in to the home organization while a guest organization is open.
    pub(crate) fn hosts_app_pages(&self) -> bool {
        self.web_pages.is_some() && self.orgs.active_guest().is_none()
    }

    /// The page of an app beside the Activity list, or in the browser where no page can be shown.
    /// Gives whether it is in the window.
    pub fn open_app_link(&mut self, link: &str, cx: &mut Context<Self>) -> bool {
        let parsed = AppLink::parse(link);
        let engine = self.engine.clone().filter(|_| self.hosts_app_pages());
        let Some((link, engine)) = parsed.zip(engine) else {
            open_url(cx, link);
            return false;
        };
        self.close_pages();
        self.app_pages_opened += 1;
        let id = self.app_pages_opened;
        self.app_page = Some(AppPage {
            id,
            link: link.clone(),
            whole_window: false,
            page: None,
        });
        cx.emit(AppEvent::Sidebar);
        cx.notify();
        let loading = runtime::spawn(async move { hosted_page(engine, &link).await });
        cx.spawn(async move |this, cx| {
            let page = loading.await.ok().flatten();
            this.update(cx, |state, cx| match page {
                Some(page) => state.show_app_page(id, page, cx),
                None => state.give_app_page_to_browser(id, cx),
            })
            .ok();
        })
        .detach();
        true
    }

    fn show_app_page(&mut self, id: u64, page: HostedPage, cx: &mut Context<Self>) {
        let Some(open) = self.app_page.as_mut().filter(|open| open.id == id) else {
            return;
        };
        let icon = page.icon.clone();
        open.page = Some(page);
        if let Some(icon) = icon
            .filter(|icon| teams_core::is_account_image_url(icon))
            .filter(|icon| self.directory.image(icon).is_none())
        {
            self.request_images(vec![crate::data::card_image(&icon)], cx);
        }
        cx.notify();
    }

    pub fn give_app_page_to_browser(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(open) = self.app_page.take_if(|open| open.id == id) else {
            return;
        };
        cx.emit(AppEvent::Sidebar);
        cx.notify();
        open_url(cx, &open.link.url);
    }

    pub fn close_app_page(&mut self, cx: &mut Context<Self>) {
        if self.app_page.take().is_some() {
            cx.emit(AppEvent::Sidebar);
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> DialogIdentity {
        DialogIdentity {
            user_id: "user-1".into(),
            display_name: "Ada".into(),
            tenant_id: "tenant-1".into(),
        }
    }

    fn places(identity: &DialogIdentity) -> Places<'_> {
        Places {
            identity,
            session_id: "session-1",
            dark: true,
            entity_id: "home",
            sub_entity_id: "report 1&2",
            place: Place::Alone,
            my_site: Some("contoso-my.sharepoint.com"),
        }
    }

    fn app(tabs: &[(&str, &str, &str)], domains: &[&str]) -> ChatApp {
        ChatApp {
            app_id: "app-1".into(),
            name: "News".into(),
            short_description: None,
            bot_ids: Vec::new(),
            icon_url: None,
            accent_color: None,
            commands: Vec::new(),
            web_application_resource: None,
            valid_domains: domains.iter().map(|&domain| domain.into()).collect(),
            tabs: tabs
                .iter()
                .map(|&(entity_id, content_url, scope)| teams_core::AppTab {
                    entity_id: entity_id.into(),
                    content_url: content_url.into(),
                    scopes: vec![scope.into()],
                })
                .collect(),
        }
    }

    #[test]
    fn a_page_opens_in_the_browser_in_a_guest_organization() {
        use crate::app_state::{Mode, TestAccount, WebViewProfile};

        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let mut state = AppState::new(store, Mode::default());
        assert!(!state.hosts_app_pages(), "no web view here");
        state.web_pages = Some(WebViewProfile {
            user_data_folder: Default::default(),
            os_sso: false,
        });
        assert!(state.hosts_app_pages());
        for account in [TestAccount::Guest, TestAccount::MemberOrg] {
            state.set_test_account(account);
            assert!(!state.hosts_app_pages());
        }
    }

    #[test]
    fn a_link_names_the_app_its_page_and_the_place_in_it() {
        let link = "https://teams.microsoft.com/l/entity/app-1/my%20page?context=%7B%22subEntityId%22%3A%22a%2Fb%22%7D";
        let parsed = AppLink::parse(link).unwrap();
        assert_eq!(parsed.app_id, "app-1");
        assert_eq!(parsed.entity_id.as_deref(), Some("my page"));
        assert_eq!(parsed.sub_entity_id.as_deref(), Some("a/b"));
        assert_eq!(parsed.url, link);
        let bare = AppLink::parse("https://teams.microsoft.com/l/entity/app-1").unwrap();
        assert_eq!((bare.entity_id, bare.sub_entity_id), (None, None));
        for other in [
            "https://teams.microsoft.com/l/entity/app-1/tab?context=%7B%22channelId%22%3A%2219%3Aa%22%7D",
            "https://teams.microsoft.com/l/message/19:a/1",
            "https://teams.example.com/l/entity/app-1/home",
            "http://teams.microsoft.com/l/entity/app-1/home",
        ] {
            assert_eq!(AppLink::parse(other), None, "{other}");
        }
    }

    #[test]
    fn a_recap_link_names_the_chat_and_the_recording() {
        let link = "https://teams.microsoft.com/l/meetingrecap?driveId=b&driveItemId=01A&threadId=19%3Ameeting_a%40thread.v2";
        let recap = RecapLink::parse(link).unwrap();
        assert_eq!(recap.chat_id, "19:meeting_a@thread.v2");
        assert_eq!(recap.drive_item_id.as_deref(), Some("01A"));
        assert_eq!(
            RecapLink::parse("https://teams.microsoft.com/l/meetingrecap?driveId=b"),
            None
        );
    }

    #[test]
    fn the_address_of_a_page_is_filled_in() {
        let identity = identity();
        assert_eq!(
            places(&identity).fill(
                "https://{teamSiteDomain}/a?t={theme}&u={userObjectId}&s={subEntityId}&x={other}&m={mySiteDomain}"
            ),
            "https://contoso.sharepoint.com/a?t=dark&u=user-1&s=report+1%262&x=&m=contoso-my.sharepoint.com"
        );
    }

    #[test]
    fn a_page_beside_a_meeting_learns_its_chat() {
        let identity = identity();
        let address = "https://a.example/?c={chatId}&f={frameContext}&m={meetingId}";
        assert_eq!(
            places(&identity).fill(address),
            "https://a.example/?c=&f=&m="
        );
        let beside = Places {
            place: Place::Meeting("19:chat@thread.v2"),
            ..places(&identity)
        };
        assert_eq!(
            beside.fill(address),
            "https://a.example/?c=19%3Achat%40thread.v2&f=sidePanel&m=MCMxOTpjaGF0QHRocmVhZC52MiMw"
        );
        let setup = Places {
            place: Place::TabSetup("19:chat@thread.v2"),
            ..places(&identity)
        };
        assert_eq!(
            setup.fill(address),
            "https://a.example/?c=19%3Achat%40thread.v2&f=settings&m=MCMxOTpjaGF0QHRocmVhZC52MiMw"
        );
    }

    #[test]
    fn the_newer_names_of_the_parts_are_known() {
        let identity = identity();
        assert_eq!(
            places(&identity).fill(
                "https://a.example/?o={user.id}@{user.tenant.id}&h={app.host.name}&c={app.host.clientType}&t={app.theme}&s={page.subPageId}&x={page.other}"
            ),
            format!(
                "https://a.example/?o=user-1@{}&h=TeamsModern&c=web&t=dark&s=report+1%262&x=",
                identity.tenant_id
            )
        );
    }

    #[test]
    fn json_in_the_address_of_a_page_stays() {
        let identity = identity();
        assert_eq!(
            places(&identity).fill(
                r#"https://a.example/?b={"sdk":"8.0","entry":{"recent":{}},"look":"{theme}"}&t={theme}"#
            ),
            r#"https://a.example/?b={"sdk":"8.0","entry":{"recent":{}},"look":"dark"}&t=dark"#
        );
    }

    #[test]
    fn a_page_opens_only_on_the_domains_of_its_app() {
        let identity = identity();
        let places = places(&identity);
        let portal = app(&[], &["{sharePointDomains}"]);
        assert!(places.allows(&portal, "https://contoso.sharepoint.com/a"));
        assert!(places.allows(&portal, "https://contoso-my.sharepoint.com/a"));
        assert!(!places.allows(&portal, "https://fabrikam.sharepoint.com/a"));
        let unknown = Places {
            my_site: None,
            ..places
        };
        assert!(!unknown.allows(&portal, "https://contoso.sharepoint.com/a"));
    }

    #[test]
    fn an_unknown_page_opens_the_first_one_of_the_app() {
        let app = app(
            &[
                ("board", "https://a.example/board", "Team"),
                ("home", "https://a.example/home", "Personal"),
                ("mine", "https://a.example/mine", "personal"),
            ],
            &[],
        );
        let found = |entity_id| tab_of(&app, entity_id).map(|tab| tab.entity_id.as_str());
        assert_eq!(found(Some("mine")), Some("mine"));
        assert_eq!(found(Some("board")), Some("home"));
        assert_eq!(found(None), Some("home"));
    }
}
