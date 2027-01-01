use base64::Engine as _;
use serde_json::{Map, Value, json};

mod live_share;
mod nested_auth;
mod stage_share;

pub use live_share::{LiveShareCall, LiveShareWish};
pub use stage_share::{StageCall, StageRefusal, StageWish};

pub const HOST_ORIGIN: &str = "https://teams.cloud.microsoft";
pub const HOST_PAGE_PATH: &str = "/__rusty/dialog";
const SDK_VERSION: &str = "2.0.0";
const DIALOG_FRAME: &str = "task";
const TAB_FRAME: &str = "content";
const PANEL_FRAME: &str = "sidePanel";
const STAGE_FRAME: &str = "meetingStage";
const SETUP_FRAME: &str = "settings";
const CLIENT_TYPE: &str = "web";
pub const HOST_NAME: &str = "TeamsModern";
const LOCALE: &str = "en-us";
const NOT_SUPPORTED: &str = "not supported";
/// `ErrorCode.NOT_SUPPORTED_ON_PLATFORM` of the Teams SDK.
const NOT_SUPPORTED_ON_PLATFORM: u32 = 100;
/// `ErrorCode.PERMISSION_DENIED` of the Teams SDK.
const PERMISSION_DENIED: u32 = 1000;
const NO_PERMISSION: &str = "App doesn't have sufficient permission to use this API";
const NO_CONTENT_URL: &str = "contentUrl is not an https address";
const NO_SSO_RESOURCE: &str = "resourceDisabled";
/// Microsoft's own tabs that sign in to a Microsoft service, and the one service each may ask for.
const MICROSOFT_TABS: [(&str, &str); 1] = [(
    "683f3525-d193-4a67-8d91-22093beab1ca",
    "https://engage.cloud.microsoft/teams-branded-exp",
)];
pub const WHITEBOARD_APP_ID: &str = "95de633a-083e-42f5-b444-a4295d8e9314";
const WHITEBOARD_HOSTS: [&str; 4] = [
    "app.whiteboard.microsoft.com",
    "whiteboard.cloud.microsoft",
    "whiteboard.microsoft.com",
    "whiteboard.office.com",
];
/// Teams signs its own whiteboard in to every service that it asks for. These are the known ones.
const WHITEBOARD_SERVICES: [&str; 6] = [
    "https://api.office.net",
    "https://clients.config.office.net",
    "https://graph.microsoft.com",
    "https://pushchannel.1drv.ms",
    "https://whiteboard.cloud.microsoft",
    "https://whiteboard.microsoft.com",
];
const TOKEN_MARGIN_MS: u64 = 60_000;
const CHANNEL_SUFFIX: &str = "@thread.tacv2";
const HOST_PAGE_TEMPLATE: &str = include_str!("host_page.html");

pub fn host_page_url() -> String {
    format!("{HOST_ORIGIN}{HOST_PAGE_PATH}")
}

#[derive(Debug, Clone, PartialEq)]
pub struct HostContext {
    pub user_id: String,
    pub user_display_name: String,
    pub tenant_id: String,
    pub conversation_id: String,
    pub app_id: String,
    pub session_id: String,
    pub dark: bool,
    pub web_application_resource: Option<String>,
    /// Where the page of a tab lies. It may sign in to that host itself.
    pub page_host: Option<String>,
    /// The entity id when the page is a tab and not a dialog.
    pub tab: Option<String>,
    /// Optional sub-entity id for deep-linking inside a tab.
    pub sub_entity_id: Option<String>,
    /// The page stands beside the meeting of `conversation_id`.
    pub in_meeting: bool,
    /// The page stands in front of everybody in the meeting.
    pub on_stage: bool,
    /// The page asks what a new tab of the app shows.
    pub sets_up_tab: bool,
    pub meeting: MeetingAccess,
    /// The chat gave the app the permission for Live Share.
    pub live_share: bool,
    /// The app may show itself to everybody in the meeting.
    pub may_go_on_stage: bool,
}

/// What `meeting.getMeetingDetails` tells the page.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum MeetingAccess {
    /// The page does not stand in a running meeting.
    #[default]
    None,
    /// Nobody gave the app the permission.
    Denied,
    Details(Value),
}

impl HostContext {
    fn frame(&self) -> &'static str {
        if self.sets_up_tab {
            SETUP_FRAME
        } else if self.on_stage {
            STAGE_FRAME
        } else if self.in_meeting {
            PANEL_FRAME
        } else if self.tab.is_some() {
            TAB_FRAME
        } else {
            DIALOG_FRAME
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Submit(Value),
    Resize {
        width: Option<u32>,
        height: Option<u32>,
    },
    OpenLink(String),
    Board(BoardMessage),
    Setup(SetupMessage),
    LiveShare(LiveShareCall),
    Stage(StageCall),
    /// The page cannot work here, such as one that needs a sign-in this host does not give.
    Failed,
}

/// What the whiteboard tells Teams beside the calls of the public SDK.
#[derive(Debug, Clone, PartialEq)]
pub enum BoardMessage {
    /// It takes the address of a board now.
    Ready,
    Loaded(bool),
    /// The address of its board, once it has made one.
    Address {
        url: String,
        pass_through: Option<Value>,
    },
}

/// What the page that sets up a new tab tells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupMessage {
    /// Whether everything needed is filled in.
    Valid(bool),
    Tab(TabSetup),
    Saved,
    NotSaved,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TabSetup {
    pub name: Option<String>,
    pub entity_id: Option<String>,
    pub content_url: String,
    pub website_url: Option<String>,
    pub remove_url: Option<String>,
}

impl TabSetup {
    fn parse(settings: &Value) -> Option<TabSetup> {
        let text = |key: &str| {
            let text = settings[key].as_str().map(str::trim)?;
            (!text.is_empty()).then(|| text.to_owned())
        };
        let address = |key: &str| text(key).filter(|url| is_web_link(url));
        Some(TabSetup {
            name: text("suggestedDisplayName"),
            entity_id: text("entityId"),
            content_url: address("contentUrl").filter(|url| url.starts_with("https://"))?,
            website_url: address("websiteUrl"),
            remove_url: address("removeUrl"),
        })
    }
}

/// Tells the page that the user wants to save. It answers with [`SetupMessage::Saved`].
pub fn save_tab() -> Value {
    json!({
        "kind": "post",
        "message": {"func": "settings.save", "args": [{}]},
    })
}

#[derive(Debug, Default, PartialEq)]
pub struct Handled {
    pub directives: Vec<Value>,
    pub effect: Option<Effect>,
}

#[derive(Debug, Clone, PartialEq)]
struct Request {
    id: Value,
    uuid: Value,
    func: String,
    args: Vec<Value>,
    data: Option<String>,
}

impl Request {
    fn parse(envelope: &Value) -> Option<Request> {
        let message = envelope.get("message")?;
        Some(Request {
            id: message.get("id").cloned().unwrap_or(Value::Null),
            uuid: message.get("uuidAsString").cloned().unwrap_or(Value::Null),
            func: message.get("func")?.as_str()?.to_owned(),
            args: message
                .get("args")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            data: message
                .get("data")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
    }

    fn reply(&self, args: Vec<Value>) -> Value {
        json!({
            "kind": "post",
            "message": {"id": self.id, "uuidAsString": self.uuid, "args": args},
        })
    }

    fn auth_token(&self, resource: &str) -> Value {
        json!({
            "kind": "authToken",
            "id": self.id,
            "uuidAsString": self.uuid,
            "resource": resource,
        })
    }
}

pub fn handle(raw: &str, context: &HostContext) -> Handled {
    let Ok(envelope) = serde_json::from_str::<Value>(raw) else {
        return Handled::default();
    };
    match envelope.get("kind").and_then(Value::as_str) {
        Some("sdk") => Request::parse(&envelope)
            .map_or_else(Handled::default, |request| call(&request, context)),
        Some("newWindow") => new_window(&envelope),
        Some("signInNeeded") => Handled {
            directives: Vec::new(),
            effect: Some(Effect::Failed),
        },
        _ => Handled::default(),
    }
}

fn new_window(envelope: &Value) -> Handled {
    let link = envelope
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default();
    Handled {
        directives: Vec::new(),
        effect: is_web_link(link).then(|| Effect::OpenLink(link.to_owned())),
    }
}

fn is_web_link(link: &str) -> bool {
    link.starts_with("https://") || link.starts_with("http://")
}

/// Teams SSO hands out a token only for the app's own `api://…` resource. Anything else,
/// such as `https://graph.microsoft.com`, would give the app the user's first-party Teams token.
/// The page matches cached tokens by prefix, so the resource also needs a path (`api://host/<id>`
/// or `api://botid-<id>`): a bare `api://host` would collect other apps' tokens on that host.
fn is_app_sso_resource(resource: &str) -> bool {
    let Some(rest) = resource.strip_prefix("api://") else {
        return false;
    };
    let Ok(url) = url::Url::parse(resource) else {
        return false;
    };
    let canonical = url.as_str().trim_end_matches('/') == resource.trim_end_matches('/');
    let has_id = rest.starts_with("botid-")
        || url
            .path_segments()
            .is_some_and(|mut segments| segments.any(|segment| !segment.is_empty()));
    canonical && url.host_str().is_some_and(|host| !host.is_empty()) && has_id
}

fn may_sign_in(resource: &str, context: &HostContext) -> bool {
    let is_own_service = context.tab.is_some()
        && MICROSOFT_TABS.iter().any(|(app_id, service)| {
            context.app_id.eq_ignore_ascii_case(app_id)
                && resource.trim_end_matches('/') == *service
        });
    is_own_service || is_host_of_page(resource, context) || is_app_sso_resource(resource)
}

/// A Microsoft address inside the frame. The host page only passes on what this origin sends.
pub fn is_whiteboard_page(address: &str) -> bool {
    url::Url::parse(address).is_ok_and(|url| {
        url.scheme() == "https"
            && url.port().is_none()
            && url.host_str().is_some_and(is_whiteboard_host)
    })
}

/// Tells the page of a shared board that whoever shares it has a new address for it.
pub fn board_address_changed(url: &str, pass_through: Option<&str>) -> Value {
    let pass_through = pass_through.and_then(|text| serde_json::from_str::<Value>(text).ok());
    let args: Vec<Value> = [json!(url)].into_iter().chain(pass_through).collect();
    json!({
        "kind": "post",
        "message": {"func": "whiteboardUrlChanged", "args": args},
    })
}

fn is_whiteboard_host(host: &str) -> bool {
    WHITEBOARD_HOSTS.contains(&host)
}

fn is_whiteboard(context: &HostContext) -> bool {
    context.app_id == WHITEBOARD_APP_ID
        && context.page_host.as_deref().is_some_and(is_whiteboard_host)
}

/// The file of a board lies in the OneDrive of its owner.
fn is_sharepoint(service: &str) -> bool {
    let name = service
        .strip_prefix("https://")
        .and_then(|host| host.strip_suffix(".sharepoint.com"));
    name.is_some_and(|name| {
        !name.is_empty()
            && name
                .bytes()
                .all(|it| it.is_ascii_alphanumeric() || it == b'-')
    })
}

fn whiteboard_service(request: &Request) -> Option<&str> {
    let asked = request.args.first()?.as_array()?.first()?.as_str()?;
    let asked = asked.trim_end_matches('/');
    (WHITEBOARD_SERVICES.contains(&asked) || is_sharepoint(asked)).then_some(asked)
}

fn whiteboard_call(request: &Request, context: &HostContext) -> Option<Handled> {
    let told = |message: BoardMessage| Handled {
        directives: Vec::new(),
        effect: Some(Effect::Board(message)),
    };
    let first = request.args.first();
    Some(match request.func.as_str() {
        "authentication.getAuthToken" => answer(match whiteboard_service(request) {
            Some(service) => request.auth_token(service),
            None => request.reply(vec![json!(false), json!(NO_SSO_RESOURCE)]),
        }),
        "authentication.getUser" => answer(request.reply(vec![
            json!(true),
            json!({"oid": context.user_id, "tid": context.tenant_id, "upn": ""}),
        ])),
        "readyForUrl" => told(BoardMessage::Ready),
        "loadingCallback" => told(BoardMessage::Loaded(first == Some(&json!(true)))),
        "changeWhiteboardUrl" => {
            let url = first.and_then(Value::as_str)?;
            if !is_whiteboard_page(url) {
                return Some(Handled::default());
            }
            told(BoardMessage::Address {
                url: url.to_owned(),
                pass_through: request.args.get(1).filter(|it| it.is_object()).cloned(),
            })
        }
        _ => return None,
    })
}

fn setup_call(request: &Request) -> Option<Handled> {
    let told = |message: SetupMessage| Handled {
        directives: Vec::new(),
        effect: Some(Effect::Setup(message)),
    };
    let first = request.args.first();
    Some(match request.func.as_str() {
        "settings.setValidityState" => told(SetupMessage::Valid(first.and_then(Value::as_bool)?)),
        "settings.setSettings" => match first.and_then(TabSetup::parse) {
            Some(tab) => Handled {
                directives: vec![request.reply(vec![json!(true)])],
                ..told(SetupMessage::Tab(tab))
            },
            None => answer(request.reply(vec![json!(false), json!(NO_CONTENT_URL)])),
        },
        "settings.getSettings" => answer(request.reply(vec![json!({})])),
        "settings.save.success" => told(SetupMessage::Saved),
        "settings.save.failure" => told(SetupMessage::NotSaved),
        _ => return None,
    })
}

fn is_host_of_page(resource: &str, context: &HostContext) -> bool {
    let host = resource
        .strip_prefix("https://")
        .map(|host| host.trim_end_matches('/'));
    context.tab.is_some()
        && host.is_some_and(|host| !host.is_empty())
        && host == context.page_host.as_deref()
}

fn call(request: &Request, context: &HostContext) -> Handled {
    if is_whiteboard(context)
        && let Some(handled) = whiteboard_call(request, context)
    {
        return handled;
    }
    if context.sets_up_tab
        && let Some(handled) = setup_call(request)
    {
        return handled;
    }
    if context.in_meeting
        && let Some(handled) = stage_share::respond(request, context)
    {
        return handled;
    }
    match request.func.as_str() {
        "initialize" => answer(request.reply(vec![
            json!(context.frame()),
            json!(CLIENT_TYPE),
            json!(SDK_VERSION),
            json!(runtime_config(context).to_string()),
        ])),
        "getContext" => answer(request.reply(vec![legacy_context(context)])),
        "authentication.getAuthToken" => match context.web_application_resource.as_deref() {
            Some(resource) if may_sign_in(resource, context) => {
                answer(request.auth_token(resource))
            }
            _ => Handled {
                effect: asks_for_services(request).then_some(Effect::Failed),
                ..answer(request.reply(vec![json!(false), json!(NO_SSO_RESOURCE)]))
            },
        },
        nested_auth::CALL if nested_auth::is_offered(context) => {
            answer(nested_auth::respond(request, context))
        }
        "appInitialization.failure" => Handled {
            directives: Vec::new(),
            effect: Some(Effect::Failed),
        },
        "tasks.completeTask" | "tasks.submitTask" | "dialog.url.submit" => Handled {
            directives: Vec::new(),
            effect: request
                .args
                .first()
                .filter(|result| !result.is_null())
                .cloned()
                .map(Effect::Submit),
        },
        "tasks.updateTask" | "dialog.update.resize" => Handled {
            directives: Vec::new(),
            effect: Some(resize_of(request.args.first())),
        },
        "executeDeepLink" | "app.openLink" => open_link(request),
        "registerHandler" => register_handler(request, context),
        // The OneDrive app stays empty without a list. Storage of others is not offered here.
        "files.getExternalProviders" => answer(request.reply(vec![Value::Null, json!([])])),
        "meeting.getMeetingDetails" if context.meeting != MeetingAccess::None => {
            answer(request.reply(match &context.meeting {
                MeetingAccess::Details(details) => vec![Value::Null, details.clone()],
                _ => vec![
                    json!({"errorCode": PERMISSION_DENIED, "message": NO_PERMISSION}),
                    Value::Null,
                ],
            }))
        }
        name if name.starts_with(live_share::CALLS) => {
            let in_meeting = context.in_meeting.then_some(context);
            (in_meeting.and_then(|context| live_share::respond(request, context)))
                .unwrap_or_else(|| not_supported(request))
        }
        name if is_notification(name) => Handled::default(),
        name if answers_with_an_error_first(name) => not_supported(request),
        _ => answer(request.reply(vec![json!(false), json!(NOT_SUPPORTED)])),
    }
}

fn not_supported(request: &Request) -> Handled {
    answer(request.reply(vec![
        json!({"errorCode": NOT_SUPPORTED_ON_PLATFORM, "message": NOT_SUPPORTED}),
        Value::Null,
    ]))
}

fn answer(directive: Value) -> Handled {
    Handled {
        directives: vec![directive],
        effect: None,
    }
}

/// Whether the page wants the sign-in of other services instead of its own.
fn asks_for_services(request: &Request) -> bool {
    let resources = request.args.first().and_then(Value::as_array);
    resources.is_some_and(|resources| !resources.is_empty())
}

/// These take `(error, result)`. The usual `(false, reason)` would read as a result to them.
fn answers_with_an_error_first(name: &str) -> bool {
    name.starts_with("meeting.")
        || name == "getIncomingClientAudioState"
        || name == "toggleIncomingClientAudio"
}

fn is_notification(name: &str) -> bool {
    name.starts_with("appInitialization.") || name == "readyToUnload" || name == "setFrameContext"
}

fn resize_of(dimensions: Option<&Value>) -> Effect {
    let pixels = |key: &str| {
        dimensions
            .and_then(|dimensions| dimensions.get(key))
            .and_then(Value::as_u64)
            .and_then(|pixels| u32::try_from(pixels).ok())
    };
    Effect::Resize {
        width: pixels("width"),
        height: pixels("height"),
    }
}

fn open_link(request: &Request) -> Handled {
    let link = request
        .args
        .first()
        .and_then(Value::as_str)
        .unwrap_or_default();
    if is_web_link(link) {
        Handled {
            directives: vec![request.reply(vec![json!(true)])],
            effect: Some(Effect::OpenLink(link.to_owned())),
        }
    } else {
        answer(request.reply(vec![json!(false), json!(NOT_SUPPORTED)]))
    }
}

fn register_handler(request: &Request, context: &HostContext) -> Handled {
    let wants_theme = request.args.first().and_then(Value::as_str) == Some("themeChange");
    Handled {
        directives: if wants_theme {
            vec![json!({
                "kind": "post",
                "message": {"func": "themeChange", "args": [theme_name(context.dark)]},
            })]
        } else {
            Vec::new()
        },
        effect: None,
    }
}

fn theme_name(dark: bool) -> &'static str {
    if dark { "dark" } else { "default" }
}

pub fn runtime_config(context: &HostContext) -> Value {
    let mut config = json!({
        "apiVersion": 4,
        "hostVersionsInfo": {"adaptiveCardSchemaVersion": {"major": 1, "minor": 5}},
        "isLegacyTeams": true,
        "supports": {
            "dialog": {
                "card": {"bot": {}},
                "url": {"bot": {}, "parentCommunication": {}},
                "update": {},
            },
            "logs": {},
            "teamsCore": {},
        },
    });
    if nested_auth::is_offered(context) {
        config["isNAAChannelRecommended"] = json!(true);
        config["supports"]["nestedAppAuth"] = json!({});
    }
    if context.sets_up_tab {
        config["supports"]["pages"] = json!({"config": {}});
    }
    if context.in_meeting {
        config["supports"]["interactive"] = json!({});
    }
    config
}

/// What apps know a meeting by, also in their requests to Teams.
pub fn meeting_id(thread_id: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(format!("0#{thread_id}#0"))
}

pub fn legacy_context(context: &HostContext) -> Value {
    let mut fields = Map::new();
    let mut put = |key: &str, value: Value| {
        fields.insert(key.to_owned(), value);
    };
    put("locale", json!(LOCALE));
    put("theme", json!(theme_name(context.dark)));
    put("frameContext", json!(context.frame()));
    if let Some(entity_id) = &context.tab {
        put("entityId", json!(entity_id));
    }
    if let Some(sub_entity_id) = &context.sub_entity_id {
        put("subEntityId", json!(sub_entity_id));
    }
    put("hostClientType", json!(CLIENT_TYPE));
    put("hostName", json!(HOST_NAME));
    put("sessionId", json!(context.session_id));
    put("appSessionId", json!(context.session_id));
    put("userObjectId", json!(context.user_id));
    put("userDisplayName", json!(context.user_display_name));
    put("tid", json!(context.tenant_id));
    put("appId", json!(context.app_id));
    put("isFullScreen", json!(false));
    let conversation_key = if context.conversation_id.ends_with(CHANNEL_SUFFIX) {
        "channelId"
    } else {
        "chatId"
    };
    if !context.conversation_id.is_empty() {
        put(conversation_key, json!(context.conversation_id));
    }
    if context.in_meeting || context.sets_up_tab {
        put("meetingId", json!(meeting_id(&context.conversation_id)));
    }
    Value::Object(fields)
}

pub struct HostPage<'a> {
    pub task_url: &'a str,
    pub background: u32,
    pub token_acquirer_script: &'a str,
}

impl HostPage<'_> {
    pub fn html(&self) -> String {
        let config = json!({"url": self.task_url, "marginMs": TOKEN_MARGIN_MS});
        let safe_config = config.to_string().replace('<', "\\u003c");
        HOST_PAGE_TEMPLATE
            .replace("__BACKGROUND__", &format!("#{:06x}", self.background))
            .replace("__ACQUIRE__", self.token_acquirer_script)
            .replace("__CONFIG__", &safe_config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn context() -> HostContext {
        HostContext {
            user_id: "user-1".into(),
            user_display_name: "Ada".into(),
            tenant_id: "tenant-1".into(),
            conversation_id: "19:chat@thread.v2".into(),
            app_id: "app-1".into(),
            session_id: "session-1".into(),
            dark: true,
            web_application_resource: Some("api://bot.example/app-1".into()),
            page_host: None,
            tab: None,
            sub_entity_id: None,
            in_meeting: false,
            on_stage: false,
            meeting: MeetingAccess::None,
            live_share: false,
            may_go_on_stage: false,
            sets_up_tab: false,
        }
    }

    fn call(func: &str, args: Value) -> String {
        json!({"kind": "sdk", "message": {"id": 7, "uuidAsString": "uuid-7", "func": func, "args": args}})
            .to_string()
    }

    fn reply_args(handled: &Handled) -> Value {
        handled.directives[0]["message"]["args"].clone()
    }

    #[test]
    fn replies_carry_the_numeric_id_and_the_uuid_string() {
        let handled = handle(&call("getContext", json!([])), &context());
        let message = &handled.directives[0]["message"];
        assert_eq!(handled.directives[0]["kind"], "post");
        assert_eq!(message["id"], 7);
        assert_eq!(message["uuidAsString"], "uuid-7");
    }

    #[test]
    fn initialize_answers_a_task_frame_on_the_web_client_with_a_runtime_config_string() {
        let handled = handle(&call("initialize", json!(["2.0.0", 4, []])), &context());
        let args = reply_args(&handled);
        assert_eq!(args[0], "task");
        assert_eq!(args[1], "web");
        let runtime: Value = serde_json::from_str(args[3].as_str().unwrap()).unwrap();
        assert_eq!(runtime, runtime_config(&context()));
        assert_eq!(args[2], SDK_VERSION);
        assert!(handled.effect.is_none());
    }

    #[test]
    fn a_tab_is_told_that_it_is_content_and_which_tab() {
        let mut tab = context();
        tab.tab = Some("storyline".into());
        let args = reply_args(&handle(&call("initialize", json!([])), &tab));
        assert_eq!(args[0], "content");
        let legacy = legacy_context(&tab);
        assert_eq!(legacy["frameContext"], "content");
        assert_eq!(legacy["entityId"], "storyline");
        assert_eq!(legacy["chatId"], "19:chat@thread.v2");
    }

    #[test]
    fn a_page_beside_a_meeting_is_told_which_one() {
        let mut panel = context();
        panel.tab = Some("poll".into());
        panel.in_meeting = true;
        let args = reply_args(&handle(&call("initialize", json!([])), &panel));
        assert_eq!(args[0], "sidePanel");
        let stage = HostContext {
            on_stage: true,
            ..panel.clone()
        };
        let args = reply_args(&handle(&call("initialize", json!([])), &stage));
        assert_eq!(args[0], "meetingStage");
        let legacy = legacy_context(&panel);
        assert_eq!(legacy["frameContext"], "sidePanel");
        assert_eq!(legacy["meetingId"], "MCMxOTpjaGF0QHRocmVhZC52MiMw");
        assert!(legacy_context(&context()).get("meetingId").is_none());
    }

    #[test]
    fn the_runtime_config_supports_bot_url_dialogs_and_resizing() {
        let runtime = runtime_config(&context());
        assert_eq!(runtime["apiVersion"], 4);
        assert!(runtime["supports"]["dialog"]["url"]["bot"].is_object());
        assert!(runtime["supports"]["dialog"]["update"].is_object());
    }

    #[test]
    fn get_context_describes_the_user_tenant_chat_and_theme() {
        let args = reply_args(&handle(&call("getContext", json!([])), &context()));
        let legacy = &args[0];
        assert_eq!(legacy["frameContext"], "task");
        assert_eq!(legacy["hostClientType"], "web");
        assert_eq!(legacy["hostName"], "TeamsModern");
        assert_eq!(legacy["locale"], "en-us");
        assert_eq!(legacy["theme"], "dark");
        assert_eq!(legacy["userObjectId"], "user-1");
        assert_eq!(legacy["tid"], "tenant-1");
        assert_eq!(legacy["chatId"], "19:chat@thread.v2");
        assert_eq!(legacy["appSessionId"], "session-1");
        assert!(legacy.get("channelId").is_none());
    }

    #[test]
    fn channel_conversations_are_reported_as_channels() {
        let mut channel = context();
        channel.conversation_id = "19:abc@thread.tacv2".into();
        let legacy = legacy_context(&channel);
        assert_eq!(legacy["channelId"], "19:abc@thread.tacv2");
        assert!(legacy.get("chatId").is_none());
    }

    #[test]
    fn a_light_theme_is_called_default() {
        let mut light = context();
        light.dark = false;
        assert_eq!(legacy_context(&light)["theme"], "default");
    }

    #[test]
    fn auth_tokens_are_requested_from_the_page_for_the_app_resource() {
        let handled = handle(
            &call("authentication.getAuthToken", json!([[], null, false])),
            &context(),
        );
        assert_eq!(
            handled.directives,
            vec![json!({
                "kind": "authToken",
                "id": 7,
                "uuidAsString": "uuid-7",
                "resource": "api://bot.example/app-1",
            })]
        );
    }

    #[test]
    fn auth_tokens_fail_when_the_app_has_no_sso_resource() {
        let mut without_resource = context();
        without_resource.web_application_resource = None;
        let handled = handle(
            &call("authentication.getAuthToken", json!([])),
            &without_resource,
        );
        assert_eq!(reply_args(&handled), json!([false, NO_SSO_RESOURCE]));
    }

    fn whiteboard(page_host: &str) -> HostContext {
        let mut board = context();
        board.app_id = WHITEBOARD_APP_ID.into();
        board.page_host = Some(page_host.into());
        board.web_application_resource = None;
        board
    }

    #[test]
    fn a_board_hears_its_new_address_with_what_belongs_to_it() {
        let args = |pass_through| {
            board_address_changed("https://board", pass_through)["message"]["args"].clone()
        };
        assert_eq!(
            args(Some(r#"{"fileId":"1"}"#)),
            json!(["https://board", {"fileId": "1"}])
        );
        assert_eq!(args(None), json!(["https://board"]));
        assert_eq!(args(Some("{")), json!(["https://board"]));
    }

    #[test]
    fn the_whiteboard_signs_in_to_the_known_services_that_it_asks_for() {
        let asks = |service: &str, page_host: &str| {
            let request = call("authentication.getAuthToken", json!([[service], null]));
            handle(&request, &whiteboard(page_host)).directives[0]["resource"].clone()
        };
        let host = "app.whiteboard.microsoft.com";
        for service in WHITEBOARD_SERVICES {
            assert_eq!(asks(service, host), service);
        }
        let drive = "https://contoso-my.sharepoint.com";
        assert_eq!(asks(drive, host), drive);
        assert!(asks("https://a.b@c.sharepoint.com", host).is_null());
        assert!(asks("https://outlook.office.com", host).is_null());
        assert!(asks("https://graph.microsoft.com", "board.example").is_null());
    }

    #[test]
    fn the_whiteboard_tells_the_address_of_its_new_board() {
        let host = "app.whiteboard.microsoft.com";
        let board = whiteboard(host);
        let address = format!("https://{host}/meeting?encodedShareLink=abc");
        let told = handle(&call("changeWhiteboardUrl", json!([address])), &board);
        let expected = BoardMessage::Address {
            url: address.clone(),
            pass_through: None,
        };
        assert_eq!(told.effect, Some(Effect::Board(expected)));
        let other = call("changeWhiteboardUrl", json!(["https://board.example/x"]));
        assert_eq!(handle(&other, &board), Handled::default());
        let elsewhere = handle(&call("changeWhiteboardUrl", json!([address])), &context());
        assert!(elsewhere.effect.is_none());
    }

    #[test]
    fn auth_tokens_fail_for_first_party_resources() {
        for resource in [
            "https://graph.microsoft.com",
            "https://ic3.teams.office.com",
            "00000003-0000-0000-c000-000000000000",
            "api://",
            "api://contoso.com",
            "api://x/app https://graph.microsoft.com",
        ] {
            let mut first_party = context();
            first_party.web_application_resource = Some(resource.into());
            let handled = handle(
                &call("authentication.getAuthToken", json!([])),
                &first_party,
            );
            assert_eq!(
                reply_args(&handled),
                json!([false, NO_SSO_RESOURCE]),
                "{resource}"
            );
        }
    }

    #[test]
    fn only_the_tab_of_the_engage_app_signs_in_to_its_microsoft_service() {
        let asks = |app_id: &str, tab: Option<&str>, resource: &str| {
            let mut asking = context();
            asking.app_id = app_id.into();
            asking.tab = tab.map(str::to_owned);
            asking.web_application_resource = Some(resource.into());
            let handled = handle(&call("authentication.getAuthToken", json!([])), &asking);
            handled.directives[0]["kind"] == "authToken"
        };
        let (engage, own) = MICROSOFT_TABS[0];
        assert!(asks(engage, Some("storyline"), own));
        assert!(!asks(engage, None, own));
        assert!(!asks("app-1", Some("storyline"), own));
        assert!(!asks(
            engage,
            Some("storyline"),
            "https://graph.microsoft.com"
        ));
        assert!(!asks(
            engage,
            Some("storyline"),
            "https://engage.cloud.microsoft"
        ));
    }

    #[test]
    fn a_tab_signs_in_to_the_host_of_its_own_page_only() {
        let asks = |host: &str, resource: &str| {
            let mut asking = context();
            asking.tab = Some("home".into());
            asking.page_host = Some(host.into());
            asking.web_application_resource = Some(resource.into());
            let handled = handle(&call("authentication.getAuthToken", json!([])), &asking);
            handled.directives[0]["kind"] == "authToken"
        };
        let host = "contoso.sharepoint.com";
        assert!(asks(host, "https://contoso.sharepoint.com"));
        assert!(asks(host, "https://contoso.sharepoint.com/"));
        assert!(!asks(host, "http://contoso.sharepoint.com"));
        assert!(!asks(host, "https://graph.microsoft.com"));
        assert!(!asks("app.example", "https://contoso.sharepoint.com"));
        assert!(!asks("", "https://"));
    }

    #[test]
    fn a_page_outside_a_conversation_names_none() {
        let mut page = context();
        page.conversation_id = String::new();
        let legacy = legacy_context(&page);
        assert!(legacy.get("chatId").is_none() && legacy.get("channelId").is_none());
    }

    #[test]
    fn submitting_hands_the_result_to_the_bot() {
        for func in [
            "tasks.completeTask",
            "tasks.submitTask",
            "dialog.url.submit",
        ] {
            let handled = handle(&call(func, json!([{"choice": "a"}, ["app-1"]])), &context());
            assert_eq!(handled.effect, Some(Effect::Submit(json!({"choice": "a"}))));
            assert!(handled.directives.is_empty());
        }
    }

    #[test]
    fn submitting_without_a_result_sends_nothing() {
        let handled = handle(&call("tasks.completeTask", json!([])), &context());
        assert_eq!(handled, Handled::default());
    }

    #[test]
    fn resizing_takes_numeric_dimensions_only() {
        let handled = handle(
            &call(
                "tasks.updateTask",
                json!([{"width": 700, "height": "large"}]),
            ),
            &context(),
        );
        assert_eq!(
            handled.effect,
            Some(Effect::Resize {
                width: Some(700),
                height: None
            })
        );
    }

    #[test]
    fn web_links_open_in_the_browser_and_other_schemes_are_refused() {
        let handled = handle(
            &call("executeDeepLink", json!(["https://example.com/page"])),
            &context(),
        );
        assert_eq!(
            handled.effect,
            Some(Effect::OpenLink("https://example.com/page".into()))
        );
        assert_eq!(reply_args(&handled), json!([true]));
        let refused = handle(
            &call("executeDeepLink", json!(["file:///etc/passwd"])),
            &context(),
        );
        assert!(refused.effect.is_none());
        assert_eq!(reply_args(&refused), json!([false, NOT_SUPPORTED]));
    }

    #[test]
    fn popups_of_the_page_open_in_the_browser() {
        let popup = |url: &str| json!({"kind": "newWindow", "url": url}).to_string();
        let handled = handle(&popup("https://example.com/docs"), &context());
        assert_eq!(
            handled.effect,
            Some(Effect::OpenLink("https://example.com/docs".into()))
        );
        assert!(
            handle(&popup("javascript:alert(1)"), &context())
                .effect
                .is_none()
        );
    }

    #[test]
    fn registering_a_theme_handler_pushes_the_current_theme() {
        let handled = handle(&call("registerHandler", json!(["themeChange"])), &context());
        assert_eq!(
            handled.directives,
            vec![json!({"kind": "post", "message": {"func": "themeChange", "args": ["dark"]}})]
        );
        let other = handle(&call("registerHandler", json!(["load"])), &context());
        assert_eq!(other, Handled::default());
    }

    #[test]
    fn lifecycle_notifications_are_not_answered() {
        for func in [
            "appInitialization.appLoaded",
            "appInitialization.success",
            "readyToUnload",
        ] {
            assert_eq!(
                handle(&call(func, json!([])), &context()),
                Handled::default()
            );
        }
    }

    #[test]
    fn a_page_that_cannot_work_here_has_failed() {
        let failure = call("appInitialization.failure", json!(["AuthFailed"]));
        assert_eq!(handle(&failure, &context()).effect, Some(Effect::Failed));
        let app = HostContext {
            web_application_resource: None,
            ..context()
        };
        let services = json!([["https://graph.microsoft.com"], null, null, null]);
        let refused = handle(&call("authentication.getAuthToken", services), &app);
        assert_eq!(refused.effect, Some(Effect::Failed));
        assert_eq!(reply_args(&refused), json!([false, NO_SSO_RESOURCE]));
        let own = handle(&call("authentication.getAuthToken", json!([])), &app);
        assert_eq!(own.effect, None);
    }

    #[test]
    fn the_onedrive_app_gets_a_list_of_storage() {
        let asked = call("files.getExternalProviders", json!([false]));
        assert_eq!(reply_args(&handle(&asked, &context())), json!([null, []]));
    }

    #[test]
    fn a_refused_meeting_call_reads_as_an_error_and_not_as_a_result() {
        for func in ["meeting.getMeetingDetails", "getIncomingClientAudioState"] {
            let args = reply_args(&handle(&call(func, json!([])), &context()));
            assert_eq!(args[0]["errorCode"], 100);
            assert_eq!(args[1], Value::Null);
        }
    }

    #[test]
    fn only_an_app_with_the_permission_learns_about_the_meeting() {
        let ask = |meeting: MeetingAccess| {
            let page = HostContext {
                meeting,
                ..context()
            };
            reply_args(&handle(
                &call("meeting.getMeetingDetails", json!([])),
                &page,
            ))
        };
        let denied = ask(MeetingAccess::Denied);
        assert_eq!(denied[0]["errorCode"], 1000);
        assert_eq!(denied[1], Value::Null);
        let details = json!({"details": {"title": "Standup"}});
        let allowed = ask(MeetingAccess::Details(details.clone()));
        assert_eq!(allowed, json!([null, details]));
    }

    #[test]
    fn unknown_calls_are_answered_as_unsupported() {
        let handled = handle(&call("media.captureImage", json!([])), &context());
        assert_eq!(reply_args(&handled), json!([false, NOT_SUPPORTED]));
    }

    #[test]
    fn malformed_or_foreign_messages_are_ignored() {
        for raw in [
            "not json",
            r#"{"kind":"other"}"#,
            r#"{"kind":"sdk","message":{"id":1}}"#,
        ] {
            assert_eq!(handle(raw, &context()), Handled::default());
        }
    }

    #[test]
    fn the_host_page_embeds_the_task_url_and_cannot_be_broken_out_of() {
        let page = HostPage {
            task_url: "https://bot.example/task?x=</script><script>alert(1)",
            background: 0x0f0f10,
            token_acquirer_script: "(async () => () => null)",
        }
        .html();
        assert!(page.contains("#0f0f10"));
        assert!(page.contains("(async () => () => null)"));
        assert!(page.contains(r"\u003c/script>\u003cscript>alert(1)"));
        assert_eq!(page.matches("</script>").count(), 1);
        assert!(
            !page.contains("__CONFIG__")
                && !page.contains("__ACQUIRE__")
                && !page.contains("__BACKGROUND__")
        );
    }

    #[test]
    fn the_host_page_url_lives_on_an_origin_the_sdk_trusts() {
        assert_eq!(
            host_page_url(),
            "https://teams.cloud.microsoft/__rusty/dialog"
        );
    }

    #[test]
    fn a_page_that_sets_up_a_tab_tells_what_to_save() {
        let page = HostContext {
            sets_up_tab: true,
            ..context()
        };
        let told = |func: &str, args: Value| handle(&call(func, args), &page);
        let setup = |message| Some(Effect::Setup(message));
        let legacy = legacy_context(&page);
        assert_eq!(legacy["frameContext"], "settings");
        assert_eq!(legacy["meetingId"], "MCMxOTpjaGF0QHRocmVhZC52MiMw");
        let valid = told("settings.setValidityState", json!([true]));
        assert_eq!(valid.effect, setup(SetupMessage::Valid(true)));

        let chosen = told(
            "settings.setSettings",
            json!([{
                "suggestedDisplayName": " Lunch ", "entityId": "poll-1",
                "contentUrl": "https://app.example/poll", "websiteUrl": "file:///etc",
            }]),
        );
        assert_eq!(reply_args(&chosen), json!([true]));
        let tab = TabSetup {
            name: Some("Lunch".into()),
            entity_id: Some("poll-1".into()),
            content_url: "https://app.example/poll".into(),
            ..TabSetup::default()
        };
        assert_eq!(chosen.effect, setup(SetupMessage::Tab(tab)));
        let unsafe_page = json!([{"contentUrl": "http://app.example/poll"}]);
        let refused = told("settings.setSettings", unsafe_page);
        assert_eq!(reply_args(&refused)[0], json!(false));
        assert_eq!(refused.effect, None);

        let saved = told("settings.save.success", json!([]));
        assert_eq!(saved.effect, setup(SetupMessage::Saved));
        let failed = told("settings.save.failure", json!(["full"]));
        assert_eq!(failed.effect, setup(SetupMessage::NotSaved));

        let elsewhere = call(
            "settings.setSettings",
            json!([{"contentUrl": "https://a.example"}]),
        );
        assert_eq!(handle(&elsewhere, &context()).effect, None);
    }

    #[test]
    fn legacy_context_includes_sub_entity_id_when_set() {
        let mut ctx = context();
        ctx.tab = Some("storyline".into());
        ctx.sub_entity_id = Some("type=custom,data=officeuserstorylinepublisher:user-1".into());
        let value = legacy_context(&ctx);
        assert_eq!(value["entityId"], "storyline");
        assert_eq!(
            value["subEntityId"],
            "type=custom,data=officeuserstorylinepublisher:user-1"
        );
    }
}
