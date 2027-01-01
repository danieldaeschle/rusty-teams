use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use session::{Method, Request, Session};

use crate::channel_notifications::{ChannelNotifications, PROPERTY_NAME};
use crate::chat_notifications::{
    self, ChatNotificationMode, ChatNotificationWrite, DesktopNotifications,
};
use crate::error::{Error, Result};
use crate::messages::{MessageTransport, SessionMessageTransport, encode, ensure_success};
use crate::pins::DEFAULT_REGION;
use crate::read_horizon::{self, ReadHorizon};

const PAGE_SIZE: usize = 200;
const MAX_PAGES: usize = 100;
const ALERTS_OFF: &str = "false";
const CLEAR_HISTORY_PROPERTY: &str = "clearHistoryTime";
const RETENTION_PROPERTY: &str = "retentionHorizonV2";
const HIDDEN_TIME_PROPERTY: &str = "unpinnedTime";
const SUGGESTION_QUIET_PROPERTY: &str = "chatScheduleSuggestionSuppressUntil";
const SUGGESTED_REPLIES_PROPERTY: &str = "quickReplyAugmentation";
const HISTORY_HIDDEN_TIME_PROPERTY: &str = "historyHiddenTime";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConversationState {
    pub id: String,
    pub muted: bool,
    pub hidden: Option<bool>,
    pub read: ReadHorizon,
    pub history_cleared_ms: Option<i64>,
    pub hidden_at_ms: Option<i64>,
    /// The retention policy of the organization removed everything up to this time.
    pub retained_from_ms: Option<i64>,
    pub notification_settings: Option<String>,
    /// Whether the chat itself says that it is muted or not. Without it a meeting chat follows the
    /// account settings.
    pub alerts_chosen: bool,
    /// The answer to the invitation of a meeting chat, such as "Accepted".
    pub meeting_answer: Option<String>,
    pub creator: Option<String>,
}

impl ConversationState {
    pub fn desktop_notifications(&self) -> DesktopNotifications {
        chat_notifications::parse_desktop(self.notification_settings.as_deref())
    }
}

pub struct Conversations<T: MessageTransport = SessionMessageTransport> {
    transport: T,
    base_url: String,
}

impl Conversations<SessionMessageTransport> {
    pub fn new(session: &Session) -> Self {
        Self::with_region(session, DEFAULT_REGION)
    }

    pub fn with_region(session: &Session, region: &str) -> Self {
        Conversations::with_transport(SessionMessageTransport::new(session), region)
    }
}

impl<T: MessageTransport> Conversations<T> {
    pub fn with_transport(transport: T, region: &str) -> Self {
        Conversations {
            transport,
            base_url: format!(
                "https://teams.cloud.microsoft/api/chatsvc/{region}/v1/users/ME/conversations"
            ),
        }
    }

    pub fn alerts_url(&self, conversation_id: &str) -> String {
        format!(
            "{}/{}/properties?name=alerts",
            self.base_url,
            encode(conversation_id)
        )
    }

    /// Every conversation of the account, page by page.
    pub async fn conversation_states(&self) -> Result<Vec<ConversationState>> {
        self.states(MAX_PAGES).await
    }

    /// The conversations with the latest activity, in one request.
    pub async fn recent_conversation_states(&self) -> Result<Vec<ConversationState>> {
        self.states(1).await
    }

    async fn states(&self, max_pages: usize) -> Result<Vec<ConversationState>> {
        let url = format!(
            "{}?view=msnp24Equivalent&pageSize={PAGE_SIZE}",
            self.base_url
        );
        let mut states = Vec::new();
        let mut next_url = Some(url);
        for _ in 0..max_pages {
            let Some(url) = next_url.take() else {
                break;
            };
            let answer = self.transport.send(Request::get(&url)).await?;
            ensure_success(&answer)?;
            let page = states_in_page(&answer.body)?;
            if page.is_empty() {
                break;
            }
            states.extend(page);
            next_url = backward_link(&answer.body).filter(|link| *link != url);
        }
        Ok(states)
    }

    pub async fn set_alerts(&self, conversation_id: &str, enabled: bool) -> Result<()> {
        let body = json!({"alerts": if enabled { "true" } else { ALERTS_OFF }});
        let answer = self
            .transport
            .send(Request::with_body(
                Method::Put,
                self.alerts_url(conversation_id),
                body,
            ))
            .await?;
        ensure_success(&answer)
    }

    /// Teams writes the merged notification settings first, then `alerts`.
    pub async fn set_chat_notifications(
        &self,
        conversation_id: &str,
        current_settings: Option<&str>,
        mode: ChatNotificationMode,
        desktop: DesktopNotifications,
    ) -> Result<ChatNotificationWrite> {
        let write = chat_notifications::chat_notification_write(current_settings, mode, desktop);
        let url = format!(
            "{}/{}/properties?name={}",
            self.base_url,
            encode(conversation_id),
            chat_notifications::PROPERTY_NAME
        );
        let body = json!({ chat_notifications::PROPERTY_NAME: write.settings });
        let answer = self
            .transport
            .send(Request::with_body(Method::Put, url, body))
            .await?;
        ensure_success(&answer)?;
        self.set_alerts(conversation_id, write.alerts).await?;
        Ok(write)
    }

    /// Teams' "Remove chat history": everything up to this time disappears for the current user only.
    pub async fn clear_history(&self, conversation_id: &str, cleared_until_ms: i64) -> Result<()> {
        let answer = self
            .transport
            .send(clear_history_request(
                &self.base_url,
                conversation_id,
                cleared_until_ms,
            ))
            .await?;
        ensure_success(&answer)
    }

    pub async fn set_read_horizon(&self, conversation_id: &str, horizon: &str) -> Result<()> {
        self.put_property(conversation_id, read_horizon::PROPERTY_NAME, json!(horizon))
            .await
    }

    /// A channel's horizon for the replies in its threads, written after a reply is sent.
    pub async fn set_reply_chain_horizon(
        &self,
        conversation_id: &str,
        horizon: &str,
    ) -> Result<()> {
        self.put_property(
            conversation_id,
            read_horizon::REPLY_CHAIN_PROPERTY_NAME,
            json!(horizon),
        )
        .await
    }

    /// Teams' "Mark as unread": a bookmark marks the conversation unread even when the last message is my own.
    pub async fn set_read_bookmark(&self, conversation_id: &str, bookmark: &str) -> Result<()> {
        self.put_property(
            conversation_id,
            read_horizon::BOOKMARK_PROPERTY_NAME,
            json!(bookmark),
        )
        .await
    }

    /// Teams' chat "Hide" (`setChatVisibility`): hidden until a newer message; `None` shows it again.
    pub async fn set_hidden_at(
        &self,
        conversation_id: &str,
        hidden_at_ms: Option<i64>,
    ) -> Result<()> {
        self.put_property(conversation_id, HIDDEN_TIME_PROPERTY, json!(hidden_at_ms))
            .await?;
        let history_hidden = hidden_at_ms.map(|millis| millis.to_string());
        self.put_property(
            conversation_id,
            HISTORY_HIDDEN_TIME_PROPERTY,
            json!(history_hidden),
        )
        .await
    }

    /// No suggestion to send at the start of the other person's working hours until then.
    pub async fn quiet_send_suggestion(
        &self,
        conversation_id: &str,
        until: DateTime<Utc>,
    ) -> Result<()> {
        let until = until.to_rfc3339_opts(SecondsFormat::Millis, true);
        self.put_property(conversation_id, SUGGESTION_QUIET_PROPERTY, json!(until))
            .await
    }

    async fn put_property(&self, conversation_id: &str, name: &str, value: Value) -> Result<()> {
        let url = format!(
            "{}/{}/properties?name={name}",
            self.base_url,
            encode(conversation_id)
        );
        let answer = self
            .transport
            .send(Request::with_body(Method::Put, url, json!({ name: value })))
            .await?;
        ensure_success(&answer)
    }

    pub async fn set_channel_notifications(
        &self,
        channel_id: &str,
        notifications: ChannelNotifications,
    ) -> Result<()> {
        let url = format!(
            "{}/{}/properties?name={PROPERTY_NAME}",
            self.base_url,
            encode(channel_id)
        );
        let body = json!({ PROPERTY_NAME: notifications.property_value() });
        let answer = self
            .transport
            .send(Request::with_body(Method::Put, url, body))
            .await?;
        ensure_success(&answer)
    }
}

pub fn clear_history_request(
    base_url: &str,
    conversation_id: &str,
    cleared_until_ms: i64,
) -> Request {
    Request::with_body(
        Method::Put,
        format!(
            "{base_url}/{}/properties?name={CLEAR_HISTORY_PROPERTY}",
            encode(conversation_id)
        ),
        json!({ CLEAR_HISTORY_PROPERTY: cleared_until_ms }),
    )
}

pub fn send_suggestion_quiet_until(conversation: &Value) -> Option<DateTime<Utc>> {
    let until = conversation["properties"][SUGGESTION_QUIET_PROPERTY].as_str()?;
    until.parse().ok()
}

/// The answers Teams suggests in this chat, as the JSON text it keeps them in.
pub fn suggested_replies_of(conversation: &Value) -> Option<&str> {
    conversation["properties"][SUGGESTED_REPLIES_PROPERTY].as_str()
}

fn history_cleared_ms(conversation: &Value) -> Option<i64> {
    millis_of(&conversation["properties"][CLEAR_HISTORY_PROPERTY])
}

fn hidden_at_ms(conversation: &Value) -> Option<i64> {
    [HIDDEN_TIME_PROPERTY, HISTORY_HIDDEN_TIME_PROPERTY]
        .into_iter()
        .filter_map(|name| millis_of(&conversation["properties"][name]))
        .max()
}

fn millis_of(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|millis| *millis > 0)
}

/// One conversation with its thread properties, as Teams reads a meeting or 1:1 thread.
pub fn thread_url(region: &str, thread_id: &str) -> String {
    format!(
        "https://teams.cloud.microsoft/api/chatsvc/{region}/v1/users/ME/conversations/{}?view=msnp24Equivalent",
        encode(thread_id)
    )
}

fn backward_link(body: &Value) -> Option<String> {
    body.pointer("/_metadata/backwardLink")
        .and_then(Value::as_str)
        .filter(|link| !link.is_empty())
        .map(str::to_owned)
}

fn hidden_flag(conversation: &Value) -> Option<bool> {
    let flags: Vec<bool> = [
        &conversation["properties"]["hidden"],
        &conversation["threadProperties"]["hidden"],
    ]
    .into_iter()
    .filter_map(|value| match value {
        Value::Bool(flag) => Some(*flag),
        Value::String(text) => text.parse().ok(),
        _ => None,
    })
    .collect();
    if flags.contains(&true) {
        Some(true)
    } else {
        flags.first().copied()
    }
}

/// `properties.meetingInfo` is JSON in a string.
fn meeting_answer(conversation: &Value) -> Option<String> {
    let info = conversation["properties"]["meetingInfo"].as_str()?;
    let info: Value = serde_json::from_str(info).ok()?;
    info["rsvpStatus"].as_str().map(str::to_owned)
}

fn states_in_page(body: &Value) -> Result<Vec<ConversationState>> {
    let conversations = body
        .get("conversations")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::UnexpectedAnswer("no conversations list".into()))?;
    Ok(conversations
        .iter()
        .filter_map(|conversation| {
            let id = conversation["id"].as_str()?;
            let alerts = conversation["properties"]["alerts"].as_str();
            let muted = alerts == Some(ALERTS_OFF);
            Some(ConversationState {
                id: id.to_owned(),
                muted,
                hidden: hidden_flag(conversation),
                read: ReadHorizon::from_conversation(conversation),
                notification_settings: conversation["properties"]
                    [chat_notifications::PROPERTY_NAME]
                    .as_str()
                    .map(str::to_owned),
                history_cleared_ms: history_cleared_ms(conversation),
                hidden_at_ms: hidden_at_ms(conversation),
                retained_from_ms: millis_of(&conversation["threadProperties"][RETENTION_PROPERTY]),
                alerts_chosen: alerts.is_some_and(|alerts| !alerts.is_empty()),
                meeting_answer: meeting_answer(conversation),
                creator: conversation["threadProperties"]["creator"]
                    .as_str()
                    .map(str::to_owned),
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use session::ApiResponse;

    use super::*;

    struct Canned {
        answers: Mutex<VecDeque<(u16, Value)>>,
        requests: Mutex<Vec<Request>>,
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

    fn canned(answers: Vec<(u16, Value)>) -> Canned {
        Canned {
            answers: Mutex::new(answers.into()),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn state(id: &str, alerts: Option<bool>) -> ConversationState {
        ConversationState {
            id: id.to_owned(),
            muted: alerts == Some(false),
            alerts_chosen: alerts.is_some(),
            ..Default::default()
        }
    }

    const BASE: &str = "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations";

    #[test]
    fn a_meeting_chat_says_how_i_answered() {
        let page = json!({"conversations": [
            {
                "id": "19:meeting_a@thread.v2",
                "properties": {"meetingInfo": "{\"rsvpStatus\":\"Accepted\"}"},
                "threadProperties": {"creator": "8:orgid:ann"},
            },
            {"id": "19:meeting_b@thread.v2", "properties": {"alerts": "true", "meetingInfo": "{"}},
        ]});
        let states = states_in_page(&page).unwrap();
        assert_eq!(states[0].meeting_answer.as_deref(), Some("Accepted"));
        assert_eq!(states[0].creator.as_deref(), Some("8:orgid:ann"));
        assert!(!states[0].alerts_chosen);
        assert_eq!(states[1].meeting_answer, None);
        assert!(states[1].alerts_chosen);
    }

    #[test]
    fn thread_url_escapes_the_thread_id() {
        assert_eq!(
            thread_url("emea", "19:meeting_a@thread.v2"),
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/19%3Ameeting_a%40thread.v2?view=msnp24Equivalent"
        );
    }

    #[tokio::test]
    async fn mute_states_pair_every_conversation_with_its_flag() {
        let transport = canned(vec![(
            200,
            json!({
                "conversations": [
                    {"id": "19:a", "properties": {"alerts": "false"}},
                    {"id": "19:b", "properties": {"alerts": "true"}},
                    {"id": "19:c", "properties": {}},
                    {"id": "19:d"},
                ],
            }),
        )]);
        let states = Conversations::with_transport(&transport, "emea")
            .conversation_states()
            .await
            .unwrap();
        assert_eq!(
            states,
            vec![
                state("19:a", Some(false)),
                state("19:b", Some(true)),
                state("19:c", None),
                state("19:d", None),
            ]
        );
        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].url,
            format!("{BASE}?view=msnp24Equivalent&pageSize=200")
        );
    }

    #[tokio::test]
    async fn mute_states_follow_the_backward_link_through_every_page() {
        let transport = canned(vec![
            (
                200,
                json!({
                    "conversations": [{"id": "19:a", "properties": {"alerts": "true"}}],
                    "_metadata": {"backwardLink": "https://example.test/page2"},
                }),
            ),
            (
                200,
                json!({
                    "conversations": [{"id": "19:old", "properties": {"alerts": "false"}}],
                    "_metadata": {"backwardLink": "https://example.test/page3"},
                }),
            ),
            (200, json!({"conversations": [{"id": "19:oldest"}]})),
        ]);
        let states = Conversations::with_transport(&transport, "emea")
            .conversation_states()
            .await
            .unwrap();
        assert_eq!(
            states,
            vec![
                state("19:a", Some(true)),
                state("19:old", Some(false)),
                state("19:oldest", None),
            ]
        );
        let requests = transport.requests.lock().unwrap();
        let urls: Vec<&str> = requests
            .iter()
            .map(|request| request.url.as_str())
            .collect();
        assert_eq!(urls[1], "https://example.test/page2");
        assert_eq!(urls[2], "https://example.test/page3");
    }

    #[tokio::test]
    async fn the_recent_states_are_one_page() {
        let transport = canned(vec![(
            200,
            json!({
                "conversations": [{"id": "19:a", "properties": {"alerts": "true"}}],
                "_metadata": {"backwardLink": "https://example.test/page2"},
            }),
        )]);
        let states = Conversations::with_transport(&transport, "emea")
            .recent_conversation_states()
            .await
            .unwrap();
        assert_eq!(states, vec![state("19:a", Some(true))]);
        assert_eq!(transport.requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn hidden_flag_is_read_from_the_thread_properties_as_text_or_bool() {
        let transport = canned(vec![(
            200,
            json!({
                "conversations": [
                    {"id": "19:a", "threadProperties": {"hidden": "true"}},
                    {"id": "19:b", "threadProperties": {"hidden": "false"}},
                    {"id": "19:c", "properties": {"hidden": true}},
                    {"id": "19:d", "properties": {}},
                    {"id": "19:e", "properties": {"hidden": "false"}, "threadProperties": {"hidden": "true"}},
                    {"id": "19:f", "properties": {"hidden": "true"}, "threadProperties": {"hidden": "false"}},
                ],
            }),
        )]);
        let states = Conversations::with_transport(&transport, "emea")
            .conversation_states()
            .await
            .unwrap();
        let hidden: Vec<Option<bool>> = states.iter().map(|state| state.hidden).collect();
        assert_eq!(
            hidden,
            [
                Some(true),
                Some(false),
                Some(true),
                None,
                Some(true),
                Some(true)
            ]
        );
    }

    #[test]
    fn the_retention_time_is_a_number_or_text_and_zero_is_none() {
        let retained = |value: Value| {
            let page = json!({"conversations": [
                {"id": "19:a", "threadProperties": {"retentionHorizonV2": value}},
            ]});
            states_in_page(&page).unwrap()[0].retained_from_ms
        };
        assert_eq!(retained(json!(1790000000000_i64)), Some(1790000000000));
        assert_eq!(retained(json!("1790000000000")), Some(1790000000000));
        assert_eq!(retained(json!(0)), None);
        assert_eq!(retained(Value::Null), None);
    }

    #[tokio::test]
    async fn mute_states_fail_on_an_error_status() {
        let transport = canned(vec![(500, Value::Null)]);
        let outcome = Conversations::with_transport(&transport, "emea")
            .conversation_states()
            .await;
        assert!(outcome.is_err());
    }

    #[tokio::test]
    async fn set_alerts_puts_the_flag_as_text() {
        let transport = canned(vec![(200, Value::Null), (200, Value::Null)]);
        let conversations = Conversations::with_transport(&transport, "emea");
        conversations
            .set_alerts("19:a@thread.v2", false)
            .await
            .unwrap();
        conversations
            .set_alerts("19:a@thread.v2", true)
            .await
            .unwrap();
        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests[0].method, Method::Put);
        assert_eq!(
            requests[0].url,
            format!("{BASE}/19%3Aa%40thread.v2/properties?name=alerts")
        );
        assert_eq!(requests[0].body, Some(json!({"alerts": "false"})));
        assert_eq!(requests[1].body, Some(json!({"alerts": "true"})));
    }

    #[tokio::test]
    async fn states_carry_the_read_horizon() {
        let transport = canned(vec![(
            200,
            json!({
                "conversations": [{
                    "id": "19:a",
                    "properties": {"consumptionhorizon": "5;6;7"},
                    "lastMessage": {"originalarrivaltime": "1970-01-01T00:00:00.009Z", "from": "x/contacts/8:orgid:b"},
                }],
            }),
        )]);
        let states = Conversations::with_transport(&transport, "emea")
            .conversation_states()
            .await
            .unwrap();
        assert_eq!(states[0].read.consumed_until_ms, 5);
        assert_eq!(states[0].read.last_message_ms, 9);
        assert!(states[0].read.is_unread("8:orgid:me"));
    }

    #[tokio::test]
    async fn clear_history_puts_the_time_as_a_number() {
        let transport = canned(vec![(200, Value::Null)]);
        Conversations::with_transport(&transport, "emea")
            .clear_history("19:a_b@unq.gbl.spaces", 1_792_200_000_001)
            .await
            .unwrap();
        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests[0].method, Method::Put);
        assert_eq!(
            requests[0].url,
            format!("{BASE}/19%3Aa_b%40unq.gbl.spaces/properties?name=clearHistoryTime")
        );
        assert_eq!(
            requests[0].body,
            Some(json!({"clearHistoryTime": 1_792_200_000_001_i64}))
        );
    }

    #[tokio::test]
    async fn states_carry_the_clear_history_time_as_text_or_number() {
        let transport = canned(vec![(
            200,
            json!({
                "conversations": [
                    {"id": "19:a", "properties": {"clearHistoryTime": "1792200000001"}},
                    {"id": "19:b", "properties": {"clearHistoryTime": 1_792_200_000_002_i64}},
                    {"id": "19:c", "properties": {"clearHistoryTime": "0"}},
                    {"id": "19:d"},
                ],
            }),
        )]);
        let states = Conversations::with_transport(&transport, "emea")
            .conversation_states()
            .await
            .unwrap();
        let cleared: Vec<Option<i64>> = states
            .iter()
            .map(|state| state.history_cleared_ms)
            .collect();
        assert_eq!(
            cleared,
            [Some(1_792_200_000_001), Some(1_792_200_000_002), None, None]
        );
    }

    #[tokio::test]
    async fn set_read_horizon_puts_the_consumption_horizon_property() {
        let transport = canned(vec![(200, Value::Null)]);
        Conversations::with_transport(&transport, "emea")
            .set_read_horizon("19:a@thread.skype", "9;10;0")
            .await
            .unwrap();
        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests[0].method, Method::Put);
        assert_eq!(
            requests[0].url,
            format!("{BASE}/19%3Aa%40thread.skype/properties?name=consumptionhorizon")
        );
        assert_eq!(
            requests[0].body,
            Some(json!({"consumptionhorizon": "9;10;0"}))
        );
    }

    #[tokio::test]
    async fn set_reply_chain_horizon_puts_the_rclch_property() {
        let transport = canned(vec![(200, Value::Null)]);
        Conversations::with_transport(&transport, "emea")
            .set_reply_chain_horizon("19:a@thread.tacv2", "9;10;11")
            .await
            .unwrap();
        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests[0].method, Method::Put);
        assert_eq!(
            requests[0].url,
            format!("{BASE}/19%3Aa%40thread.tacv2/properties?name=rclch")
        );
        assert_eq!(requests[0].body, Some(json!({"rclch": "9;10;11"})));
    }

    #[tokio::test]
    async fn set_read_bookmark_puts_the_bookmark_property() {
        let transport = canned(vec![(200, Value::Null)]);
        Conversations::with_transport(&transport, "emea")
            .set_read_bookmark("48:notes", "8;10;9")
            .await
            .unwrap();
        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests[0].method, Method::Put);
        assert_eq!(
            requests[0].url,
            format!("{BASE}/48%3Anotes/properties?name=consumptionHorizonBookmark")
        );
        assert_eq!(
            requests[0].body,
            Some(json!({"consumptionHorizonBookmark": "8;10;9"}))
        );
    }

    #[tokio::test]
    async fn hide_puts_the_hidden_time_as_number_and_the_history_time_as_text() {
        let transport = canned(vec![(200, Value::Null); 4]);
        let conversations = Conversations::with_transport(&transport, "emea");
        conversations
            .set_hidden_at("48:notes", Some(42))
            .await
            .unwrap();
        conversations.set_hidden_at("48:notes", None).await.unwrap();
        let requests = transport.requests.lock().unwrap();
        let writes: Vec<(String, Option<Value>)> = requests
            .iter()
            .map(|request| (request.url.replace(BASE, ""), request.body.clone()))
            .collect();
        assert_eq!(
            writes,
            [
                (
                    "/48%3Anotes/properties?name=unpinnedTime".to_owned(),
                    Some(json!({"unpinnedTime": 42}))
                ),
                (
                    "/48%3Anotes/properties?name=historyHiddenTime".to_owned(),
                    Some(json!({"historyHiddenTime": "42"}))
                ),
                (
                    "/48%3Anotes/properties?name=unpinnedTime".to_owned(),
                    Some(json!({"unpinnedTime": null}))
                ),
                (
                    "/48%3Anotes/properties?name=historyHiddenTime".to_owned(),
                    Some(json!({"historyHiddenTime": null}))
                ),
            ]
        );
    }

    #[tokio::test]
    async fn states_carry_the_newest_hidden_time() {
        let transport = canned(vec![(
            200,
            json!({"conversations": [
                {"id": "48:notes", "properties": {"unpinnedTime": 30, "historyHiddenTime": "40"}},
                {"id": "19:b", "properties": {"unpinnedTime": "50"}},
                {"id": "19:c", "properties": {}},
            ]}),
        )]);
        let states = Conversations::with_transport(&transport, "emea")
            .conversation_states()
            .await
            .unwrap();
        let hidden: Vec<Option<i64>> = states.iter().map(|state| state.hidden_at_ms).collect();
        assert_eq!(hidden, [Some(40), Some(50), None]);
    }

    #[tokio::test]
    async fn chat_notifications_put_the_settings_then_alerts() {
        let transport = canned(vec![(200, Value::Null), (200, Value::Null)]);
        let write = Conversations::with_transport(&transport, "emea")
            .set_chat_notifications(
                "19:a@thread.v2",
                Some(r#"{"everyone":"On"}"#),
                ChatNotificationMode::Mute,
                DesktopNotifications::MatchAllChats,
            )
            .await
            .unwrap();
        assert!(!write.alerts);
        let requests = transport.requests.lock().unwrap();
        assert_eq!(
            requests[0].url,
            format!("{BASE}/19%3Aa%40thread.v2/properties?name=conversationNotificationSettings")
        );
        let sent = requests[0].body.as_ref().unwrap()["conversationNotificationSettings"]
            .as_str()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(sent).unwrap(),
            json!({"everyone": "Off", "dskNotif": null, "allNewPosts": "Off"})
        );
        assert_eq!(
            requests[1].url,
            format!("{BASE}/19%3Aa%40thread.v2/properties?name=alerts")
        );
        assert_eq!(requests[1].body, Some(json!({"alerts": "false"})));
    }

    #[tokio::test]
    async fn states_carry_the_chat_notification_settings() {
        let transport = canned(vec![(
            200,
            json!({"conversations": [{"id": "19:a", "properties": {"conversationNotificationSettings": "{\"dskNotif\":\"Off\"}"}}]}),
        )]);
        let states = Conversations::with_transport(&transport, "emea")
            .conversation_states()
            .await
            .unwrap();
        assert_eq!(states[0].desktop_notifications(), DesktopNotifications::Off);
    }
}
