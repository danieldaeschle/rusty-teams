//! The tabs of apps in a chat, with the page that each shows.

use serde_json::Value;

use super::teams::decode_tab_name;
use super::{CsaTransport, Pins};
use crate::error::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppTabPage {
    pub id: String,
    pub name: String,
    pub app_id: String,
    pub entity_id: String,
    pub content_url: String,
}

fn app_tab(item: &Value) -> Option<AppTabPage> {
    let text = |path: &str| item.pointer(path)?.as_str().filter(|text| !text.is_empty());
    let configuration = |key: &str| text(&format!("/tabProperties/configuration/{key}"));
    (text("/type")? == "tab").then_some(())?;
    Some(AppTabPage {
        id: text("/pinBarItemId")?.to_owned(),
        name: decode_tab_name(text("/displayName")?),
        app_id: text("/tabProperties/appId")?.to_owned(),
        entity_id: configuration("entityId").unwrap_or_default().to_owned(),
        content_url: configuration("contentUrl")
            .filter(|url| url.starts_with("https://"))?
            .to_owned(),
    })
}

pub fn parse_app_tabs(pinbar: &Value) -> Vec<AppTabPage> {
    fn collect(items: &Value, tabs: &mut Vec<AppTabPage>) {
        for item in items.as_array().into_iter().flatten() {
            tabs.extend(app_tab(item));
            collect(&item["children"], tabs);
        }
    }
    let mut tabs = Vec::new();
    collect(&pinbar["children"], &mut tabs);
    tabs
}

impl<T: CsaTransport> Pins<T> {
    pub async fn app_tabs(&self, chat_id: &str) -> Result<Vec<AppTabPage>> {
        Ok(parse_app_tabs(&self.read_pinbar(chat_id).await?))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{AppTabPage, parse_app_tabs};

    #[test]
    fn a_tab_of_an_app_keeps_its_page_also_inside_a_folder() {
        let tab = |id: &str, url: &str| {
            json!({
                "type": "tab", "pinBarItemId": id, "displayName": "Team%20polls",
                "tabProperties": {
                    "appId": "app-1",
                    "configuration": {"entityId": "poll", "contentUrl": url},
                },
            })
        };
        let pinbar = json!({"children": [
            tab("one", "https://app.example/poll"),
            tab("plain", "http://app.example/poll"),
            {"type": "pinmsg", "pinBarItemId": "5"},
            {"type": "folder", "children": [tab("two", "https://app.example/two")]},
        ]});
        let page = |id: &str, url: &str| AppTabPage {
            id: id.into(),
            name: "Team polls".into(),
            app_id: "app-1".into(),
            entity_id: "poll".into(),
            content_url: url.into(),
        };
        assert_eq!(
            parse_app_tabs(&pinbar),
            [
                page("one", "https://app.example/poll"),
                page("two", "https://app.example/two"),
            ]
        );
    }
}
