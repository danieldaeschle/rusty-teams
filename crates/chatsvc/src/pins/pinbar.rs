use std::cmp::Reverse;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use session::{Method, Request};

use super::Pins;
use super::chats::{api_error, ensure_success};
use super::teams::{ChannelTab, decode_tab_name, tab_open_url};
use super::transport::CsaTransport;
use crate::error::{Error, Result};
use crate::messages::encode;

const PIN_MESSAGE_TYPE: &str = "pinmsg";
const FOLDER_TYPE: &str = "folder";
const TAB_TYPE: &str = "tab";
const WEBSITE_APP: &str = "com.microsoft.teamspace.tab.web";
const WEBSITE_DIRECTIVE: &str = "webpage-tab";
const APP_DIRECTIVE: &str = "extension-tab";
const FILE_APP: &str = "com.microsoft.teamspace.tab.file.staticviewer";
const FILE_DIRECTIVE: &str = "files-pin-tab";
const SHAREPOINT_HOST: &str = ".sharepoint.com";
const ENTITY_LINK: &str = "https://teams.microsoft.com/l/entity";

/// What people put at the top of a chat: messages and tabs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChatPinbar {
    /// Newest first.
    pub messages: Vec<PinnedMessage>,
    pub tabs: Vec<ChannelTab>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedMessage {
    pub message_id: String,
    pub pinned_at: Option<DateTime<Utc>>,
    pub parent_id: Option<String>,
}

fn pinned_message(item: &Value, parent_id: Option<&str>) -> Option<PinnedMessage> {
    if item.get("type")?.as_str()? != PIN_MESSAGE_TYPE {
        return None;
    }
    let message_id = item
        .get("pinBarItemId")
        .and_then(Value::as_str)
        .or_else(|| item.pointer("/pinnedMessageProperties/messageId")?.as_str())?
        .to_owned();
    let pinned_at = item
        .pointer("/pinnedMessageProperties/pinnedDateTime")
        .and_then(|value| match value {
            Value::String(text) => text.parse::<i64>().ok(),
            other => other.as_i64(),
        })
        .and_then(DateTime::from_timestamp_millis);
    Some(PinnedMessage {
        message_id,
        pinned_at,
        parent_id: parent_id.map(str::to_owned),
    })
}

/// A tab somebody puts at the top of a chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTab {
    pub name: String,
    pub target: TabTarget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabTarget {
    Link(String),
    File {
        object_id: String,
        url: String,
        /// The address of the site that holds the file.
        site_url: String,
        extension: String,
    },
    /// What the configuration page of an app asked for.
    App {
        app_id: String,
        entity_id: Option<String>,
        content_url: String,
        website_url: Option<String>,
        remove_url: Option<String>,
    },
}

/// The app that shows a tab, with the ID and address it shows.
pub struct TabContent<'a> {
    pub app_id: String,
    pub entity_id: Option<&'a str>,
    pub url: &'a str,
}

impl TabTarget {
    pub fn content(&self) -> TabContent<'_> {
        if let TabTarget::App {
            app_id,
            entity_id,
            content_url,
            ..
        } = self
        {
            return TabContent {
                app_id: app_id.clone(),
                entity_id: entity_id.as_deref(),
                url: content_url,
            };
        }
        if let TabTarget::File {
            object_id,
            url,
            extension,
            ..
        } = self
            && let Some(viewer) = file_tab_viewer(extension)
        {
            return TabContent {
                app_id: format!("{FILE_APP}.{viewer}"),
                entity_id: Some(object_id),
                url,
            };
        }
        let (TabTarget::Link(url)
        | TabTarget::File { url, .. }
        | TabTarget::App {
            content_url: url, ..
        }) = self;
        TabContent {
            app_id: WEBSITE_APP.to_owned(),
            entity_id: None,
            url,
        }
    }
}

/// The part of Teams that shows this kind of file in a tab. `None` where Teams has none.
pub fn file_tab_viewer(extension: &str) -> Option<&'static str> {
    Some(match extension.to_ascii_lowercase().as_str() {
        "doc" | "docm" | "docx" | "dot" | "dotm" | "dotx" => "word",
        "csv" | "xls" | "xlsb" | "xlsm" | "xlsx" => "excel",
        "pot" | "potm" | "potx" | "pps" | "ppsm" | "ppsx" | "ppt" | "pptm" | "pptx" => "powerpoint",
        "pdf" => "pdf",
        "vsd" | "vsdx" => "visio",
        _ => return None,
    })
}

/// The SharePoint site of a file: its host and the first two parts of its path.
pub fn file_site_url(file_url: &str) -> Option<String> {
    let url = url::Url::parse(file_url).ok()?;
    let host = url
        .host_str()
        .filter(|host| host.ends_with(SHAREPOINT_HOST))?;
    let mut parts = url.path_segments()?;
    let kind = parts
        .next()
        .filter(|kind| matches!(*kind, "sites" | "teams" | "personal"))?;
    let name = parts.next().filter(|name| !name.is_empty())?;
    Some(format!("https://{host}/{kind}/{name}"))
}

pub fn add_tab_body(chat_id: &str, tab: &NewTab, position: usize) -> Value {
    let content = tab.target.content();
    let app_id = &content.app_id;
    let (directive, configuration) = match (&tab.target, content.entity_id) {
        (
            TabTarget::File {
                site_url,
                extension,
                ..
            },
            Some(entity_id),
        ) => (
            FILE_DIRECTIVE,
            json!({
                "entityId": entity_id,
                "contentUrl": content.url,
                "websiteUrl": site_url,
                "fileType": extension.to_ascii_lowercase(),
            }),
        ),
        (
            TabTarget::App {
                website_url,
                remove_url,
                ..
            },
            entity_id,
        ) => {
            let mut configuration = json!({"contentUrl": content.url});
            let optional = [
                ("entityId", entity_id),
                ("websiteUrl", website_url.as_deref()),
                ("removeUrl", remove_url.as_deref()),
            ];
            for (key, value) in optional {
                if let Some(value) = value {
                    configuration[key] = json!(value);
                }
            }
            (APP_DIRECTIVE, configuration)
        }
        _ => (WEBSITE_DIRECTIVE, json!({"websiteUrl": content.url})),
    };
    // Teams decodes the names it reads: a bare "%" in one breaks that.
    let name = encode(&tab.name);
    json!({
        "pinbarId": chat_id,
        "pinbarItemType": TAB_TYPE,
        "pinbarItemName": name,
        "pinbarParentItemId": "",
        "pinbarItemPosition": position,
        "pinbarOperation": "add",
        "pinbarTabAppId": app_id,
        "tabProperties": {
            "name": name,
            "appId": app_id,
            "configuration": configuration,
            "directive": directive,
        },
    })
}

/// Where a tab is in the pinbar, as each change to it repeats it.
pub struct TabPlace {
    pub name: String,
    pub parent_id: String,
    pub position: usize,
}

fn tab_place(body: &Value, tab_id: &str) -> Option<TabPlace> {
    fn find(items: &[Value], parent_id: &str, tab_id: &str) -> Option<TabPlace> {
        items.iter().enumerate().find_map(|(position, item)| {
            let id = item.get("pinBarItemId").and_then(Value::as_str)?;
            match item.get("type").and_then(Value::as_str)? {
                TAB_TYPE if id == tab_id => Some(TabPlace {
                    name: item.get("displayName")?.as_str()?.to_owned(),
                    parent_id: parent_id.to_owned(),
                    position,
                }),
                FOLDER_TYPE => find(item.get("children")?.as_array()?, id, tab_id),
                _ => None,
            }
        })
    }
    find(body.get("children")?.as_array()?, "", tab_id)
}

pub fn change_tab_body(chat_id: &str, tab_id: &str, place: &TabPlace, operation: &str) -> Value {
    json!({
        "pinbarId": chat_id,
        "pinbarItemType": TAB_TYPE,
        "pinbarItemId": tab_id,
        "pinbarItemName": place.name,
        "pinbarParentItemId": place.parent_id,
        "pinbarItemPosition": place.position,
        "pinbarOperation": operation,
    })
}

pub const APP_STORE_LINK: &str = "https://teams.microsoft.com/l/store";

/// Deep link to an app's static tab inside a chat.
pub fn entity_tab_link(chat_id: &str, app_id: &str, entity_id: &str) -> String {
    entity_tab_link_with_sub_entity(chat_id, app_id, entity_id, None)
}

/// Deep link to an app's static tab inside a chat, optionally targeting a sub-entity.
pub fn entity_tab_link_with_sub_entity(
    chat_id: &str,
    app_id: &str,
    entity_id: &str,
    sub_entity_id: Option<&str>,
) -> String {
    let mut context = json!({"chatId": chat_id, "contextType": "chat"});
    if let Some(sub_entity_id) = sub_entity_id {
        context["subEntityId"] = json!(sub_entity_id);
    }
    format!(
        "{ENTITY_LINK}/{}/{}?context={}",
        encode(app_id),
        encode(entity_id),
        encode(&context.to_string())
    )
}

/// `None` for a tab of an app that names nothing to open.
fn chat_tab(item: &Value, chat_id: &str) -> Option<ChannelTab> {
    if item.get("type")?.as_str()? != TAB_TYPE {
        return None;
    }
    let properties = item.get("tabProperties")?;
    let app_id = properties.get("appId").and_then(Value::as_str)?;
    let configuration = properties.get("configuration").unwrap_or(&Value::Null);
    let file_url = (app_id.starts_with(FILE_APP))
        .then(|| configuration.get("contentUrl")?.as_str())
        .flatten()
        .filter(|url| url.starts_with("https://"));
    let page = file_url
        .map(str::to_owned)
        .or_else(|| tab_open_url(configuration));
    let open_url = page.or_else(|| {
        let entity_id = configuration.get("entityId")?.as_str()?;
        Some(entity_tab_link(chat_id, app_id, entity_id))
    })?;
    Some(ChannelTab {
        id: item.get("pinBarItemId")?.as_str()?.to_owned(),
        name: decode_tab_name(item.get("displayName")?.as_str()?),
        definition_id: app_id.to_owned(),
        open_url: Some(open_url),
    })
}

pub fn parse_chat_pinbar(chat_id: &str, body: &Value) -> Result<ChatPinbar> {
    let children = body
        .get("children")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::UnexpectedAnswer("pinbar children missing".into()))?;
    let mut pins = Vec::new();
    let mut tabs = Vec::new();
    for child in children {
        if child.get("type").and_then(Value::as_str) == Some(FOLDER_TYPE) {
            let folder_id = child.get("pinBarItemId").and_then(Value::as_str);
            let nested = child.get("children").and_then(Value::as_array);
            for item in nested.into_iter().flatten() {
                pins.extend(pinned_message(item, folder_id));
                tabs.extend(chat_tab(item, chat_id));
            }
        } else {
            pins.extend(pinned_message(child, None));
            tabs.extend(chat_tab(child, chat_id));
        }
    }
    pins.sort_by_key(|pin| Reverse(pin.pinned_at));
    Ok(ChatPinbar {
        messages: pins,
        tabs,
    })
}

fn pin_body(chat_id: &str, message_id: &str, parent_id: &str, operation: &str) -> Value {
    let mut body = json!({
        "pinbarId": chat_id,
        "pinbarItemType": PIN_MESSAGE_TYPE,
        "pinbarItemId": message_id,
        "pinbarParentItemId": parent_id,
        "pinbarOperation": operation,
        "pinnedMessageProperties": {"messageId": message_id, "rootMessageId": message_id},
    });
    if operation == "add" {
        body["pinbarItemPosition"] = json!(0);
    }
    body
}

impl<T: CsaTransport> Pins<T> {
    pub fn pinbar_url(&self, chat_id: &str) -> String {
        format!("{}/chats/{}/pinbar", self.api_url, encode(chat_id))
    }

    pub async fn chat_pinbar(&self, chat_id: &str) -> Result<ChatPinbar> {
        parse_chat_pinbar(chat_id, &self.read_pinbar(chat_id).await?)
    }

    pub(super) async fn read_pinbar(&self, chat_id: &str) -> Result<Value> {
        let answer = self
            .transport
            .send(Request::get(self.pinbar_url(chat_id)))
            .await?;
        ensure_success(&answer)?;
        Ok(answer.body)
    }

    pub async fn add_tab(&self, chat_id: &str, tab: &NewTab) -> Result<()> {
        let pinbar = self.read_pinbar(chat_id).await?;
        let position = pinbar["children"].as_array().map_or(0, Vec::len);
        let body = add_tab_body(chat_id, tab, position);
        self.write_pinbar(Method::Post, chat_id, body).await
    }

    pub async fn rename_tab(&self, chat_id: &str, tab_id: &str, name: &str) -> Result<()> {
        let mut place = self.place_of(chat_id, tab_id).await?;
        place.name = encode(name);
        let body = change_tab_body(chat_id, tab_id, &place, "rename");
        self.write_pinbar(Method::Patch, chat_id, body).await
    }

    pub async fn remove_tab(&self, chat_id: &str, tab_id: &str) -> Result<()> {
        let place = self.place_of(chat_id, tab_id).await?;
        let body = change_tab_body(chat_id, tab_id, &place, "remove");
        self.write_pinbar(Method::Delete, chat_id, body).await
    }

    async fn place_of(&self, chat_id: &str, tab_id: &str) -> Result<TabPlace> {
        tab_place(&self.read_pinbar(chat_id).await?, tab_id)
            .ok_or_else(|| Error::UnexpectedAnswer("the tab is not in the pinbar".into()))
    }

    pub async fn pin_message(&self, chat_id: &str, message_id: &str) -> Result<()> {
        let body = pin_body(chat_id, message_id, "", "add");
        self.write_pinbar(Method::Post, chat_id, body).await
    }

    /// `parent_id` is the folder id from `chat_pinbar`, `None` for a pin at the root.
    pub async fn unpin_message(
        &self,
        chat_id: &str,
        message_id: &str,
        parent_id: Option<&str>,
    ) -> Result<()> {
        let body = pin_body(chat_id, message_id, parent_id.unwrap_or_default(), "remove");
        self.write_pinbar(Method::Delete, chat_id, body).await
    }

    async fn write_pinbar(&self, method: Method, chat_id: &str, body: Value) -> Result<()> {
        let answer = self
            .transport
            .send(Request::with_body(method, self.pinbar_url(chat_id), body))
            .await?;
        if answer.is_success() {
            Ok(())
        } else {
            Err(api_error(&answer))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use session::ApiResponse;

    use super::*;

    struct Canned {
        status: u16,
        body: Value,
        requests: Mutex<Vec<Request>>,
    }

    impl CsaTransport for Canned {
        async fn send(&self, request: Request) -> Result<ApiResponse> {
            self.requests.lock().unwrap().push(request);
            Ok(ApiResponse {
                status: self.status,
                body: self.body.clone(),
                retry_after: None,
            })
        }
    }

    fn canned(status: u16, body: Value) -> Pins<Canned> {
        Pins::with_transport(
            Canned {
                status,
                body,
                requests: Mutex::new(Vec::new()),
            },
            "emea",
        )
    }

    fn pinmsg(message_id: &str, pinned_at: &str) -> Value {
        json!({
            "type": "pinmsg",
            "pinBarItemId": message_id,
            "pinnedMessageProperties": {
                "messageId": message_id,
                "rootMessageId": message_id,
                "pinnedDateTime": pinned_at,
            },
        })
    }

    #[tokio::test]
    async fn reads_the_tabs_people_added() {
        let tab = |id: &str, configuration: Value| {
            json!({
                "type": "tab",
                "pinBarItemId": id,
                "displayName": "Team%20lunch",
                "tabProperties": {"appId": "app-1", "configuration": configuration},
            })
        };
        let body = json!({"children": [
            tab("web", json!({
                "entityId": "form",
                "contentUrl": "https://forms.example/{locale}",
                "websiteUrl": "https://forms.example/form",
            })),
            pinmsg("100", "1791368000000"),
            {"type": "folder", "pinBarItemId": "f", "children": [
                tab("app", json!({"entityId": "board 1", "contentUrl": "https://board.example/x"})),
            ]},
            tab("nothing to open", json!({})),
        ]});
        let bar = canned(200, body)
            .chat_pinbar("19:abc@thread.v2")
            .await
            .unwrap();
        assert_eq!(bar.messages.len(), 1);
        assert_eq!(bar.tabs.len(), 2);
        assert_eq!(bar.tabs[0].name, "Team lunch");
        assert_eq!(
            bar.tabs[0].open_url.as_deref(),
            Some("https://forms.example/form")
        );
        assert_eq!(
            bar.tabs[1].open_url.as_deref(),
            Some(
                "https://teams.microsoft.com/l/entity/app-1/board%201?context=%7B%22chatId%22%3A%2219%3Aabc%40thread.v2%22%2C%22contextType%22%3A%22chat%22%7D"
            )
        );
    }

    #[tokio::test]
    async fn a_file_tab_opens_the_file_and_not_its_site() {
        let body = json!({"children": [{
            "type": "tab",
            "pinBarItemId": "plan",
            "displayName": "Plan.xlsx",
            "tabProperties": {
                "appId": "com.microsoft.teamspace.tab.file.staticviewer.excel",
                "configuration": {
                    "entityId": "file-1",
                    "contentUrl": "https://contoso.sharepoint.com/sites/plan/Docs/Plan.xlsx",
                    "websiteUrl": "https://contoso.sharepoint.com/sites/plan",
                },
            },
        }]});
        let bar = canned(200, body).chat_pinbar("19:abc@thread.v2").await;
        assert_eq!(
            bar.unwrap().tabs[0].open_url.as_deref(),
            Some("https://contoso.sharepoint.com/sites/plan/Docs/Plan.xlsx")
        );
    }

    #[test]
    fn a_tab_in_a_folder_is_found_with_its_place() {
        let tab = |id: &str| json!({"type": "tab", "pinBarItemId": id, "displayName": id});
        let body = json!({"children": [
            pinmsg("100", "1791368000000"),
            {"type": "folder", "pinBarItemId": "f", "children": [tab("a"), tab("b")]},
            tab("c"),
        ]});
        let place = |id| tab_place(&body, id).map(|place| (place.parent_id, place.position));
        assert_eq!(place("b"), Some(("f".to_owned(), 1)));
        assert_eq!(place("c"), Some((String::new(), 2)));
        assert_eq!(place("d"), None);
    }

    #[tokio::test]
    async fn reads_root_and_folder_pins_newest_first() {
        let body = json!({
            "pinBarId": "19:abc@thread.v2",
            "children": [
                pinmsg("100", "1791368000000"),
                {"type": "folder", "pinBarItemId": "default-pinmsg-folder::g1", "children": [
                    pinmsg("300", "1791368300000"),
                    {"type": "tab", "pinBarItemId": "t"},
                    pinmsg("200", "1791368200000"),
                ]},
                {"type": "tab", "pinBarItemId": "t2"},
            ]
        });
        let pins = canned(200, body);
        let found = pins.chat_pinbar("19:abc@thread.v2").await.unwrap().messages;
        let ids: Vec<&str> = found.iter().map(|pin| pin.message_id.as_str()).collect();
        assert_eq!(ids, ["300", "200", "100"]);
        assert_eq!(
            found[0].parent_id.as_deref(),
            Some("default-pinmsg-folder::g1")
        );
        assert_eq!(found[2].parent_id, None);
        assert_eq!(
            found[2].pinned_at.map(|time| time.timestamp_millis()),
            Some(1791368000000)
        );
        let requests = pins.transport.requests.lock().unwrap();
        assert_eq!(requests[0].method, Method::Get);
        assert_eq!(
            requests[0].url,
            "https://teams.cloud.microsoft/api/csa/emea/api/v1/chats/19%3Aabc%40thread.v2/pinbar"
        );
    }

    #[tokio::test]
    async fn pin_posts_add_body_at_position_zero() {
        let pins = canned(201, json!({"pinBarItemId": "100"}));
        pins.pin_message("19:abc@thread.v2", "100").await.unwrap();
        let requests = pins.transport.requests.lock().unwrap();
        assert_eq!(requests[0].method, Method::Post);
        assert_eq!(
            requests[0].url,
            "https://teams.cloud.microsoft/api/csa/emea/api/v1/chats/19%3Aabc%40thread.v2/pinbar"
        );
        assert_eq!(
            requests[0].body,
            Some(json!({
                "pinbarId": "19:abc@thread.v2",
                "pinbarItemType": "pinmsg",
                "pinbarItemId": "100",
                "pinbarParentItemId": "",
                "pinbarItemPosition": 0,
                "pinbarOperation": "add",
                "pinnedMessageProperties": {"messageId": "100", "rootMessageId": "100"},
            }))
        );
    }

    #[tokio::test]
    async fn unpin_deletes_with_remove_and_folder_parent() {
        let pins = canned(204, Value::Null);
        pins.unpin_message("c", "100", Some("default-pinmsg-folder::g1"))
            .await
            .unwrap();
        pins.unpin_message("c", "100", None).await.unwrap();
        let requests = pins.transport.requests.lock().unwrap();
        assert_eq!(requests[0].method, Method::Delete);
        let body = requests[0].body.as_ref().unwrap();
        assert_eq!(body["pinbarOperation"], "remove");
        assert_eq!(body["pinbarParentItemId"], "default-pinmsg-folder::g1");
        assert!(body.get("pinbarItemPosition").is_none());
        assert_eq!(requests[1].body.as_ref().unwrap()["pinbarParentItemId"], "");
    }

    #[tokio::test]
    async fn failures_are_errors() {
        let pins = canned(403, json!({}));
        assert!(pins.chat_pinbar("c").await.is_err());
        assert!(pins.pin_message("c", "1").await.is_err());
        assert!(pins.unpin_message("c", "1", None).await.is_err());
    }

    #[tokio::test]
    async fn pinbar_without_children_is_unexpected() {
        let pins = canned(200, json!({"pinBarId": "c"}));
        assert!(matches!(
            pins.chat_pinbar("c").await,
            Err(Error::UnexpectedAnswer(_))
        ));
    }

    #[test]
    fn entity_tab_link_with_sub_entity_encodes_sub_entity_in_context() {
        let link = super::entity_tab_link_with_sub_entity(
            "48:notes",
            "app-1",
            "storyline",
            Some("type=custom,data=officeuserstorylinepublisher:u1"),
        );
        assert!(link.starts_with("https://teams.microsoft.com/l/entity/app-1/storyline?context="));
        assert!(link.contains("subEntityId"));
        assert!(link.contains("officeuserstorylinepublisher"));
    }
}
