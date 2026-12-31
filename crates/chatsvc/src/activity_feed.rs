use std::collections::{BTreeMap, HashSet};

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use session::{Method, Request, Session};

use crate::error::{Error, Result};
use crate::messages::{MessageTransport, SessionMessageTransport, encode, ensure_success};
use crate::pins::DEFAULT_REGION;

pub const ACTIVITY_FEED_ID: &str = "48:notifications";
const PAGE_SIZE: usize = 200;
const MAX_PAGES: usize = 3;
const READ_PROPERTY: &str = "isread";
const SEEN_PROPERTY: &str = "consumptionhorizon";
const BOOKMARK_PROPERTY: &str = "consumptionHorizonBookmark";
const MEETING_THREAD_PREFIX: &str = "19:meeting_";
const MEETING_THREAD_SUFFIX: &str = "@thread.v2";

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ActivityItem {
    pub message_id: String,
    pub activity_id: String,
    pub activity_type: String,
    pub activity_subtype: String,
    pub source_thread_id: String,
    pub source_message_id: Option<String>,
    pub source_reply_chain_id: Option<String>,
    pub source_user_id: Option<String>,
    pub source_user_name: String,
    pub source_app_name: Option<String>,
    pub preview: String,
    pub preview_template: String,
    pub thread_topic: Option<String>,
    pub thread_type: Option<String>,
    pub count: u32,
    pub timestamp_ms: i64,
    pub version_ms: i64,
    pub read_flag: bool,
    pub tap_url: Option<String>,
    pub meeting_thread_id: Option<String>,
    #[serde(default)]
    pub template_parameters: BTreeMap<String, String>,
    pub event_start_ms: Option<i64>,
    pub event_end_ms: Option<i64>,
}

/// `seen_ms`: the bell horizon (`consumptionhorizon`), `bookmark_ms`: Mark all as read (`consumptionHorizonBookmark`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ActivityHorizons {
    pub seen_ms: i64,
    pub bookmark_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ActivitySnapshot {
    pub items: Vec<ActivityItem>,
    pub horizons: ActivityHorizons,
}

impl ActivitySnapshot {
    /// Teams `isActivityRead` (module 804106): the item flag, or the Mark all as read bookmark at or after its version.
    pub fn is_read(&self, item: &ActivityItem) -> bool {
        item.read_flag || self.horizons.bookmark_ms >= item.version_ms
    }

    /// Teams `getUnreadMetadataInfo`: unread and newer than the bell horizon.
    pub fn counts_for_bell(&self, item: &ActivityItem) -> bool {
        !self.is_read(item) && item.timestamp_ms > self.horizons.seen_ms
    }

    pub fn mark_read(&mut self, message_id: &str) -> bool {
        let Some(item) = self
            .items
            .iter_mut()
            .find(|item| item.message_id == message_id && !item.read_flag)
        else {
            return false;
        };
        item.read_flag = true;
        true
    }

    pub fn mark_all_read(&mut self, now_ms: i64) {
        self.horizons.bookmark_ms = self.horizons.bookmark_ms.max(now_ms);
    }

    /// The write gives the item a new version on the server, past the Mark all as read bookmark.
    pub fn mark_unread(&mut self, message_id: &str) {
        let bookmark_ms = self.horizons.bookmark_ms;
        if let Some(item) = self
            .items
            .iter_mut()
            .find(|item| item.message_id == message_id)
        {
            item.read_flag = false;
            item.version_ms = item.version_ms.max(bookmark_ms + 1);
        }
    }
}

/// What was marked here and the server's list may not show yet: a fetch can start before the
/// write lands.
#[derive(Debug, Default)]
pub struct PendingActivityMarks {
    read: HashSet<String>,
    unread: HashSet<String>,
    removed: HashSet<String>,
    all_read_ms: Option<i64>,
}

impl PendingActivityMarks {
    pub fn read(&mut self, message_id: &str) {
        self.unread.remove(message_id);
        self.read.insert(message_id.to_owned());
    }

    pub fn unread(&mut self, message_id: &str) {
        self.read.remove(message_id);
        self.unread.insert(message_id.to_owned());
    }

    pub fn removed(&mut self, message_id: &str) {
        self.removed.insert(message_id.to_owned());
    }

    pub fn all_read(&mut self, now_ms: i64) {
        self.unread.clear();
        self.all_read_ms = self.all_read_ms.max(Some(now_ms));
    }

    /// The write was refused.
    pub fn forget(&mut self, message_id: &str) {
        self.read.remove(message_id);
        self.unread.remove(message_id);
        self.removed.remove(message_id);
    }

    pub fn forget_all_read(&mut self) {
        self.all_read_ms = None;
    }

    /// For a list from the server: drops the marks it already shows and puts the others on it.
    pub fn settle(&mut self, snapshot: &mut ActivitySnapshot) {
        let shows = |message_id: &String, read: bool| {
            snapshot
                .items
                .iter()
                .any(|item| item.message_id == *message_id && snapshot.is_read(item) == read)
        };
        self.read.retain(|message_id| shows(message_id, false));
        self.unread.retain(|message_id| shows(message_id, true));
        self.all_read_ms = self
            .all_read_ms
            .filter(|marked_ms| snapshot.horizons.bookmark_ms < *marked_ms);
        self.apply(snapshot);
    }

    /// For the stored list, which proves nothing about the server's.
    pub fn apply(&self, snapshot: &mut ActivitySnapshot) {
        for message_id in &self.read {
            snapshot.mark_read(message_id);
        }
        if let Some(marked_ms) = self.all_read_ms {
            snapshot.mark_all_read(marked_ms);
        }
        for message_id in &self.unread {
            snapshot.mark_unread(message_id);
        }
        snapshot
            .items
            .retain(|item| !self.removed.contains(&item.message_id));
    }
}

pub struct ActivityFeed<T: MessageTransport = SessionMessageTransport> {
    transport: T,
    conversation_url: String,
}

impl ActivityFeed<SessionMessageTransport> {
    pub fn new(session: &Session) -> Self {
        ActivityFeed::with_transport(SessionMessageTransport::new(session), DEFAULT_REGION)
    }
}

impl<T: MessageTransport> ActivityFeed<T> {
    pub fn with_transport(transport: T, region: &str) -> Self {
        Self::with_conversation_url(
            transport,
            format!(
                "https://teams.cloud.microsoft/api/chatsvc/{region}/v1/users/ME/conversations/{}",
                encode(ACTIVITY_FEED_ID)
            ),
        )
    }

    /// Targets an explicit `48:notifications` conversation URL (for example consumer `teams.live.com`).
    pub fn with_conversation_url(transport: T, conversation_url: String) -> Self {
        ActivityFeed {
            transport,
            conversation_url,
        }
    }

    pub fn first_page_url(&self) -> String {
        format!(
            "{}/messages?view=msnp24Equivalent|supportsMessageProperties&pageSize={PAGE_SIZE}&startTime=1",
            self.conversation_url
        )
    }

    pub async fn snapshot(&self) -> Result<ActivitySnapshot> {
        let answer = self
            .transport
            .send(Request::get(&self.conversation_url))
            .await?;
        // An account that never had an activity has no such conversation yet, only an empty list.
        if answer.status != 404 {
            ensure_success(&answer)?;
        }
        let horizons = parse_horizons(&answer.body);
        let mut items = Vec::new();
        let mut next_url = Some(self.first_page_url());
        for _ in 0..MAX_PAGES {
            let Some(url) = next_url.take() else {
                break;
            };
            let answer = self.transport.send(Request::get(&url)).await?;
            ensure_success(&answer)?;
            items.extend(parse_page(&answer.body)?);
            next_url = answer
                .body
                .pointer("/_metadata/backwardLink")
                .and_then(Value::as_str)
                .filter(|link| !link.is_empty() && *link != url)
                .and_then(|link| backward_page_url(&self.conversation_url, link))
                .filter(|next| *next != url);
        }
        keep_newest_versions(&mut items);
        items.sort_by_key(|item| std::cmp::Reverse(item.timestamp_ms));
        Ok(ActivitySnapshot { items, horizons })
    }

    /// Teams `markReadStatus`: the `isread` property on the activity message.
    pub async fn mark_read(&self, message_id: &str) -> Result<()> {
        self.put_read(message_id, true).await
    }

    pub async fn mark_unread(&self, message_id: &str) -> Result<()> {
        self.put_read(message_id, false).await
    }

    /// Teams deletes the activity's message from the feed conversation.
    pub async fn remove(&self, message_id: &str) -> Result<()> {
        let url = format!(
            "{}/messages/{}?behavior=softDelete",
            self.conversation_url,
            encode(message_id)
        );
        let answer = self.transport.send(Request::delete(&url)).await?;
        ensure_success(&answer)
    }

    async fn put_read(&self, message_id: &str, read: bool) -> Result<()> {
        let url = format!(
            "{}/messages/{}/properties?name={READ_PROPERTY}",
            self.conversation_url,
            encode(message_id)
        );
        let body = json!({ READ_PROPERTY: read.to_string() });
        let answer = self
            .transport
            .send(Request::with_body(Method::Put, url, body))
            .await?;
        ensure_success(&answer)
    }

    /// Teams `setConsumptionHorizonBookmark`: everything up to now counts as read.
    pub async fn mark_all_read(&self, now_ms: i64) -> Result<()> {
        let url = format!(
            "{}/properties?name={BOOKMARK_PROPERTY}",
            self.conversation_url
        );
        let body = json!({ BOOKMARK_PROPERTY: format!("0;{now_ms};0") });
        let answer = self
            .transport
            .send(Request::with_body(Method::Put, url, body))
            .await?;
        ensure_success(&answer)
    }
}

pub fn parse_horizons(conversation: &Value) -> ActivityHorizons {
    let properties = &conversation["properties"];
    let seen = horizon_parts(properties[SEEN_PROPERTY].as_str());
    let bookmark = horizon_parts(properties[BOOKMARK_PROPERTY].as_str());
    ActivityHorizons {
        seen_ms: seen.map_or(0, |(arrival, _)| arrival),
        bookmark_ms: bookmark.map_or(
            0,
            |(arrival, timestamp)| {
                if arrival == 0 { timestamp } else { arrival }
            },
        ),
    }
}

fn horizon_parts(text: Option<&str>) -> Option<(i64, i64)> {
    let mut parts = text?.split(';');
    let arrival = parts.next()?.trim().parse().ok()?;
    let timestamp = parts.next()?.trim().parse().ok()?;
    Some((arrival, timestamp))
}

/// Two pages can repeat an entry that changed in between.
fn keep_newest_versions(items: &mut Vec<ActivityItem>) {
    items.sort_by_key(|item| std::cmp::Reverse(item.version_ms));
    let mut listed = HashSet::new();
    items.retain(|item| listed.insert(item.message_id.clone()));
}

pub fn parse_page(body: &Value) -> Result<Vec<ActivityItem>> {
    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::UnexpectedAnswer("activity messages missing".into()))?;
    Ok(messages.iter().filter_map(activity_item).collect())
}

fn activity_item(message: &Value) -> Option<ActivityItem> {
    let properties = message.get("properties")?;
    if properties
        .get("deletetime")
        .is_some_and(|value| !value.is_null())
    {
        return None;
    }
    let activity = object_property(properties, "activity")?;
    let text = |key: &str| activity.get(key).and_then(text_of);
    let context = activity.get("activityContext");
    let location = context
        .and_then(|context| object_property(context, "location"))
        .and_then(|location| {
            location
                .get("Custom")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let message_id = message.get("id").and_then(text_of)?;
    let version_ms = message
        .get("version")
        .and_then(timestamp_ms)
        .unwrap_or_default();
    let timestamp_ms = activity
        .get("activityTimestamp")
        .and_then(timestamp_ms)
        .or_else(|| message.get("originalarrivaltime").and_then(timestamp_ms))
        .unwrap_or(version_ms);
    Some(ActivityItem {
        activity_id: text("activityId").unwrap_or_else(|| message_id.clone()),
        message_id,
        activity_type: text("activityType")?,
        activity_subtype: text("activitySubtype").unwrap_or_default(),
        source_thread_id: text("sourceThreadId").unwrap_or_default(),
        source_message_id: text("sourceMessageId"),
        source_reply_chain_id: text("sourceReplyChainId"),
        source_user_id: text("sourceUserId"),
        source_user_name: text("sourceUserImDisplayName").unwrap_or_default(),
        source_app_name: text("sourceAppDisplayName"),
        preview: text("messagePreview").unwrap_or_default(),
        preview_template: text("messagePreviewTemplateOption").unwrap_or_default(),
        thread_topic: text("sourceThreadTopic"),
        thread_type: text("sourceThreadType"),
        count: text("count")
            .and_then(|count| count.parse().ok())
            .unwrap_or(1),
        timestamp_ms,
        version_ms,
        read_flag: flag(properties.get(READ_PROPERTY)),
        tap_url: text("customTapAction"),
        meeting_thread_id: meeting_thread_in(&activity.to_string()),
        template_parameters: context
            .and_then(|context| object_property(context, "templateParameters"))
            .and_then(|parameters| parameters.as_object().cloned())
            .map(|parameters| {
                parameters
                    .iter()
                    .filter_map(|(key, value)| Some((key.clone(), text_of(value)?)))
                    .collect()
            })
            .unwrap_or_default(),
        event_start_ms: tag_time(&location, "StartDateTime"),
        event_end_ms: tag_time(&location, "EndDateTime"),
    })
}

fn tag_time(text: &str, tag: &str) -> Option<i64> {
    let open = format!("<{tag}>");
    let start = text.find(&open)? + open.len();
    let end = start + text[start..].find(&format!("</{tag}>"))?;
    timestamp_ms(&Value::String(text[start..end].to_owned()))
}

fn meeting_thread_in(text: &str) -> Option<String> {
    let decoded = text
        .replace("%3a", ":")
        .replace("%3A", ":")
        .replace("%40", "@");
    let start = decoded.find(MEETING_THREAD_PREFIX)?;
    let rest = &decoded[start..];
    let end = rest.find(MEETING_THREAD_SUFFIX)? + MEETING_THREAD_SUFFIX.len();
    let thread_id = &rest[..end];
    thread_id
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || "_:@.-=".contains(character))
        .then(|| thread_id.to_owned())
}

fn object_property(properties: &Value, key: &str) -> Option<Value> {
    match properties.get(key)? {
        Value::String(text) => serde_json::from_str::<Value>(text)
            .ok()
            .filter(Value::is_object),
        other if other.is_object() => Some(other.clone()),
        _ => None,
    }
}

fn text_of(value: &Value) -> Option<String> {
    crate::json_id::id_text(value)
}

fn flag(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => text.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

fn timestamp_ms(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.parse::<i64>().ok().or_else(|| {
            DateTime::parse_from_rfc3339(text)
                .ok()
                .map(|time| time.timestamp_millis())
        }),
        _ => None,
    }
}

/// Keeps pagination on `conversation_url` when a server echoes a different host in `backwardLink`.
/// Rejects non-HTTPS, credentialed, or port-mismatched links and cross-host links with no query.
fn backward_page_url(conversation_url: &str, backward_link: &str) -> Option<String> {
    let parsed = url::Url::parse(backward_link).ok()?;
    let base = url::Url::parse(conversation_url).ok()?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port() != base.port()
    {
        return None;
    }
    if parsed.host_str() == base.host_str() {
        return Some(backward_link.to_owned());
    }
    let query = parsed.query().filter(|query| !query.is_empty())?;
    let trimmed_base = conversation_url.trim_end_matches('/');
    Some(format!("{trimmed_base}/messages?{query}"))
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use session::ApiResponse;

    use super::*;

    const BASE: &str = "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/48%3Anotifications";

    struct Canned {
        answers: Mutex<VecDeque<(u16, Value)>>,
        requests: Mutex<Vec<Request>>,
    }

    impl Canned {
        fn new(answers: Vec<(u16, Value)>) -> Self {
            Canned {
                answers: Mutex::new(answers.into()),
                requests: Mutex::new(Vec::new()),
            }
        }
    }

    impl MessageTransport for &Canned {
        async fn send(&self, request: Request) -> Result<ApiResponse> {
            self.requests.lock().unwrap().push(request);
            let (status, body) = self.answers.lock().unwrap().pop_front().expect("exhausted");
            Ok(ApiResponse {
                status,
                body,
                retry_after: None,
            })
        }
    }

    fn message(id: &str, version: i64, activity: Value, isread: &str) -> Value {
        json!({
            "id": id,
            "version": version.to_string(),
            "originalarrivaltime": "2026-10-17T08:00:00.000Z",
            "properties": {"activity": activity.to_string(), "isread": isread}
        })
    }

    #[test]
    fn maps_an_activity_message() {
        let body = json!({"messages": [
            message("1791368000001", 1791368000500, json!({
                "activityId": 4711, "activityType": "reactionInChat", "activitySubtype": "heart",
                "activityTimestamp": "1791368000000", "sourceThreadId": "19:a@thread.v2",
                "sourceMessageId": 1791367000000.0, "sourceReplyChainId": "1791367000000",
                "sourceUserId": "8:orgid:user-1", "sourceUserImDisplayName": "Ada Example",
                "messagePreview": "Ship it", "messagePreviewTemplateOption": "hasText",
                "sourceThreadTopic": "Release", "sourceThreadType": "chat", "count": "3"
            }), "false"),
            {"id": "2", "version": "1", "properties": {}},
            {"id": "3", "version": "1", "properties": {"deletetime": "5", "activity": {"activityType": "mention"}}}
        ]});
        let items = parse_page(&body).unwrap();
        assert_eq!(
            items,
            [ActivityItem {
                message_id: "1791368000001".into(),
                activity_id: "4711".into(),
                activity_type: "reactionInChat".into(),
                activity_subtype: "heart".into(),
                source_thread_id: "19:a@thread.v2".into(),
                source_message_id: Some("1791367000000".into()),
                source_reply_chain_id: Some("1791367000000".into()),
                source_user_id: Some("8:orgid:user-1".into()),
                source_user_name: "Ada Example".into(),
                source_app_name: None,
                preview: "Ship it".into(),
                preview_template: "hasText".into(),
                thread_topic: Some("Release".into()),
                thread_type: Some("chat".into()),
                count: 3,
                timestamp_ms: 1791368000000,
                version_ms: 1791368000500,
                read_flag: false,
                tap_url: None,
                meeting_thread_id: None,
                ..ActivityItem::default()
            }]
        );
    }

    #[test]
    fn an_app_activity_keeps_its_tap_link_and_the_meeting_it_names() {
        let body = json!({"messages": [
            message("1", 1, json!({
                "activityType": "msGraph", "activitySubtype": "recapIsReadyV2",
                "customTapAction": "https://teams.microsoft.com/l/entity/x?context=%7B%22threadId%22%3A%2219%3Ameeting_Zm9v%40thread.v2%22%7D",
            }), "false"),
            message("2", 1, json!({
                "activityType": "msGraph", "activitySubtype": "recapIsReadyV2",
                "activityContext": {"templateParameters": "{\"threadId\":\"19:meeting_YmFy@thread.v2\"}"},
            }), "false"),
        ]});
        let items = parse_page(&body).unwrap();
        assert!(
            items[0]
                .tap_url
                .as_deref()
                .unwrap()
                .starts_with("https://teams.microsoft.com/l/entity/")
        );
        assert_eq!(
            items[0].meeting_thread_id.as_deref(),
            Some("19:meeting_Zm9v@thread.v2")
        );
        assert_eq!(items[1].tap_url, None);
        assert_eq!(
            items[1].meeting_thread_id.as_deref(),
            Some("19:meeting_YmFy@thread.v2")
        );
    }

    #[test]
    fn an_app_activity_keeps_its_template_parameters_and_time_range() {
        let body = json!({"messages": [message("1", 1, json!({
            "activityType": "msGraph", "activitySubtype": "recapIsReadyForFollowedMeetingsV2",
            "activityContext": {
                "location": "{\"Custom\":\"<DateTimeRange><StartDateTime>2026-11-05T08:00:00.0000000Z</StartDateTime><EndDateTime>2026-11-05T09:00:00.0000000Z</EndDateTime></DateTimeRange>\"}",
                "templateParameters": "{\"subject\":\"Following: Sprint Demo \"}",
            },
        }), "false")]});
        let item = &parse_page(&body).unwrap()[0];
        assert_eq!(
            item.template_parameters.get("subject").map(String::as_str),
            Some("Following: Sprint Demo ")
        );
        assert_eq!(item.event_start_ms, Some(1793865600000));
        assert_eq!(item.event_end_ms, Some(1793869200000));
    }

    #[test]
    fn reads_both_horizons_of_the_feed_conversation() {
        let conversation = json!({"properties": {
            "consumptionhorizon": "1791368000000;1791368005000;1791368000000",
            "consumptionHorizonBookmark": "0;1791000000000;0"
        }});
        assert_eq!(
            parse_horizons(&conversation),
            ActivityHorizons {
                seen_ms: 1791368000000,
                bookmark_ms: 1791000000000
            }
        );
        assert_eq!(parse_horizons(&json!({})), ActivityHorizons::default());
    }

    #[test]
    fn read_and_bell_follow_the_teams_rules() {
        let item = |version_ms: i64, read_flag: bool| ActivityItem {
            version_ms,
            timestamp_ms: version_ms,
            read_flag,
            ..ActivityItem::default()
        };
        let snapshot = ActivitySnapshot {
            items: Vec::new(),
            horizons: ActivityHorizons {
                seen_ms: 300,
                bookmark_ms: 200,
            },
        };
        assert!(snapshot.is_read(&item(150, false)));
        assert!(snapshot.is_read(&item(250, true)));
        assert!(!snapshot.is_read(&item(250, false)));
        assert!(!snapshot.counts_for_bell(&item(250, false)));
        assert!(snapshot.counts_for_bell(&item(350, false)));
        assert!(!snapshot.counts_for_bell(&item(350, true)));
    }

    #[test]
    fn backward_page_url_enforces_https_and_rewrites_cross_host_queries() {
        let base = "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations/48%3Anotifications";
        assert_eq!(
            backward_page_url(base, "https://teams.live.com/next?startTime=2").as_deref(),
            Some("https://teams.live.com/next?startTime=2")
        );
        assert_eq!(
            backward_page_url(base, "https://msgapi.teams.live.com/next?startTime=2").as_deref(),
            Some(
                "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations/48%3Anotifications/messages?startTime=2"
            )
        );
        assert_eq!(backward_page_url(base, "https://evil.example/next"), None);
        assert_eq!(
            backward_page_url(base, "http://teams.live.com/next?startTime=2"),
            None
        );
        assert_eq!(
            backward_page_url(base, "https://user:pass@teams.live.com/next?startTime=2"),
            None
        );
    }

    #[tokio::test]
    async fn snapshot_reads_the_horizons_then_pages_backward() {
        let transport = Canned::new(vec![
            (200, json!({"properties": {"consumptionhorizon": "5;6;7"}})),
            (
                200,
                json!({"messages": [message("a", 10, json!({"activityType": "mention", "activityTimestamp": "10"}), "true")],
                       "_metadata": {"backwardLink": "https://teams.cloud.microsoft/next?page=2"}}),
            ),
            (
                200,
                json!({"messages": [message("b", 20, json!({"activityType": "call", "activityTimestamp": "20"}), "false"),
                                    message("a", 10, json!({"activityType": "mention", "activityTimestamp": "10"}), "true")],
                       "_metadata": {"backwardLink": ""}}),
            ),
        ]);
        let feed = ActivityFeed::with_transport(&transport, "emea");
        let snapshot = feed.snapshot().await.unwrap();
        let ids: Vec<&str> = snapshot
            .items
            .iter()
            .map(|item| item.message_id.as_str())
            .collect();
        assert_eq!(ids, ["b", "a"]);
        assert_eq!(snapshot.horizons.seen_ms, 5);
        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests[0].url, BASE);
        assert_eq!(
            requests[1].url,
            format!(
                "{BASE}/messages?view=msnp24Equivalent|supportsMessageProperties&pageSize=200&startTime=1"
            )
        );
        assert_eq!(requests[2].url, "https://teams.cloud.microsoft/next?page=2");
        assert_eq!(requests.len(), 3);
    }

    #[test]
    fn an_entry_on_two_pages_keeps_its_newest_version() {
        let (read, unread) = (listed("a", 10, true), listed("a", 11, false));
        for mut pages in [
            vec![read.clone(), listed("b", 5, true), unread.clone()],
            vec![unread.clone(), listed("b", 5, true), read],
        ] {
            keep_newest_versions(&mut pages);
            assert_eq!(pages, [unread.clone(), listed("b", 5, true)]);
        }
    }

    #[tokio::test]
    async fn an_account_without_any_activity_has_an_empty_feed() {
        let transport = Canned::new(vec![
            (404, json!({"errorCode": 404})),
            (200, json!({"messages": []})),
        ]);
        let feed = ActivityFeed::with_transport(&transport, "emea");
        assert_eq!(feed.snapshot().await.unwrap(), ActivitySnapshot::default());
    }

    #[tokio::test]
    async fn writes_like_teams() {
        let transport = Canned::new(vec![(200, json!({})), (200, json!({}))]);
        let feed = ActivityFeed::with_transport(&transport, "emea");
        feed.mark_read("1791368000001").await.unwrap();
        feed.mark_all_read(1791368009000).await.unwrap();
        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests[0].method, Method::Put);
        assert_eq!(
            requests[0].url,
            format!("{BASE}/messages/1791368000001/properties?name=isread")
        );
        assert_eq!(requests[0].body, Some(json!({"isread": "true"})));
        assert_eq!(
            requests[1].url,
            format!("{BASE}/properties?name=consumptionHorizonBookmark")
        );
        assert_eq!(
            requests[1].body,
            Some(json!({"consumptionHorizonBookmark": "0;1791368009000;0"}))
        );
    }

    #[test]
    fn local_marks_follow_the_writes() {
        let mut snapshot = ActivitySnapshot {
            items: vec![ActivityItem {
                message_id: "a".into(),
                version_ms: 50,
                ..ActivityItem::default()
            }],
            horizons: ActivityHorizons::default(),
        };
        assert!(!snapshot.is_read(&snapshot.items[0]));
        assert!(snapshot.mark_read("a"));
        assert!(!snapshot.mark_read("a"));
        assert!(snapshot.is_read(&snapshot.items[0]));
        snapshot.items[0].read_flag = false;
        snapshot.mark_all_read(60);
        assert!(snapshot.is_read(&snapshot.items[0]));
    }

    fn listed(message_id: &str, version_ms: i64, read_flag: bool) -> ActivityItem {
        ActivityItem {
            message_id: message_id.into(),
            timestamp_ms: version_ms,
            version_ms,
            read_flag,
            ..ActivityItem::default()
        }
    }

    fn list(items: Vec<ActivityItem>, bookmark_ms: i64) -> ActivitySnapshot {
        ActivitySnapshot {
            items,
            horizons: ActivityHorizons {
                seen_ms: 0,
                bookmark_ms,
            },
        }
    }

    #[test]
    fn a_mark_stays_until_the_server_shows_it() {
        let mut marks = PendingActivityMarks::default();
        marks.read("1");
        let mut stored = list(vec![listed("1", 20, false)], 0);
        marks.apply(&mut stored);
        marks.apply(&mut stored);
        assert!(stored.is_read(&stored.items[0]));
        let mut stale = list(vec![listed("1", 20, false)], 0);
        marks.settle(&mut stale);
        assert!(stale.is_read(&stale.items[0]));
        marks.settle(&mut list(vec![listed("1", 20, true)], 0));
        let mut unread_elsewhere = list(vec![listed("1", 30, false)], 0);
        marks.settle(&mut unread_elsewhere);
        assert!(!unread_elsewhere.is_read(&unread_elsewhere.items[0]));
    }

    #[test]
    fn all_read_stays_until_the_bookmark_moves() {
        let mut marks = PendingActivityMarks::default();
        marks.all_read(50);
        let mut stale = list(vec![listed("1", 20, false)], 0);
        marks.settle(&mut stale);
        assert_eq!(stale.horizons.bookmark_ms, 50);
        marks.settle(&mut list(Vec::new(), 60));
        let mut later = list(Vec::new(), 10);
        marks.settle(&mut later);
        assert_eq!(later.horizons.bookmark_ms, 10);
    }

    #[test]
    fn an_entry_marked_unread_is_unread_after_mark_all_as_read() {
        let mut marks = PendingActivityMarks::default();
        marks.all_read(50);
        marks.unread("1");
        let mut stale = list(vec![listed("1", 20, true), listed("2", 20, false)], 0);
        marks.settle(&mut stale);
        assert!(!stale.is_read(&stale.items[0]));
        assert!(stale.is_read(&stale.items[1]));
        marks.read("1");
        marks.apply(&mut stale);
        assert!(stale.is_read(&stale.items[0]));
    }

    #[test]
    fn a_removed_entry_does_not_come_back_with_an_older_list() {
        let mut marks = PendingActivityMarks::default();
        marks.removed("1");
        let mut stale = list(vec![listed("1", 20, false), listed("2", 20, false)], 0);
        marks.settle(&mut stale);
        assert_eq!(stale.items.len(), 1);
        marks.forget("1");
        let mut refused = list(vec![listed("1", 20, false)], 0);
        marks.settle(&mut refused);
        assert_eq!(refused.items.len(), 1);
    }
}
