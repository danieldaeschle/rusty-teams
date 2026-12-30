use serde_json::{Value, json};
use session::{Method, Request, Scope, Session};

use super::base;
use crate::error::Result;

pub const MAX_PRESENCE_IDS: usize = 650;
pub const MAX_SUBSCRIBE_IDS: usize = 200;
const PRESENCE_SERVICE_SCOPE: &str = "user_impersonation";
const ORGID_PREFIX: &str = "8:orgid:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserPresence {
    pub user_id: String,
    pub availability: String,
    pub activity: Option<String>,
    pub out_of_office: bool,
    pub last_active_at: Option<String>,
    pub device_type: Option<String>,
}

impl UserPresence {
    /// Returns `true` when the service reports `Offline` with `activity: "OffWork"`.
    pub fn is_off_work(&self) -> bool {
        self.availability == "Offline" && self.activity.as_deref() == Some(super::OFFLINE_ACTIVITY)
    }
}

pub(crate) fn non_empty_str(presence: &Value, key: &str) -> Option<String> {
    presence
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

pub struct PresenceLookup {
    session: Session,
}

impl PresenceLookup {
    pub fn new(session: &Session) -> Self {
        PresenceLookup {
            session: session.clone(),
        }
    }

    /// Graph `Presence.Read.All` is not in the web app tokens.
    pub async fn presences(&self, user_ids: &[String]) -> Result<Vec<UserPresence>> {
        let mut endpoint = base::resolve(&self.session).await;
        let mut presences = Vec::with_capacity(user_ids.len());
        for chunk in user_ids.chunks(MAX_PRESENCE_IDS) {
            let answer = match self.read(&endpoint, chunk).await {
                Err(error @ session::Error::Api { status: 401, .. }) => {
                    let Some(direct) = base::direct_after_refusal(&endpoint) else {
                        return Err(error.into());
                    };
                    let answer = self.read(&direct, chunk).await?;
                    base::keep_direct(&self.session, &endpoint, direct.clone()).await;
                    endpoint = direct;
                    answer
                }
                answer => answer?,
            };
            presences.extend(parse_service_presences(&answer.body));
        }
        Ok(presences)
    }

    async fn read(
        &self,
        endpoint: &base::PresenceEndpoint,
        chunk: &[String],
    ) -> std::result::Result<session::ApiResponse, session::Error> {
        let body: Vec<Value> = chunk
            .iter()
            .map(|user_id| json!({"mri": format!("{ORGID_PREFIX}{user_id}")}))
            .collect();
        let url = format!("{}/presence/getpresence/", endpoint.base);
        let request = Request {
            headers: client_headers(),
            ..Request::with_body(Method::Post, &url, Value::Array(body))
        };
        let scope = Scope::new(endpoint.resource.clone(), PRESENCE_SERVICE_SCOPE);
        self.session.send(request, &scope).await
    }

    pub async fn subscribe(
        &self,
        endpoint_id: &str,
        trouter_uri: &str,
        user_ids: &[String],
        purge: bool,
    ) -> Result<()> {
        let endpoint = base::resolve(&self.session).await;
        let scope = Scope::new(endpoint.resource, PRESENCE_SERVICE_SCOPE);
        let url = format!("{}/pubsub/subscriptions/{endpoint_id}", endpoint.base);
        for (index, chunk) in user_ids.chunks(MAX_SUBSCRIBE_IDS).enumerate() {
            let mris: Vec<String> = chunk
                .iter()
                .map(|user_id| format!("{ORGID_PREFIX}{user_id}"))
                .collect();
            let request = Request {
                method: Method::Post,
                headers: subscribe_headers(endpoint_id),
                body: Some(subscribe_body(trouter_uri, &mris, purge && index == 0)),
                ..Request::get(url.clone())
            };
            let answer = self.session.send(request, &scope).await?;
            if !(200..300).contains(&answer.status) {
                return Err(session::Error::api(answer.status, &url, answer.body).into());
            }
        }
        Ok(())
    }
}

fn client_headers() -> Vec<(String, String)> {
    super::service_headers(super::WEB_USER_AGENT)
}

// The service answers 400 naming each of the three x-ms-* client headers when one is missing.
pub(super) fn subscribe_headers(endpoint_id: &str) -> Vec<(String, String)> {
    let mut headers = client_headers();
    headers.push(("x-ms-endpoint-id".into(), endpoint_id.into()));
    headers.push(("x-ms-client-type".into(), "cdlworker".into()));
    headers
}

pub(super) fn subscribe_body(trouter_uri: &str, mris: &[String], purge: bool) -> Value {
    let additions: Vec<Value> = mris
        .iter()
        .map(|mri| json!({"mri": mri, "source": "ups"}))
        .collect();
    json!({
        "trouterUri": trouter_uri,
        "shouldPurgePreviousSubscriptions": purge,
        "subscriptionsToAdd": additions,
        "subscriptionsToRemove": [],
    })
}

fn parse_service_presences(body: &Value) -> Vec<UserPresence> {
    body.as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let mri = entry.get("mri")?.as_str()?;
            let presence = entry.get("presence")?;
            let activity = presence
                .get("activity")
                .and_then(Value::as_str)
                .map(str::to_owned);
            Some(UserPresence {
                user_id: mri.strip_prefix(ORGID_PREFIX).unwrap_or(mri).to_owned(),
                availability: presence.get("availability")?.as_str()?.to_owned(),
                out_of_office: presence
                    .pointer("/calendarData/isOutOfOffice")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || activity.as_deref() == Some(super::OUT_OF_OFFICE_ACTIVITY),
                activity,
                last_active_at: non_empty_str(presence, "lastActiveTime"),
                device_type: non_empty_str(presence, "deviceType"),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscribe_body_carries_mris_and_purge_flag() {
        let body = subscribe_body(
            "https://t/unifiedPresenceService",
            &["8:orgid:a".into()],
            true,
        );
        assert_eq!(
            body,
            json!({
                "trouterUri": "https://t/unifiedPresenceService",
                "shouldPurgePreviousSubscriptions": true,
                "subscriptionsToAdd": [{"mri": "8:orgid:a", "source": "ups"}],
                "subscriptionsToRemove": [],
            })
        );
    }

    #[test]
    fn subscribe_headers_use_a_fresh_correlation_id() {
        let correlation = |headers: &[(String, String)]| {
            headers
                .iter()
                .find(|(name, _)| name == "x-ms-correlation-id")
                .map(|(_, value)| value.clone())
        };
        let first = subscribe_headers("e");
        assert_ne!(correlation(&first), correlation(&subscribe_headers("e")));
        assert!(
            first
                .iter()
                .any(|(name, value)| name == "x-ms-endpoint-id" && value == "e")
        );
    }

    #[test]
    fn service_presences_strip_the_mri_prefix() {
        let parsed = parse_service_presences(&json!([
            {"mri": "8:orgid:a", "presence": {"availability": "Away", "activity": "Away"}},
            {"mri": "8:orgid:b"}
        ]));
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].user_id, "a");
    }

    #[test]
    fn out_of_office_from_the_calendar_keeps_the_activity() {
        let parsed = parse_service_presences(&json!([
            {"mri": "8:orgid:a", "presence": {"availability": "Offline", "activity": "OffWork", "calendarData": {"isOutOfOffice": true}}},
            {"mri": "8:orgid:b", "presence": {"availability": "Busy", "activity": "InACall", "calendarData": {"isOutOfOffice": true}}},
            {"mri": "8:orgid:c", "presence": {"availability": "Available", "activity": "Available", "calendarData": {"isOutOfOffice": false}}}
        ]));
        assert!(parsed[0].out_of_office);
        assert_eq!(parsed[0].activity.as_deref(), Some("OffWork"));
        assert!(parsed[1].out_of_office);
        assert_eq!(parsed[1].activity.as_deref(), Some("InACall"));
        assert!(!parsed[2].out_of_office);
        assert_eq!(parsed[2].activity.as_deref(), Some("Available"));
    }

    #[test]
    fn service_presences_parse_last_active_device_and_off_work() {
        let parsed = parse_service_presences(&json!([
            {
                "mri": "8:orgid:offwork",
                "presence": {
                    "availability": "Offline",
                    "activity": "OffWork",
                    "deviceType": "Mobile",
                    "lastActiveTime": "2026-12-21T10:00:00Z"
                }
            },
            {
                "mri": "8:orgid:plain",
                "presence": {
                    "availability": "Offline",
                    "activity": "Offline",
                    "lastActiveTime": "   "
                }
            }
        ]));
        assert_eq!(parsed.len(), 2);
        assert!(parsed[0].is_off_work());
        assert_eq!(parsed[0].device_type.as_deref(), Some("Mobile"));
        assert_eq!(
            parsed[0].last_active_at.as_deref(),
            Some("2026-12-21T10:00:00Z")
        );
        assert!(!parsed[1].is_off_work());
        assert_eq!(parsed[1].device_type, None);
        assert_eq!(parsed[1].last_active_at, None);
    }
}
