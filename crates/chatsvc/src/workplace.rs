//! Teams' workplace check-in: the work location from the organization's Wi-Fi.

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use session::{IC3, Method, Request, Scope, Session};

use crate::cards::{CardTransport, SessionCardTransport};
use crate::error::{Error, Result};
use crate::presence::{endpoint_headers, error_status};

const SCOPE: &str = "Teams.AccessAsUser.All";

/// `teamsWorkLocationDetectionPolicy` of the organization. Without one it is off, as in Teams.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkplacePolicy {
    pub allowed: bool,
    /// For a user who has not chosen.
    pub on_by_default: bool,
}

pub(crate) fn parse_policy(body: &Value) -> WorkplacePolicy {
    let field =
        |name: &str| body.pointer(&format!("/teamsWorkLocationDetectionPolicy/value/{name}"));
    WorkplacePolicy {
        allowed: field("enableWorkLocationDetection")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        on_by_default: field("userSettingsDefault").and_then(Value::as_str) == Some("Enabled"),
    }
}

pub(crate) fn policy_body() -> Value {
    json!({"teamsWorkLocationDetectionPolicy": true})
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetwork {
    pub name: String,
    /// The address of the access point, with colons.
    pub access_point: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckIn {
    Building(String),
    /// At work, in no building the organization has listed.
    Office,
    Unknown,
}

pub struct WorkplaceService<T: CardTransport = SessionCardTransport> {
    transport: T,
    base: String,
}

impl WorkplaceService<SessionCardTransport> {
    pub fn new(session: &Session, base: String) -> Self {
        Self::with_transport(SessionCardTransport::new(session), base)
    }
}

impl<T: CardTransport> WorkplaceService<T> {
    pub fn with_transport(transport: T, base: String) -> Self {
        WorkplaceService { transport, base }
    }

    /// The names of the organization's networks.
    pub async fn networks(&self, endpoint_id: &str) -> Result<Vec<String>> {
        let request = Request::get(format!("{}/v1/me/ssid-allowlist", self.base));
        let (_, body) = self.send(request, endpoint_id).await?;
        let names = body.get("SSIDList").and_then(Value::as_array);
        Ok(names
            .into_iter()
            .flatten()
            .filter_map(|name| Some(name.as_str()?.to_owned()))
            .collect())
    }

    pub async fn check_in(
        &self,
        endpoint_id: &str,
        network: &WifiNetwork,
        at: DateTime<Utc>,
    ) -> Result<CheckIn> {
        let url = format!(
            "{}/v1/me/endpoints/{endpoint_id}/location/network",
            self.base
        );
        let body = json!({
            "bssid": network.access_point,
            "ssid": network.name,
            "eventTime": at.to_rfc3339_opts(SecondsFormat::Millis, true),
            "shouldUpdate": true,
            "canShareLocationDetails": true,
        });
        let request = Request::with_body(Method::Put, url, body);
        match self.send(request, endpoint_id).await {
            Ok((207, _)) => Ok(CheckIn::Office),
            Ok((_, body)) => Ok(CheckIn::Building(
                body.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            )),
            Err(error) if error_status(&error) == Some(404) => Ok(CheckIn::Unknown),
            Err(error) => Err(error),
        }
    }

    pub async fn check_out(&self, endpoint_id: &str) -> Result<()> {
        let url = format!(
            "{}/v1/me/endpoints/{endpoint_id}/location/wifiNetwork",
            self.base
        );
        let request = Request {
            method: Method::Delete,
            ..Request::get(url)
        };
        self.send(request, endpoint_id).await.map(drop)
    }

    async fn send(&self, mut request: Request, endpoint_id: &str) -> Result<(u16, Value)> {
        let url = request.url.clone();
        request.headers = endpoint_headers(endpoint_id);
        let answer = self.transport.send(request, Scope::new(IC3, SCOPE)).await?;
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                &url,
                answer.body,
            )));
        }
        Ok((answer.status, answer.body))
    }
}
