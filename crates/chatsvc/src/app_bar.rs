use serde_json::{Value, json};
use session::{Method, Request, Session};

use crate::cards::{CardTransport, DEFAULT_MT_REGION, SessionCardTransport, spaces_scope};
use crate::error::{Error, Result};

pub const ACTIVITY_APP_ID: &str = "14d6962d-6eeb-4f48-8890-de55454bb136";
pub const CHAT_APP_ID: &str = "86fcd49b-61a2-4701-b771-54728cd291fb";
pub const CHAT_COMBINED_APP_ID: &str = "3b64df9d-7e97-4d9c-ac5c-2e0a5d8e6f40";
pub const TEAMS_APP_ID: &str = "2a84919f-59d8-4441-a975-2a8c2643b741";
pub const CALENDAR_APP_ID: &str = "ef56c0de-36fc-4ef8-b417-3d82ba9d073c";
pub const CALLS_APP_ID: &str = "20c3440d-c67e-4420-9f80-0e50c39693df";
pub const FILES_APP_ID: &str = "5af6a76b-40fc-4ba1-af29-8f49b08e44fd";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedApp {
    pub app_id: String,
    pub order: i64,
}

pub struct AppBarClient<T: CardTransport = SessionCardTransport> {
    transport: T,
    mt_base: String,
}

impl AppBarClient<SessionCardTransport> {
    pub fn new(session: &Session) -> Self {
        Self::with_transport(SessionCardTransport::new(session), DEFAULT_MT_REGION)
    }
}

impl<T: CardTransport> AppBarClient<T> {
    pub fn with_transport(transport: T, mt_region: &str) -> Self {
        Self {
            transport,
            mt_base: format!("https://teams.cloud.microsoft/api/mt/{mt_region}/beta"),
        }
    }

    pub fn pinned_apps_url(&self) -> String {
        format!(
            "{}/users/apps/aggregatedEntitlements?appbarview=userpinned",
            self.mt_base
        )
    }

    pub async fn pinned_apps(&self) -> Result<Vec<PinnedApp>> {
        let request = Request::with_body(Method::Post, self.pinned_apps_url(), json!([]));
        let answer = self.transport.send(request, spaces_scope()).await?;
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                "aggregatedEntitlements",
                answer.body,
            )));
        }
        parse_pinned_apps(&answer.body)
    }
}

pub fn parse_pinned_apps(body: &Value) -> Result<Vec<PinnedApp>> {
    let entries: Vec<&Value> = if let Some(by_user) = body
        .pointer("/value/userEntitlements")
        .and_then(Value::as_object)
    {
        by_user
            .values()
            .filter_map(Value::as_array)
            .flatten()
            .collect()
    } else if let Some(list) = body.get("value").and_then(Value::as_array) {
        list.iter().collect()
    } else if let Some(list) = body.as_array() {
        list.iter().collect()
    } else {
        return Err(Error::UnexpectedAnswer("no user entitlements".into()));
    };

    let mut pinned: Vec<PinnedApp> = entries.into_iter().filter_map(parse_pinned_entry).collect();
    pinned.sort_by_key(|app| app.order);
    Ok(pinned)
}

fn parse_pinned_entry(entry: &Value) -> Option<PinnedApp> {
    if entry.get("isAppBarPinned").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    if entry.get("state").and_then(Value::as_str) == Some("Uninstalled") {
        return None;
    }
    let app_id = entry
        .get("id")
        .or_else(|| entry.get("appId"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())?;
    let order = entry.get("appBarOrder").and_then(Value::as_i64)?;
    Some(PinnedApp {
        app_id: app_id.to_owned(),
        order,
    })
}

pub fn rail_key_for_app_id(app_id: &str) -> Option<&'static str> {
    if app_id.eq_ignore_ascii_case(ACTIVITY_APP_ID) {
        Some("activity")
    } else if app_id.eq_ignore_ascii_case(CHAT_APP_ID)
        || app_id.eq_ignore_ascii_case(CHAT_COMBINED_APP_ID)
    {
        Some("chat")
    } else if app_id.eq_ignore_ascii_case(TEAMS_APP_ID) {
        Some("teams")
    } else if app_id.eq_ignore_ascii_case(CALENDAR_APP_ID) {
        Some("calendar")
    } else if app_id.eq_ignore_ascii_case(CALLS_APP_ID) {
        Some("calls")
    } else {
        None
    }
}

pub fn rail_keys_from_pinned(pinned: &[PinnedApp]) -> Vec<&'static str> {
    let mut keys = Vec::new();
    for app in pinned {
        if let Some(key) = rail_key_for_app_id(&app.app_id)
            && !keys.contains(&key)
        {
            keys.push(key);
        }
    }
    keys
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use session::{ApiResponse, Scope};

    use super::*;

    struct FakeTransport {
        responses: Mutex<Vec<(u16, Value)>>,
        sent: Mutex<Vec<(Request, Scope)>>,
    }

    impl CardTransport for FakeTransport {
        async fn send(&self, request: Request, scope: Scope) -> Result<ApiResponse> {
            self.sent.lock().unwrap().push((request, scope));
            let (status, body) = self.responses.lock().unwrap().remove(0);
            Ok(ApiResponse {
                status,
                body,
                retry_after: None,
            })
        }
    }

    #[tokio::test]
    async fn pinned_apps_reads_user_entitlements_sorted_by_app_bar_order() {
        let transport = FakeTransport {
            responses: Mutex::new(vec![(
                200,
                json!({
                    "value": {
                        "definitions": {},
                        "userEntitlements": {
                            "user-1": [
                                {"id": CALLS_APP_ID, "state": "InstalledAndPermanent", "isAppBarPinned": true, "appBarOrder": 5},
                                {"id": ACTIVITY_APP_ID, "state": "InstalledAndPermanent", "isAppBarPinned": true, "appBarOrder": 1},
                                {"id": FILES_APP_ID, "state": "InstalledAndPermanent", "isAppBarPinned": true, "appBarOrder": 2},
                                {"id": TEAMS_APP_ID, "state": "InstalledAndPermanent", "isAppBarPinned": true, "appBarOrder": 2},
                                {"id": CALENDAR_APP_ID, "state": "InstalledAndPermanent", "isAppBarPinned": false, "appBarOrder": 3},
                                {"id": CHAT_APP_ID, "state": "Uninstalled", "isAppBarPinned": true, "appBarOrder": 4}
                            ]
                        }
                    }
                }),
            )]),
            sent: Mutex::new(Vec::new()),
        };
        let client = AppBarClient::with_transport(transport, "emea");
        let pinned = client.pinned_apps().await.unwrap();
        let ids: Vec<_> = pinned.iter().map(|app| app.app_id.as_str()).collect();
        assert_eq!(
            ids,
            [ACTIVITY_APP_ID, FILES_APP_ID, TEAMS_APP_ID, CALLS_APP_ID]
        );
        assert_eq!(
            rail_keys_from_pinned(&pinned),
            ["activity", "teams", "calls"]
        );

        let sent = client.transport.sent.lock().unwrap();
        assert_eq!(sent[0].0.method, Method::Post);
        assert_eq!(
            sent[0].0.url,
            "https://teams.cloud.microsoft/api/mt/emea/beta/users/apps/aggregatedEntitlements?appbarview=userpinned"
        );
        assert_eq!(sent[0].0.body, Some(json!([])));
        assert_eq!(sent[0].1, spaces_scope());
    }

    #[test]
    fn flat_entitlements_list_also_parses_and_deduplicates_chat_variants() {
        let body = json!({
            "value": [
                {"appId": CHAT_COMBINED_APP_ID, "isAppBarPinned": true, "appBarOrder": 1},
                {"id": CHAT_APP_ID, "isAppBarPinned": true, "appBarOrder": 2},
                {"id": ACTIVITY_APP_ID, "isAppBarPinned": true, "appBarOrder": 3}
            ]
        });
        let pinned = parse_pinned_apps(&body).unwrap();
        assert_eq!(rail_keys_from_pinned(&pinned), ["chat", "activity"]);
    }

    #[test]
    fn missing_entitlements_are_unexpected() {
        assert!(matches!(
            parse_pinned_apps(&json!({"value": {}})),
            Err(Error::UnexpectedAnswer(_))
        ));
    }
}
