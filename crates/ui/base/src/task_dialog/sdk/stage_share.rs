//! What the page of an app beside a meeting asks to show itself to everybody in the meeting.

use serde_json::{Value, json};

use super::{Effect, Handled, HostContext, NO_PERMISSION, PERMISSION_DENIED, Request, answer};

/// `ErrorCode` of the Teams SDK.
const INTERNAL_ERROR: u32 = 500;
const NOT_SUPPORTED_HERE: u32 = 501;
const THROTTLED: u32 = 7000;
/// Shares the page as a window. The stage is the default.
const SCREEN_SHARE: &str = "ScreenShare";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageWish {
    /// Whether the app is made for the stage.
    CanShare,
    Share {
        url: String,
    },
    IsShared,
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageRefusal {
    NotForTheStage,
    NotAllowedInMeeting,
    WrongAddress,
    TooManyAtOnce,
    Failed,
}

/// A call that the meeting answers.
#[derive(Debug, Clone, PartialEq)]
pub struct StageCall {
    pub wish: StageWish,
    request: Request,
}

impl StageCall {
    pub fn answer(&self, result: Value) -> Value {
        self.request.reply(vec![Value::Null, result])
    }

    pub fn refuse(&self, why: StageRefusal) -> Value {
        let (code, message) = match why {
            StageRefusal::NotForTheStage => (
                NOT_SUPPORTED_HERE,
                "App does not have stage sharing capability",
            ),
            StageRefusal::NotAllowedInMeeting => (NOT_SUPPORTED_HERE, "App sharing disabled"),
            StageRefusal::WrongAddress => (NOT_SUPPORTED_HERE, "Provided URL is invalid"),
            StageRefusal::TooManyAtOnce => (THROTTLED, "API was invoked too frequently"),
            StageRefusal::Failed => (INTERNAL_ERROR, "The app is not on the stage"),
        };
        refusal(&self.request, code, message)
    }
}

fn refusal(request: &Request, code: u32, message: &str) -> Value {
    request.reply(vec![
        json!({"errorCode": code, "message": message}),
        Value::Null,
    ])
}

/// `None` for any other call.
pub(super) fn respond(request: &Request, context: &HostContext) -> Option<Handled> {
    let wish = match request.func.strip_prefix("meeting.")? {
        "getAppContentStageSharingCapabilities" => StageWish::CanShare,
        "shareAppContentToStage" => {
            let url = request.args.first().and_then(Value::as_str);
            let url = url.unwrap_or_default().to_owned();
            StageWish::Share { url }
        }
        "getAppContentStageSharingState" => StageWish::IsShared,
        "stopSharingAppContentToStage" => StageWish::Stop,
        _ => return None,
    };
    if !context.may_go_on_stage {
        return Some(answer(refusal(request, PERMISSION_DENIED, NO_PERMISSION)));
    }
    let protocol = request.args.get(1).map(|how| &how["sharingProtocol"]);
    if matches!(wish, StageWish::Share { .. }) && protocol.is_some_and(|it| it == SCREEN_SHARE) {
        let message = "Sharing an app as a screen is not supported";
        return Some(answer(refusal(request, NOT_SUPPORTED_HERE, message)));
    }
    Some(Handled {
        directives: Vec::new(),
        effect: Some(Effect::Stage(StageCall {
            wish,
            request: request.clone(),
        })),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::super::{Effect, Handled, HostContext, handle};
    use super::{StageCall, StageRefusal, StageWish};

    fn ask(func: &str, args: Value, in_meeting: bool, may_go_on_stage: bool) -> Handled {
        let context = HostContext {
            tab: Some("video".into()),
            in_meeting,
            may_go_on_stage,
            ..super::super::tests::context()
        };
        let message = json!({"id": 4, "uuidAsString": "uuid-4", "func": func, "args": args});
        let raw = json!({"kind": "sdk", "message": message}).to_string();
        handle(&raw, &context)
    }

    fn call(func: &str, args: Value) -> StageCall {
        match ask(func, args, true, true).effect {
            Some(Effect::Stage(call)) => call,
            other => panic!("{other:?}"),
        }
    }

    fn error_code(handled: Handled) -> Value {
        assert_eq!(handled.effect, None);
        handled.directives[0]["message"]["args"][0]["errorCode"].clone()
    }

    #[test]
    fn a_page_beside_the_meeting_can_ask_for_the_stage() {
        let share = call(
            "meeting.shareAppContentToStage",
            json!(["https://video.example/?theme={theme}", {"sharingProtocol": "Collaborative"}]),
        );
        let url = "https://video.example/?theme={theme}".to_owned();
        assert_eq!(share.wish, StageWish::Share { url });
        let told = share.answer(json!(true));
        assert_eq!(told["message"]["id"], 4);
        assert_eq!(told["message"]["args"], json!([null, true]));
        let refused = share.refuse(StageRefusal::TooManyAtOnce);
        assert_eq!(refused["message"]["args"][0]["errorCode"], 7000);

        let wish = |func| call(func, json!([])).wish;
        let can_share = wish("meeting.getAppContentStageSharingCapabilities");
        assert_eq!(can_share, StageWish::CanShare);
        let is_shared = wish("meeting.getAppContentStageSharingState");
        assert_eq!(is_shared, StageWish::IsShared);
        let stop = wish("meeting.stopSharingAppContentToStage");
        assert_eq!(stop, StageWish::Stop);
    }

    #[test]
    fn a_page_without_the_permission_or_the_meeting_is_refused() {
        let share = "meeting.shareAppContentToStage";
        let args = json!(["https://video.example/"]);
        assert_eq!(error_code(ask(share, args.clone(), true, false)), 1000);
        assert_eq!(error_code(ask(share, args, false, true)), 100);
        let as_screen = json!(["https://video.example/", {"sharingProtocol": "ScreenShare"}]);
        assert_eq!(error_code(ask(share, as_screen, true, true)), 501);
    }
}
