use serde_json::{Value, json};
use session::{ApiResponse, Method, Request, SPACES, Scope, Session};

use crate::error::{Error, Result};
use crate::members::remove_picture_request;
use crate::message_extensions::{AppCommand, ExtensionAnswer, app_commands, parse_answer};
use crate::messages::{encode, messages_scope};
use crate::pins::DEFAULT_REGION;

mod app_catalog;
mod meeting;
mod tab_apps;

pub use app_catalog::parse_catalog_page;
pub use meeting::{PanelApp, parse_panel_apps};
pub use tab_apps::{TabApp, parse_tab_apps};

pub const DEFAULT_MT_REGION: &str = "emea";
pub const FALLBACK_INVOKE_REGION: &str = "de";
const SPACES_SCOPE: &str = "user_impersonation";
const TOKEN_PLACEHOLDER: &str = "@@rusty-teams-user-aad-token@@";
const BOT_MRI_PREFIX: &str = "28:";
const CARD_MESSAGE_TYPE: &str = "RichText/Media_Card";
const ADAPTIVE_CARD_TYPE: &str = "application/vnd.microsoft.card.adaptive";
const MESSAGE_TYPE: &str = "application/vnd.microsoft.activity.message";
const SEARCH_RESPONSE_TYPE: &str = "application/vnd.microsoft.search.searchResponse";
const ERROR_STATUS_FLOOR: u64 = 400;

pub fn spaces_scope() -> Scope {
    Scope::new(SPACES, SPACES_SCOPE)
}

pub fn bot_mri(bot_id: &str) -> String {
    if bot_id.starts_with(BOT_MRI_PREFIX) {
        bot_id.to_owned()
    } else {
        format!("{BOT_MRI_PREFIX}{bot_id}")
    }
}

pub fn bot_guid(bot_id: &str) -> &str {
    bot_id.strip_prefix(BOT_MRI_PREFIX).unwrap_or(bot_id)
}

pub trait CardTransport {
    fn send(
        &self,
        request: Request,
        scope: Scope,
    ) -> impl std::future::Future<Output = Result<ApiResponse>>;
}

pub struct SessionCardTransport {
    session: Session,
}

impl SessionCardTransport {
    pub fn new(session: &Session) -> Self {
        SessionCardTransport {
            session: session.clone(),
        }
    }
}

impl CardTransport for SessionCardTransport {
    async fn send(&self, request: Request, scope: Scope) -> Result<ApiResponse> {
        let request = crate::endpoints::resolve(&self.session)
            .await
            .rewrite_request(request);
        let mut answers = self.session.batch(&[request], &scope).await?;
        Ok(answers.remove(0))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct InvokeRequest {
    pub bot_id: String,
    pub app_id: String,
    /// `None` only for a Microsoft Forms poll vote: a Teams web capture shows that invoke without
    /// a `name`, and the bot ignores the vote when one is set. Every other invoke has a name.
    pub name: Option<String>,
    pub value: Value,
    pub display_name: String,
    /// `None` for an app started from the message box.
    pub server_message_id: Option<String>,
    pub client_message_id: Option<String>,
    pub conversation_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum InvokeResponse {
    Empty,
    Card(Value),
    Message(String),
    Search(Value),
    Task(TaskResponse),
    Failed { status_code: u16, message: String },
}

#[derive(Debug, Clone, PartialEq)]
pub enum TaskResponse {
    Continue(TaskContinue),
    Message(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskContinue {
    pub title: Option<String>,
    pub width: Option<DialogLength>,
    pub height: Option<DialogLength>,
    pub content: TaskContent,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TaskContent {
    Url {
        url: String,
        fallback_url: Option<String>,
    },
    Card(Value),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatApp {
    pub app_id: String,
    pub name: String,
    pub short_description: Option<String>,
    pub bot_ids: Vec<String>,
    /// The coloured icon, as Teams shows it for a bot. The small one is only an outline.
    pub icon_url: Option<String>,
    pub accent_color: Option<String>,
    pub web_application_resource: Option<String>,
    pub valid_domains: Vec<String>,
    /// The pages of the app itself, outside a chat's or channel's own tabs.
    pub tabs: Vec<AppTab>,
    pub commands: Vec<AppCommand>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppTab {
    pub entity_id: String,
    /// The address, with placeholders such as `{theme}`.
    pub content_url: String,
    pub scopes: Vec<String>,
}

impl ChatApp {
    /// Teams loads a task dialog page only over https and, when the manifest lists them, only from its valid domains.
    pub fn allows_task_url(&self, url: &str) -> bool {
        task_url_allowed(&self.valid_domains, url)
    }

    /// The manifest's SSO resource, only when it names this app: its own bot (`api://botid-<id>`) or
    /// the host of the dialog page or one of its valid domains (`api://<host>/…`). Another app's
    /// resource would hand that app's token to this app's page.
    pub fn own_sso_resource(&self, task_url: &str) -> Option<String> {
        let resource = self.web_application_resource.as_deref()?;
        let rest = resource.strip_prefix("api://")?;
        if let Some(bot) = rest.strip_prefix("botid-") {
            let bot = bot.trim_end_matches('/');
            return self.has_bot(bot).then(|| resource.to_owned());
        }
        let host = url::Url::parse(resource)
            .ok()?
            .host_str()?
            .to_ascii_lowercase();
        let page_host = url::Url::parse(task_url)
            .ok()
            .and_then(|page| page.host_str().map(str::to_ascii_lowercase));
        let named = page_host.as_deref() == Some(host.as_str())
            || self
                .valid_domains
                .iter()
                .any(|domain| domain_allows(domain, &host));
        named.then(|| resource.to_owned())
    }

    pub fn has_bot(&self, bot_id: &str) -> bool {
        self.bot_ids
            .iter()
            .any(|known| bot_guid(known).eq_ignore_ascii_case(bot_guid(bot_id)))
    }
}

pub struct CardActions<T: CardTransport = SessionCardTransport> {
    transport: T,
    chatsvc_base: String,
    fallback_chatsvc_base: String,
    mt_base: String,
    mt_region: String,
}

impl CardActions<SessionCardTransport> {
    pub fn new(session: &Session) -> Self {
        CardActions::with_transport(
            SessionCardTransport::new(session),
            DEFAULT_REGION,
            DEFAULT_MT_REGION,
        )
    }
}

impl<T: CardTransport> CardActions<T> {
    pub fn with_transport(transport: T, region: &str, mt_region: &str) -> Self {
        CardActions {
            transport,
            chatsvc_base: chatsvc_base(region),
            fallback_chatsvc_base: chatsvc_base(FALLBACK_INVOKE_REGION),
            mt_base: format!("https://teams.cloud.microsoft/api/mt/{mt_region}/beta"),
            mt_region: mt_region.to_owned(),
        }
    }

    pub fn invoke_url(&self, bot_id: &str) -> String {
        invoke_url(&self.chatsvc_base, bot_id)
    }

    pub fn entitlements_url(&self, chat_id: &str) -> String {
        format!(
            "{}/chats/{}/apps/chatentitlements",
            self.mt_base,
            encode(chat_id)
        )
    }

    pub fn user_apps_url(&self) -> String {
        format!("{}/users/apps/aggregatedEntitlements", self.mt_base)
    }

    pub async fn invoke(&self, invoke: InvokeRequest) -> Result<InvokeResponse> {
        Ok(parse_invoke_response(&self.ask_bot(invoke).await?))
    }

    /// One step of a message extension: a search, a picked result or an action's dialog.
    pub async fn ask_extension(&self, invoke: InvokeRequest) -> Result<ExtensionAnswer> {
        Ok(parse_answer(&self.ask_bot(invoke).await?))
    }

    async fn ask_bot(&self, invoke: InvokeRequest) -> Result<Value> {
        let body = invoke_body(&invoke);
        let mut answer = self.post(&self.invoke_url(&invoke.bot_id), &body).await?;
        if answer.status == 404 && self.fallback_chatsvc_base != self.chatsvc_base {
            let url = invoke_url(&self.fallback_chatsvc_base, &invoke.bot_id);
            answer = self.post(&url, &body).await?;
        }
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                "chatsvc",
                answer.body,
            )));
        }
        Ok(answer.body)
    }

    pub async fn chat_apps(&self, chat_id: &str) -> Result<Vec<ChatApp>> {
        let body = self
            .read_apps(
                Request::get(self.entitlements_url(chat_id)),
                "chatentitlements",
            )
            .await?;
        parse_chat_apps(&body)
    }

    pub async fn installed_apps(&self, chat_id: &str) -> Result<Vec<ChatApp>> {
        let request = Request::get(self.entitlements_url(chat_id));
        parse_installed_apps(&self.read_apps(request, "chatentitlements").await?)
    }

    /// Whether the chat gave the app this resource-specific permission.
    pub async fn has_permission(&self, chat_id: &str, app_id: &str, name: &str) -> Result<bool> {
        let request = Request::get(self.entitlements_url(chat_id));
        let body = self.read_apps(request, "chatentitlements").await?;
        Ok(permission_given(&body, app_id, name))
    }

    /// Removes a bot's app from the chat, the way Teams web does when an agent is removed from
    /// the members list: a capture shows `DELETE .../apps/entitlements/{id}` with no body, where
    /// the id is the app's entry in the chat's entitlements. An agent without an app entitlement
    /// in this chat (such as a newer agent with an account of its own) is an error, not a guess
    /// at the person-removal request.
    pub async fn remove_bot_app(&self, chat_id: &str, bot_id: &str) -> Result<()> {
        let body = self
            .read_apps(
                Request::get(self.entitlements_url(chat_id)),
                "chatentitlements",
            )
            .await?;
        let entitlement = bot_entitlement_id(&body, bot_id).ok_or(Error::NoAgentEntitlement)?;
        self.remove_app(chat_id, &entitlement).await
    }

    /// Removes an app from the chat for everybody in it.
    pub async fn remove_app(&self, chat_id: &str, app_id: &str) -> Result<()> {
        let url = format!(
            "{}/chats/{}/apps/entitlements/{}",
            self.mt_base,
            encode(chat_id),
            encode(app_id)
        );
        let answer = self
            .transport
            .send(Request::delete(url), spaces_scope())
            .await?;
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                "entitlements",
                answer.body,
            )));
        }
        Ok(())
    }

    /// Removes a group chat's picture, the way Teams web does with "Restore default avatar":
    /// a capture shows `DELETE .../beta/threads/{id}/properties/picture` with no body.
    pub async fn remove_chat_picture(&self, chat_id: &str) -> Result<()> {
        let answer = self
            .transport
            .send(
                remove_picture_request(&self.mt_region, chat_id),
                spaces_scope(),
            )
            .await?;
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                "picture",
                answer.body,
            )));
        }
        Ok(())
    }

    /// Apps installed for the user, such as a bot an admin installed in personal scope: the chat's own list leaves those out.
    pub async fn user_apps(&self) -> Result<Vec<ChatApp>> {
        let request = Request::with_body(Method::Post, self.user_apps_url(), json!([]));
        let body = self.read_apps(request, "aggregatedEntitlements").await?;
        parse_user_apps(&body)
    }

    /// Apps added to a team. Teams reads the bots for the `@` picker of its channels from here.
    pub async fn team_apps(&self, team_thread_id: &str) -> Result<Vec<ChatApp>> {
        let url = format!("{}/teams/apps/aggregatedEntitlements", self.mt_base);
        let request = Request::with_body(Method::Post, url, json!([team_thread_id]));
        let body = self.read_apps(request, "aggregatedEntitlements").await?;
        parse_team_apps(&body, team_thread_id)
    }

    async fn read_apps(&self, request: Request, endpoint: &str) -> Result<Value> {
        let answer = self.transport.send(request, spaces_scope()).await?;
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                endpoint,
                answer.body,
            )));
        }
        Ok(answer.body)
    }

    async fn post(&self, url: &str, body: &Value) -> Result<ApiResponse> {
        let mut request = Request::with_body(Method::Post, url, body.clone()).with_body_token(
            SPACES,
            SPACES_SCOPE,
            TOKEN_PLACEHOLDER,
        );
        request.headers = vec![
            ("x-ms-migration".to_owned(), "True".to_owned()),
            ("behavioroverride".to_owned(), "redirectAs404".to_owned()),
            ("content-type".to_owned(), "application/json".to_owned()),
        ];
        self.transport.send(request, messages_scope()).await
    }
}

fn chatsvc_base(region: &str) -> String {
    format!("https://teams.cloud.microsoft/api/chatsvc/{region}/v1/agents")
}

fn invoke_url(base: &str, bot_id: &str) -> String {
    format!("{base}/{}/invoke", encode(&bot_mri(bot_id)))
}

pub fn invoke_body(invoke: &InvokeRequest) -> Value {
    let mut body = serde_json::Map::new();
    // `name` stays the first key of a named invoke.
    if let Some(name) = &invoke.name {
        body.insert("name".to_owned(), json!(name));
    }
    let rest = json!({
        "appId": invoke.app_id,
        "value": invoke.value,
        "imdisplayname": invoke.display_name,
        "userAadToken": TOKEN_PLACEHOLDER,
        "conversation": {"id": invoke.conversation_id},
    });
    if let Value::Object(rest) = rest {
        body.extend(rest);
    }
    if let Some(server_message_id) = &invoke.server_message_id {
        body.insert("messageType".to_owned(), json!(CARD_MESSAGE_TYPE));
        body.insert("serverMessageId".to_owned(), json!(server_message_id));
    }
    if let Some(client_message_id) = &invoke.client_message_id {
        body.insert("clientMessageId".to_owned(), json!(client_message_id));
    }
    Value::Object(body)
}

pub fn parse_invoke_response(body: &Value) -> InvokeResponse {
    let Some(object) = body.as_object() else {
        return InvokeResponse::Empty;
    };
    if let Some(task) = object.get("task") {
        return parse_task(task);
    }
    let status_code = object.get("statusCode").and_then(Value::as_u64);
    let value = object.get("value");
    if let Some(status_code) = status_code.filter(|code| *code >= ERROR_STATUS_FLOOR) {
        return InvokeResponse::Failed {
            status_code: status_code as u16,
            message: value.map(text_of).unwrap_or_default(),
        };
    }
    match object.get("type").and_then(Value::as_str) {
        Some(ADAPTIVE_CARD_TYPE) => value
            .map(|card| InvokeResponse::Card(card.clone()))
            .unwrap_or(InvokeResponse::Empty),
        Some(MESSAGE_TYPE) => InvokeResponse::Message(value.map(text_of).unwrap_or_default()),
        Some(SEARCH_RESPONSE_TYPE) => InvokeResponse::Search(value.cloned().unwrap_or(Value::Null)),
        _ => InvokeResponse::Empty,
    }
}

pub(crate) fn parse_task(task: &Value) -> InvokeResponse {
    let value = task.get("value");
    match task.get("type").and_then(Value::as_str) {
        Some("message") => InvokeResponse::Task(TaskResponse::Message(
            value.map(text_of).unwrap_or_default(),
        )),
        Some("continue") => {
            let Some(value) = value else {
                return InvokeResponse::Empty;
            };
            let content = match value.get("card") {
                Some(card) => TaskContent::Card(card_content(card)),
                None => match value.get("url").and_then(Value::as_str) {
                    Some(url) => TaskContent::Url {
                        url: url.to_owned(),
                        fallback_url: value
                            .get("fallbackUrl")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    },
                    None => return InvokeResponse::Empty,
                },
            };
            InvokeResponse::Task(TaskResponse::Continue(TaskContinue {
                title: value
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                width: dimension(value.get("width")),
                height: dimension(value.get("height")),
                content,
            }))
        }
        _ => InvokeResponse::Empty,
    }
}

/// A dialog's width or height as the app asked: pixels, or a share of the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogLength {
    Pixels(u32),
    Small,
    Medium,
    Large,
}

impl DialogLength {
    /// Teams: small, medium and large take 20, 50 and 60 percent of the window's width.
    pub fn width_in(self, window: f32) -> f32 {
        self.resolve(window, [0.2, 0.5, 0.6])
    }

    /// Teams: small, medium and large take 20, 50 and 66 percent of the window's height.
    pub fn height_in(self, window: f32) -> f32 {
        self.resolve(window, [0.2, 0.5, 0.66])
    }

    fn resolve(self, window: f32, shares: [f32; 3]) -> f32 {
        match self {
            DialogLength::Pixels(pixels) => pixels as f32,
            DialogLength::Small => (window * shares[0]).round(),
            DialogLength::Medium => (window * shares[1]).round(),
            DialogLength::Large => (window * shares[2]).round(),
        }
    }
}

fn dimension(value: Option<&Value>) -> Option<DialogLength> {
    match value? {
        Value::String(size) => match size.to_ascii_lowercase().as_str() {
            "small" => Some(DialogLength::Small),
            "medium" => Some(DialogLength::Medium),
            "large" => Some(DialogLength::Large),
            _ => None,
        },
        value => {
            let pixels = value.as_u64()?;
            u32::try_from(pixels)
                .ok()
                .filter(|pixels| *pixels > 0)
                .map(DialogLength::Pixels)
        }
    }
}

fn card_content(card: &Value) -> Value {
    match card.get("content") {
        Some(Value::String(text)) => serde_json::from_str(text).unwrap_or_else(|_| card.clone()),
        Some(content) => content.clone(),
        None => card.clone(),
    }
}

fn text_of(value: &Value) -> String {
    match value.as_str() {
        Some(text) => text.to_owned(),
        None => value.to_string(),
    }
}

pub fn task_url_allowed(valid_domains: &[String], url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str().filter(|_| parsed.scheme() == "https") else {
        return false;
    };
    valid_domains
        .iter()
        .any(|domain| domain_allows(domain, host))
}

fn domain_allows(domain: &str, host: &str) -> bool {
    let domain = domain
        .trim()
        .trim_start_matches("https://")
        .split(['/', ':'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match domain.strip_prefix("*.") {
        Some(parent) => host
            .strip_suffix(parent)
            .is_some_and(|prefix| prefix.len() > 1 && prefix.ends_with('.')),
        None => !domain.is_empty() && host == domain,
    }
}

/// The states an app entitlement in a chat can be in while the app is there to remove.
/// A capture of Teams web removing a bot deleted an `InstalledAndHidden` entitlement, among
/// dozens in other states (`InstalledAndPermanent`, `PreConsented`, `HiddenFromAppStore`, ...).
const INSTALLED_IN_CHAT: [&str; 5] = [
    "Installed",
    "InstalledAndHidden",
    "AdminPreInstalled",
    "InstalledAndFavorited",
    "InstalledAndDeprecated",
];

/// The entitlement to delete to remove `bot_id`'s app from a chat. Several definitions can
/// name the same bot; the one to delete is an entitlement of such an app in an installed
/// state, not merely the first definition that names the bot.
pub fn bot_entitlement_id(body: &Value, bot_id: &str) -> Option<String> {
    let definitions = body.pointer("/value/definitions")?.as_array()?;
    let app_ids: Vec<&str> = definitions
        .iter()
        .filter(|definition| {
            definition
                .get("bots")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|bot| bot.get("id")?.as_str())
                .any(|known| bot_guid(known).eq_ignore_ascii_case(bot_guid(bot_id)))
        })
        .filter_map(|definition| definition.get("id")?.as_str())
        .collect();
    let entitlements = body.pointer("/value/entitlements")?.as_array()?;
    entitlements.iter().find_map(|entry| {
        let id = entry.get("id")?.as_str()?;
        let state = entry.get("state")?.as_str()?;
        (INSTALLED_IN_CHAT.contains(&state)
            && app_ids.iter().any(|app| app.eq_ignore_ascii_case(id)))
        .then(|| id.to_owned())
    })
}

/// The apps in an answer of the chat app list, none when it has another shape.
pub fn apps_in_answer(body: &Value) -> Vec<ChatApp> {
    parse_chat_apps(body).unwrap_or_default()
}

pub fn parse_chat_apps(body: &Value) -> Result<Vec<ChatApp>> {
    let definitions = body
        .pointer("/value/definitions")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::UnexpectedAnswer("no app definitions".into()))?;
    Ok(definitions.iter().filter_map(parse_app).collect())
}

/// The states with which Teams lists an app under "Manage apps" of a chat.
const LISTED_IN_CHAT: [&str; 3] = ["Installed", "AdminPreInstalled", "InstalledAndFavorited"];

/// The apps that stand in the chat, by name.
pub fn parse_installed_apps(body: &Value) -> Result<Vec<ChatApp>> {
    let entitlements = body["value"]["entitlements"].as_array();
    let listed: Vec<&str> = (entitlements.into_iter().flatten())
        .filter(|entry| (entry["state"].as_str()).is_some_and(|it| LISTED_IN_CHAT.contains(&it)))
        .filter_map(|entry| entry["id"].as_str())
        .collect();
    let mut apps = parse_chat_apps(body)?;
    apps.retain(|app| (listed.iter()).any(|id| id.eq_ignore_ascii_case(&app.app_id)));
    apps.sort_by_cached_key(|app| app.name.to_lowercase());
    Ok(apps)
}

fn permission_given(body: &Value, app_id: &str, name: &str) -> bool {
    let entitlements = body["value"]["entitlements"].as_array();
    let entry = entitlements.into_iter().flatten().find(|entry| {
        (entry["id"].as_str()).is_some_and(|id| id.eq_ignore_ascii_case(app_id))
            && (entry["state"].as_str()).is_some_and(|it| INSTALLED_IN_CHAT.contains(&it))
    });
    let given = entry
        .and_then(|entry| entry["authorization"]["permissions"]["resourceSpecific"].as_array());
    (given.into_iter().flatten()).any(|it| it["name"] == name && it["type"] == "Delegated")
}

/// The user's apps arrive keyed by app id instead of as a list.
pub fn parse_user_apps(body: &Value) -> Result<Vec<ChatApp>> {
    let definitions = body
        .pointer("/value/definitions")
        .and_then(Value::as_object)
        .ok_or_else(|| Error::UnexpectedAnswer("no app definitions".into()))?;
    Ok(definitions.values().filter_map(parse_app).collect())
}

/// The states Teams counts as installed in a team.
const INSTALLED_IN_TEAM: [&str; 3] = ["Installed", "AdminPreInstalled", "InstalledAndFavorited"];

/// Like the user's apps, with one entry per team that says whether each app is still installed.
fn parse_team_apps(body: &Value, team_thread_id: &str) -> Result<Vec<ChatApp>> {
    let removed: Vec<&str> = body["value"]["teamsEntitlements"][team_thread_id]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| {
            entry["state"]
                .as_str()
                .is_some_and(|state| !INSTALLED_IN_TEAM.contains(&state))
        })
        .filter_map(|entry| entry["id"].as_str().or(entry["appId"].as_str()))
        .collect();
    let mut apps = parse_user_apps(body)?;
    apps.retain(|app| !removed.contains(&app.app_id.as_str()));
    for app in &mut apps {
        let bots = &body["value"]["definitions"][&app.app_id]["bots"];
        app.bot_ids.retain(|bot_id| works_in_team(bots, bot_id));
    }
    Ok(apps)
}

fn works_in_team(bots: &Value, bot_id: &str) -> bool {
    let mut listed = bots.as_array().into_iter().flatten();
    listed.any(|bot| {
        bot["id"] == bot_id
            && bot["scopes"].as_array().is_none_or(|scopes| {
                let mut scopes = scopes.iter().filter_map(Value::as_str);
                scopes.any(|scope| scope.eq_ignore_ascii_case("team"))
            })
    })
}

pub(crate) fn parse_app(definition: &Value) -> Option<ChatApp> {
    let text = |key: &str| {
        definition
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    Some(ChatApp {
        app_id: text("id")?,
        name: text("name")?,
        short_description: text("shortDescription"),
        bot_ids: definition
            .get("bots")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|bot| bot.get("id")?.as_str().map(str::to_owned))
            .collect(),
        icon_url: text("largeImageUrl").or_else(|| text("smallImageUrl")),
        accent_color: text("accentColor"),
        web_application_resource: definition
            .pointer("/webApplicationInfo/resource")
            .and_then(Value::as_str)
            .map(str::to_owned),
        valid_domains: definition
            .get("validDomains")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|domain| domain.as_str().map(str::to_owned))
            .collect(),
        tabs: definition
            .get("staticTabs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(parse_tab)
            .collect(),
        commands: app_commands(definition),
    })
}

fn parse_tab(tab: &Value) -> Option<AppTab> {
    Some(AppTab {
        entity_id: tab.get("entityId")?.as_str()?.to_owned(),
        content_url: tab.get("contentUrl")?.as_str()?.to_owned(),
        scopes: tab
            .get("scopes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|scope| scope.as_str().map(str::to_owned))
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_app_names_its_own_pages() {
        let definition = serde_json::json!({
            "id": "app-1",
            "name": "Reports",
            "staticTabs": [
                {"entityId": "home", "contentUrl": "https://app.example/?t={theme}", "scopes": ["Personal"]},
                {"entityId": "about", "scopes": ["Personal"]},
            ],
        });
        let app = super::parse_app(&definition).expect("an app");
        let home = super::AppTab {
            entity_id: "home".into(),
            content_url: "https://app.example/?t={theme}".into(),
            scopes: vec!["Personal".into()],
        };
        assert_eq!(app.tabs, [home], "a page without an address is left out");
    }

    use super::ChatApp;

    #[test]
    fn only_the_apps_own_sso_resource_is_offered() {
        let app = |resource: &str| ChatApp {
            short_description: None,
            app_id: "a".into(),
            name: "Bot".into(),
            bot_ids: vec!["28:11111111-2222-3333-4444-555555555555".into()],
            icon_url: None,
            accent_color: None,
            web_application_resource: Some(resource.into()),
            valid_domains: vec!["*.bot.example".into()],
            tabs: Vec::new(),
            commands: Vec::new(),
        };
        let page = "https://tasks.bot.example/dialog";
        for own in [
            "api://tasks.bot.example/app-1",
            "api://sso.bot.example/app-1",
            "api://botid-11111111-2222-3333-4444-555555555555",
        ] {
            assert_eq!(app(own).own_sso_resource(page).as_deref(), Some(own));
        }
        for foreign in [
            "api://other.example/app-2",
            "api://botid-99999999-2222-3333-4444-555555555555",
            "https://graph.microsoft.com",
        ] {
            assert_eq!(app(foreign).own_sso_resource(page), None, "{foreign}");
        }
    }

    use std::sync::Mutex;

    use session::IC3;

    use super::*;

    struct Canned {
        answers: Mutex<Vec<(u16, Value)>>,
        sent: Mutex<Vec<(Request, Scope)>>,
    }

    impl CardTransport for Canned {
        async fn send(&self, request: Request, scope: Scope) -> Result<ApiResponse> {
            self.sent.lock().unwrap().push((request, scope));
            let (status, body) = self.answers.lock().unwrap().remove(0);
            Ok(ApiResponse {
                status,
                body,
                retry_after: None,
            })
        }
    }

    fn canned(answers: Vec<(u16, Value)>) -> CardActions<Canned> {
        CardActions::with_transport(
            Canned {
                answers: Mutex::new(answers),
                sent: Mutex::new(Vec::new()),
            },
            "emea",
            "emea",
        )
    }

    #[test]
    fn an_unnamed_invoke_body_has_no_name_key() {
        let request = InvokeRequest {
            name: None,
            value: json!({"data": {"Type": "QuickPoll.SubmitVote"}, "choice": "a"}),
            ..sample_request()
        };
        let body = invoke_body(&request);
        assert!(body.get("name").is_none());
        assert_eq!(body["value"]["choice"], "a");
        assert_eq!(body["appId"], "app-1");
    }

    fn sample_request() -> InvokeRequest {
        InvokeRequest {
            bot_id: "0000aaaa-0000-0000-0000-000000000001".into(),
            app_id: "app-1".into(),
            name: Some("messageback".into()),
            value: json!({"type": "unwatch", "page": "p1"}),
            display_name: "Test User".into(),
            server_message_id: Some("1700000000001".into()),
            client_message_id: None,
            conversation_id: "19:chat@unq.gbl.spaces".into(),
        }
    }

    fn entitlements() -> Value {
        json!({"value": {"entitlements": [
            {"id": "app-1", "state": "InstalledAndHidden"},
            {"id": "app-2", "state": "Installed"}
        ], "definitions": [
            {
                "id": "app-1",
                "name": "Wiki Bot",
                "shortDescription": "Finds wiki pages",
                "smallImageUrl": "https://cdn.example/small.png",
                "largeImageUrl": "https://cdn.example/large.png",
                "accentColor": "#0052CC",
                "bots": [{"id": "0000aaaa-0000-0000-0000-000000000001"}],
                "webApplicationInfo": {"id": "web-1", "resource": "https://bot.example"}
            },
            {"id": "app-2", "name": "Tabs Only"},
            {"name": "No Id"}
        ]}})
    }

    #[tokio::test]
    async fn invoke_posts_to_the_bot_with_the_card_body() {
        let actions = canned(vec![(200, Value::Null)]);
        let response = actions.invoke(sample_request()).await.unwrap();
        assert_eq!(response, InvokeResponse::Empty);
        let sent = actions.transport.sent.lock().unwrap();
        let (request, scope) = &sent[0];
        assert_eq!(
            request.url,
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/agents/28%3A0000aaaa-0000-0000-0000-000000000001/invoke"
        );
        assert_eq!(scope.resource, IC3);
        assert!(
            request
                .headers
                .contains(&("x-ms-migration".into(), "True".into()))
        );
        assert!(
            request
                .headers
                .contains(&("behavioroverride".into(), "redirectAs404".into()))
        );
        assert_eq!(request.body_tokens[0].resource, SPACES);
        let body = request.body.as_ref().unwrap();
        assert_eq!(body["name"], "messageback");
        assert_eq!(body["appId"], "app-1");
        assert_eq!(body["messageType"], "RichText/Media_Card");
        assert_eq!(body["value"]["type"], "unwatch");
        assert_eq!(body["serverMessageId"], "1700000000001");
        assert_eq!(body["conversation"]["id"], "19:chat@unq.gbl.spaces");
        assert_eq!(body["userAadToken"], request.body_tokens[0].placeholder);
        assert!(body.get("clientMessageId").is_none());
    }

    #[tokio::test]
    async fn an_invoke_body_has_the_placeholder_once_unless_the_card_carries_it() {
        let actions = canned(vec![(200, Value::Null), (200, Value::Null)]);
        // A bot controls the card's data, so it can put the placeholder there.
        let from_bot = InvokeRequest {
            value: json!({"action": {"type": "Action.Execute", "data": {"x": TOKEN_PLACEHOLDER}}}),
            ..sample_request()
        };
        actions.invoke(sample_request()).await.unwrap();
        actions.invoke(from_bot).await.unwrap();
        let sent = actions.transport.sent.lock().unwrap();
        assert!(sent[0].0.token_placeholders_unambiguous());
        // Session::batch refuses such a request before the page fills in any placeholder.
        assert!(!sent[1].0.token_placeholders_unambiguous());
    }

    #[tokio::test]
    async fn invoke_keeps_a_known_client_message_id() {
        let actions = canned(vec![(200, Value::Null)]);
        let request = InvokeRequest {
            client_message_id: Some("client-1".into()),
            ..sample_request()
        };
        actions.invoke(request).await.unwrap();
        let sent = actions.transport.sent.lock().unwrap();
        assert_eq!(
            sent[0].0.body.as_ref().unwrap()["clientMessageId"],
            "client-1"
        );
    }

    #[tokio::test]
    async fn invoke_retries_a_missing_route_in_the_fallback_region() {
        let actions = canned(vec![(404, Value::Null), (200, Value::Null)]);
        actions.invoke(sample_request()).await.unwrap();
        let sent = actions.transport.sent.lock().unwrap();
        assert!(sent[1].0.url.contains("/chatsvc/de/"));
    }

    #[tokio::test]
    async fn invoke_failure_is_an_error_without_retry() {
        let actions = canned(vec![(500, json!({"message": "boom"}))]);
        assert!(actions.invoke(sample_request()).await.is_err());
        assert_eq!(actions.transport.sent.lock().unwrap().len(), 1);
    }

    #[test]
    fn empty_and_unknown_answers_are_empty() {
        assert_eq!(parse_invoke_response(&Value::Null), InvokeResponse::Empty);
        assert_eq!(parse_invoke_response(&json!("")), InvokeResponse::Empty);
        assert_eq!(
            parse_invoke_response(&json!({"other": 1})),
            InvokeResponse::Empty
        );
    }

    fn app_with_domains(domains: &[&str]) -> ChatApp {
        ChatApp {
            app_id: "a".into(),
            name: "A".into(),
            short_description: None,
            bot_ids: Vec::new(),
            icon_url: None,
            accent_color: None,
            web_application_resource: None,
            valid_domains: domains.iter().map(|domain| (*domain).to_owned()).collect(),
            tabs: Vec::new(),
            commands: Vec::new(),
        }
    }

    #[test]
    fn task_dialog_urls_need_https_and_a_valid_domain() {
        let app = app_with_domains(&["bot.example", "*.contoso.com", "https://tabs.example/app"]);
        assert!(app.allows_task_url("https://bot.example/task"));
        assert!(app.allows_task_url("https://eu.contoso.com/x"));
        assert!(app.allows_task_url("https://tabs.example/app/x"));
        assert!(!app.allows_task_url("https://contoso.com.evil.example/"));
        assert!(!app.allows_task_url("https://evil.example/"));
        assert!(!app.allows_task_url("javascript:alert(document.cookie)"));
        assert!(!app.allows_task_url("http://bot.example/task"));
        let open = app_with_domains(&[]);
        assert!(!open.allows_task_url("https://anything.example/"));
        assert!(!open.allows_task_url("javascript:alert(1)"));
        assert!(!open.allows_task_url("data:text/html,x"));
    }

    #[test]
    fn task_with_a_url() {
        let response = parse_invoke_response(&json!({
            "responseType": "task",
            "task": {"type": "continue", "value": {
                "url": "https://bot.example/task", "fallbackUrl": "https://bot.example/fallback",
                "height": 380, "width": 620, "title": "Settings"
            }}
        }));
        assert_eq!(
            response,
            InvokeResponse::Task(TaskResponse::Continue(TaskContinue {
                title: Some("Settings".into()),
                width: Some(DialogLength::Pixels(620)),
                height: Some(DialogLength::Pixels(380)),
                content: TaskContent::Url {
                    url: "https://bot.example/task".into(),
                    fallback_url: Some("https://bot.example/fallback".into()),
                },
            }))
        );
    }

    #[test]
    fn task_with_a_card_attachment() {
        let response = parse_invoke_response(&json!({
            "task": {"type": "continue", "value": {
                "size": "medium",
                "card": {"contentType": "application/vnd.microsoft.card.adaptive", "content": {"type": "AdaptiveCard"}}
            }}
        }));
        let InvokeResponse::Task(TaskResponse::Continue(task)) = response else {
            panic!("expected a continue task");
        };
        assert_eq!(
            task.content,
            TaskContent::Card(json!({"type": "AdaptiveCard"}))
        );
        assert_eq!(task.width, None);
    }

    #[test]
    fn a_task_may_ask_for_a_preset_size() {
        let response = parse_invoke_response(&json!({
            "task": {"type": "continue", "value": {
                "width": "medium", "height": "Large", "url": "https://bot.example/task"
            }}
        }));
        let InvokeResponse::Task(TaskResponse::Continue(task)) = response else {
            panic!("expected a continue task");
        };
        assert_eq!(task.width, Some(DialogLength::Medium));
        assert_eq!(task.height, Some(DialogLength::Large));
    }

    #[test]
    fn preset_sizes_take_the_teams_share_of_the_window() {
        assert_eq!(DialogLength::Small.width_in(1000.), 200.);
        assert_eq!(DialogLength::Medium.width_in(1000.), 500.);
        assert_eq!(DialogLength::Large.width_in(1000.), 600.);
        assert_eq!(DialogLength::Small.height_in(1000.), 200.);
        assert_eq!(DialogLength::Medium.height_in(1000.), 500.);
        assert_eq!(DialogLength::Large.height_in(1000.), 660.);
        assert_eq!(DialogLength::Pixels(420).width_in(1000.), 420.);
    }

    #[test]
    fn task_message_and_unusable_continue() {
        assert_eq!(
            parse_invoke_response(&json!({"task": {"type": "message", "value": "Done"}})),
            InvokeResponse::Task(TaskResponse::Message("Done".into()))
        );
        assert_eq!(
            parse_invoke_response(&json!({"task": {"type": "continue", "value": {}}})),
            InvokeResponse::Empty
        );
    }

    #[test]
    fn search_answers_carry_the_results_value() {
        let value = json!({"results": [{"title": "Ada", "value": "ada"}]});
        assert_eq!(
            parse_invoke_response(&json!({
                "type": "application/vnd.microsoft.search.searchResponse",
                "value": value
            })),
            InvokeResponse::Search(value)
        );
    }

    #[test]
    fn universal_action_answers() {
        assert_eq!(
            parse_invoke_response(&json!({
                "statusCode": 200,
                "type": "application/vnd.microsoft.card.adaptive",
                "value": {"type": "AdaptiveCard"}
            })),
            InvokeResponse::Card(json!({"type": "AdaptiveCard"}))
        );
        assert_eq!(
            parse_invoke_response(&json!({
                "statusCode": 200,
                "type": "application/vnd.microsoft.activity.message",
                "value": "Saved"
            })),
            InvokeResponse::Message("Saved".into())
        );
        assert_eq!(
            parse_invoke_response(&json!({"statusCode": 500, "type": "x", "value": "Broken"})),
            InvokeResponse::Failed {
                status_code: 500,
                message: "Broken".into()
            }
        );
    }

    #[tokio::test]
    async fn chat_apps_use_the_spaces_scope_and_parse_definitions() {
        let actions = canned(vec![(200, entitlements())]);
        let apps = actions.chat_apps("19:chat@unq.gbl.spaces").await.unwrap();
        assert_eq!(apps.len(), 2);
        let wiki = &apps[0];
        assert_eq!(wiki.name, "Wiki Bot");
        assert_eq!(wiki.short_description.as_deref(), Some("Finds wiki pages"));
        assert_eq!(
            wiki.icon_url.as_deref(),
            Some("https://cdn.example/large.png")
        );
        assert_eq!(wiki.accent_color.as_deref(), Some("#0052CC"));
        assert_eq!(
            wiki.web_application_resource.as_deref(),
            Some("https://bot.example")
        );
        assert!(wiki.has_bot("0000AAAA-0000-0000-0000-000000000001"));
        assert!(wiki.has_bot("28:0000aaaa-0000-0000-0000-000000000001"));
        assert!(!apps[1].has_bot("0000aaaa-0000-0000-0000-000000000001"));
        let sent = actions.transport.sent.lock().unwrap();
        assert_eq!(
            sent[0].0.url,
            "https://teams.cloud.microsoft/api/mt/emea/beta/chats/19%3Achat%40unq.gbl.spaces/apps/chatentitlements"
        );
        assert_eq!(sent[0].1, spaces_scope());
    }

    #[tokio::test]
    async fn user_apps_post_an_empty_list_and_read_the_keyed_definitions() {
        let actions = canned(vec![(
            200,
            json!({"value": {
                "definitions": {
                    "app-1": {
                        "id": "app-1",
                        "name": "Notices",
                        "bots": [{"id": "0000aaaa-0000-0000-0000-000000000001", "scopes": ["Personal"]}]
                    },
                    "app-2": {"name": "No Id"}
                },
                "userEntitlements": {"user-1": [{"id": "app-1", "state": "AdminPreInstalled"}]}
            }}),
        )]);
        let apps = actions.user_apps().await.unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].app_id, "app-1");
        assert!(apps[0].has_bot("28:0000aaaa-0000-0000-0000-000000000001"));
        let sent = actions.transport.sent.lock().unwrap();
        let (request, scope) = &sent[0];
        assert_eq!(request.method, Method::Post);
        assert_eq!(
            request.url,
            "https://teams.cloud.microsoft/api/mt/emea/beta/users/apps/aggregatedEntitlements"
        );
        assert_eq!(request.body, Some(json!([])));
        assert_eq!(*scope, spaces_scope());
    }

    #[tokio::test]
    async fn team_apps_are_the_installed_ones_with_the_bots_that_work_in_a_team() {
        const TEAM: &str = "19:team@thread.tacv2";
        let app = |id: &str, scope: &str| json!({"id": id, "name": id, "bots": [{"id": format!("bot-{id}"), "scopes": [scope]}]});
        let actions = canned(vec![(
            200,
            json!({"value": {
                "definitions": {
                    "helper": app("helper", "Team"),
                    "notes": app("notes", "Personal"),
                    "old": app("old", "Team"),
                },
                "teamsEntitlements": {TEAM: [
                    {"id": "helper", "state": "Installed"},
                    {"id": "notes", "state": "InstalledAndFavorited"},
                    {"id": "old", "state": "Uninstalled"},
                ]},
            }}),
        )]);
        let apps = actions.team_apps(TEAM).await.unwrap();
        let bots: Vec<_> = apps
            .iter()
            .map(|app| (app.app_id.as_str(), app.bot_ids.clone()))
            .collect();
        assert_eq!(
            bots,
            [("helper", vec!["bot-helper".to_owned()]), ("notes", vec![])]
        );
        let sent = actions.transport.sent.lock().unwrap();
        assert_eq!(
            sent[0].0.url,
            "https://teams.cloud.microsoft/api/mt/emea/beta/teams/apps/aggregatedEntitlements"
        );
        assert_eq!(sent[0].0.body, Some(json!([TEAM])));
    }

    #[tokio::test]
    async fn removing_a_bot_deletes_its_app_entitlement() {
        let actions = canned(vec![(200, entitlements()), (200, Value::Null)]);
        actions
            .remove_bot_app(
                "19:group@thread.v2",
                "28:0000AAAA-0000-0000-0000-000000000001",
            )
            .await
            .unwrap();
        let sent = actions.transport.sent.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[1].0.method, Method::Delete);
        assert_eq!(
            sent[1].0.url,
            "https://teams.cloud.microsoft/api/mt/emea/beta/chats/19%3Agroup%40thread.v2/apps/entitlements/app-1"
        );
        assert_eq!(sent[1].0.body, None);
        assert_eq!(sent[1].1, spaces_scope());
    }

    #[tokio::test]
    async fn a_bot_without_an_entitlement_is_not_removed_by_guessing() {
        let actions = canned(vec![(200, entitlements())]);
        let error = actions
            .remove_bot_app(
                "19:group@thread.v2",
                "28:99999999-0000-0000-0000-000000000001",
            )
            .await
            .unwrap_err();
        assert!(matches!(error, Error::NoAgentEntitlement));
        // Only the entitlements read went out; no delete followed it.
        assert_eq!(actions.transport.sent.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn removing_a_bot_skips_definitions_without_an_installed_entitlement() {
        // The same bot named by two definitions: the first app has no entitlement in the
        // chat, the second is installed; the delete must name the second.
        let body = json!({"value": {"entitlements": [
            {"id": "app-2", "state": "InstalledAndHidden"}
        ], "definitions": [
            {"id": "app-1", "name": "Same Bot, Other App",
             "bots": [{"id": "28:0000AAAA-0000-0000-0000-000000000001"}]},
            {"id": "app-2", "name": "Wiki Bot",
             "bots": [{"id": "0000aaaa-0000-0000-0000-000000000001"}]}
        ]}});
        let actions = canned(vec![(200, body), (200, Value::Null)]);
        actions
            .remove_bot_app(
                "19:group@thread.v2",
                "28:0000aaaa-0000-0000-0000-000000000001",
            )
            .await
            .unwrap();
        let sent = actions.transport.sent.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert!(sent[1].0.url.ends_with("/apps/entitlements/app-2"));
    }

    #[test]
    fn an_app_that_is_only_offered_in_the_chat_is_not_the_one_to_remove() {
        let mut body = entitlements();
        let bot = "28:0000AAAA-0000-0000-0000-000000000001";
        assert_eq!(bot_entitlement_id(&body, bot).as_deref(), Some("app-1"));
        body["value"]["entitlements"][0]["state"] = json!("PreConsented");
        assert_eq!(bot_entitlement_id(&body, bot), None);
    }

    #[test]
    fn only_apps_that_stand_in_the_chat_are_listed() {
        let app = |id: &str| json!({"id": id, "name": id});
        let body = json!({"value": {
            "definitions": [app("polls"), app("Agenda"), app("allowed"), app("hidden"), app("gone")],
            "entitlements": [
                {"id": "POLLS", "state": "Installed"},
                {"id": "Agenda", "state": "AdminPreInstalled"},
                {"id": "allowed", "state": "PreConsented"},
                {"id": "hidden", "state": "InstalledAndHidden"},
            ],
        }});
        let found = parse_installed_apps(&body).unwrap();
        let names: Vec<_> = found.iter().map(|app| app.name.as_str()).collect();
        assert_eq!(names, ["Agenda", "polls"]);
    }

    #[test]
    fn a_permission_counts_when_the_chat_gave_it_to_the_app() {
        let name = "OnlineMeeting.ReadBasic.Chat";
        let entry = |id: &str, state: &str, kind: &str| {
            json!({"id": id, "state": state, "authorization": {"permissions": {
                "resourceSpecific": [{"name": name, "type": kind}]}}})
        };
        let body = json!({"value": {"entitlements": [
            entry("agenda", "Installed", "Delegated"),
            entry("bot", "Installed", "Application"),
            entry("offered", "PreConsented", "Delegated"),
            {"id": "plain", "state": "Installed"},
        ]}});
        let given = |app_id| permission_given(&body, app_id, name);
        assert!(given("AGENDA"));
        assert!(!given("bot") && !given("offered") && !given("plain") && !given("other"));
        assert!(!permission_given(&body, "agenda", "ChatMessage.Read.Chat"));
    }

    #[test]
    fn entitlements_without_definitions_are_unexpected() {
        assert!(matches!(
            parse_chat_apps(&json!({"value": {}})),
            Err(Error::UnexpectedAnswer(_))
        ));
    }

    #[test]
    fn bot_ids_convert_both_ways() {
        assert_eq!(bot_mri("abc"), "28:abc");
        assert_eq!(bot_mri("28:abc"), "28:abc");
        assert_eq!(bot_guid("28:abc"), "abc");
    }
}
