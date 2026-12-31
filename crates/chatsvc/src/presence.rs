use chrono::{DateTime, Datelike, SecondsFormat, Utc};
use serde_json::{Value, json};
use session::{Method, Request, Scope, Session};
use uuid::Uuid;

use crate::CLIENT_VERSION;
use crate::cards::{CardTransport, SessionCardTransport};
use crate::error::{Error, Result};
use crate::realtime::TrouterEndpoint;

mod base;
mod lookup;

pub use base::{PresenceEndpoint, endpoint_from_answer};
pub(crate) use lookup::non_empty_str;
pub use lookup::{MAX_PRESENCE_IDS, PresenceLookup, UserPresence};

const PRESENCE_SCOPE: &str = "user_impersonation";
const ORGID_PREFIX: &str = "8:orgid:";
const PINNED_NOTE_SUFFIX: &str = "<pinnednote></pinnednote>";
const NEVER_EXPIRES: &str = "9999-12-31T23:59:59.999Z";
const NEVER_YEAR: i32 = 9999;
pub(super) const OFFLINE_ACTIVITY: &str = "OffWork";
pub(super) const OUT_OF_OFFICE_ACTIVITY: &str = "OutOfOffice";
const WEB_USER_AGENT: &str = "Teams-V2-Web";
pub(crate) const ENDPOINT_ID_HEADER: &str = "x-ms-endpoint-id";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForcedKind {
    Available,
    Busy,
    DoNotDisturb,
    BeRightBack,
    Away,
    Offline,
}

impl ForcedKind {
    pub fn code(self) -> &'static str {
        match self {
            ForcedKind::Available => "Available",
            ForcedKind::Busy => "Busy",
            ForcedKind::DoNotDisturb => "DoNotDisturb",
            ForcedKind::BeRightBack => "BeRightBack",
            ForcedKind::Away => "Away",
            ForcedKind::Offline => "Offline",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        match code {
            "Available" => Some(ForcedKind::Available),
            "Busy" => Some(ForcedKind::Busy),
            "DoNotDisturb" => Some(ForcedKind::DoNotDisturb),
            "BeRightBack" => Some(ForcedKind::BeRightBack),
            "Away" => Some(ForcedKind::Away),
            "Offline" => Some(ForcedKind::Offline),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EndpointPresence {
    #[default]
    Available,
    InACall,
    InAConferenceCall,
    Presenting,
}

impl EndpointPresence {
    pub fn availability(self) -> &'static str {
        match self {
            EndpointPresence::Available => "Available",
            EndpointPresence::InACall | EndpointPresence::InAConferenceCall => "Busy",
            EndpointPresence::Presenting => "DoNotDisturb",
        }
    }

    pub fn activity(self) -> &'static str {
        match self {
            EndpointPresence::Available => "Available",
            EndpointPresence::InACall => "InACall",
            EndpointPresence::InAConferenceCall => "InAConferenceCall",
            EndpointPresence::Presenting => "Presenting",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityReporting {
    Transport,
    Direct,
}

impl ActivityReporting {
    fn code(self) -> &'static str {
        match self {
            ActivityReporting::Transport => "Transport",
            ActivityReporting::Direct => "Direct",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForcedAvailability {
    pub kind: ForcedKind,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusNote {
    pub text: String,
    pub show_when_messaged: bool,
    pub expires_at: Option<DateTime<Utc>>,
    /// People named in `text`, in the order their names appear there.
    pub mentions: Vec<StatusMention>,
}

/// A person mentioned in a status note; `name` is how `text` names them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusMention {
    pub user_id: String,
    pub name: String,
    /// Where `name` starts in `text`, in bytes.
    pub at: usize,
}

/// `text` cut at the mentioned names: the words before each name with its mention, then the rest.
/// A mention whose name is not at its place is left out.
pub fn note_parts<'a>(
    text: &'a str,
    mentions: &'a [StatusMention],
) -> (Vec<(&'a str, &'a StatusMention)>, &'a str) {
    let mut ordered: Vec<&StatusMention> = mentions.iter().collect();
    ordered.sort_by_key(|mention| mention.at);
    let mut parts = Vec::new();
    let mut from = 0;
    for mention in ordered {
        let named = text
            .get(mention.at..)
            .is_some_and(|rest| rest.starts_with(&mention.name));
        if named && mention.at >= from {
            parts.push((&text[from..mention.at], mention));
            from = mention.at + mention.name.len();
        }
    }
    (parts, &text[from..])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkLocationKind {
    Office,
    Remote,
}

impl WorkLocationKind {
    fn code(self) -> u8 {
        match self {
            WorkLocationKind::Office => 1,
            WorkLocationKind::Remote => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkLocationSource {
    Set,
    Scheduled,
    Verified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkLocation {
    pub kind: WorkLocationKind,
    pub source: WorkLocationSource,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PresenceStatus {
    pub availability: String,
    pub activity: Option<String>,
    pub forced: Option<ForcedAvailability>,
    pub note: Option<StatusNote>,
    pub out_of_office: bool,
    pub out_of_office_note: Option<String>,
    pub work_location: Option<WorkLocation>,
}

enum Route {
    Discover(Session),
    Fixed(PresenceEndpoint),
}

pub struct PresenceService<T: CardTransport = SessionCardTransport> {
    transport: T,
    route: Route,
}

impl PresenceService<SessionCardTransport> {
    pub fn new(session: &Session) -> Self {
        PresenceService {
            transport: SessionCardTransport::new(session),
            route: Route::Discover(session.clone()),
        }
    }
}

impl<T: CardTransport> PresenceService<T> {
    pub fn with_transport(transport: T) -> Self {
        Self::at(transport, PresenceEndpoint::default())
    }

    pub(crate) fn at(transport: T, endpoint: PresenceEndpoint) -> Self {
        PresenceService {
            transport,
            route: Route::Fixed(endpoint),
        }
    }

    async fn url(&self, path: &str) -> (String, String) {
        let endpoint = self.endpoint().await;
        (format!("{}{path}", endpoint.base), endpoint.resource)
    }

    pub async fn endpoint(&self) -> PresenceEndpoint {
        match &self.route {
            Route::Discover(session) => base::resolve(session).await,
            Route::Fixed(endpoint) => endpoint.clone(),
        }
    }

    pub async fn set_availability(&self, forced: Option<&ForcedAvailability>) -> Result<()> {
        let (url, resource) = self.url("/me/forceavailability/").await;
        let request = match forced {
            Some(forced) => Request::with_body(Method::Put, &url, availability_body(forced)),
            None => Request {
                method: Method::Put,
                ..Request::get(&url)
            },
        };
        self.send(request, &url, resource).await.map(drop)
    }

    pub async fn register_endpoint(
        &self,
        endpoint_id: &str,
        reporting: ActivityReporting,
    ) -> Result<()> {
        self.register_endpoint_with_presence(endpoint_id, reporting, EndpointPresence::Available)
            .await
    }

    pub async fn register_endpoint_with_presence(
        &self,
        endpoint_id: &str,
        reporting: ActivityReporting,
        presence: EndpointPresence,
    ) -> Result<()> {
        let (url, resource) = self.url("/me/endpoints/").await;
        let mut request = Request::with_body(
            Method::Put,
            &url,
            endpoint_body(endpoint_id, reporting, presence),
        );
        request.headers = endpoint_headers(endpoint_id);
        self.send(request, &url, resource).await.map(drop)
    }

    pub async fn unregister_endpoint(&self, endpoint_id: &str) -> Result<()> {
        let (url, resource) = self.url(&format!("/me/endpoints/{endpoint_id}")).await;
        let mut request = Request {
            method: Method::Delete,
            ..Request::get(&url)
        };
        request.headers = endpoint_headers(endpoint_id);
        self.send(request, &url, resource).await.map(drop)
    }

    /// Statuses of `mris` arrive on the live connection from now on, and no others.
    pub async fn follow_only(&self, endpoint: &TrouterEndpoint, mris: &[String]) -> Result<()> {
        let path = format!("/pubsub/subscriptions/{}", endpoint.endpoint_id);
        let (url, resource) = self.url(&path).await;
        let body = lookup::subscribe_body(&endpoint.trouter_uri, mris, true);
        let mut request = Request::with_body(Method::Post, &url, body);
        request.headers = lookup::subscribe_headers(&endpoint.endpoint_id);
        self.send(request, &url, resource).await.map(drop)
    }

    pub async fn report_activity(&self, endpoint_id: &str, active: bool) -> Result<()> {
        let (url, resource) = self.url("/me/reportmyactivity/").await;
        let body = json!({"endpointId": endpoint_id, "isActive": active});
        let mut request = Request::with_body(Method::Post, &url, body);
        request.headers = endpoint_headers(endpoint_id);
        self.send(request, &url, resource).await.map(drop)
    }

    pub async fn set_note(&self, note: Option<&StatusNote>) -> Result<()> {
        let (url, resource) = self.url("/me/publishnote").await;
        let body = note.map_or_else(|| json!({"message": ""}), note_body);
        self.send(Request::with_body(Method::Put, &url, body), &url, resource)
            .await
            .map(drop)
    }

    pub async fn set_work_location(
        &self,
        location: Option<(WorkLocationKind, DateTime<Utc>)>,
    ) -> Result<()> {
        let (url, resource) = self.url("/me/workLocation/").await;
        let body = match location {
            Some((kind, expires_at)) => json!({
                "location": kind.code(),
                "expirationTime": format_expiry(Some(expires_at)),
            }),
            None => json!({"location": 0}),
        };
        self.send(Request::with_body(Method::Put, &url, body), &url, resource)
            .await
            .map(drop)
    }

    pub async fn status(&self, user_id: &str) -> Result<PresenceStatus> {
        let (url, resource) = self.url("/presence/getpresence/").await;
        let mri = format!("{ORGID_PREFIX}{user_id}");
        let body = json!([{ "mri": mri }]);
        let answer = self
            .send(Request::with_body(Method::Post, &url, body), &url, resource)
            .await?;
        parse_status(&answer, &mri, Utc::now())
    }

    async fn send(&self, mut request: Request, url: &str, resource: String) -> Result<Value> {
        if request.headers.is_empty() {
            request.headers = service_headers(WEB_USER_AGENT);
        }
        let answer = self
            .transport
            .send(request, Scope::new(resource, PRESENCE_SCOPE))
            .await?;
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                url,
                answer.body,
            )));
        }
        Ok(answer.body)
    }
}

pub fn error_status(error: &Error) -> Option<u16> {
    match error {
        Error::Session(session::Error::Api { status, .. }) => Some(*status),
        _ => None,
    }
}

pub fn is_endpoint_missing(error: &Error) -> bool {
    error_status(error) == Some(404)
}

fn endpoint_body(
    endpoint_id: &str,
    reporting: ActivityReporting,
    presence: EndpointPresence,
) -> Value {
    json!({
        "id": endpoint_id,
        "availability": presence.availability(),
        "activity": presence.activity(),
        "activityReporting": reporting.code(),
        "deviceType": "Web",
    })
}

pub(crate) fn endpoint_headers(endpoint_id: &str) -> Vec<(String, String)> {
    let mut headers = service_headers(WEB_USER_AGENT);
    headers.insert(1, (ENDPOINT_ID_HEADER.into(), endpoint_id.to_owned()));
    headers
}

fn service_headers(user_agent: &str) -> Vec<(String, String)> {
    vec![
        ("x-ms-client-user-agent".into(), user_agent.into()),
        ("x-ms-correlation-id".into(), Uuid::new_v4().to_string()),
        ("x-ms-client-version".into(), CLIENT_VERSION.into()),
    ]
}

pub fn format_expiry(expires_at: Option<DateTime<Utc>>) -> String {
    match expires_at {
        Some(expires_at) => expires_at.to_rfc3339_opts(SecondsFormat::Millis, true),
        None => NEVER_EXPIRES.to_owned(),
    }
}

fn availability_body(forced: &ForcedAvailability) -> Value {
    let mut body = json!({"availability": forced.kind.code()});
    if forced.kind == ForcedKind::Offline {
        body["activity"] = json!(OFFLINE_ACTIVITY);
    }
    if let Some(expires_at) = forced.expires_at {
        body["desiredExpirationTime"] = json!(format_expiry(Some(expires_at)));
    }
    body
}

fn note_body(note: &StatusNote) -> Value {
    let suffix = if note.show_when_messaged {
        PINNED_NOTE_SUFFIX
    } else {
        ""
    };
    json!({
        "message": format!("{}{suffix}", note_message(note)),
        "expiry": format_expiry(note.expires_at),
    })
}

/// Teams web wraps a mentioned name in a mention span (captured 2026-12-31);
/// the rest of the note stays escaped plain text.
fn note_message(note: &StatusNote) -> String {
    let (parts, rest) = note_parts(&note.text, &note.mentions);
    let mut message = String::new();
    for (itemid, (before, mention)) in parts.into_iter().enumerate() {
        message.push_str(&escape_text(before));
        message.push_str(&format!(
            "<span itemtype=\"http://schema.skype.com/Mention\" itemscope itemid=\"{itemid}\" \
             data-itemprops=\"{{&quot;mri&quot;:&quot;{ORGID_PREFIX}{}&quot;,&quot;mentionType&quot;:&quot;person&quot;}}\">\
             {}</span>",
            escape_text(&mention.user_id),
            escape_text(&mention.name)
        ));
    }
    message.push_str(&escape_text(rest));
    message
}

/// The mention spans in a note message, in order. The span text is the name
/// as the plain text shows it.
fn parse_mentions(message: &str) -> Vec<StatusMention> {
    let mut mentions = Vec::new();
    let text = without_tags(message);
    let trimmed = text.len() - text.trim_start().len();
    let mut rest = message;
    while let Some(at) = rest.find("schema.skype.com/Mention") {
        rest = &rest[at..];
        // A malformed or non-person span must not hide the mentions after it.
        let Some((tag, after_tag)) = rest.split_once('>') else {
            break;
        };
        let user_id = tag
            .split_once("&quot;mri&quot;:&quot;")
            .or_else(|| tag.split_once("\"mri\":\""))
            .and_then(|(_, tail)| tail.strip_prefix(ORGID_PREFIX))
            .and_then(|tail| tail.split(['&', '"']).next());
        let Some(user_id) = user_id else {
            rest = after_tag;
            continue;
        };
        let Some((name, tail)) = after_tag.split_once("</span>") else {
            rest = after_tag;
            continue;
        };
        let before = without_tags(&message[..message.len() - after_tag.len()]);
        let raw_name = without_tags(name);
        let name = raw_name.trim();
        if !name.is_empty() {
            let start = before.len() + raw_name.len() - raw_name.trim_start().len();
            mentions.push(StatusMention {
                user_id: user_id.to_owned(),
                name: name.to_owned(),
                at: start.saturating_sub(trimmed),
            });
        }
        rest = tail;
    }
    mentions
}

fn escape_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn unescape_text(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

fn without_tags(message: &str) -> String {
    let mut text = String::with_capacity(message.len());
    let mut inside_tag = false;
    for character in message.chars() {
        match character {
            '<' => inside_tag = true,
            '>' if inside_tag => inside_tag = false,
            _ if !inside_tag => text.push(character),
            _ => {}
        }
    }
    unescape_text(&text)
}

fn plain_text(message: &str) -> Option<String> {
    let text = without_tags(message);
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn split_pinned(message: &str) -> (String, bool) {
    let pinned = message
        .find(PINNED_NOTE_SUFFIX)
        .is_some_and(|index| index > 0);
    (message.replace(PINNED_NOTE_SUFFIX, ""), pinned)
}

fn parse_expiry(value: Option<&Value>) -> Option<DateTime<Utc>> {
    let parsed = DateTime::parse_from_rfc3339(value?.as_str()?)
        .ok()?
        .with_timezone(&Utc);
    (parsed.year() < NEVER_YEAR).then_some(parsed)
}

fn parse_forced(forced: &Value) -> Option<ForcedAvailability> {
    Some(ForcedAvailability {
        kind: ForcedKind::from_code(forced.get("availability")?.as_str()?)?,
        expires_at: parse_expiry(forced.get("expiry")),
    })
}

fn parse_note(note: &Value, now: DateTime<Utc>) -> Option<StatusNote> {
    let (message, show_when_messaged) = split_pinned(note.get("message")?.as_str()?);
    let text = plain_text(&message)?;
    let expires_at = parse_expiry(note.get("expiry"));
    let expired = expires_at.is_some_and(|expires_at| expires_at <= now);
    (!expired).then_some(StatusNote {
        mentions: parse_mentions(&message),
        text,
        show_when_messaged,
        expires_at,
    })
}

fn parse_work_location(location: &Value, now: DateTime<Utc>) -> Option<WorkLocation> {
    let kind = match location.get("location")?.as_str()? {
        "Office" => WorkLocationKind::Office,
        "Remote" => WorkLocationKind::Remote,
        _ => return None,
    };
    let expired = parse_expiry(location.get("expiry")).is_some_and(|expires_at| expires_at <= now);
    (!expired).then(|| WorkLocation {
        kind,
        source: match location.get("locationSource").and_then(Value::as_str) {
            Some("ScheduledLocation") => WorkLocationSource::Scheduled,
            Some("VerifiedLocation") => WorkLocationSource::Verified,
            _ => WorkLocationSource::Set,
        },
    })
}

pub fn parse_status(body: &Value, mri: &str, now: DateTime<Utc>) -> Result<PresenceStatus> {
    let entries = body
        .as_array()
        .ok_or_else(|| Error::UnexpectedAnswer("no presence list".into()))?;
    let presence = entries
        .iter()
        .find(|entry| entry.get("mri").and_then(Value::as_str) == Some(mri))
        .or_else(|| entries.first())
        .and_then(|entry| entry.get("presence"))
        .ok_or_else(|| Error::UnexpectedAnswer("no own presence".into()))?;
    Ok(PresenceStatus {
        availability: presence
            .get("availability")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        activity: presence
            .get("activity")
            .and_then(Value::as_str)
            .map(str::to_owned),
        forced: presence.get("forcedAvailability").and_then(parse_forced),
        note: presence.get("note").and_then(|note| parse_note(note, now)),
        out_of_office: presence
            .pointer("/calendarData/isOutOfOffice")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        out_of_office_note: presence
            .pointer("/calendarData/outOfOfficeNote/message")
            .and_then(Value::as_str)
            .and_then(plain_text),
        work_location: presence
            .get("workLocation")
            .and_then(|location| parse_work_location(location, now)),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use chrono::TimeZone;
    use session::{ApiResponse, Method, PRESENCE};

    use super::*;

    struct Recorder {
        status: u16,
        body: Value,
        sent: Mutex<Vec<(Request, Scope)>>,
    }

    impl CardTransport for Recorder {
        async fn send(&self, request: Request, scope: Scope) -> Result<ApiResponse> {
            self.sent.lock().unwrap().push((request, scope));
            Ok(ApiResponse {
                status: self.status,
                body: self.body.clone(),
                retry_after: None,
            })
        }
    }

    fn service(status: u16, body: Value) -> PresenceService<Recorder> {
        PresenceService::with_transport(Recorder {
            status,
            body,
            sent: Mutex::new(Vec::new()),
        })
    }

    fn only_request(service: &PresenceService<Recorder>) -> (Request, Scope) {
        let mut sent = service.transport.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        sent.remove(0)
    }

    fn at(hour: u32, minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 9, hour, minute, 0).unwrap()
    }

    #[tokio::test]
    async fn busy_with_expiry_puts_availability_and_desired_expiration() {
        let service = service(200, Value::Null);
        let forced = ForcedAvailability {
            kind: ForcedKind::Busy,
            expires_at: Some(at(15, 30)),
        };
        service.set_availability(Some(&forced)).await.unwrap();
        let (request, scope) = only_request(&service);
        assert_eq!(request.method, Method::Put);
        assert_eq!(
            request.url,
            "https://presence.teams.microsoft.com/v1/me/forceavailability/"
        );
        assert_eq!(
            request.body,
            Some(json!({
                "availability": "Busy",
                "desiredExpirationTime": "2026-10-09T15:30:00.000Z",
            }))
        );
        assert_eq!(scope, Scope::new(PRESENCE, "user_impersonation"));
        let names: Vec<&str> = request
            .headers
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "x-ms-client-user-agent",
                "x-ms-correlation-id",
                "x-ms-client-version"
            ]
        );
    }

    fn header_pairs(request: &Request) -> Vec<(&str, &str)> {
        request
            .headers
            .iter()
            .filter(|(name, _)| name != "x-ms-correlation-id")
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect()
    }

    #[tokio::test]
    async fn register_endpoint_puts_the_transport_endpoint_as_web() {
        let service = service(200, Value::Null);
        service
            .register_endpoint("epid-1", ActivityReporting::Transport)
            .await
            .unwrap();
        let (request, scope) = only_request(&service);
        assert_eq!(request.method, Method::Put);
        assert_eq!(
            request.url,
            "https://presence.teams.microsoft.com/v1/me/endpoints/"
        );
        assert_eq!(
            request.body,
            Some(json!({
                "id": "epid-1",
                "availability": "Available",
                "activity": "Available",
                "activityReporting": "Transport",
                "deviceType": "Web",
            }))
        );
        assert_eq!(scope, Scope::new(PRESENCE, "user_impersonation"));
        assert_eq!(
            header_pairs(&request),
            [
                ("x-ms-client-user-agent", "Teams-V2-Web"),
                ("x-ms-endpoint-id", "epid-1"),
                ("x-ms-client-version", CLIENT_VERSION),
            ]
        );
    }

    #[tokio::test]
    async fn register_endpoint_can_switch_to_direct_reporting() {
        let service = service(200, Value::Null);
        service
            .register_endpoint("epid-1", ActivityReporting::Direct)
            .await
            .unwrap();
        let (request, _) = only_request(&service);
        assert_eq!(request.body.unwrap()["activityReporting"], "Direct");
    }

    #[tokio::test]
    async fn register_endpoint_with_presence_publishes_call_and_presenting_states() {
        for (presence, availability, activity) in [
            (EndpointPresence::Available, "Available", "Available"),
            (EndpointPresence::InACall, "Busy", "InACall"),
            (
                EndpointPresence::InAConferenceCall,
                "Busy",
                "InAConferenceCall",
            ),
            (EndpointPresence::Presenting, "DoNotDisturb", "Presenting"),
        ] {
            let service = service(200, Value::Null);
            service
                .register_endpoint_with_presence("epid-1", ActivityReporting::Transport, presence)
                .await
                .unwrap();
            let (request, _) = only_request(&service);
            assert_eq!(
                request.body,
                Some(json!({
                    "id": "epid-1",
                    "availability": availability,
                    "activity": activity,
                    "activityReporting": "Transport",
                    "deviceType": "Web",
                }))
            );
        }
    }

    #[tokio::test]
    async fn unregister_endpoint_deletes_by_id_without_body() {
        let service = service(200, Value::Null);
        service.unregister_endpoint("epid-1").await.unwrap();
        let (request, _) = only_request(&service);
        assert_eq!(request.method, Method::Delete);
        assert_eq!(
            request.url,
            "https://presence.teams.microsoft.com/v1/me/endpoints/epid-1"
        );
        assert_eq!(request.body, None);
        assert!(header_pairs(&request).contains(&("x-ms-endpoint-id", "epid-1")));
    }

    #[tokio::test]
    async fn report_activity_posts_the_state_for_the_endpoint() {
        let service = service(200, Value::Null);
        service.report_activity("epid-1", false).await.unwrap();
        let (request, _) = only_request(&service);
        assert_eq!(request.method, Method::Post);
        assert_eq!(
            request.url,
            "https://presence.teams.microsoft.com/v1/me/reportmyactivity/"
        );
        assert_eq!(
            request.body,
            Some(json!({"endpointId": "epid-1", "isActive": false}))
        );
        assert!(header_pairs(&request).contains(&("x-ms-endpoint-id", "epid-1")));
    }

    #[tokio::test]
    async fn not_found_marks_the_endpoint_as_missing() {
        let service = service(404, Value::Null);
        let error = service.report_activity("epid-1", true).await.unwrap_err();
        assert!(is_endpoint_missing(&error));
        let service = self::service(500, Value::Null);
        let error = service.report_activity("epid-1", true).await.unwrap_err();
        assert!(!is_endpoint_missing(&error));
    }

    #[tokio::test]
    async fn offline_carries_the_off_work_activity_and_no_expiry_when_open() {
        let service = service(200, Value::Null);
        let forced = ForcedAvailability {
            kind: ForcedKind::Offline,
            expires_at: None,
        };
        service.set_availability(Some(&forced)).await.unwrap();
        let (request, _) = only_request(&service);
        assert_eq!(
            request.body,
            Some(json!({"availability": "Offline", "activity": "OffWork"}))
        );
    }

    #[tokio::test]
    async fn reset_is_a_put_without_body() {
        let service = service(200, Value::Null);
        service.set_availability(None).await.unwrap();
        let (request, _) = only_request(&service);
        assert_eq!(request.method, Method::Put);
        assert_eq!(request.body, None);
        assert!(request.url.ends_with("/v1/me/forceavailability/"));
    }

    #[tokio::test]
    async fn note_with_pin_marker_and_escaped_text() {
        let service = service(200, Value::Null);
        let note = StatusNote {
            text: "Out <b> & about".into(),
            show_when_messaged: true,
            expires_at: Some(at(18, 0)),
            mentions: Vec::new(),
        };
        service.set_note(Some(&note)).await.unwrap();
        let (request, _) = only_request(&service);
        assert_eq!(request.method, Method::Put);
        assert_eq!(
            request.url,
            "https://presence.teams.microsoft.com/v1/me/publishnote"
        );
        assert_eq!(
            request.body,
            Some(json!({
                "message": "Out &lt;b&gt; &amp; about<pinnednote></pinnednote>",
                "expiry": "2026-10-09T18:00:00.000Z",
            }))
        );
    }

    #[tokio::test]
    async fn note_without_pin_and_never_expiring() {
        let service = service(200, Value::Null);
        let note = StatusNote {
            text: "Focus".into(),
            show_when_messaged: false,
            expires_at: None,
            mentions: Vec::new(),
        };
        service.set_note(Some(&note)).await.unwrap();
        let (request, _) = only_request(&service);
        assert_eq!(
            request.body,
            Some(json!({"message": "Focus", "expiry": "9999-12-31T23:59:59.999Z"}))
        );
    }

    #[tokio::test]
    async fn clearing_the_note_sends_an_empty_message_only() {
        let service = service(200, Value::Null);
        service.set_note(None).await.unwrap();
        let (request, _) = only_request(&service);
        assert_eq!(request.body, Some(json!({"message": ""})));
    }

    #[tokio::test]
    async fn note_with_a_mention_wraps_the_name_in_a_mention_span() {
        let service = service(200, Value::Null);
        let note = StatusNote {
            text: "Ask Mara Example or Bo Sample".into(),
            show_when_messaged: false,
            expires_at: None,
            mentions: vec![
                StatusMention {
                    user_id: "mara".into(),
                    name: "Mara Example".into(),
                    at: 4,
                },
                StatusMention {
                    user_id: "bo".into(),
                    name: "Bo Sample".into(),
                    at: 20,
                },
            ],
        };
        service.set_note(Some(&note)).await.unwrap();
        let (request, _) = only_request(&service);
        assert_eq!(
            request.body,
            Some(json!({
                "message": "Ask <span itemtype=\"http://schema.skype.com/Mention\" itemscope itemid=\"0\" data-itemprops=\"{&quot;mri&quot;:&quot;8:orgid:mara&quot;,&quot;mentionType&quot;:&quot;person&quot;}\">Mara Example</span> or <span itemtype=\"http://schema.skype.com/Mention\" itemscope itemid=\"1\" data-itemprops=\"{&quot;mri&quot;:&quot;8:orgid:bo&quot;,&quot;mentionType&quot;:&quot;person&quot;}\">Bo Sample</span>",
                "expiry": "9999-12-31T23:59:59.999Z",
            }))
        );
    }

    #[test]
    fn a_note_message_with_a_mention_span_parses_back() {
        let body = json!([{"mri": "8:orgid:me", "presence": {
            "availability": "Available",
            "note": {
                "message": "<p>Ask <span itemtype=\"http://schema.skype.com/Mention\" itemscope itemid=\"0\" data-itemprops=\"{&quot;mri&quot;:&quot;8:orgid:mara&quot;,&quot;mentionType&quot;:&quot;person&quot;}\">Mara Example</span></p>",
                "expiry": "9999-12-31T23:59:59.9999999Z"
            }
        }}]);
        let note = parse_status(&body, "8:orgid:me", at(12, 0))
            .unwrap()
            .note
            .unwrap();
        assert_eq!(note.text, "Ask Mara Example");
        assert_eq!(
            note.mentions,
            vec![StatusMention {
                user_id: "mara".into(),
                name: "Mara Example".into(),
                at: 4,
            }]
        );
    }

    #[tokio::test]
    async fn mentions_picked_out_of_order_still_wrap_their_own_names() {
        let service = service(200, Value::Null);
        let note = StatusNote {
            text: "Ask Mara Example or Bo Sample".into(),
            show_when_messaged: false,
            expires_at: None,
            // Picked Bo first, Mara second; the text names Mara first.
            mentions: vec![
                StatusMention {
                    user_id: "bo".into(),
                    name: "Bo Sample".into(),
                    at: 20,
                },
                StatusMention {
                    user_id: "mara".into(),
                    name: "Mara Example".into(),
                    at: 4,
                },
            ],
        };
        service.set_note(Some(&note)).await.unwrap();
        let (request, _) = only_request(&service);
        assert_eq!(
            request.body,
            Some(json!({
                "message": "Ask <span itemtype=\"http://schema.skype.com/Mention\" itemscope itemid=\"0\" data-itemprops=\"{&quot;mri&quot;:&quot;8:orgid:mara&quot;,&quot;mentionType&quot;:&quot;person&quot;}\">Mara Example</span> or <span itemtype=\"http://schema.skype.com/Mention\" itemscope itemid=\"1\" data-itemprops=\"{&quot;mri&quot;:&quot;8:orgid:bo&quot;,&quot;mentionType&quot;:&quot;person&quot;}\">Bo Sample</span>",
                "expiry": "9999-12-31T23:59:59.999Z",
            }))
        );
    }

    #[test]
    fn a_malformed_mention_span_does_not_hide_the_next_mention() {
        let message = "<p><span itemtype=\"http://schema.skype.com/Mention\" itemscope \
            data-itemprops=\"{&quot;mri&quot;:&quot;28:bot&quot;}\">Helper</span> ask \
            <span itemtype=\"http://schema.skype.com/Mention\" itemscope itemid=\"1\" \
            data-itemprops=\"{&quot;mri&quot;:&quot;8:orgid:mara&quot;,&quot;mentionType&quot;:&quot;person&quot;}\">Mara Example</span></p>";
        assert_eq!(
            parse_mentions(message),
            vec![StatusMention {
                user_id: "mara".into(),
                name: "Mara Example".into(),
                at: 11,
            }]
        );
    }

    #[tokio::test]
    async fn the_picked_name_is_linked_not_the_same_letters_before_it() {
        let service = service(200, Value::Null);
        let note = StatusNote {
            text: "Annual <review>: Ann".into(),
            show_when_messaged: false,
            expires_at: None,
            mentions: vec![StatusMention {
                user_id: "ann".into(),
                name: "Ann".into(),
                at: 17,
            }],
        };
        service.set_note(Some(&note)).await.unwrap();
        let (request, _) = only_request(&service);
        let message = request.body.unwrap()["message"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            message.starts_with("Annual &lt;review&gt;: <span "),
            "{message}"
        );
        assert_eq!(parse_mentions(&message), note.mentions);
        let padded = format!("<p>  {message}</p>");
        assert_eq!(parse_mentions(&padded), note.mentions);
    }

    #[tokio::test]
    async fn failures_surface_as_errors() {
        let service = service(400, json!({"message": "bad"}));
        assert!(service.set_note(None).await.is_err());
    }

    #[tokio::test]
    async fn reads_own_presence_by_mri() {
        let body = json!([{
            "mri": "8:orgid:me",
            "presence": {"availability": "Available", "activity": "Available"}
        }]);
        let service = service(200, body);
        let status = service.status("me").await.unwrap();
        assert_eq!(status.availability, "Available");
        let (request, _) = only_request(&service);
        assert_eq!(request.method, Method::Post);
        assert_eq!(
            request.url,
            "https://presence.teams.microsoft.com/v1/presence/getpresence/"
        );
        assert_eq!(request.body, Some(json!([{"mri": "8:orgid:me"}])));
    }

    #[test]
    fn parses_forced_note_and_out_of_office() {
        let body = json!([{
            "mri": "8:orgid:me",
            "presence": {
                "availability": "Busy",
                "activity": "Busy",
                "forcedAvailability": {
                    "availability": "Busy",
                    "expiry": "2026-10-09T15:30:00Z",
                    "publishTime": "2026-10-09T15:00:00Z"
                },
                "note": {
                    "message": "In &lt;focus&gt;<pinnednote></pinnednote>",
                    "expiry": "2026-10-09T18:00:00Z"
                },
                "calendarData": {"isOutOfOffice": true}
            }
        }]);
        let status = parse_status(&body, "8:orgid:me", at(12, 0)).unwrap();
        assert_eq!(status.availability, "Busy");
        assert_eq!(
            status.forced,
            Some(ForcedAvailability {
                kind: ForcedKind::Busy,
                expires_at: Some(at(15, 30)),
            })
        );
        assert_eq!(
            status.note,
            Some(StatusNote {
                text: "In <focus>".into(),
                show_when_messaged: true,
                expires_at: Some(at(18, 0)),
                mentions: Vec::new(),
            })
        );
        assert!(status.out_of_office);
    }

    #[test]
    fn never_expiry_reads_back_as_none() {
        let body = json!([{
            "mri": "8:orgid:me",
            "presence": {
                "availability": "Available",
                "note": {"message": "Hi", "expiry": "9999-12-31T23:59:59.9999999Z"}
            }
        }]);
        let status = parse_status(&body, "8:orgid:me", at(12, 0)).unwrap();
        let note = status.note.unwrap();
        assert_eq!(note.expires_at, None);
        assert!(!note.show_when_messaged);
    }

    #[test]
    fn expired_and_empty_notes_are_dropped() {
        let expired = json!([{"mri": "m", "presence": {
            "availability": "Available",
            "note": {"message": "Old", "expiry": "2026-10-09T08:00:00Z"}
        }}]);
        let empty = json!([{"mri": "m", "presence": {
            "availability": "Available",
            "note": {"message": "", "expiry": "9999-12-31T23:59:59.9999999Z"}
        }}]);
        assert_eq!(parse_status(&expired, "m", at(12, 0)).unwrap().note, None);
        assert_eq!(parse_status(&empty, "m", at(12, 0)).unwrap().note, None);
    }

    #[test]
    fn pin_marker_at_the_start_does_not_count() {
        let (text, pinned) = split_pinned("<pinnednote></pinnednote>");
        assert_eq!(text, "");
        assert!(!pinned);
    }

    #[test]
    fn unknown_forced_availability_is_ignored() {
        let body = json!([{"mri": "m", "presence": {
            "availability": "Away",
            "forcedAvailability": {"availability": "Mystery"}
        }}]);
        assert_eq!(parse_status(&body, "m", at(12, 0)).unwrap().forced, None);
    }

    #[test]
    fn missing_presence_is_unexpected() {
        assert!(matches!(
            parse_status(&json!({}), "m", at(12, 0)),
            Err(Error::UnexpectedAnswer(_))
        ));
    }

    #[tokio::test]
    async fn work_location_puts_numbers_and_end_of_day_expiry() {
        let service = service(200, Value::Null);
        service
            .set_work_location(Some((WorkLocationKind::Remote, at(21, 59))))
            .await
            .unwrap();
        let (request, scope) = only_request(&service);
        assert_eq!(request.method, Method::Put);
        assert_eq!(
            request.url,
            "https://presence.teams.microsoft.com/v1/me/workLocation/"
        );
        assert_eq!(
            request.body,
            Some(json!({"location": 2, "expirationTime": "2026-10-09T21:59:00.000Z"}))
        );
        assert_eq!(scope, Scope::new(PRESENCE, "user_impersonation"));
        service
            .set_work_location(Some((WorkLocationKind::Office, at(21, 59))))
            .await
            .unwrap();
        let (request, _) = only_request(&service);
        assert_eq!(request.body.unwrap()["location"], json!(1));
    }

    #[tokio::test]
    async fn clearing_the_work_location_sends_zero_without_expiry() {
        let service = service(200, Value::Null);
        service.set_work_location(None).await.unwrap();
        let (request, _) = only_request(&service);
        assert_eq!(request.body, Some(json!({"location": 0})));
    }

    #[test]
    fn parses_work_location_and_hides_unknown_or_expired() {
        let read = |location: Value| {
            let body = json!([{"mri": "m", "presence": {
                "availability": "Available", "workLocation": location
            }}]);
            parse_status(&body, "m", at(12, 0)).unwrap().work_location
        };
        assert_eq!(
            read(
                json!({"location": "Remote", "expiry": "2026-10-09T21:59:59.9999999Z",
                "isForced": true, "locationSource": "ForcedLocation"})
            ),
            Some(WorkLocation {
                kind: WorkLocationKind::Remote,
                source: WorkLocationSource::Set
            })
        );
        assert_eq!(
            read(
                json!({"location": "Office", "locationSource": "ScheduledLocation",
                "expiry": "2026-10-09T21:59:59Z"})
            ),
            Some(WorkLocation {
                kind: WorkLocationKind::Office,
                source: WorkLocationSource::Scheduled
            })
        );
        assert_eq!(
            read(json!({"location": "Office", "locationSource": "VerifiedLocation"}))
                .map(|found| found.source),
            Some(WorkLocationSource::Verified)
        );
        assert_eq!(read(json!({"location": "Unknown"})), None);
        assert_eq!(read(json!({"location": "TimeOff"})), None);
        assert_eq!(
            read(json!({"location": "Office", "expiry": "2026-10-09T08:00:00Z"})),
            None
        );
    }

    #[test]
    fn note_text_is_unescaped_and_the_pin_marker_stripped() {
        let body = json!([{"mri": "m", "presence": {
            "availability": "Busy",
            "note": {
                "message": "Back at 3 &amp; later<pinnednote></pinnednote>",
                "expiry": "9999-12-31T23:59:59.9999999Z"
            },
            "calendarData": {"isOutOfOffice": false}
        }}]);
        let status = parse_status(&body, "m", at(12, 0)).unwrap();
        assert_eq!(status.note.unwrap().text, "Back at 3 & later");
        assert!(!status.out_of_office);
        assert_eq!(status.out_of_office_note, None);
    }

    #[test]
    fn out_of_office_carries_its_plain_text() {
        let read = |calendar: Value| {
            let body = json!([{"mri": "m", "presence": {
                "availability": "Away", "calendarData": calendar
            }}]);
            parse_status(&body, "m", at(12, 0)).unwrap()
        };
        let with_text = read(
            json!({"isOutOfOffice": true, "outOfOfficeNote": {"message": "<p>On &amp; leave</p>"}}),
        );
        assert!(with_text.out_of_office);
        assert_eq!(with_text.out_of_office_note.as_deref(), Some("On & leave"));
        let bare = read(json!({"isOutOfOffice": true}));
        assert!(bare.out_of_office);
        assert_eq!(bare.out_of_office_note, None);
    }

    #[test]
    fn expiry_formats_to_milliseconds_utc() {
        assert_eq!(format_expiry(Some(at(15, 30))), "2026-10-09T15:30:00.000Z");
        assert_eq!(format_expiry(None), "9999-12-31T23:59:59.999Z");
    }
}
