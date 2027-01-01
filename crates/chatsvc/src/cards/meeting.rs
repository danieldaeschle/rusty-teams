//! The apps of a chat that have a page for the side panel of its meeting.

use serde_json::Value;
use session::{Method, Request};

use super::tab_apps::setup_url;
use super::{AppTab, CardActions, CardTransport, ChatApp, parse_app, parse_tab, spaces_scope};
use crate::error::{Error, Result};
use crate::messages::encode;

const CHAT_SCOPE: &str = "GroupChat";
const PANEL: &str = "MeetingSidePanel";
const CHAT_TAB: &str = "MeetingChatTab";
const STAGE: &str = "MeetingStage";
/// `extensibleAppShareButtonBlacklist` of Teams web.
const NEVER_ON_STAGE: [&str; 5] = [
    "1517b59d-6d65-4316-a708-035adc659394",
    "67d5fafa-1382-4359-9327-50a1861d04ff",
    "76903584-359f-4e1e-9f6e-741f48322709",
    "4e3f4cce-24da-4291-9b70-1621b53c7e90",
    "c92c289e-ceb4-4755-819d-0d1dffdab6fa",
];
const PANEL_SURFACE: &str = "SidePanel";
/// Allowed in the chat, and Teams adds it with the first click.
const ALLOWED: &str = "PreConsented";
const IN_CHAT: [&str; 6] = [
    "Installed",
    "InstalledAndFavorited",
    "InstalledAndHidden",
    "InstalledAndPermanent",
    "InstalledAndDeprecated",
    "AdminPreInstalled",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelApp {
    pub app: ChatApp,
    /// The tabs that people added to the chat with this app may stand in the panel.
    pub shows_added_tabs: bool,
    /// The app's own pages for the panel, which nobody has to add.
    pub own_pages: Vec<AppTab>,
    /// The added tabs may be shown to everybody in the meeting.
    pub added_tabs_on_stage: bool,
    /// The entity ids of the own pages that may be shown to everybody.
    pub own_pages_on_stage: Vec<String>,
    /// The page that asks what an added tab shows.
    pub setup_url: Option<String>,
    /// What adds the app to the chat, which its pages need. `None` when it is there already.
    pub to_add: Option<Value>,
}

fn names(tab: &Value, list: &str, wanted: &str) -> bool {
    let mut names = tab[list].as_array().into_iter().flatten();
    names.any(|name| {
        name.as_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
    })
}

pub(super) fn tabs_in_chats<'a>(
    definition: &'a Value,
    kind: &str,
) -> impl Iterator<Item = &'a Value> {
    let tabs = definition[kind].as_array().into_iter().flatten();
    tabs.filter(|tab| names(tab, "scopes", CHAT_SCOPE))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Standing {
    Added,
    /// The organization allows it, and it is added when somebody opens it.
    Allowed,
    Missing,
}

pub(super) fn standing(definition: &Value, entitlements: &[Value]) -> Standing {
    let id = definition["id"].as_str().unwrap_or_default();
    let mut states = entitlements.iter().filter_map(|entry| {
        let same = entry["id"].as_str()?.eq_ignore_ascii_case(id);
        same.then(|| entry["state"].as_str())?
    });
    match states.next() {
        Some(ALLOWED) => Standing::Allowed,
        Some(state) if !IN_CHAT.contains(&state) => Standing::Missing,
        _ => Standing::Added,
    }
}

/// A tab that people add with this app may stand beside the meeting.
pub(super) fn stands_in_panel(definition: &Value) -> bool {
    tabs_in_chats(definition, "galleryTabs")
        .any(|tab| names(tab, "context", PANEL) || names(tab, "meetingSurfaces", PANEL_SURFACE))
}

fn panel_app(definition: &Value, entitlements: &[Value]) -> Option<PanelApp> {
    let to_add = match standing(definition, entitlements) {
        Standing::Added => None,
        Standing::Allowed => Some(definition.clone()),
        Standing::Missing => return None,
    };
    let shows_added_tabs = stands_in_panel(definition);
    let app = parse_app(definition)?;
    let on_stage = !NEVER_ON_STAGE
        .iter()
        .any(|id| app.app_id.eq_ignore_ascii_case(id));
    // Teams looks at the first page for tabs, whatever its scopes.
    let first_tab = definition.pointer("/galleryTabs/0");
    let own_pages_on_stage = tabs_in_chats(definition, "staticTabs")
        .filter(|tab| on_stage && names(tab, "context", STAGE))
        .filter_map(|tab| tab["entityId"].as_str().map(str::to_owned));
    let own_pages: Vec<AppTab> = tabs_in_chats(definition, "staticTabs")
        .filter(|tab| names(tab, "context", PANEL) && names(tab, "context", CHAT_TAB))
        .filter_map(parse_tab)
        .collect();
    (shows_added_tabs || !own_pages.is_empty()).then_some(PanelApp {
        app,
        shows_added_tabs,
        own_pages,
        added_tabs_on_stage: on_stage && first_tab.is_some_and(|tab| names(tab, "context", STAGE)),
        own_pages_on_stage: own_pages_on_stage.collect(),
        setup_url: setup_url(definition),
        to_add,
    })
}

pub fn parse_panel_apps(body: &Value) -> Result<Vec<PanelApp>> {
    let definitions = body
        .pointer("/value/definitions")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::UnexpectedAnswer("no app definitions".into()))?;
    let entitlements = body
        .pointer("/value/entitlements")
        .and_then(Value::as_array);
    let entitlements = entitlements.map(Vec::as_slice).unwrap_or_default();
    let apps = definitions.iter();
    Ok(apps
        .filter_map(|definition| panel_app(definition, entitlements))
        .collect())
}

impl<T: CardTransport> CardActions<T> {
    pub async fn panel_apps(&self, chat_id: &str) -> Result<Vec<PanelApp>> {
        let request = Request::get(self.entitlements_url(chat_id));
        parse_panel_apps(&self.read_apps(request, "chatentitlements").await?)
    }

    /// Adds an app to a chat. Teams web sends the whole definition of the app.
    pub async fn add_app(&self, chat_id: &str, definition: &Value) -> Result<()> {
        let url = format!(
            "{}/chats/{}/apps/entitlements",
            self.mt_base,
            encode(chat_id)
        );
        let request = Request::with_body(Method::Post, url, definition.clone());
        let answer = self.transport.send(request, spaces_scope()).await?;
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                "entitlements",
                answer.body,
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::parse_panel_apps;

    #[test]
    fn only_apps_with_a_page_for_the_side_panel_are_offered() {
        let page = |id: &str, context: &[&str]| {
            json!({
                "entityId": id, "contentUrl": "https://app.example/", "scopes": ["GroupChat"],
                "context": context,
            })
        };
        let added = |tab: serde_json::Value| json!([tab]);
        let apps = [
            (
                "polls",
                "galleryTabs",
                added(page("", &["meetingSidePanel"])),
            ),
            (
                "older",
                "galleryTabs",
                added(json!({"scopes": ["groupchat"], "meetingSurfaces": ["SidePanel"]})),
            ),
            (
                "team only",
                "galleryTabs",
                added(json!({"scopes": ["Team"], "context": ["MeetingSidePanel"]})),
            ),
            (
                "no place",
                "galleryTabs",
                added(page("", &["MeetingChatTab"])),
            ),
            (
                "agenda",
                "staticTabs",
                json!([
                    page("panel", &["MeetingSidePanel", "MeetingChatTab"]),
                    page("half", &["MeetingSidePanel"]),
                ]),
            ),
        ];
        let definitions: Vec<_> = (apps.iter())
            .map(|(name, kind, tabs)| json!({"id": name, "name": name, *kind: tabs}))
            .collect();
        let found = parse_panel_apps(&json!({"value": {"definitions": definitions}})).unwrap();
        let found: Vec<(&str, bool, Vec<&str>)> = (found.iter())
            .map(|found| {
                let pages = found.own_pages.iter();
                let pages = pages.map(|page| page.entity_id.as_str()).collect();
                (found.app.name.as_str(), found.shows_added_tabs, pages)
            })
            .collect();
        let expected = [
            ("polls", true, vec![]),
            ("older", true, vec![]),
            ("agenda", false, vec!["panel"]),
        ];
        assert_eq!(found, expected);
    }

    #[test]
    fn only_pages_for_the_stage_are_shown_to_everybody() {
        let tab = |id: &str, stage: bool| {
            let context = ["MeetingSidePanel", "MeetingChatTab", "MeetingStage"];
            json!({
                "entityId": id, "contentUrl": "https://app.example/", "scopes": ["GroupChat"],
                "context": context[..if stage { 3 } else { 2 }],
            })
        };
        let app = |id: &str, stage: bool| {
            json!({
                "id": id, "name": id,
                "galleryTabs": [tab("", stage), tab("", true)],
                "staticTabs": [tab("for all", stage), tab("mine", false)],
            })
        };
        let never = super::NEVER_ON_STAGE[0].to_uppercase();
        let definitions = [app("a", true), app("b", false), app(&never, true)];
        let found = parse_panel_apps(&json!({"value": {"definitions": definitions}})).unwrap();
        let found: Vec<(bool, Vec<String>)> = (found.into_iter())
            .map(|found| (found.added_tabs_on_stage, found.own_pages_on_stage))
            .collect();
        let expected = [
            (true, vec!["for all".to_owned()]),
            (false, vec![]),
            (false, vec![]),
        ];
        assert_eq!(found, expected);
    }

    #[test]
    fn an_app_that_is_only_allowed_is_added_first() {
        let app = |id: &str| {
            json!({"id": id, "name": id, "galleryTabs": [
                {"scopes": ["GroupChat"], "context": ["MeetingSidePanel"]}]})
        };
        let body = json!({"value": {
            "definitions": [app("there"), app("allowed"), app("offered"), app("unlisted")],
            "entitlements": [
                {"id": "there", "state": "InstalledAndPermanent"},
                {"id": "ALLOWED", "state": "PreConsented"},
                {"id": "offered", "state": "NotInstalled"},
            ],
        }});
        let found = parse_panel_apps(&body).unwrap();
        let found: Vec<_> = (found.into_iter())
            .map(|found| (found.app.name, found.to_add))
            .collect();
        let expected = [
            ("there".to_owned(), None),
            ("allowed".to_owned(), Some(app("allowed"))),
            ("unlisted".to_owned(), None),
        ];
        assert_eq!(found, expected);
    }
}
