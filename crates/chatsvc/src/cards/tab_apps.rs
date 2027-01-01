//! The apps that can stand as a tab at the top of a chat, after a page of their own asked what the
//! tab shows.

use serde_json::{Value, json};
use session::{Method, Request};

use super::meeting::{Standing, standing, tabs_in_chats};
use super::{CardActions, CardTransport, ChatApp, parse_app};
use crate::error::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabApp {
    pub app: ChatApp,
    /// The page that asks, with placeholders such as `{theme}`.
    pub setup_url: String,
    /// What adds the app to the chat. `None` when it is there already.
    pub to_add: Option<Value>,
}

pub(super) fn setup_url(definition: &Value) -> Option<String> {
    tabs_in_chats(definition, "galleryTabs")
        .find_map(|tab| tab["configurationUrl"].as_str())
        .filter(|url| url.starts_with("https://"))
        .map(str::to_owned)
}

pub(super) fn tab_app(definition: &Value, to_add: Option<Value>) -> Option<TabApp> {
    Some(TabApp {
        app: parse_app(definition)?,
        setup_url: setup_url(definition)?,
        to_add,
    })
}

/// The apps of the chat, then the ones that the user has, each by name.
pub fn parse_tab_apps(of_chat: &Value, of_user: &Value) -> Result<Vec<TabApp>> {
    let missing = || Error::UnexpectedAnswer("no app definitions".into());
    let in_chat = of_chat["value"]["definitions"]
        .as_array()
        .ok_or_else(missing)?;
    let entitlements = of_chat["value"]["entitlements"].as_array();
    let entitlements = entitlements.map(Vec::as_slice).unwrap_or_default();
    let mut apps: Vec<TabApp> = in_chat
        .iter()
        .filter_map(|definition| match standing(definition, entitlements) {
            Standing::Added => tab_app(definition, None),
            Standing::Allowed => tab_app(definition, Some(definition.clone())),
            Standing::Missing => None,
        })
        .collect();
    let of_user = of_user["value"]["definitions"].as_object();
    for definition in of_user.into_iter().flat_map(|apps| apps.values()) {
        let found = tab_app(definition, Some(definition.clone()));
        apps.extend(found.filter(|found| {
            let id = &found.app.app_id;
            !(apps.iter()).any(|known| known.app.app_id.eq_ignore_ascii_case(id))
        }));
    }
    apps.sort_by_cached_key(|found| found.app.name.to_lowercase());
    Ok(apps)
}

impl<T: CardTransport> CardActions<T> {
    pub async fn tab_apps(&self, chat_id: &str) -> Result<Vec<TabApp>> {
        let of_chat = Request::get(self.entitlements_url(chat_id));
        let of_chat = self.read_apps(of_chat, "chatentitlements").await?;
        let of_user = Request::with_body(Method::Post, self.user_apps_url(), json!([]));
        let of_user = self.read_apps(of_user, "aggregatedEntitlements").await;
        let of_user = of_user.unwrap_or_else(|error| {
            log::warn!("the user's apps for a tab: {error}");
            Value::Null
        });
        parse_tab_apps(&of_chat, &of_user)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::parse_tab_apps;

    #[test]
    fn apps_with_a_setup_page_are_offered_once_and_added_when_missing() {
        let app = |id: &str, scope: &str, url: &str| {
            json!({"id": id, "name": id, "galleryTabs": [
                {"scopes": [scope], "configurationUrl": url}]})
        };
        let page = "https://app.example/setup";
        let notes = app("Notes", "GroupChat", page);
        let of_chat = json!({"value": {
            "definitions": [
                app("polls", "GroupChat", page),
                app("allowed", "groupchat", page),
                app("gone", "GroupChat", page),
                app("unsafe", "GroupChat", "http://app.example/setup"),
            ],
            "entitlements": [
                {"id": "polls", "state": "Installed"},
                {"id": "allowed", "state": "PreConsented"},
                {"id": "gone", "state": "NotInstalled"},
            ],
        }});
        let of_user = json!({"value": {"definitions": {
            "Notes": notes,
            "POLLS": app("POLLS", "GroupChat", page),
            "team": app("team", "Team", page),
        }}});
        let found = parse_tab_apps(&of_chat, &of_user).unwrap();
        let found: Vec<_> = (found.iter())
            .map(|found| (found.app.name.as_str(), found.to_add.is_some()))
            .collect();
        assert_eq!(
            found,
            [("allowed", true), ("Notes", true), ("polls", false)]
        );
        let without_own = parse_tab_apps(&of_chat, &json!(null)).unwrap();
        assert_eq!(without_own.len(), 2);
    }
}
