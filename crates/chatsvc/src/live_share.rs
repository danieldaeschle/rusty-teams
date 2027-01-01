//! Live Share: through this service the pages of an app in a meeting find each other, so that a
//! video or a board stays the same for everybody.

use serde_json::{Value, json};
use session::{Method, Request, Scope};

use crate::cards::{CardTransport, SessionCardTransport};
use crate::error::{Error, Result};

const SERVICE: &str = "https://teams.microsoft.com/api/platform/livesync/v1";
const RESOURCE: &str = "https://tabs.teams.microsoft.com";
const SCOPE: &str = ".default";

/// The page that asks, and the meeting it stands in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSharePlace {
    pub app_id: String,
    pub origin: String,
    pub chat_id: String,
    pub join_url: Option<String>,
    pub own_mri: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveShareRequest {
    /// The servers that keep what the pages share.
    Servers,
    Container,
    KeepContainer(String),
    Token {
        container_id: Option<String>,
        user_name: String,
    },
    Time,
    /// Tells the service that this client belongs to the user.
    Register(String),
    /// Gives the id of the user that a client belongs to.
    UserOf(String),
}

impl LiveShareRequest {
    fn path(&self) -> &'static str {
        match self {
            LiveShareRequest::Servers => "fluid/tenantInfo/get",
            LiveShareRequest::Container => "fluid/container/get",
            LiveShareRequest::KeepContainer(_) => "fluid/container/set",
            LiveShareRequest::Token { .. } => "fluid/token/get",
            LiveShareRequest::Time => "getNTPTime",
            LiveShareRequest::Register(_) => "client/register",
            LiveShareRequest::UserOf(_) => "user/get",
        }
    }

    fn body(&self, place: &LiveSharePlace) -> Value {
        let (kind, context) = match &place.join_url {
            Some(join_url) => (
                "MeetingJoinUrl",
                json!({
                    "meetingJoinUrl": join_url,
                    "conversationId": place.chat_id,
                    "skypeMri": place.own_mri,
                }),
            ),
            None => ("GroupChatId", json!({"conversationId": place.chat_id})),
        };
        let mut body = json!({
            "appId": place.app_id,
            "originUri": place.origin,
            "teamsContextType": kind,
            "teamsContext": context,
        });
        match self {
            LiveShareRequest::Servers => body["expiresAt"] = json!(0),
            LiveShareRequest::KeepContainer(id) => body["containerId"] = json!(id),
            LiveShareRequest::Token {
                container_id,
                user_name,
            } => {
                if let Some(id) = container_id {
                    body["containerId"] = json!(id);
                }
                body["userId"] = json!(place.own_mri);
                body["userName"] = json!(user_name);
            }
            LiveShareRequest::Register(id) | LiveShareRequest::UserOf(id) => {
                body["clientId"] = json!(id);
            }
            LiveShareRequest::Container | LiveShareRequest::Time => {}
        }
        body
    }

    /// What the page gets of the answer.
    fn read(&self, answer: &Value) -> Result<Value> {
        let missing = || Error::UnexpectedAnswer(format!("Live Share: {}", self.path()));
        let parts = |from: &Value, names: &[&str]| -> Value {
            let known = names.iter().filter(|name| !from[**name].is_null());
            known
                .map(|name| ((*name).to_owned(), from[*name].clone()))
                .collect::<serde_json::Map<_, _>>()
                .into()
        };
        match self {
            LiveShareRequest::Servers => {
                let servers = answer.pointer("/broadcaster/frsTenantInfo");
                let servers = servers.filter(|it| it.is_object()).ok_or_else(missing)?;
                let names = [
                    "tenantId",
                    "ordererEndpoint",
                    "storageEndpoint",
                    "serviceEndpoint",
                ];
                Ok(parts(servers, &names))
            }
            LiveShareRequest::Container | LiveShareRequest::KeepContainer(_) => {
                let names = [
                    "containerState",
                    "containerId",
                    "shouldCreate",
                    "retryAfter",
                ];
                answer["containerState"].as_str().ok_or_else(missing)?;
                Ok(parts(answer, &names))
            }
            LiveShareRequest::Token { .. } => {
                let token = answer.as_str().or_else(|| answer["token"].as_str());
                Ok(json!(token.ok_or_else(missing)?))
            }
            LiveShareRequest::Time => {
                let utc = &answer["ntpTimeInUTC"];
                let utc = utc.as_f64().or_else(|| utc.as_str()?.parse().ok());
                Ok(json!({
                    "ntpTime": answer["ntpTime"],
                    "ntpTimeInUTC": utc.ok_or_else(missing)? as i64,
                }))
            }
            LiveShareRequest::Register(_) => Ok(Value::Null),
            LiveShareRequest::UserOf(_) => {
                Ok(json!(answer["userId"].as_str().ok_or_else(missing)?))
            }
        }
    }
}

pub struct LiveShare<T> {
    transport: T,
}

impl LiveShare<SessionCardTransport> {
    pub fn new(session: &session::Session) -> Self {
        LiveShare::with_transport(SessionCardTransport::new(session))
    }
}

impl<T: CardTransport> LiveShare<T> {
    pub fn with_transport(transport: T) -> Self {
        LiveShare { transport }
    }

    pub async fn ask(&self, place: &LiveSharePlace, asked: &LiveShareRequest) -> Result<Value> {
        let url = format!("{SERVICE}/{}", asked.path());
        let request = match asked {
            LiveShareRequest::Time => Request::get(url),
            _ => Request::with_body(Method::Post, url, asked.body(place)),
        };
        let scope = Scope::new(RESOURCE, SCOPE);
        let answer = self.transport.send(request, scope).await?;
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                asked.path(),
                answer.body,
            )));
        }
        asked.read(&answer.body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_gets_only_the_parts_that_teams_hands_on() {
        let servers = json!({"broadcaster": {"type": "FRS", "frsTenantInfo": {
            "tenantId": "t", "ordererEndpoint": "o", "storageEndpoint": "s",
            "serviceEndpoint": "e", "other": 1,
        }}});
        assert_eq!(
            LiveShareRequest::Servers.read(&servers).unwrap(),
            json!({"tenantId": "t", "ordererEndpoint": "o", "storageEndpoint": "s",
                "serviceEndpoint": "e"})
        );
        let container = json!({"containerState": "NotFound", "shouldCreate": true,
            "containerId": null, "retryAfter": 0});
        assert_eq!(
            LiveShareRequest::Container.read(&container).unwrap(),
            json!({"containerState": "NotFound", "shouldCreate": true, "retryAfter": 0})
        );
        let time = json!({"ntpTime": "2027-01-01T00:00:00Z", "ntpTimeInUTC": "1798761600000"});
        let time = LiveShareRequest::Time.read(&time).unwrap();
        assert_eq!(time["ntpTimeInUTC"], 1_798_761_600_000_i64);
    }

    #[test]
    fn an_answer_without_its_content_is_an_error() {
        let empty = json!({});
        for asked in [
            LiveShareRequest::Servers,
            LiveShareRequest::Container,
            LiveShareRequest::Time,
            LiveShareRequest::UserOf("c".into()),
        ] {
            assert!(asked.read(&empty).is_err(), "{asked:?}");
        }
    }
}
