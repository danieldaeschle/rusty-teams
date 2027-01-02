use serde_json::{Value, json};
use session::{Method, Request, Session};

use crate::cards::{CardTransport, ChatApp, DEFAULT_MT_REGION, SessionCardTransport, spaces_scope};
use crate::error::{Error, Result};

pub const ACTIVITY_APP_ID: &str = "14d6962d-6eeb-4f48-8890-de55454bb136";
pub const CHAT_APP_ID: &str = "86fcd49b-61a2-4701-b771-54728cd291fb";
pub const CHAT_COMBINED_APP_ID: &str = "3b64df9d-7e97-4d9c-ac5c-2e0a5d8e6f40";
pub const TEAMS_APP_ID: &str = "2a84919f-59d8-4441-a975-2a8c2643b741";
pub const CALENDAR_APP_ID: &str = "ef56c0de-36fc-4ef8-b417-3d82ba9d073c";
pub const CALLS_APP_ID: &str = "20c3440d-c67e-4420-9f80-0e50c39693df";
pub const FILES_APP_ID: &str = "5af6a76b-40fc-4ba1-af29-8f49b08e44fd";

#[derive(Debug, Clone, PartialEq)]
pub struct PinnedApp {
    pub app_id: String,
    pub order: f64,
}

/// An app of the user that has a page or a chat of its own, outside chats and channels.
#[derive(Debug, Clone, PartialEq)]
pub struct PersonalApp {
    pub app: ChatApp,
    /// The bar shows the outline, which takes the colour of the text.
    pub outline_url: Option<String>,
    /// Its place in the bar. `None` for an app that is only under "More apps".
    pub pinned_at: Option<f64>,
}

pub struct AppBarClient<T: CardTransport = SessionCardTransport> {
    pub(crate) transport: T,
    pub(crate) mt_base: String,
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

    pub fn save_pinned_apps_url(&self) -> String {
        format!("{}/users/apps/pinned", self.mt_base)
    }

    pub async fn pinned_apps(&self) -> Result<Vec<PinnedApp>> {
        let body = self.fetch_entitlements().await?;
        parse_pinned_apps(&body)
    }

    /// Strict read for saving: fails if any pinned entry lacks an id or order or is uninstalled,
    /// because writing a partial list to `users/apps/pinned` would drop the skipped entries.
    pub async fn pinned_apps_strict(&self) -> Result<Vec<PinnedApp>> {
        let body = self.fetch_entitlements().await?;
        parse_pinned_apps_strict(&body)
    }

    /// The apps that stand beside Chat, Teams and the other parts of Teams itself, and everything
    /// that is pinned, those parts too.
    pub async fn personal_apps(&self) -> Result<(Vec<PersonalApp>, Vec<PinnedApp>)> {
        let body = self.fetch_entitlements().await?;
        Ok((parse_personal_apps(&body)?, parse_pinned_apps(&body)?))
    }

    /// Whether the admin lets people pin apps.
    pub async fn can_pin_apps(&self) -> Result<bool> {
        let request = Request::get(format!("{}/me/settings/appPolicy", self.mt_base));
        let answer = self.transport.send(request, spaces_scope()).await?;
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                "appPolicy",
                answer.body,
            )));
        }
        let policy = answer.body.get("value").unwrap_or(&answer.body);
        Ok(policy["isUserPinningAllowed"].as_bool().unwrap_or(false))
    }

    async fn fetch_entitlements(&self) -> Result<Value> {
        let request = Request::with_body(Method::Post, self.pinned_apps_url(), json!([]));
        let answer = self.transport.send(request, spaces_scope()).await?;
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                "aggregatedEntitlements",
                answer.body,
            )));
        }
        Ok(answer.body)
    }

    pub async fn save_pinned_apps(&self, apps: &[PinnedApp]) -> Result<()> {
        let payload: Vec<Value> = apps
            .iter()
            .enumerate()
            .map(|(index, app)| {
                json!({
                    "appId": app.app_id,
                    "appBarOrder": index + 1,
                })
            })
            .collect();
        let request = Request::with_body(
            Method::Post,
            self.save_pinned_apps_url(),
            json!({ "appBarPinnedApps": payload }),
        );
        let answer = self.transport.send(request, spaces_scope()).await?;
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                "pinned",
                answer.body,
            )));
        }
        Ok(())
    }
}

fn entitlement_entries(body: &Value) -> Result<Vec<&Value>> {
    if let Some(by_user) = body
        .pointer("/value/userEntitlements")
        .and_then(Value::as_object)
    {
        Ok(by_user
            .values()
            .filter_map(Value::as_array)
            .flatten()
            .collect())
    } else if let Some(list) = body.get("value").and_then(Value::as_array) {
        Ok(list.iter().collect())
    } else if let Some(list) = body.as_array() {
        Ok(list.iter().collect())
    } else {
        Err(Error::UnexpectedAnswer("no user entitlements".into()))
    }
}

const INSTALLED_STATES: [&str; 5] = [
    "Installed",
    "InstalledAndFavorited",
    "InstalledAndPermanent",
    "AdminPreInstalled",
    "RequireConsent",
];

/// Pinned apps first, in their order. The rest by name.
pub fn parse_personal_apps(body: &Value) -> Result<Vec<PersonalApp>> {
    let definitions = body
        .pointer("/value/definitions")
        .and_then(Value::as_object)
        .ok_or_else(|| Error::UnexpectedAnswer("no app definitions".into()))?;
    let by_id = |id: &str| {
        let mut all = definitions.values();
        all.find(|definition| {
            let known = definition["id"].as_str();
            known.is_some_and(|known| known.eq_ignore_ascii_case(id))
        })
    };
    let mut apps: Vec<PersonalApp> = Vec::new();
    for entry in entitlement_entries(body)? {
        let Some(id) = non_empty_str(entry, "id").or_else(|| non_empty_str(entry, "appId")) else {
            continue;
        };
        let Some(definition) = by_id(id).filter(|it| it["isCoreApp"] != true) else {
            continue;
        };
        let pinned_at = parse_pinned_entry(entry).map(|pinned| pinned.order);
        let installed = entry["state"]
            .as_str()
            .is_some_and(|state| INSTALLED_STATES.contains(&state));
        if pinned_at.is_none() && !(installed && is_personal(definition)) {
            continue;
        }
        let Some(app) = crate::cards::parse_app(definition) else {
            continue;
        };
        if apps.iter().any(|known| known.app.app_id == app.app_id) {
            continue;
        }
        apps.push(PersonalApp {
            app,
            outline_url: non_empty_str(definition, "smallImageUrl").map(str::to_owned),
            pinned_at,
        });
    }
    apps.sort_by(|left, right| {
        let place = |app: &PersonalApp| app.pinned_at.unwrap_or(f64::INFINITY);
        let names = || (left.app.name.to_lowercase()).cmp(&right.app.name.to_lowercase());
        place(left).total_cmp(&place(right)).then_with(names)
    });
    Ok(apps)
}

/// Teams looks at the first bot and the first page only.
fn is_personal(definition: &Value) -> bool {
    ["bots", "staticTabs"].iter().any(|part| {
        let scopes = definition[part][0]["scopes"].as_array();
        let mut scopes = scopes.into_iter().flatten().filter_map(Value::as_str);
        scopes.any(|scope| scope.eq_ignore_ascii_case("personal"))
    })
}

pub fn parse_pinned_apps(body: &Value) -> Result<Vec<PinnedApp>> {
    let entries = entitlement_entries(body)?;
    let mut pinned: Vec<PinnedApp> = entries.into_iter().filter_map(parse_pinned_entry).collect();
    pinned.sort_by(|left, right| left.order.total_cmp(&right.order));
    Ok(pinned)
}

pub fn parse_pinned_apps_strict(body: &Value) -> Result<Vec<PinnedApp>> {
    let entries = entitlement_entries(body)?;
    let mut pinned = Vec::new();
    for entry in entries {
        if entry.get("isAppBarPinned").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let parsed = parse_pinned_entry(entry).ok_or_else(|| {
            Error::UnexpectedAnswer("pinned app entry is incomplete for saving".into())
        })?;
        pinned.push(parsed);
    }
    pinned.sort_by(|left, right| left.order.total_cmp(&right.order));
    Ok(pinned)
}

fn non_empty_str<'a>(entry: &'a Value, key: &str) -> Option<&'a str> {
    entry
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

fn parse_pinned_entry(entry: &Value) -> Option<PinnedApp> {
    if entry.get("isAppBarPinned").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    if entry.get("state").and_then(Value::as_str) == Some("Uninstalled") {
        return None;
    }
    let app_id = non_empty_str(entry, "id").or_else(|| non_empty_str(entry, "appId"))?;
    let order = entry
        .get("appBarOrder")
        .and_then(Value::as_f64)
        .filter(|order| order.is_finite())?;
    Some(PinnedApp {
        app_id: app_id.to_owned(),
        order,
    })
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
    fn personal_apps_are_the_pinned_ones_and_the_installed_ones_with_a_personal_part() {
        let app = |id: &str, name: &str, part: &str, scope: &str| {
            json!({"id": id, "name": name, "smallImageUrl": "https://example.com/o.png",
                part: [{"id": "bot", "entityId": "home", "contentUrl": "https://example.com",
                    "scopes": [scope]}]})
        };
        let mut core = app(CHAT_APP_ID, "Chat", "staticTabs", "Personal");
        core["isCoreApp"] = json!(true);
        let body = json!({"value": {
            "definitions": {
                "a": app("tasks", "tasks", "staticTabs", "Personal"),
                "b": app("polls", "Polls", "bots", "personal"),
                "c": app("team-only", "Team only", "staticTabs", "Team"),
                "d": app("gone", "Gone", "staticTabs", "Personal"),
                "e": app("wiki", "Wiki", "staticTabs", "Team"),
                "f": core
            },
            "userEntitlements": {"user-1": [
                {"id": "tasks", "state": "Installed"},
                {"id": "POLLS", "state": "AdminPreInstalled"},
                {"id": "team-only", "state": "Installed"},
                {"id": "gone", "state": "Uninstalled"},
                {"id": "wiki", "state": "Installed", "isAppBarPinned": true, "appBarOrder": 6},
                {"id": CHAT_APP_ID, "state": "Installed", "isAppBarPinned": true, "appBarOrder": 1}
            ]}
        }});
        let apps = parse_personal_apps(&body).unwrap();
        let found: Vec<_> = (apps.iter())
            .map(|it| (it.app.name.as_str(), it.pinned_at))
            .collect();
        assert_eq!(
            found,
            [("Wiki", Some(6.0)), ("Polls", None), ("tasks", None)]
        );
        assert!(apps[0].outline_url.is_some());
    }

    #[tokio::test]
    async fn the_policy_of_the_admin_says_whether_apps_can_be_pinned() {
        for (body, allowed) in [
            (json!({"value": {"isUserPinningAllowed": true}}), true),
            (json!({"isUserPinningAllowed": true}), true),
            (json!({}), false),
        ] {
            let transport = FakeTransport {
                responses: Mutex::new(vec![(200, body)]),
                sent: Mutex::new(Vec::new()),
            };
            let client = AppBarClient::with_transport(transport, "emea");
            assert_eq!(client.can_pin_apps().await.unwrap(), allowed);
            assert_eq!(
                client.transport.sent.lock().unwrap()[0].0.url,
                "https://teams.cloud.microsoft/api/mt/emea/beta/me/settings/appPolicy"
            );
        }
    }

    #[test]
    fn strict_parse_fails_when_pinned_app_lacks_order() {
        let body = json!({
            "value": [
                {"id": ACTIVITY_APP_ID, "isAppBarPinned": true, "appBarOrder": 1},
                {"id": FILES_APP_ID, "isAppBarPinned": true}
            ]
        });
        assert!(matches!(
            parse_pinned_apps_strict(&body),
            Err(Error::UnexpectedAnswer(_))
        ));
    }

    #[test]
    fn flat_entitlements_list_handles_empty_id_fallback_and_float_orders() {
        let body = json!({
            "value": [
                {"id": "", "appId": CHAT_COMBINED_APP_ID, "isAppBarPinned": true, "appBarOrder": 1.5},
                {"id": null, "appId": ACTIVITY_APP_ID, "isAppBarPinned": true, "appBarOrder": 1.0}
            ]
        });
        let pinned = parse_pinned_apps(&body).unwrap();
        let ids: Vec<_> = pinned.iter().map(|app| app.app_id.as_str()).collect();
        assert_eq!(ids, [ACTIVITY_APP_ID, CHAT_COMBINED_APP_ID]);
    }

    #[test]
    fn missing_entitlements_are_unexpected() {
        assert!(matches!(
            parse_pinned_apps(&json!({"value": {}})),
            Err(Error::UnexpectedAnswer(_))
        ));
    }

    #[tokio::test]
    async fn save_pinned_apps_posts_every_pinned_app_with_one_based_order() {
        let transport = FakeTransport {
            responses: Mutex::new(vec![(200, json!({}))]),
            sent: Mutex::new(Vec::new()),
        };
        let client = AppBarClient::with_transport(transport, "emea");
        let apps = vec![
            PinnedApp {
                app_id: CALLS_APP_ID.to_owned(),
                order: 5.0,
            },
            PinnedApp {
                app_id: FILES_APP_ID.to_owned(),
                order: 2.0,
            },
            PinnedApp {
                app_id: ACTIVITY_APP_ID.to_owned(),
                order: 1.0,
            },
        ];

        client.save_pinned_apps(&apps).await.unwrap();

        let sent = client.transport.sent.lock().unwrap();
        assert_eq!(sent[0].0.method, Method::Post);
        assert_eq!(
            sent[0].0.url,
            "https://teams.cloud.microsoft/api/mt/emea/beta/users/apps/pinned"
        );
        assert_eq!(
            sent[0].0.body,
            Some(json!({
                "appBarPinnedApps": [
                    {"appId": CALLS_APP_ID, "appBarOrder": 1},
                    {"appId": FILES_APP_ID, "appBarOrder": 2},
                    {"appId": ACTIVITY_APP_ID, "appBarOrder": 3}
                ]
            }))
        );
        assert_eq!(sent[0].1, spaces_scope());
    }
}
