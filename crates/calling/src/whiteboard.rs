use base64::Engine as _;
use serde_json::Value;
use session::trusted_url::{MICROSOFT_HOSTS, trusted_https_url};
use session::{Method, Request, SPACES, Scope, Session};
use url::Url;

use crate::error::{Error, Result};
use crate::signaling::{CHATSVC_REGION, MEETING_MESSAGE_ID, MeetingTarget};
use crate::trouter_events::find_key;

const WHITEBOARD_HOST: &str = "whiteboard.microsoft.com";
const BOARD_SCOPE: &str = "user_impersonation";
const POWERPOINT: &str = "ppt";
const WHITEBOARD: &str = "whiteboard";
/// Numbers of Teams web for `meetingType`.
const SCHEDULED_MEETING: &str = "0";
const CHANNEL_MEETING: &str = "2";
const GROUP_CALL: &str = "4";
const MEETING_THREAD: &str = "19:meeting_";
const APP: &str = "extensible_app";
const PROOF_TOKEN: &str = "proofToken";
const ANNOTATION: &str = "annotation";
const SHARE_URL_KEYS: [&str; 6] = [
    "url",
    "shareUrl",
    "webUrl",
    "documentUrl",
    "contentUrl",
    "presentationUrl",
];
const SHARE_SUBJECT_KEYS: [&str; 3] = ["title", "fileName", "documentName"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentShare {
    pub session_id: String,
    pub presenter: Option<String>,
    pub subject: String,
    pub url: Option<String>,
    pub whiteboard: bool,
    /// The app whose page this is. `url` is its page then.
    pub app_id: Option<String>,
    /// What the page of a board gets with its address, as JSON.
    pub pass_through: Option<String>,
}

impl ContentShare {
    pub fn has_share_url(&self) -> bool {
        self.url.as_deref().is_some_and(is_web_url)
    }

    /// Whiteboard shares always surface (even before a link arrives); other content shares
    /// (such as PowerPoint Live or shared documents) surface when they carry a web link.
    pub fn is_supported(&self) -> bool {
        self.whiteboard || self.has_share_url()
    }
}

fn is_web_url(raw: &str) -> bool {
    Url::parse(raw.trim()).ok().is_some_and(|url| {
        matches!(url.scheme(), "https" | "http")
            && url.host_str().is_some_and(|host| !host.is_empty())
    })
}

/// A whiteboard share is told apart by the board host in the share URL or by its name.
fn is_whiteboard(identifier: &str, subject: &str, url: Option<&str>) -> bool {
    let named = |text: &str| text.to_ascii_lowercase().contains("whiteboard");
    let board_host = url.is_some_and(|raw| {
        Url::parse(raw.trim()).ok().is_some_and(|parsed| {
            parsed.host_str().is_some_and(|host| {
                host.eq_ignore_ascii_case(WHITEBOARD_HOST)
                    || host
                        .to_ascii_lowercase()
                        .ends_with(&format!(".{WHITEBOARD_HOST}"))
            })
        })
    });
    board_host || named(identifier) || named(subject)
}

fn first_web_url(root: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        find_key(root, key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| is_web_url(value))
            .map(str::to_owned)
    })
}

fn first_non_empty(root: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        find_key(root, key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    })
}

/// What is shared. Teams web puts it in `identifier` as base64 of a JSON object with a `type`
/// (`stringifySharingContent`); the session state only says where the presenter is in it.
fn shared_content(identifier: &str) -> Option<Value> {
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(identifier)
        .ok()?;
    let content: Value = serde_json::from_slice(&decoded).ok()?;
    content["type"].is_string().then_some(content)
}

/// The page of an app for everybody in the meeting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageApp {
    pub app_id: String,
    pub name: String,
    pub url: String,
}

/// Teams names the app behind the thread: `<thread>|<app>`.
fn shared_app(content: &Value) -> Option<String> {
    let named = content["conversationId"].as_str();
    let named = named.and_then(|id| Some(id.rsplit_once('|')?.1));
    let id = named.or_else(|| content["id"].as_str())?;
    (!id.is_empty()).then(|| id.to_owned())
}

/// The session state is JSON, mostly as text.
fn session_state(body: &Value) -> Value {
    match find_key(body, "sessionState") {
        Some(Value::String(text)) => serde_json::from_str(text).unwrap_or_default(),
        Some(state) => state.clone(),
        None => Value::Null,
    }
}

fn pass_through(state: &Value) -> Option<String> {
    match &state["passThrough"] {
        Value::String(text) => Some(text.clone()),
        Value::Object(data) => Some(Value::Object(data.clone()).to_string()),
        _ => None,
    }
}

fn presenter(body: &Value) -> Option<String> {
    match find_key(body, "presenter")? {
        Value::String(mri) => Some(mri.clone()),
        other => other["id"]
            .as_str()
            .or_else(|| other["mri"].as_str())
            .map(str::to_owned),
    }
}

/// `None` also for drawing on a shared screen, which is no content of its own.
pub fn content_share(body: &Value) -> Option<ContentShare> {
    let content = find_key(body, "identifier")
        .and_then(Value::as_str)
        .and_then(shared_content);
    if find_key(body, "sessionState").is_none() && content.is_none() {
        return None;
    }
    let kind = content
        .as_ref()
        .and_then(|content| content["type"].as_str());
    if kind == Some(ANNOTATION) {
        return None;
    }
    let state = &session_state(body);
    let text = |key: &str| {
        find_key(body, key)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned()
    };
    let content_url = || {
        let content = content.as_ref()?;
        first_web_url(content, &["webUrl", "shareUrl", "url"])
    };
    // The state of a deck links the embedded viewer, which does not open on its own. The state
    // of a whiteboard has a newer link than its description.
    let app = content.as_ref().filter(|_| kind == Some(APP));
    let url = if kind == Some(POWERPOINT) {
        content_url()
    } else if let Some(app) = app {
        first_web_url(app, &["url"])
    } else {
        first_web_url(state, &SHARE_URL_KEYS)
            .or_else(content_url)
            .or_else(|| {
                first_web_url(
                    body,
                    &["shareUrl", "webUrl", "documentUrl", "presentationUrl"],
                )
            })
    };
    let identifier = text("identifier");
    let explicit_subject = text("subject");
    let whiteboard = kind.map_or_else(
        || is_whiteboard(&identifier, &explicit_subject, url.as_deref()),
        |kind| kind == WHITEBOARD,
    );
    let app_name = app.and_then(|app| first_non_empty(app, &["loaderLabel"]));
    let subject = if let Some(name) = app_name {
        name
    } else if explicit_subject.is_empty() {
        first_non_empty(state, &SHARE_SUBJECT_KEYS)
            .or_else(|| first_non_empty(content.as_ref()?, &["name"]))
            .unwrap_or_default()
    } else {
        explicit_subject
    };
    Some(ContentShare {
        session_id: text("sessionId"),
        presenter: presenter(body),
        subject,
        url,
        whiteboard,
        app_id: app.and_then(shared_app),
        pass_through: pass_through(state),
    })
}

/// Whether `identifier` describes a PowerPoint Live deck.
pub(crate) fn is_deck(identifier: &Value) -> bool {
    identifier
        .as_str()
        .and_then(shared_content)
        .is_some_and(|content| content["type"] == POWERPOINT)
}

/// Applies an update of the same session. What the update leaves out stays, and only the session
/// state can bring a new link: the description still has the one from the start.
pub(crate) fn update_content_share(share: &mut ContentShare, deck: bool, body: &Value) {
    if let Some(presenter) = presenter(body) {
        share.presenter = Some(presenter);
    }
    if let Some(subject) = first_non_empty(body, &["subject"]) {
        share.subject = subject;
    }
    let state = session_state(body);
    let moves = !deck && share.app_id.is_none();
    if moves && let Some(url) = first_web_url(&state, &SHARE_URL_KEYS) {
        share.url = Some(url);
        share.pass_through = None;
    }
    if let Some(data) = pass_through(&state) {
        share.pass_through = Some(data);
    }
}

pub(crate) fn encoded(component: &str) -> String {
    component
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

pub fn board_url(target: &MeetingTarget, meeting_title: &str) -> String {
    format!(
        "https://teams.cloud.microsoft/api/mt/{CHATSVC_REGION}/beta/meetings/fluidboard?threadId={}&messageId=0&organizerId={}&tenantId={}&meetingTitle={}",
        encoded(&target.thread_id),
        encoded(&target.organizer_id),
        encoded(&target.tenant_id),
        encoded(meeting_title),
    )
}

const BOARD_HOSTS: [&str; 3] = [
    WHITEBOARD_HOST,
    "whiteboard.cloud.microsoft",
    "whiteboard.office.com",
];
/// The boards of the person. A meeting without a board has no page that works outside Teams.
const BOARDS_PAGE: &str = "https://whiteboard.cloud.microsoft/";

/// The page for the browser. Teams tells the address of a board inside Teams, which a browser only
/// shows an error for; the link to the board's file is in it.
pub fn browser_page(address: &str) -> String {
    let Ok(page) = Url::parse(address) else {
        return BOARDS_PAGE.to_owned();
    };
    let parameter = |name: &str| {
        let mut pairs = page.query_pairs();
        pairs.find(|(key, _)| key == name).map(|(_, value)| value)
    };
    if !is_board_host(&page) {
        return address.to_owned();
    }
    match parameter("encodedShareLink") {
        Some(link) => share_link(&link).unwrap_or_else(|| BOARDS_PAGE.to_owned()),
        None if parameter("embed").is_some() => BOARDS_PAGE.to_owned(),
        None => address.to_owned(),
    }
}

fn is_board_host(page: &Url) -> bool {
    page.host_str().is_some_and(|host| {
        BOARD_HOSTS.contains(&host) || host.ends_with(".whiteboard.microsoft.com")
    })
}

/// Base64 that can be URL encoded once more. A plain `+` arrives as a space.
fn share_link(encoded: &str) -> Option<String> {
    let encoded = encoded
        .replace(' ', "+")
        .replace("%2B", "+")
        .replace("%2F", "/")
        .replace("%3D", "=");
    let link = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    let link = String::from_utf8(link).ok()?;
    trusted_https_url(&link, &MICROSOFT_HOSTS).map(Into::into)
}

/// Who looks at a board, and in which meeting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardViewer {
    /// Makes the file of the board when there is none, and passes its address on.
    pub starts_it: bool,
    pub thread_id: String,
    pub meeting_tenant_id: String,
    pub user_id: String,
    pub tenant_id: String,
    pub culture: String,
}

/// The address of a board inside the app, with what Teams adds to it (`loadWithUrlParameters`).
pub fn board_page(address: &str, viewer: &BoardViewer) -> Option<String> {
    let mut page = Url::parse(address).ok()?;
    if page.scheme() != "https" || !is_board_host(&page) {
        return None;
    }
    let has = |wanted: &str| page.query_pairs().any(|(name, _)| name == wanted);
    let (has_embed, has_tenant) = (has("embed"), has("meetingTenantId"));
    let thread = viewer.thread_id.split(';').next().unwrap_or_default();
    let meeting_id = base64::engine::general_purpose::STANDARD.encode(format!("0#{thread}#0"));
    let correlation_id = uuid::Uuid::new_v4().to_string();
    let mut query = page.query_pairs_mut();
    query
        .append_pair("correlationId", &correlation_id)
        .append_pair("culture", &viewer.culture)
        .append_pair("enableReactApp", "1")
        .append_pair("isInitiator", if viewer.starts_it { "1" } else { "0" })
        .append_pair("isEduUser", "0")
        .append_pair("meetingId", &meeting_id);
    if !has_embed {
        query.append_pair("embed", "1");
    }
    if !has_tenant {
        query.append_pair("meetingTenantId", &viewer.meeting_tenant_id);
    }
    query
        .append_pair("userId", &viewer.user_id)
        .append_pair("userTenantId", &viewer.tenant_id);
    drop(query);
    Some(page.into())
}

pub struct MeetingBoard {
    pub url: String,
    pub share_url: String,
}

pub async fn fetch_board(
    session: &Session,
    target: &MeetingTarget,
    meeting_title: &str,
) -> Result<MeetingBoard> {
    let url = chatsvc::endpoints::resolve(session)
        .await
        .rewrite_url(&board_url(target, meeting_title));
    let request = Request {
        method: Method::Get,
        ..Request::get(url)
    };
    let response = session
        .send(request, &Scope::new(SPACES, BOARD_SCOPE))
        .await?;
    if !response.is_success() {
        return Err(Error::Signaling(format!(
            "whiteboard answered HTTP {}",
            response.status
        )));
    }
    let share_url = response.body["shareUrl"].as_str();
    response.body["url"]
        .as_str()
        .or(share_url)
        .map(|url| MeetingBoard {
            url: url.to_owned(),
            share_url: share_url.unwrap_or(url).to_owned(),
        })
        .ok_or_else(|| Error::Signaling("whiteboard answer without a url".into()))
}

/// Where the board lies, and what everybody else's page gets with it, as JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardAddress {
    pub url: String,
    pub pass_through: Option<String>,
}

/// The address that goes out when we share the board: it names who started it and the meeting.
pub fn started_address(address: &str, target: &MeetingTarget, user_id: &str) -> Result<String> {
    let mut page = Url::parse(address)
        .map_err(|_| Error::Signaling("the whiteboard has no valid address".into()))?;
    let in_channel =
        target.message_id.as_deref().unwrap_or(MEETING_MESSAGE_ID) != MEETING_MESSAGE_ID;
    let meeting_type = if in_channel {
        CHANNEL_MEETING
    } else if target.thread_id.starts_with(MEETING_THREAD) {
        SCHEDULED_MEETING
    } else {
        GROUP_CALL
    };
    page.query_pairs_mut()
        .append_pair("initiatorId", user_id)
        .append_pair(
            "initiatorTimestamp",
            &chrono::Utc::now().timestamp_millis().to_string(),
        )
        .append_pair("meetingType", meeting_type)
        .append_pair("meetingTenantId", &target.tenant_id);
    Ok(page.into())
}

/// What is shared, as Teams web names it (`stringifySharingContent`).
pub fn sharing_identifier(address: &str, share_url: &str, target: &MeetingTarget) -> String {
    let content = serde_json::json!({
        "type": WHITEBOARD,
        "conversationId": target.thread_id,
        "url": address,
        "shareUrl": share_url,
        "loaderLabel": "",
        "messageId": target.message_id.as_deref().unwrap_or(MEETING_MESSAGE_ID),
    });
    base64::engine::general_purpose::STANDARD.encode(content.to_string())
}

pub fn app_identifier(app: &StageApp, target: &MeetingTarget) -> String {
    let content = serde_json::json!({
        "type": APP,
        "conversationId": format!("{}|{}", target.thread_id, app.app_id),
        "id": app.app_id,
        "url": app.url,
        "loaderLabel": app.name,
        "messageId": target.message_id.as_deref().unwrap_or(MEETING_MESSAGE_ID),
    });
    base64::engine::general_purpose::STANDARD.encode(content.to_string())
}

/// Keeps the address of the meeting's board, so the next one who opens it gets the same board.
pub async fn store_board(session: &Session, target: &MeetingTarget, address: &str) -> Result<()> {
    let (url, body) = store_board_request(target, address)?;
    let url = chatsvc::endpoints::resolve(session).await.rewrite_url(&url);
    let request = Request::with_body(Method::Post, url, body);
    let response = session
        .send(request, &Scope::new(SPACES, BOARD_SCOPE))
        .await?;
    if !response.is_success() {
        return Err(Error::Signaling(format!(
            "storing the whiteboard answered HTTP {}",
            response.status
        )));
    }
    Ok(())
}

/// Teams leaves out the proof token: whoever reads the address could use it.
pub fn store_board_request(target: &MeetingTarget, address: &str) -> Result<(String, Value)> {
    let mut page = Url::parse(address)
        .map_err(|_| Error::Signaling("the whiteboard has no valid address".into()))?;
    if page.query_pairs().any(|(name, _)| name == PROOF_TOKEN) {
        let kept: Vec<(String, String)> = (page.query_pairs().into_owned())
            .filter(|(name, _)| name != PROOF_TOKEN)
            .collect();
        page.query_pairs_mut().clear().extend_pairs(kept);
    }
    let url = format!(
        "https://teams.cloud.microsoft/api/mt/{CHATSVC_REGION}/beta/meetings/v2/whiteboard?threadId={}&messageId={}&organizerId={}&tenantId={}",
        encoded(&target.thread_id),
        encoded(target.message_id.as_deref().unwrap_or(MEETING_MESSAGE_ID)),
        encoded(&target.organizer_id),
        encoded(&target.tenant_id),
    );
    Ok((url, Value::String(page.into())))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn board_with(link: &str) -> String {
        let link = base64::engine::general_purpose::STANDARD.encode(link);
        let mut page = Url::parse("https://app.whiteboard.microsoft.com/meeting?embed=1").unwrap();
        page.query_pairs_mut()
            .append_pair("encodedShareLink", &link);
        page.into()
    }

    fn meeting() -> MeetingTarget {
        MeetingTarget {
            thread_id: "19:meeting_abc@thread.v2".into(),
            message_id: None,
            tenant_id: "tenant".into(),
            organizer_id: "organizer".into(),
            meeting_data: None,
        }
    }

    #[test]
    fn a_kept_board_address_has_no_proof_token() {
        let address =
            "https://app.whiteboard.microsoft.com/meeting?embed=1&proofToken=secret&x=a%20b";
        let (url, body) = store_board_request(&meeting(), address).unwrap();
        let kept = body.as_str().unwrap();
        assert!(!kept.contains("secret"), "{kept}");
        assert!(kept.contains("embed=1") && kept.contains("x=a"), "{kept}");
        assert!(url.ends_with(
            "/beta/meetings/v2/whiteboard?threadId=19%3Ameeting_abc%40thread.v2&messageId=0&organizerId=organizer&tenantId=tenant"
        ));
    }

    #[test]
    fn others_can_read_what_we_share() {
        let page = "https://app.whiteboard.microsoft.com/meeting?embed=1";
        let page = started_address(page, &meeting(), "me").unwrap();
        let identifier = sharing_identifier(&page, "https://share.example", &meeting());
        let content = base64::engine::general_purpose::STANDARD
            .decode(identifier)
            .unwrap();
        let content: Value = serde_json::from_slice(&content).unwrap();
        assert_eq!(content["type"], "whiteboard");
        assert_eq!(content["url"], page);
        assert_eq!(content["messageId"], "0");
        assert_eq!(content["shareUrl"], "https://share.example");
        assert!(page.contains("initiatorId=me&initiatorTimestamp="));
        assert!(page.ends_with("&meetingType=0&meetingTenantId=tenant"));
    }

    #[test]
    fn the_browser_opens_the_file_of_the_board() {
        let file = "https://contoso-my.sharepoint.com/:wb:/g/personal/ana/Ab_c?e=1~2";
        assert_eq!(browser_page(&board_with(file)), file);
        let encoded_twice = board_with(file).replace("%3D", "%253D");
        assert_eq!(browser_page(&encoded_twice), file);
    }

    #[test]
    fn the_browser_never_opens_a_page_that_only_works_in_teams() {
        let no_board = "https://app.whiteboard.microsoft.com/meeting?embed=1&meetingTitle=Plan";
        assert_eq!(browser_page(no_board), BOARDS_PAGE);
        assert_eq!(
            browser_page(&board_with("https://board.example/x")),
            BOARDS_PAGE
        );
        assert_eq!(browser_page(&board_with("file:///tmp/x")), BOARDS_PAGE);
    }

    #[test]
    fn other_shared_pages_open_as_they_are() {
        for page in [
            "https://contoso.sharepoint.com/deck.pptx?embed=1",
            "https://whiteboard.microsoft.com/boards/1",
        ] {
            assert_eq!(browser_page(page), page);
        }
    }

    #[test]
    fn the_page_inside_the_app_names_the_meeting_and_the_viewer() {
        let viewer = BoardViewer {
            starts_it: true,
            thread_id: "19:meeting@thread.v2;messageid=5".into(),
            meeting_tenant_id: "tenant-2".into(),
            user_id: "user-1".into(),
            tenant_id: "tenant-1".into(),
            culture: "de".into(),
        };
        let page = board_page(
            "https://app.whiteboard.microsoft.com/meeting?embed=1",
            &viewer,
        );
        let page = Url::parse(&page.unwrap()).unwrap();
        let value = |name: &str| {
            let mut found = page.query_pairs().filter(|(key, _)| key == name);
            let value = found.next().map(|(_, value)| value.into_owned());
            assert!(found.next().is_none(), "{name}");
            value.unwrap()
        };
        assert_eq!(value("embed"), "1");
        assert_eq!(value("isInitiator"), "1");
        assert_eq!(value("meetingTenantId"), "tenant-2");
        let meeting = base64::engine::general_purpose::STANDARD.decode(value("meetingId"));
        assert_eq!(meeting.unwrap(), b"0#19:meeting@thread.v2#0");
        for other in [
            "http://app.whiteboard.microsoft.com/meeting?embed=1",
            "https://app.whiteboard.microsoft.com.example.com/meeting",
            "https://example.com/meeting",
        ] {
            assert_eq!(board_page(other, &viewer), None, "{other}");
        }
    }

    fn share(url: &str, subject: &str) -> Value {
        json!({"contentSharingUpdate": {
            "sessionId": "s-1",
            "identifier": "app-id",
            "presenter": {"id": "8:orgid:ana", "displayName": "Ana"},
            "subject": subject,
            "sequenceNumber": 2,
            "sessionState": {"url": url, "passThrough": "x"},
            "links": {"contentSharingController": "https://css.skype.com/contentshare/1"},
        }})
    }

    #[test]
    fn a_board_url_marks_the_share_as_a_whiteboard() {
        let parsed = content_share(&share(
            "https://app.whiteboard.microsoft.com/me/whiteboards/x?encodedShareLink=1",
            "Meeting",
        ))
        .unwrap();
        assert!(parsed.whiteboard);
        assert_eq!(parsed.presenter.as_deref(), Some("8:orgid:ana"));
        assert_eq!(parsed.session_id, "s-1");
        assert!(parsed.url.as_deref().unwrap().contains("encodedShareLink"));
    }

    #[test]
    fn the_name_marks_a_whiteboard_when_the_url_does_not() {
        assert!(
            content_share(&share("https://example.com/board", "Microsoft Whiteboard"))
                .unwrap()
                .whiteboard
        );
        assert!(
            !content_share(&share("https://example.com/deck", "Quarterly slides"))
                .unwrap()
                .whiteboard
        );
    }

    #[test]
    fn a_string_presenter_and_a_missing_url_still_parse() {
        let body = json!({"sessionId": "s", "presenter": "8:orgid:bo", "identifier": "whiteboard", "sessionState": {}});
        let parsed = content_share(&body).unwrap();
        assert_eq!(parsed.presenter.as_deref(), Some("8:orgid:bo"));
        assert!(parsed.url.is_none());
        assert!(parsed.whiteboard);
        assert!(content_share(&json!({"sessionId": "s"})).is_none());
    }

    #[test]
    fn a_document_share_with_a_web_url_is_supported_and_non_web_shares_are_ignored() {
        let deck = content_share(&share(
            "https://contoso.sharepoint.com/sites/eng/Q3-slides.pptx",
            "Q3 slides.pptx",
        ))
        .unwrap();
        assert!(!deck.whiteboard);
        assert!(deck.is_supported());
        assert_eq!(deck.subject, "Q3 slides.pptx");

        let alt_keys = json!({
            "sessionId": "s-2",
            "presenter": "8:orgid:bo",
            "identifier": "powerpoint-live",
            "sessionState": {
                "shareUrl": "https://contoso.sharepoint.com/decks/review",
                "fileName": "Architecture.pptx"
            }
        });
        let parsed = content_share(&alt_keys).unwrap();
        assert!(!parsed.whiteboard);
        assert!(parsed.is_supported());
        assert_eq!(parsed.subject, "Architecture.pptx");
        assert_eq!(
            parsed.url.as_deref(),
            Some("https://contoso.sharepoint.com/decks/review")
        );

        let encoded_state = json!({
            "sessionId": "s-3",
            "presenter": "8:orgid:bo",
            "identifier": "powerpoint-live",
            "sessionState": "{\"webUrl\":\"https://contoso.sharepoint.com/decks/q4\",\"title\":\"Q4 Plan\"}"
        });
        let parsed = content_share(&encoded_state).unwrap();
        assert!(parsed.is_supported());
        assert_eq!(parsed.subject, "Q4 Plan");

        for rejected in [
            json!({"sessionId": "s", "identifier": "app", "sessionState": {}}),
            json!({"sessionId": "s", "identifier": "app", "sessionState": {"url": "javascript:alert(1)"}}),
            json!({"sessionId": "s", "identifier": "app", "sessionState": {"url": "file:///etc/passwd"}}),
            json!({"sessionId": "s", "identifier": "app", "sessionState": {"url": "ms-word:ofe|u|https://attacker.example/a.docx"}}),
            json!({"sessionId": "s", "identifier": "app", "sessionState": {"url": "not-a-url"}}),
        ] {
            let parsed = content_share(&rejected).unwrap();
            assert!(!parsed.whiteboard);
            assert!(!parsed.is_supported(), "should reject {rejected}");
            assert!(
                parsed.url.is_none(),
                "non-web url should be dropped for {rejected}"
            );
        }
    }

    #[test]
    fn non_web_url_never_shadows_web_url_or_bypasses_whiteboard_safety() {
        let shadowed = json!({
            "sessionId": "s-4",
            "presenter": "8:orgid:ana",
            "identifier": "powerpoint-live",
            "sessionState": {
                "url": "ms-powerpoint:ofe|u|https://contoso.sharepoint.com/deck.pptx",
                "presentation": {
                    "webUrl": "https://contoso.sharepoint.com/decks/q4",
                    "fileName": "Nested.pptx"
                }
            }
        });
        let parsed = content_share(&shadowed).unwrap();
        assert!(!parsed.whiteboard);
        assert_eq!(
            parsed.url.as_deref(),
            Some("https://contoso.sharepoint.com/decks/q4")
        );
        assert_eq!(parsed.subject, "Nested.pptx");

        let spoofed_host = share("https://evil.example/whiteboard.microsoft.com/x", "Slides");
        let parsed = content_share(&spoofed_host).unwrap();
        assert!(!parsed.whiteboard);

        let unsafe_wb = share(
            "ms-word:ofe|u|https://attacker.example/x.docx",
            "Whiteboard",
        );
        let parsed = content_share(&unsafe_wb).unwrap();
        assert!(parsed.whiteboard);
        assert!(parsed.url.is_none());
    }

    #[test]
    fn an_update_keeps_what_it_leaves_out() {
        let board = |link: &str| format!("https://app.whiteboard.microsoft.com/meeting{link}");
        let mut shared = content_share(&share(&board(""), "Board")).unwrap();
        update_content_share(
            &mut shared,
            false,
            &share(&board("?encodedShareLink=1"), ""),
        );
        // Updates repeat the description from the start, whose link is older.
        let repeated = json!({
            "identifier": identifier(json!({"type": "whiteboard", "url": board("")})),
            "sessionState": {"passThrough": "x"},
        });
        update_content_share(&mut shared, false, &repeated);
        assert_eq!(shared.url, Some(board("?encodedShareLink=1")));
        assert_eq!(shared.pass_through.as_deref(), Some("x"));
        assert_eq!(shared.subject, "Board");
        assert_eq!(shared.presenter.as_deref(), Some("8:orgid:ana"));

        let mut deck = content_share(&share(
            "https://contoso.sharepoint.com/deck.pptx",
            "Deck.pptx",
        ))
        .unwrap();
        let slide = json!({
            "presenter": {"id": "8:orgid:bo"},
            "sessionState": {"presentationUrlEvent": {"presentationUrl": "https://pods.example/view"}},
        });
        update_content_share(&mut deck, true, &slide);
        assert_eq!(deck.presenter.as_deref(), Some("8:orgid:bo"));
        assert_eq!(
            deck.url.as_deref(),
            Some("https://contoso.sharepoint.com/deck.pptx")
        );
    }

    #[test]
    fn an_identifier_that_describes_nothing_usable_opens_nothing() {
        for broken in ["%%%", "bm90IGpzb24=", &identifier(json!(["ppt"]))] {
            let body = json!({"sessionId": "s", "identifier": broken, "sessionState": null});
            assert!(!content_share(&body).unwrap().is_supported(), "{broken}");
        }
        let local = identifier(json!({
            "type": "ppt", "name": "a.pptx", "url": "file:///etc/passwd", "webUrl": "ms-powerpoint:ofe|u|x",
        }));
        let deck = content_share(&json!({"sessionId": "s", "identifier": local})).unwrap();
        assert!(!deck.is_supported());
    }

    /// What Teams web puts in `identifier`: base64 of a JSON description of the content.
    fn identifier(content: Value) -> String {
        base64::engine::general_purpose::STANDARD.encode(content.to_string())
    }

    #[test]
    fn a_powerpoint_live_deck_takes_its_link_and_name_from_the_identifier() {
        let deck = identifier(json!({
            "type": "ppt",
            "id": "site_list_item",
            "name": "Kế hoạch Q3.pptx",
            "url": "https://contoso.sharepoint.com/sites/eng/Docs/Q3.pptx",
            "webUrl": "https://contoso.sharepoint.com/:p:/r/sites/eng/_layouts/15/Doc.aspx?sourcedoc=1",
            "wacUrl": "",
        }));
        // A deck that was just shared has no session state yet.
        for state in [
            Value::Null,
            json!(
                "{\"slideIndex\":4,\"presentationUrlEvent\":{\"presentationUrl\":\"https://pods.example/view\"}}"
            ),
        ] {
            let parsed = content_share(&json!({
                "sessionId": "s-ppt",
                "identifier": deck,
                "presenter": {"id": "8:orgid:ana"},
                "subject": null,
                "sessionState": state,
            }))
            .expect("deck");
            assert!(parsed.is_supported());
            assert!(!parsed.whiteboard);
            assert_eq!(parsed.subject, "Kế hoạch Q3.pptx");
            assert_eq!(
                parsed.url.as_deref(),
                Some(
                    "https://contoso.sharepoint.com/:p:/r/sites/eng/_layouts/15/Doc.aspx?sourcedoc=1"
                )
            );
        }
    }

    #[test]
    fn the_type_in_the_identifier_says_what_is_shared() {
        let shared = |kind: &str, state: Value| {
            content_share(&json!({
                "sessionId": "s-1",
                "identifier": identifier(json!({
                    "type": kind,
                    "name": "Whiteboard training.pptx",
                    "url": "https://app.whiteboard.microsoft.com/meeting",
                })),
                "sessionState": state,
            }))
        };
        assert!(!shared("ppt", Value::Null).unwrap().whiteboard);
        let board = shared(
            "whiteboard",
            json!({"url": "https://app.whiteboard.microsoft.com/meeting?encodedShareLink=1"}),
        )
        .unwrap();
        assert!(board.whiteboard);
        assert!(board.url.unwrap().contains("encodedShareLink"));
        // Drawing on a shared screen is no content of its own.
        assert!(shared("annotation", Value::Null).is_none());
    }

    #[test]
    fn fallback_filename_mentioning_whiteboard_is_not_classified_as_a_whiteboard() {
        let body = json!({
            "sessionId": "s-wb-doc",
            "identifier": "com.microsoft.teamspace.tab.powerpoint",
            "sessionState": {
                "fileName": "Whiteboard training.pptx",
                "webUrl": "https://contoso.sharepoint.com/sites/eng/Whiteboard%20training.pptx"
            }
        });
        let share = content_share(&body).expect("document share");
        assert!(!share.whiteboard);
        assert_eq!(share.subject, "Whiteboard training.pptx");
    }

    #[test]
    fn the_page_of_an_app_is_told_like_teams_does_and_read_back() {
        let app = StageApp {
            app_id: "app-1".into(),
            name: "Polls".into(),
            url: "https://app.example/?t={theme}".into(),
        };
        let identifier = app_identifier(&app, &meeting());
        let mut told = shared_content(&identifier).unwrap();
        assert_eq!(told["conversationId"], "19:meeting_abc@thread.v2|app-1");
        assert_eq!(told["messageId"], "0");
        let body = |identifier: String| json!({"contentSharing": {"identifier": identifier}});
        let mut share = content_share(&body(identifier)).unwrap();
        assert_eq!(share.app_id.as_deref(), Some("app-1"));
        assert_eq!(share.url.as_deref(), Some(app.url.as_str()));
        assert_eq!(share.subject, "Polls");
        assert!(!share.whiteboard && share.is_supported());

        // Only who shares it says where the page is.
        let state = json!({"sessionState": r#"{"url": "https://other.example/"}"#});
        update_content_share(&mut share, false, &state);
        assert_eq!(share.url.as_deref(), Some(app.url.as_str()));

        told["conversationId"] = json!("19:meeting_abc@thread.v2");
        told["id"] = json!("app-2");
        let named = base64::engine::general_purpose::STANDARD.encode(told.to_string());
        let share = content_share(&body(named)).unwrap();
        assert_eq!(share.app_id.as_deref(), Some("app-2"));
    }

    #[test]
    fn the_board_request_names_the_meeting() {
        let target = MeetingTarget {
            thread_id: "19:meeting_x@thread.v2".into(),
            message_id: None,
            tenant_id: "t-1".into(),
            organizer_id: "o-1".into(),
            meeting_data: None,
        };
        let url = board_url(&target, "Q3 plan");
        assert!(
            url.starts_with("https://teams.cloud.microsoft/api/mt/emea/beta/meetings/fluidboard?")
        );
        assert!(url.contains("threadId=19%3Ameeting_x%40thread.v2"));
        assert!(url.contains("messageId=0&organizerId=o-1&tenantId=t-1&meetingTitle=Q3%20plan"));
    }
}
