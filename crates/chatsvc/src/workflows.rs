//! The workflow templates of a chat or channel, from the service of the Workflows app.
use serde_json::Value;
use session::{Request, Scope, Session};
use url::Url;

use crate::cards::{CardTransport, SessionCardTransport};
use crate::error::{Error, Result};
use crate::workflow_ids::{
    CHANNEL_ALL, CHANNEL_DIGEST, CHANNEL_NOTIFY, CHAT_ALL, CHAT_DIGEST, CHAT_NOTIFY,
};

/// The Workflows app, and the older id its templates open under.
pub const WORKFLOWS_APPS: [&str; 2] = [
    "c3a1996d-db0f-4857-a6ea-7aabf0266b00",
    "00001016-de05-492e-9106-4828fc8a8687",
];
const TEMPLATES_URL: &str = "https://api.flow.microsoft.com/providers/Microsoft.ProcessSimple/galleries/public/teamsworkflowtemplates";
/// The slash belongs to the name of the service.
const FLOW: &str = "https://service.flow.microsoft.com/";
const ICONS: usize = 4;
/// The user's own flows.
pub const MANAGE_WORKFLOWS_URL: &str = "https://make.powerautomate.com/";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowTemplate {
    pub id: String,
    pub title: String,
    pub icons: Vec<String>,
    pub page_url: String,
}

/// Where a workflow is set up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowPlace {
    Chat {
        chat_id: String,
    },
    Channel {
        channel_id: String,
        group_id: Option<String>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkflowTemplates {
    pub notify: Vec<WorkflowTemplate>,
    pub digest: Vec<WorkflowTemplate>,
    pub all: Vec<WorkflowTemplate>,
}

impl WorkflowPlace {
    fn category(&self) -> &'static str {
        match self {
            WorkflowPlace::Chat { .. } => "microsoftteams_chat",
            WorkflowPlace::Channel { .. } => "microsoftteams_channel",
        }
    }

    pub fn conversation_id(&self) -> &str {
        match self {
            WorkflowPlace::Chat { chat_id } => chat_id,
            WorkflowPlace::Channel { channel_id, .. } => channel_id,
        }
    }

    /// The page of a template, filled in for this chat or channel.
    pub fn page_url(&self, template: &WorkflowTemplate) -> Option<String> {
        let mut url = Url::parse(&template.page_url).ok()?;
        match self {
            WorkflowPlace::Chat { chat_id } => {
                url.query_pairs_mut()
                    .append_pair("parameters.teams.chat", chat_id);
            }
            WorkflowPlace::Channel {
                channel_id,
                group_id,
            } => {
                if let Some(group_id) = group_id {
                    url.query_pairs_mut()
                        .append_pair("parameters.teams.group", group_id);
                }
                url.query_pairs_mut()
                    .append_pair("parameters.teams.channel", channel_id);
            }
        }
        Some(url.into())
    }

    fn sorted(&self, templates: &[WorkflowTemplate]) -> WorkflowTemplates {
        let (notify, digest, all) = match self {
            WorkflowPlace::Chat { .. } => (CHAT_NOTIFY, CHAT_DIGEST, CHAT_ALL),
            WorkflowPlace::Channel { .. } => (CHANNEL_NOTIFY, CHANNEL_DIGEST, CHANNEL_ALL),
        };
        let named = |ids: &[&str]| -> Vec<WorkflowTemplate> {
            let found = |id: &&str| templates.iter().find(|template| template.id == **id);
            ids.iter().filter_map(found).cloned().collect()
        };
        let listed = named(all);
        WorkflowTemplates {
            notify: named(notify),
            digest: named(digest),
            // Teams shows everything when it knows none of them.
            all: match listed.is_empty() {
                true => templates.to_vec(),
                false => listed,
            },
        }
    }
}

/// The same page in Teams web, where the app cannot show it itself.
pub fn workflow_web_link(page_url: &str) -> String {
    let mut url = Url::parse("https://teams.microsoft.com/l/task/").expect("a fixed address");
    url.path_segments_mut()
        .expect("a web address")
        .pop_if_empty()
        .push(WORKFLOWS_APPS[0]);
    url.query_pairs_mut().append_pair("url", page_url);
    url.into()
}

fn templates_url(place: &WorkflowPlace) -> String {
    let mut url = Url::parse(TEMPLATES_URL).expect("a fixed address");
    let filter = format!(
        "properties/categoryNames/any(x:x eq '{}') and properties/categoryNames/all(x:x ne 'reported')",
        place.category()
    );
    url.query_pairs_mut()
        .append_pair("$filter", &filter)
        .append_pair("useNewConfigUrl", "true")
        .append_pair("supportBigTiles", "true")
        .append_pair("$top", "200")
        .append_pair("$orderby", "publishedTime");
    url.into()
}

fn template(value: &Value) -> Option<WorkflowTemplate> {
    let text = |name: &str| {
        let text = value[name].as_str().filter(|text| !text.trim().is_empty());
        text.map(str::to_owned)
    };
    let icons = value["icons"].as_array().into_iter().flatten();
    Some(WorkflowTemplate {
        id: text("id")?,
        title: text("name")?,
        icons: icons
            .filter_map(|icon| icon.as_str().map(str::to_owned))
            .take(ICONS)
            .collect(),
        page_url: text("configUrl")?,
    })
}

pub struct Workflows<T: CardTransport = SessionCardTransport> {
    transport: T,
}

impl Workflows<SessionCardTransport> {
    pub fn new(session: &Session) -> Self {
        Self::with_transport(SessionCardTransport::new(session))
    }
}

impl<T: CardTransport> Workflows<T> {
    pub fn with_transport(transport: T) -> Self {
        Self { transport }
    }

    pub async fn templates(&self, place: &WorkflowPlace) -> Result<WorkflowTemplates> {
        let mut request = Request::get(templates_url(place));
        let request_id = uuid::Uuid::new_v4().to_string();
        (request.headers).push(("x-ms-client-request-id".to_owned(), request_id));
        let scope = Scope::new(FLOW, ".default");
        let answer = self.transport.send(request, scope).await?;
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                "teamsworkflowtemplates",
                answer.body,
            )));
        }
        let list = answer.body["value"]
            .as_array()
            .ok_or_else(|| Error::UnexpectedAnswer("no workflow templates".into()))?;
        let templates: Vec<_> = list.iter().filter_map(template).collect();
        Ok(place.sorted(&templates))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use url::Url;

    use super::{WorkflowPlace, template, templates_url, workflow_web_link};
    use crate::workflow_ids::{CHAT_ALL, CHAT_DIGEST};

    fn chat() -> WorkflowPlace {
        WorkflowPlace::Chat {
            chat_id: "19:a b@thread.v2".into(),
        }
    }

    fn answer(id: &str) -> serde_json::Value {
        json!({
            "id": id, "name": id, "icons": ["1", "2", "3", "4", "5"],
            "configUrl": "https://make.powerautomate.com/teams/store/flowCreation?templateId=x",
        })
    }

    fn pairs(url: &str) -> Vec<(String, String)> {
        Url::parse(url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    #[test]
    fn templates_stand_in_the_order_of_teams() {
        let list = [CHAT_DIGEST[1], "unknown", CHAT_ALL[0], CHAT_DIGEST[0]];
        let list: Vec<_> = list.iter().filter_map(|id| template(&answer(id))).collect();
        let sorted = chat().sorted(&list);
        let ids = |list: &[super::WorkflowTemplate]| -> Vec<String> {
            list.iter().map(|template| template.id.clone()).collect()
        };
        assert_eq!(ids(&sorted.digest), CHAT_DIGEST);
        assert!(sorted.notify.is_empty());
        assert_eq!(
            ids(&sorted.all),
            [CHAT_ALL[0], CHAT_DIGEST[0], CHAT_DIGEST[1]]
        );
        assert_eq!(sorted.all[0].icons.len(), 4);
        assert_eq!(ids(&chat().sorted(&list[1..2]).all), ["unknown"]);
        assert_eq!(template(&json!({"id": "x", "name": "x"})), None);
    }

    #[test]
    fn the_page_knows_the_chat_or_channel() {
        let template = template(&answer("x")).unwrap();
        let page = chat().page_url(&template).unwrap();
        let known = ("parameters.teams.chat".into(), "19:a b@thread.v2".into());
        assert_eq!(pairs(&page), [("templateId".into(), "x".into()), known]);
        let channel = WorkflowPlace::Channel {
            channel_id: "19:c@thread.tacv2".into(),
            group_id: Some("group".into()),
        };
        let names: Vec<String> = pairs(&channel.page_url(&template).unwrap())
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(
            names,
            [
                "templateId",
                "parameters.teams.group",
                "parameters.teams.channel"
            ]
        );
        let web = workflow_web_link(&page);
        assert!(web.starts_with("https://teams.microsoft.com/l/task/c3a1996d-"));
        assert_eq!(pairs(&web), [("url".to_owned(), page)]);
    }

    #[test]
    fn only_templates_for_the_place_are_asked_for() {
        let asked = pairs(&templates_url(&chat()));
        assert!(asked[0].1.contains("'microsoftteams_chat'"));
        assert!(asked.contains(&("$orderby".into(), "publishedTime".into())));
    }
}
