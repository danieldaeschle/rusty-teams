//! Nested App Auth: the page signs in to its own services with the login of Teams.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{HostContext, MICROSOFT_TABS, Request, is_whiteboard};

pub(super) const CALL: &str = "nestedAppAuth.execute";
const REQUEST_TYPE: &str = "NestedAppAuthRequest";
const RESPONSE_TYPE: &str = "NestedAppAuthResponse";
const ENVIRONMENT: &str = "login.microsoftonline.com";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Asked {
    message_type: String,
    method: String,
    request_id: String,
    token_params: Option<TokenParams>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenParams {
    client_id: String,
    scope: String,
    claims: Option<String>,
}

/// The pages that sign in with the older way work with it, so they keep it.
pub(super) fn is_offered(context: &HostContext) -> bool {
    let signs_in_otherwise = MICROSOFT_TABS
        .iter()
        .any(|(app_id, _)| context.app_id.eq_ignore_ascii_case(app_id));
    context.tab.is_some() && !signs_in_otherwise && !is_whiteboard(context)
}

pub(super) fn respond(request: &Request, context: &HostContext) -> Value {
    let asked = request
        .data
        .as_deref()
        .and_then(|data| serde_json::from_str::<Asked>(data).ok())
        .filter(|asked| asked.message_type == REQUEST_TYPE);
    let Some(asked) = asked else {
        return refuse(request, "N/A");
    };
    let account = json!({
        "homeAccountId": format!("{}.{}", context.user_id, context.tenant_id),
        "tenantId": context.tenant_id,
        "environment": ENVIRONMENT,
    });
    match (asked.method.as_str(), asked.token_params) {
        ("GetInitContext", _) => reply(
            request,
            json!({
                "messageType": RESPONSE_TYPE,
                "requestId": asked.request_id,
                "success": true,
                "initContext": {
                    "sdkName": "Teams Auth SDK",
                    "sdkVersion": "V1",
                    "accountContext": account,
                },
            }),
        ),
        (method @ ("GetToken" | "GetTokenPopup"), Some(wanted))
            if is_app_id(&wanted.client_id) && !wanted.scope.trim().is_empty() =>
        {
            json!({
                "kind": "nestedToken",
                "id": request.id,
                "uuidAsString": request.uuid,
                "requestId": asked.request_id,
                "clientId": wanted.client_id,
                "scope": wanted.scope,
                "claims": wanted.claims,
                "interactive": method == "GetTokenPopup",
                "account": account,
            })
        }
        _ => refuse(request, &asked.request_id),
    }
}

fn is_app_id(text: &str) -> bool {
    text.len() == 36 && text.bytes().all(|it| it.is_ascii_hexdigit() || it == b'-')
}

fn refuse(request: &Request, request_id: &str) -> Value {
    reply(
        request,
        json!({
            "messageType": RESPONSE_TYPE,
            "requestId": request_id,
            "success": false,
            "error": {
                "status": "API_CONTRACT_VIOLATION",
                "isExpected": true,
                "description": "Not a valid request.",
            },
        }),
    )
}

fn reply(request: &Request, answer: Value) -> Value {
    request.reply(vec![Value::Null, json!(answer.to_string())])
}

#[cfg(test)]
mod tests {
    use super::super::{Effect, WHITEBOARD_APP_ID, handle, runtime_config};
    use super::*;

    const CLIENT: &str = "11111111-2222-3333-4444-555555555555";

    fn app_page() -> HostContext {
        HostContext {
            user_id: "user-1".into(),
            user_display_name: "Ada".into(),
            tenant_id: "tenant-1".into(),
            conversation_id: String::new(),
            app_id: "app-1".into(),
            session_id: "session-1".into(),
            dark: true,
            web_application_resource: None,
            page_host: Some("app.example".into()),
            tab: Some("home".into()),
            sub_entity_id: None,
            in_meeting: false,
            on_stage: false,
            meeting: Default::default(),
            live_share: false,
            may_go_on_stage: false,
            sets_up_tab: false,
        }
    }

    fn execute(data: Value) -> String {
        json!({"kind": "sdk", "message": {
            "id": 7, "uuidAsString": "uuid-7", "func": CALL, "args": [], "data": data.to_string(),
        }})
        .to_string()
    }

    fn asked(method: &str, client_id: &str) -> Value {
        json!({
            "messageType": REQUEST_TYPE, "method": method, "requestId": "request-1",
            "tokenParams": {"clientId": client_id, "scope": "https://service.example/.default"},
        })
    }

    fn answer_to(data: Value, context: &HostContext) -> Value {
        let handled = handle(&execute(data), context);
        let args = &handled.directives[0]["message"]["args"];
        assert!(args[0].is_null());
        serde_json::from_str(args[1].as_str().unwrap()).unwrap()
    }

    #[test]
    fn a_page_learns_which_account_is_signed_in() {
        let data = json!({
            "messageType": REQUEST_TYPE, "method": "GetInitContext", "requestId": "request-1",
        });
        let answer = answer_to(data, &app_page());
        assert_eq!(answer["requestId"], "request-1");
        assert_eq!(answer["success"], true);
        let account = &answer["initContext"]["accountContext"];
        assert_eq!(account["homeAccountId"], "user-1.tenant-1");
        assert_eq!(account["tenantId"], "tenant-1");
    }

    #[test]
    fn a_page_signs_in_as_its_own_app() {
        for (method, interactive) in [("GetToken", false), ("GetTokenPopup", true)] {
            let handled = handle(&execute(asked(method, CLIENT)), &app_page());
            let directive = &handled.directives[0];
            assert_eq!(directive["kind"], "nestedToken");
            assert_eq!(directive["clientId"], CLIENT);
            assert_eq!(directive["scope"], "https://service.example/.default");
            assert_eq!(directive["interactive"], interactive);
        }
    }

    #[test]
    fn a_request_without_a_real_app_is_refused() {
        for data in [
            asked("GetToken", "teams"),
            asked("Other", CLIENT),
            json!({"messageType": REQUEST_TYPE, "method": "GetToken", "requestId": "request-1"}),
            json!("nothing"),
        ] {
            let answer = answer_to(data, &app_page());
            assert_eq!(answer["success"], false);
            assert_eq!(answer["error"]["status"], "API_CONTRACT_VIOLATION");
        }
    }

    #[test]
    fn dialogs_and_the_whiteboard_are_not_offered_it() {
        let dialog = HostContext {
            tab: None,
            ..app_page()
        };
        let board = HostContext {
            app_id: WHITEBOARD_APP_ID.into(),
            page_host: Some("app.whiteboard.microsoft.com".into()),
            ..app_page()
        };
        let storyline = HostContext {
            app_id: MICROSOFT_TABS[0].0.into(),
            ..app_page()
        };
        for context in [dialog, board, storyline] {
            assert!(runtime_config(&context)["supports"]["nestedAppAuth"].is_null());
            let handled = handle(&execute(asked("GetToken", CLIENT)), &context);
            assert_eq!(handled.directives[0]["kind"], "post");
        }
        assert_eq!(runtime_config(&app_page())["isNAAChannelRecommended"], true);
    }

    #[test]
    fn a_page_that_needs_a_question_of_microsoft_has_failed() {
        let handled = handle(r#"{"kind":"signInNeeded"}"#, &app_page());
        assert_eq!(handled.effect, Some(Effect::Failed));
    }
}
