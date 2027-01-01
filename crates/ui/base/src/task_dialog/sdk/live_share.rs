//! What the page of an app in a meeting asks to stay in step with the same page of the others.

use serde_json::{Value, json};

use super::{Effect, Handled, HostContext, PERMISSION_DENIED, Request, answer};

pub(super) const CALLS: &str = "interactive.";
const NOT_ALLOWED: &str = "Live Share RSC permission needed";
/// `ErrorCode.INTERNAL_ERROR` of the Teams SDK.
const INTERNAL_ERROR: u32 = 500;
const INTERNAL: &str = "Internal error encountered while performing the required operation";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveShareWish {
    Servers,
    Container,
    KeepContainer(String),
    Token {
        container_id: Option<String>,
    },
    Time,
    /// This client belongs to the user. The answer names the user's roles.
    Register(String),
    RolesOf(String),
    PersonOf(String),
}

/// A call that is answered once the service of Live Share has answered.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveShareCall {
    pub wish: LiveShareWish,
    pub origin: String,
    request: Request,
}

impl LiveShareCall {
    pub fn answer(&self, result: Value) -> Value {
        self.request.reply(vec![Value::Null, result])
    }

    /// `code` is one of the numbers that Teams puts into the message.
    pub fn refuse(&self, code: &str) -> Value {
        let message = format!("{INTERNAL}, Error code: {code}");
        self.request.reply(vec![
            json!({"errorCode": INTERNAL_ERROR, "message": message}),
            Value::Null,
        ])
    }
}

fn wish(request: &Request) -> Option<LiveShareWish> {
    // Older pages pass the id itself.
    let id = |key: &str| {
        let argument = request.args.first()?;
        let id = argument.as_str().or_else(|| argument[key].as_str())?;
        (!id.is_empty()).then(|| id.to_owned())
    };
    Some(match request.func.strip_prefix(CALLS)? {
        "getFluidTenantInfo" => LiveShareWish::Servers,
        "getFluidContainerId" => LiveShareWish::Container,
        "setFluidContainerId" => LiveShareWish::KeepContainer(id("containerId")?),
        "getFluidToken" => LiveShareWish::Token {
            container_id: id("containerId"),
        },
        "getNtpTime" => LiveShareWish::Time,
        "registerClientId" => LiveShareWish::Register(id("clientId")?),
        "getClientRoles" => LiveShareWish::RolesOf(id("clientId")?),
        "getClientInfo" => LiveShareWish::PersonOf(id("clientId")?),
        _ => return None,
    })
}

/// `None` for a call that Teams does not know either.
pub(super) fn respond(request: &Request, context: &HostContext) -> Option<Handled> {
    let wish = wish(request)?;
    if !context.live_share {
        return Some(answer(request.reply(vec![
            json!({"errorCode": PERMISSION_DENIED, "message": NOT_ALLOWED}),
            Value::Null,
        ])));
    }
    let named = request.args.first().and_then(|it| it["origin"].as_str());
    let own = || Some(format!("https://{}", context.page_host.as_ref()?));
    let origin = named.map(str::to_owned).or_else(own)?;
    Some(Handled {
        directives: Vec::new(),
        effect: Some(Effect::LiveShare(LiveShareCall {
            wish,
            origin,
            request: request.clone(),
        })),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::super::{Effect, Handled, HostContext, handle, runtime_config};
    use super::{LiveShareCall, LiveShareWish};

    fn beside_a_meeting(live_share: bool) -> HostContext {
        HostContext {
            app_id: "app-1".into(),
            page_host: Some("video.example".into()),
            tab: Some("video".into()),
            in_meeting: true,
            live_share,
            ..super::super::tests::context()
        }
    }

    fn ask(func: &str, args: Value, context: &HostContext) -> Handled {
        let message = json!({"id": 3, "uuidAsString": "uuid-3", "func": func, "args": args});
        handle(
            &json!({"kind": "sdk", "message": message}).to_string(),
            context,
        )
    }

    fn call(func: &str, args: Value) -> LiveShareCall {
        let handled = ask(func, args, &beside_a_meeting(true));
        assert!(handled.directives.is_empty());
        match handled.effect {
            Some(Effect::LiveShare(call)) => call,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_calls_of_a_page_reach_the_service_with_the_address_of_the_page() {
        let servers = call("interactive.getFluidTenantInfo", json!([]));
        assert_eq!(servers.wish, LiveShareWish::Servers);
        assert_eq!(servers.origin, "https://video.example");
        let token = call(
            "interactive.getFluidToken",
            json!([{"containerId": "c", "origin": "https://other.example"}]),
        );
        let container_id = Some("c".to_owned());
        assert_eq!(token.wish, LiveShareWish::Token { container_id });
        assert_eq!(token.origin, "https://other.example");
        let person = call("interactive.getClientInfo", json!(["client"]));
        assert_eq!(person.wish, LiveShareWish::PersonOf("client".into()));
    }

    #[test]
    fn answers_go_back_to_the_call_they_belong_to() {
        let time = call("interactive.getNtpTime", json!([]));
        let message = time.answer(json!({"ntpTime": "now"}))["message"].clone();
        assert_eq!(message["id"], 3);
        assert_eq!(message["uuidAsString"], "uuid-3");
        assert_eq!(message["args"], json!([null, {"ntpTime": "now"}]));
        let refused = time.refuse("30103")["message"]["args"].clone();
        assert_eq!(refused[0]["errorCode"], 500);
        assert!(
            refused[0]["message"]
                .as_str()
                .unwrap()
                .ends_with("Error code: 30103")
        );
        assert_eq!(refused[1], Value::Null);
    }

    #[test]
    fn an_app_without_the_permission_is_refused() {
        let handled = ask(
            "interactive.getFluidToken",
            json!([]),
            &beside_a_meeting(false),
        );
        assert_eq!(handled.effect, None);
        let args = &handled.directives[0]["message"]["args"];
        assert_eq!(args[0]["errorCode"], 1000);
        assert_eq!(args[1], Value::Null);
    }

    #[test]
    fn only_a_page_in_a_meeting_is_offered_live_share() {
        let offered = |context: &HostContext| {
            runtime_config(context)["supports"]
                .get("interactive")
                .is_some()
        };
        let panel = beside_a_meeting(true);
        assert!(offered(&panel));
        let chat = HostContext {
            in_meeting: false,
            ..panel
        };
        assert!(!offered(&chat));
        let handled = ask("interactive.getFluidToken", json!([]), &chat);
        assert_eq!(handled.effect, None);
        assert_eq!(
            handled.directives[0]["message"]["args"][0]["errorCode"],
            100
        );
    }
}
