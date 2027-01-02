use std::time::Duration;

use chrono::Utc;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Map, Value, json};
use session::{ApiResponse, IC3, Method, Request, Scope, Session};

use crate::error::{Error, Result};
use crate::pins::DEFAULT_REGION;

const MESSAGES_SCOPE: &str = "Teams.AccessAsUser.All";
pub fn messages_scope() -> Scope {
    Scope::new(IC3, MESSAGES_SCOPE)
}

pub const DEFAULT_RETRY_DELAY: Duration = Duration::from_millis(500);

const ENCODE_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversationRef {
    Chat { chat_id: String },
    ChannelRoot { channel_id: String },
    ChannelReply { channel_id: String, root_id: String },
}

impl ConversationRef {
    pub fn chat(chat_id: &str) -> Self {
        ConversationRef::Chat {
            chat_id: chat_id.to_owned(),
        }
    }

    pub fn channel_root(channel_id: &str) -> Self {
        ConversationRef::ChannelRoot {
            channel_id: channel_id.to_owned(),
        }
    }

    pub fn channel_reply(channel_id: &str, root_id: &str) -> Self {
        ConversationRef::ChannelReply {
            channel_id: channel_id.to_owned(),
            root_id: root_id.to_owned(),
        }
    }

    pub fn conversation_id(&self) -> String {
        match self {
            ConversationRef::Chat { chat_id } => chat_id.clone(),
            ConversationRef::ChannelRoot { channel_id } => channel_id.clone(),
            ConversationRef::ChannelReply {
                channel_id,
                root_id,
            } => format!("{channel_id};messageid={root_id}"),
        }
    }
}

/// A channel, not a chat: Teams ids a channel `@thread.tacv2` (older ones `@thread.skype`).
fn is_channel_id(id: &str) -> bool {
    id.ends_with("@thread.tacv2") || id.ends_with("@thread.skype")
}

pub(crate) fn encode(value: &str) -> String {
    utf8_percent_encode(value, ENCODE_COMPONENT).to_string()
}

pub trait MessageTransport {
    fn send(&self, request: Request) -> impl std::future::Future<Output = Result<ApiResponse>>;
}

pub struct SessionMessageTransport {
    session: Session,
    scope: Scope,
}

impl SessionMessageTransport {
    pub fn new(session: &Session) -> Self {
        SessionMessageTransport {
            session: session.clone(),
            scope: messages_scope(),
        }
    }
}

impl MessageTransport for SessionMessageTransport {
    async fn send(&self, request: Request) -> Result<ApiResponse> {
        let request = crate::endpoints::resolve(&self.session)
            .await
            .rewrite_request(request);
        let mut answers = self.session.batch(&[request], &self.scope).await?;
        Ok(answers.remove(0))
    }
}

pub struct Messages<T: MessageTransport = SessionMessageTransport> {
    pub(crate) transport: T,
    pub(crate) base_url: String,
    retry_delay: Duration,
}

impl Messages<SessionMessageTransport> {
    pub fn new(session: &Session) -> Self {
        Self::with_region(session, DEFAULT_REGION)
    }

    pub fn with_region(session: &Session, region: &str) -> Self {
        Messages::with_transport(SessionMessageTransport::new(session), region)
    }
}

impl<T: MessageTransport> Messages<T> {
    pub fn with_transport(transport: T, region: &str) -> Self {
        Messages {
            transport,
            base_url: format!(
                "https://teams.cloud.microsoft/api/chatsvc/{region}/v1/users/ME/conversations"
            ),
            retry_delay: DEFAULT_RETRY_DELAY,
        }
    }

    /// Personal Teams Free chatsvc (`consumer` on `teams.live.com`). Use a page-fetch transport.
    pub fn for_personal(transport: T) -> Self {
        Messages {
            transport,
            base_url: "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations"
                .to_owned(),
            retry_delay: DEFAULT_RETRY_DELAY,
        }
    }

    pub fn with_retry_delay(mut self, retry_delay: Duration) -> Self {
        self.retry_delay = retry_delay;
        self
    }

    pub fn message_url(&self, conversation: &ConversationRef, message_id: &str) -> String {
        format!(
            "{}/{}/messages/{}",
            self.base_url,
            encode(&conversation.conversation_id()),
            encode(message_id)
        )
    }

    pub async fn edit_message(
        &self,
        conversation: &ConversationRef,
        message_id: &str,
        html: &str,
    ) -> Result<()> {
        self.edit_message_with(conversation, message_id, html, &EditChanges::default())
            .await
    }

    /// The PUT replaces all properties: what the message has besides these is read first and sent
    /// again, or its files, cards, links and importance would be gone for everybody.
    /// When it cannot be read nothing is written: an edit that loses a file is worse than none.
    pub async fn edit_message_with(
        &self,
        conversation: &ConversationRef,
        message_id: &str,
        html: &str,
        changes: &EditChanges<'_>,
    ) -> Result<()> {
        let edited = self.edited(conversation, message_id, html, changes).await?;
        self.write_edited(conversation, message_id, &edited).await
    }

    pub async fn write_edited(
        &self,
        conversation: &ConversationRef,
        message_id: &str,
        edited: &EditedMessage,
    ) -> Result<()> {
        let url = self.message_url(conversation, message_id);
        self.put_again(&url, &edited.body).await
    }

    /// The message as an edit that changes nothing.
    pub async fn unchanged(
        &self,
        conversation: &ConversationRef,
        message_id: &str,
    ) -> Result<EditedMessage> {
        let url = self.message_url(conversation, message_id);
        let current = self.current(&url).await?;
        let html = current["content"].as_str().unwrap_or_default();
        let body = edit_body(
            message_id,
            html,
            kept_properties(&current["properties"], html),
        );
        Ok(EditedMessage { current, body })
    }

    /// The message as it is and as it becomes, with nothing written yet.
    pub async fn edited(
        &self,
        conversation: &ConversationRef,
        message_id: &str,
        html: &str,
        changes: &EditChanges<'_>,
    ) -> Result<EditedMessage> {
        let url = self.message_url(conversation, message_id);
        let current = self.current(&url).await?;
        let html = &with_forwards(html, &current);
        let mut body = edit_body(
            message_id,
            html,
            kept_properties(&current["properties"], html),
        );
        let changed = [
            ("mentions", changes.mentions),
            ("subject", changes.subject),
            ("qtdMsgs", changes.qtd_msgs),
            ("importance", changes.importance),
        ];
        for (name, value) in changed {
            if let Some(value) = value {
                body["properties"][name] = json!(value);
            }
        }
        if !(changes.new_files.is_empty() && changes.removed_files.is_empty()) {
            let files = &mut body["properties"]["files"];
            let mut listed: Vec<Value> = match &*files {
                Value::String(text) => serde_json::from_str(text).unwrap_or_default(),
                Value::Array(listed) => listed.clone(),
                _ => Vec::new(),
            };
            listed.retain(|file| {
                !["itemid", "id"]
                    .iter()
                    .filter_map(|name| file[*name].as_str())
                    .any(|id| changes.removed_files.iter().any(|gone| gone == id))
            });
            listed.extend_from_slice(changes.new_files);
            *files = json!(Value::Array(listed).to_string());
        }
        Ok(EditedMessage { current, body })
    }

    /// `cards` is the JSON text of the cards array; Teams web reads each card's `content` as an object.
    pub async fn set_cards(
        &self,
        conversation: &ConversationRef,
        message_id: &str,
        cards: &str,
    ) -> Result<()> {
        let url = format!(
            "{}/properties?name=cards",
            self.message_url(conversation, message_id)
        );
        let body = json!({ "cards": cards });
        self.put_again(&url, &body).await
    }

    pub async fn soft_delete_message(
        &self,
        conversation: &ConversationRef,
        message_id: &str,
    ) -> Result<()> {
        let url = format!(
            "{}?behavior=softDelete",
            self.message_url(conversation, message_id)
        );
        let answer = self.transport.send(Request::delete(&url)).await?;
        ensure_success(&answer)
    }

    pub async fn undelete_message(
        &self,
        conversation: &ConversationRef,
        message_id: &str,
    ) -> Result<()> {
        let url = format!(
            "{}/properties?name=deletetime",
            self.message_url(conversation, message_id)
        );
        let body = json!({"deletetime": null});
        let answer = self
            .transport
            .send(Request::with_body(Method::Delete, &url, body))
            .await?;
        ensure_success(&answer)
    }

    pub async fn set_emotion(
        &self,
        conversation: &ConversationRef,
        message_id: &str,
        key: &str,
    ) -> Result<()> {
        let url = self.emotions_url(conversation, message_id);
        let body = json!({"emotions": {"key": key, "value": Utc::now().timestamp_millis()}});
        self.send_retrying_server_errors(Method::Put, &url, &body)
            .await
    }

    /// Tries `keys` in turn until Teams takes one; only a refused key (400) leads to the next.
    pub async fn set_first_accepted_emotion(
        &self,
        conversation: &ConversationRef,
        message_id: &str,
        keys: &[String],
    ) -> Result<()> {
        let mut refused = Error::UnexpectedAnswer("no reaction key".into());
        for key in keys {
            match self.set_emotion(conversation, message_id, key).await {
                Err(error @ Error::Session(session::Error::Api { status: 400, .. })) => {
                    refused = error;
                }
                outcome => return outcome,
            }
        }
        Err(refused)
    }

    pub async fn unset_emotion(
        &self,
        conversation: &ConversationRef,
        message_id: &str,
        key: &str,
    ) -> Result<()> {
        let url = self.emotions_url(conversation, message_id);
        let body = json!({"emotions": {"key": key}});
        self.send_retrying_server_errors(Method::Delete, &url, &body)
            .await
    }

    pub async fn unset_emotions(
        &self,
        conversation: &ConversationRef,
        message_id: &str,
        keys: &[&str],
    ) -> Result<()> {
        let mut last_error = None;
        let mut any_succeeded = false;
        for key in keys {
            match self.unset_emotion(conversation, message_id, key).await {
                Ok(()) => any_succeeded = true,
                Err(error) => last_error = Some(error),
            }
        }
        match last_error {
            Some(error) if !any_succeeded => Err(error),
            _ => Ok(()),
        }
    }

    /// Answers with the new message id, which chatsvc returns as `OriginalArrivalTime`.
    pub async fn post_message(
        &self,
        conversation: &ConversationRef,
        html: &str,
        display_name: &str,
        properties: &Value,
    ) -> Result<String> {
        let id = new_client_message_id();
        self.post_message_as(&id, conversation, html, display_name, properties)
            .await
    }

    /// `client_message_id` finds the message again when the answer got lost.
    pub async fn post_message_as(
        &self,
        client_message_id: &str,
        conversation: &ConversationRef,
        html: &str,
        display_name: &str,
        properties: &Value,
    ) -> Result<String> {
        let url = format!(
            "{}/{}/messages",
            self.base_url,
            encode(&conversation.conversation_id())
        );
        let mut body = message_body(client_message_id, html, display_name, properties, None);
        // Teams web names the root of a thread in the body as well as in the address. That was
        // captured in channels only; a reply in a chat thread is sent as it was before.
        if let ConversationRef::ChannelReply {
            channel_id,
            root_id,
        } = conversation
            && is_channel_id(channel_id)
        {
            body["replyChainId"] = json!(root_id);
        }
        let answer = self
            .transport
            .send(Request::with_body(Method::Post, &url, body))
            .await?;
        if !answer.is_success() {
            return Err(post_failure(&answer));
        }
        posted_message_id(&answer).ok_or_else(|| {
            Error::UnexpectedAnswer(format!(
                "message post returned HTTP {} without a message id ({})",
                answer.status,
                response_shape(&answer.body)
            ))
        })
    }

    pub async fn send_typing(&self, conversation: &ConversationRef) -> Result<()> {
        let url = format!(
            "{}/{}/messages",
            self.base_url,
            encode(&conversation.conversation_id())
        );
        let answer = self
            .transport
            .send(Request::with_body(Method::Post, &url, typing_body()))
            .await?;
        ensure_success(&answer)
    }

    fn emotions_url(&self, conversation: &ConversationRef, message_id: &str) -> String {
        format!(
            "{}/properties?name=emotions",
            self.message_url(conversation, message_id)
        )
    }

    async fn send_retrying_server_errors(
        &self,
        method: Method,
        url: &str,
        body: &Value,
    ) -> Result<()> {
        let request = || Request::with_body(method, url, body.clone());
        let mut answer = self.transport.send(request()).await?;
        if (500..600).contains(&answer.status) {
            tokio::time::sleep(self.retry_delay).await;
            answer = self.transport.send(request()).await?;
        }
        ensure_success(&answer)
    }

    /// The message as the service has it now.
    pub(crate) async fn current(&self, url: &str) -> Result<Value> {
        let mut answer = self.transport.send(Request::get(url)).await?;
        if answer.status == 404 {
            tokio::time::sleep(self.retry_delay).await;
            answer = self.transport.send(Request::get(url)).await?;
        }
        ensure_success(&answer)?;
        Ok(answer.body)
    }

    /// A message written a moment ago can be unknown for a short time.
    pub(crate) async fn put_again(&self, url: &str, body: &Value) -> Result<()> {
        let mut answer = self.put(url, body).await?;
        if answer.status == 404 {
            tokio::time::sleep(self.retry_delay).await;
            answer = self.put(url, body).await?;
        }
        ensure_success(&answer)
    }

    async fn put(&self, url: &str, body: &Value) -> Result<ApiResponse> {
        self.transport
            .send(Request::with_body(Method::Put, url, body.clone()))
            .await
    }
}

#[derive(Debug, Clone)]
pub struct EditedMessage {
    pub(crate) current: Value,
    pub(crate) body: Value,
}

impl EditedMessage {
    /// Set for a post that is in several channels.
    pub fn cross_post_id(&self) -> Option<String> {
        crate::json_id::id_text(&self.current["properties"]["crossPostId"])
    }
}

/// What an edit writes besides the text. `None` leaves it as it is.
#[derive(Debug, Default)]
pub struct EditChanges<'a> {
    /// The JSON text of the mention entries for the spans in the html.
    pub mentions: Option<&'a str>,
    pub subject: Option<&'a str>,
    pub qtd_msgs: Option<&'a str>,
    /// Empty for a standard message.
    pub importance: Option<&'a str>,
    /// Join the files the message has.
    pub new_files: &'a [Value],
    /// The ids of files that leave the message. They stay where they are stored.
    pub removed_files: &'a [String],
}

pub(crate) fn edit_body(message_id: &str, html: &str, mut properties: Map<String, Value>) -> Value {
    let edited_at = Utc::now().timestamp_millis().to_string();
    properties.insert("edittime".to_owned(), json!(edited_at));
    json!({
        "id": message_id,
        "content": html,
        "messagetype": "RichText/Html",
        "contenttype": "text",
        "properties": properties,
    })
}

/// What a client writes into a message. The service makes the others itself, such as the
/// reactions and the language.
const KEPT_ON_EDIT: [&str; 12] = [
    "importance",
    "subject",
    "title",
    "files",
    "cards",
    "links",
    "formatVariant",
    "crossPostId",
    "isSharedInMain",
    "additionalMessageContext",
    "forwardTemplateId",
    "replyPermission",
];
/// Where a forwarded message comes from. Several have a number behind the name.
const FORWARD_CONTEXT: &str = "originalMessageContext";
const FORWARD_TYPE: &str = "schema.skype.com/Forward";
const MENTION_TYPE: &str = "schema.skype.com/Mention";

pub(crate) fn kept_properties(current: &Value, html: &str) -> Map<String, Value> {
    let kept = |name: &str| {
        KEPT_ON_EDIT.contains(&name)
            || name.starts_with(FORWARD_CONTEXT)
            // For the spans that are still in the text; new ones replace them.
            || (name == "mentions" && html.contains(MENTION_TYPE))
    };
    let current = current.as_object().into_iter().flatten();
    let mut properties: Map<String, Value> = current
        .filter(|(name, value)| kept(name) && !value.is_null())
        .map(|(name, value)| match name.starts_with(FORWARD_CONTEXT) {
            true => (name.clone(), forward_context(value)),
            false => (name.clone(), value.clone()),
        })
        .collect();
    if let Some(links) = properties.get_mut("links") {
        *links = links_in(links, html);
    }
    properties
}

/// The service refuses an edit that leaves out the forwarded message. The cache knows it only as
/// an `<attachment>`, so it goes back as the service has it, below the comment as in Teams.
fn with_forwards(html: &str, current: &Value) -> String {
    let properties = current["properties"].as_object().into_iter().flatten();
    let ids: Vec<String> = properties
        .filter(|(name, _)| name.starts_with(FORWARD_CONTEXT))
        .filter_map(|(_, context)| crate::id_text(&forward_context(context)["messageId"]))
        .collect();
    if ids.is_empty() || html.contains(FORWARD_TYPE) {
        return html.to_owned();
    }
    let mut html = html.to_owned();
    for id in ids {
        html = html.replace(&format!("<attachment id=\"{id}\"></attachment>"), "");
    }
    for quote in forward_quotes(current["content"].as_str().unwrap_or_default()) {
        html.push_str(quote);
    }
    html
}

/// What Teams web sends of it. The service adds the rest itself.
fn forward_context(context: &Value) -> Value {
    let parsed = context
        .as_str()
        .and_then(|text| serde_json::from_str(text).ok());
    let mut context = parsed.unwrap_or_else(|| context.clone());
    if let Some(fields) = context.as_object_mut() {
        fields.retain(|name, value| {
            let sent = [
                "originalSender",
                "originalSentTime",
                "messageId",
                "originalThreadId",
                "parentMessageId",
                "cards",
            ];
            sent.contains(&name.as_str()) && !value.is_null()
        });
    }
    context
}

fn forward_quotes(content: &str) -> Vec<&str> {
    const OPEN: &str = "<blockquote";
    const CLOSE: &str = "</blockquote>";
    let mut quotes = Vec::new();
    let mut at = 0;
    while let Some(start) = content[at..].find(OPEN).map(|found| at + found) {
        let mut end = start + OPEN.len();
        let tag = content[start..].split('>').next().unwrap_or_default();
        if !tag.contains(FORWARD_TYPE) {
            at = end;
            continue;
        }
        let mut depth = 1;
        while depth > 0 {
            let Some(close) = content[end..].find(CLOSE) else {
                return quotes;
            };
            match content[end..end + close].find(OPEN) {
                Some(open) => {
                    depth += 1;
                    end += open + OPEN.len();
                }
                None => {
                    depth -= 1;
                    end += close + CLOSE.len();
                }
            }
        }
        quotes.push(&content[start..end]);
        at = end;
    }
    quotes
}

/// The previews of the links that are still in the text.
pub fn links_in(links: &Value, html: &str) -> Value {
    let listed: Option<Vec<Value>> = match links {
        Value::String(text) => serde_json::from_str(text).ok(),
        list => serde_json::from_value(list.clone()).ok(),
    };
    let Some(mut listed) = listed else {
        return links.clone();
    };
    let text = crate::graph_events::unescape(html);
    listed.retain(|link| {
        let url = link["url"].as_str().or(link["itemid"].as_str());
        url.is_none_or(|url| html.contains(url) || text.contains(url))
    });
    match links {
        Value::String(_) => json!(Value::Array(listed).to_string()),
        _ => Value::Array(listed),
    }
}

/// The media objects of the video clips in `html`, as Teams web lists them.
pub(crate) fn clip_references(html: &str) -> Vec<&str> {
    html.split("<video ")
        .skip(1)
        .filter_map(|clip| {
            let (object, _) = clip.split_once("/views/video\"")?;
            Some(object.rsplit_once("/objects/")?.1)
        })
        .collect()
}

pub(crate) fn message_body(
    client_message_id: &str,
    html: &str,
    display_name: &str,
    properties: &Value,
    message_id: Option<&str>,
) -> Value {
    let mut body = json!({
        "clientmessageid": client_message_id,
        "content": html,
        "messagetype": "RichText/Html",
        "contenttype": "text",
        "imdisplayname": display_name,
        "amsreferences": clip_references(html),
        "properties": properties,
    });
    if let Some(id) = message_id {
        body["id"] = json!(id);
    }
    body
}

const CLIENT_MESSAGE_ID_LENGTH: usize = 19;

/// Teams web: two random `uint32` as decimal strings, joined and cut to 19 characters.
pub fn new_client_message_id() -> String {
    client_message_id(uuid::Uuid::new_v4())
}

/// Always the same for the same `id`, so a queued message keeps its own over every try.
pub fn client_message_id(id: uuid::Uuid) -> String {
    let random = id.as_u128();
    let first = (random >> 96) as u32;
    let second = (random >> 64) as u32;
    let mut id = format!("{first}{second}");
    id.truncate(CLIENT_MESSAGE_ID_LENGTH);
    id
}

/// Teams web tells when somebody types, never that they stopped: it runs out by itself.
fn typing_body() -> Value {
    json!({
        "content": "",
        "messagetype": "Control/Typing",
        "contenttype": "Application/Message",
    })
}

/// Chatsvc normally answers with `OriginalArrivalTime`; a 201 can carry only a `Location`
/// header, which the transports put in the body as `location`.
fn posted_message_id(answer: &ApiResponse) -> Option<String> {
    let fields = answer.body.as_object()?;
    for name in ["OriginalArrivalTime", "id", "messageId"] {
        let found = fields
            .iter()
            .find_map(|(key, value)| key.eq_ignore_ascii_case(name).then_some(value))
            .and_then(crate::json_id::id_text);
        if let Some(id) = found {
            return Some(id);
        }
    }
    if answer.status != 201 {
        return None;
    }
    fields
        .iter()
        .find_map(|(key, value)| {
            key.eq_ignore_ascii_case("location")
                .then(|| value.as_str())
                .flatten()
        })
        .and_then(message_id_in_location)
}

fn message_id_in_location(location: &str) -> Option<String> {
    let path = match url::Url::parse(location) {
        Ok(url) => url.path().to_owned(),
        Err(_) => location.split(['?', '#']).next()?.to_owned(),
    };
    let (_, segment) = path.trim_end_matches('/').rsplit_once("/messages/")?;
    if segment.is_empty() || segment.contains('/') {
        return None;
    }
    let decoded = percent_encoding::percent_decode_str(segment)
        .decode_utf8()
        .ok()?;
    (!decoded.is_empty()).then(|| decoded.into_owned())
}

const MAX_SHAPE_KEYS: usize = 16;

/// Response shape for an error message, with key names and sizes but never the content.
fn response_shape(body: &Value) -> String {
    match body {
        Value::Object(fields) => {
            let mut keys: Vec<String> = fields.keys().map(|key| short_key(key)).collect();
            keys.sort_unstable();
            let total = keys.len();
            keys.truncate(MAX_SHAPE_KEYS);
            let shown = keys.join(", ");
            if total > MAX_SHAPE_KEYS {
                format!(
                    "object with keys [{shown}] and {} more",
                    total - MAX_SHAPE_KEYS
                )
            } else {
                format!("object with keys [{shown}]")
            }
        }
        Value::Array(items) => format!("array of {} items", items.len()),
        Value::String(text) => format!("string of {} characters", text.chars().count()),
        Value::Null => "empty body".to_owned(),
        Value::Bool(_) => "boolean".to_owned(),
        Value::Number(_) => "number".to_owned(),
    }
}

const MISSING_THREAD_SUB_CODE: &str = "LocationLookupFailed";
const NO_CONVERSATION: &str = "Conversation was not found";

/// A failed message post is reported by status and response shape only; the body can hold
/// private error text. Of it only the sub code that asks for a new 1:1 thread is kept.
fn post_failure(answer: &ApiResponse) -> Error {
    if answer.status == 403 && acl_check_failed(&answer.body) {
        return Error::AccessDenied;
    }
    let body = if missing_thread(answer.status, &answer.body) {
        json!({"message": json!({"subCode": MISSING_THREAD_SUB_CODE}).to_string()})
    } else {
        Value::Null
    };
    Error::Session(session::Error::Api {
        status: answer.status,
        url: "chatsvc".to_owned(),
        message: format!("HTTP {} ({})", answer.status, response_shape(&answer.body)),
        body: Box::new(body),
    })
}

fn short_key(key: &str) -> String {
    let mut short: String = key.chars().take(40).collect();
    if key.chars().count() > 40 {
        short.push('…');
    }
    short
}

pub(crate) fn ensure_success(answer: &ApiResponse) -> Result<()> {
    if answer.is_success() {
        Ok(())
    } else if answer.status == 403 && acl_check_failed(&answer.body) {
        Err(Error::AccessDenied)
    } else {
        Err(Error::Session(session::Error::api(
            answer.status,
            "chatsvc",
            answer.body.clone(),
        )))
    }
}

fn has_sub_code(body: &Value, expected: &str) -> bool {
    let Some(message) = body.get("message").and_then(Value::as_str) else {
        return false;
    };
    serde_json::from_str::<Value>(message)
        .ok()
        .is_some_and(|inner| inner["subCode"] == expected)
}

/// `errorCode` 209 whose `message` is a JSON string with `subCode` `AclCheckFailed`.
pub(crate) fn acl_check_failed(body: &Value) -> bool {
    body.get("errorCode").and_then(Value::as_i64) == Some(209)
        && has_sub_code(body, "AclCheckFailed")
}

/// The answer names the thread when it reads or writes messages, and only says that there is no
/// such conversation when it writes a property, such as hide.
pub fn missing_thread(status: u16, body: &Value) -> bool {
    status == 404 && (has_sub_code(body, MISSING_THREAD_SUB_CODE) || says_not_found(body))
}

fn says_not_found(body: &Value) -> bool {
    body["message"]
        .as_str()
        .and_then(|message| serde_json::from_str::<Value>(message).ok())
        .is_some_and(|inner| inner["message"] == NO_CONVERSATION)
}

#[cfg(test)]
mod acl_check_tests {
    use serde_json::json;
    use session::ApiResponse;

    use super::{Error, acl_check_failed, ensure_success, post_failure};

    fn denied() -> serde_json::Value {
        json!({
            "errorCode": 209,
            "message": "{\"subCode\":\"AclCheckFailed\",\"details\":\"The initiator 8:orgid:abc\"}"
        })
    }

    #[test]
    fn acl_check_failed_on_a_roster_denial() {
        assert!(acl_check_failed(&denied()));
        assert!(!acl_check_failed(
            &json!({"errorCode": 209, "message": "{\"subCode\":\"Other\"}"})
        ));
        assert!(!acl_check_failed(&json!({"errorCode": 403})));
    }

    #[test]
    fn missing_thread_does_not_include_roster_denials_or_unrelated_errors() {
        let missing = json!({"message":r#"{"subCode":"LocationLookupFailed"}"#});
        assert!(super::missing_thread(404, &missing));
        assert!(!super::missing_thread(403, &missing));
        assert!(!super::missing_thread(403, &denied()));
        assert!(!super::missing_thread(404, &denied()));
    }

    #[test]
    fn a_property_of_an_unknown_conversation_counts_as_a_missing_thread() {
        let answer = |message: &str| json!({"errorCode": 404, "message": message});
        let unknown = answer(
            r#"{"errorCode":404,"message":"Conversation was not found","subErrorCode":"x"}"#,
        );
        assert!(super::missing_thread(404, &unknown));
        assert!(!super::missing_thread(500, &unknown));
        assert!(!super::missing_thread(
            404,
            &answer("Conversation was not found")
        ));
        assert!(!super::missing_thread(
            404,
            &answer(r#"{"message":"Message was not found"}"#)
        ));
    }

    #[test]
    fn ensure_success_maps_the_denial_and_keeps_other_403s() {
        let denied = ApiResponse {
            status: 403,
            body: denied(),
            retry_after: None,
        };
        assert!(matches!(ensure_success(&denied), Err(Error::AccessDenied)));
        let other = ApiResponse {
            status: 403,
            body: json!({"error": "nope"}),
            retry_after: None,
        };
        assert!(matches!(ensure_success(&other), Err(Error::Session(_))));
    }

    #[test]
    fn failed_message_posts_hide_the_error_text_and_keep_the_status() {
        let failed = ApiResponse {
            status: 302,
            body: json!({"error": {"message": "private message text"}}),
            retry_after: None,
        };
        let error = post_failure(&failed);
        match &error {
            Error::Session(session::Error::Api {
                status, message, ..
            }) => {
                assert_eq!(status, &302);
                assert!(message.contains("object with keys"));
                assert!(!message.contains("private message text"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
        let denied = ApiResponse {
            status: 403,
            body: denied(),
            retry_after: None,
        };
        assert!(matches!(post_failure(&denied), Error::AccessDenied));
    }

    #[test]
    fn a_failed_post_keeps_only_the_missing_thread_signal() {
        let failure = |status, body| {
            post_failure(&ApiResponse {
                status,
                body,
                retry_after: None,
            })
        };
        let missing = json!({
            "errorCode": 404,
            "message": r#"{"subCode":"LocationLookupFailed","details":"private text"}"#
        });
        let Error::Session(session::Error::Api { status, body, .. }) =
            failure(404, missing.clone())
        else {
            panic!("a missing thread is an API error");
        };
        assert!(super::missing_thread(status, &body));
        assert!(!body.to_string().contains("private text"));

        for (status, body) in [(403, missing), (404, json!({"message": "private text"}))] {
            let Error::Session(session::Error::Api { body, .. }) = failure(status, body) else {
                panic!("an unrelated failure is an API error");
            };
            assert!(body.is_null());
        }
    }

    #[test]
    fn a_redirect_is_not_a_success() {
        let redirect = ApiResponse {
            status: 302,
            body: json!({"location": "https://teams.cloud.microsoft/api/chatsvc/amer/v1/x/messages"}),
            retry_after: None,
        };
        assert!(matches!(
            ensure_success(&redirect),
            Err(Error::Session(session::Error::Api { status: 302, .. }))
        ));
    }
}
