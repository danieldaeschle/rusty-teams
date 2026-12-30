//! Teams' "Remind me" on a message (MC1470887).
//!
//! The web client writes a reminder as reply chain metadata, the same call as Save:
//! `PUT …/conversations/{conv}/rcmetadata/{root}` with `{"r": due_ms, "mid": message}`.
//! `r: 0` completes it and `{"dr": true, "mid": …}` deletes it. Teams lists reminders in the
//! private feed `48:reminders`: each message carries the source message in
//! `properties.activity` and the times in `properties.duedate` and `properties.completeddate`.

use std::cmp::Reverse;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use session::{Method, Request};

use crate::error::{Error, Result};
use crate::messages::{MessageTransport, Messages, encode, ensure_success};

const REMINDERS_CONVERSATION: &str = "48:reminders";
const LIST_QUERY: &str = "view=msnp24Equivalent&pageSize=200&startTime=1";

/// What Teams' `createOrUpdateMessageReminder` and `deleteMessageReminder` write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReminderChange {
    /// Create, or move to another time.
    Due(DateTime<Utc>),
    /// Complete: the reminder moves to Teams' Completed filter.
    Complete,
    /// Remove reminder.
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageReminder {
    pub conversation_id: String,
    pub message_id: String,
    pub root_id: String,
    pub author_id: Option<String>,
    pub author_name: Option<String>,
    pub preview: String,
    pub due_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

fn text_or_number(value: &Value, key: &str) -> Option<String> {
    crate::json_id::id_text(value.get(key)?)
}

fn activity_of(message: &Value) -> Option<Value> {
    match message.pointer("/properties/activity")? {
        Value::String(text) => serde_json::from_str(text).ok(),
        object @ Value::Object(_) => Some(object.clone()),
        _ => None,
    }
}

/// Teams keeps the times as epoch milliseconds; `0` or a missing value means none.
fn epoch_ms(message: &Value, key: &str) -> Option<DateTime<Utc>> {
    let millis = match message.pointer(&format!("/properties/{key}"))? {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))?,
        Value::String(text) => text.parse().ok()?,
        _ => return None,
    };
    (millis > 0)
        .then(|| DateTime::from_timestamp_millis(millis))
        .flatten()
}

/// The source message an entry is about, read even when the entry is no reminder any more.
fn source_key(message: &Value) -> Option<(String, String)> {
    let activity = activity_of(message)?;
    Some((
        text_or_number(&activity, "sourceThreadId")?,
        text_or_number(&activity, "sourceMessageId")?,
    ))
}

fn message_reminder(message: &Value) -> Option<MessageReminder> {
    let due_at = epoch_ms(message, "duedate")?;
    let activity = activity_of(message)?;
    let message_id = text_or_number(&activity, "sourceMessageId")?;
    Some(MessageReminder {
        conversation_id: text_or_number(&activity, "sourceThreadId")?,
        root_id: text_or_number(&activity, "sourceReplyChainId")
            .unwrap_or_else(|| message_id.clone()),
        message_id,
        author_id: text_or_number(&activity, "sourceUserId"),
        author_name: text_or_number(&activity, "sourceUserImDisplayName"),
        preview: text_or_number(&activity, "messagePreview").unwrap_or_default(),
        due_at,
        completed_at: epoch_ms(message, "completeddate"),
    })
}

/// Soonest first, one entry per message. The feed is newest first and can hold older versions
/// of a reminder, so only the newest entry of a message counts: when it has no due date any
/// more (removed), the message has no reminder.
pub fn parse_message_reminders(body: &Value) -> Result<Vec<MessageReminder>> {
    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::UnexpectedAnswer("no messages list".into()))?;
    let mut seen = std::collections::HashSet::new();
    let mut reminders: Vec<MessageReminder> = messages
        .iter()
        .filter(|message| source_key(message).is_some_and(|key| seen.insert(key)))
        .filter_map(message_reminder)
        .collect();
    reminders.sort_by_key(|reminder| (reminder.completed_at.map(Reverse), reminder.due_at));
    Ok(reminders)
}

fn message_number(message_id: &str) -> Result<u64> {
    message_id
        .parse()
        .map_err(|_| Error::UnexpectedAnswer(format!("message id {message_id} is not numeric")))
}

impl<T: MessageTransport> Messages<T> {
    pub fn reminders_list_url(&self) -> String {
        format!(
            "{}/{}/messages?{LIST_QUERY}",
            self.base_url,
            encode(REMINDERS_CONVERSATION)
        )
    }

    /// `root_id` is the reply chain id: the message id in chats, the root post id in channels.
    pub async fn write_message_reminder(
        &self,
        conversation_id: &str,
        root_id: &str,
        message_id: &str,
        change: ReminderChange,
    ) -> Result<()> {
        let mid = message_number(message_id)?;
        let body = match change {
            ReminderChange::Due(at) => json!({"r": at.timestamp_millis(), "mid": mid}),
            ReminderChange::Complete => json!({"r": 0, "mid": mid}),
            ReminderChange::Delete => json!({"dr": true, "mid": mid}),
        };
        let answer = self
            .transport
            .send(Request::with_body(
                Method::Put,
                self.rc_metadata_url(conversation_id, root_id),
                body,
            ))
            .await?;
        ensure_success(&answer)
    }

    pub async fn list_message_reminders(&self) -> Result<Vec<MessageReminder>> {
        let answer = self
            .transport
            .send(Request::get(self.reminders_list_url()))
            .await?;
        ensure_success(&answer)?;
        parse_message_reminders(&answer.body)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use session::ApiResponse;

    use super::*;

    struct Canned {
        status: u16,
        body: Value,
        requests: Mutex<Vec<Request>>,
    }

    impl MessageTransport for Canned {
        async fn send(&self, request: Request) -> Result<ApiResponse> {
            self.requests.lock().unwrap().push(request);
            Ok(ApiResponse {
                status: self.status,
                body: self.body.clone(),
                retry_after: None,
            })
        }
    }

    fn canned(status: u16, body: Value) -> Messages<Canned> {
        Messages::with_transport(
            Canned {
                status,
                body,
                requests: Mutex::new(Vec::new()),
            },
            "emea",
        )
    }

    fn entry(
        message_id: u64,
        due: Value,
        completed: Option<Value>,
        activity_as_text: bool,
    ) -> Value {
        let activity = json!({
            "sourceThreadId": "19:abc@thread.v2",
            "sourceMessageId": message_id,
            "sourceReplyChainId": 1791368000000u64,
            "sourceUserId": "8:orgid:a",
            "sourceUserImDisplayName": "Ada",
            "messagePreview": "hello",
        });
        let activity = if activity_as_text {
            json!(activity.to_string())
        } else {
            activity
        };
        let mut properties = json!({"activity": activity, "duedate": due});
        if let Some(completed) = completed {
            properties["completeddate"] = completed;
        }
        json!({"messagetype": "Text", "content": "", "properties": properties})
    }

    const RCM_URL: &str = "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/19%3Aabc%40thread.v2/rcmetadata/1791368000000";

    #[tokio::test]
    async fn set_complete_and_delete_write_the_reply_chain_metadata_like_teams() {
        let messages = canned(200, json!({}));
        let due = DateTime::from_timestamp_millis(1_797_667_200_000).unwrap();
        let (conversation, root, message) = ("19:abc@thread.v2", "1791368000000", "1791368000001");
        for change in [
            ReminderChange::Due(due),
            ReminderChange::Complete,
            ReminderChange::Delete,
        ] {
            messages
                .write_message_reminder(conversation, root, message, change)
                .await
                .unwrap();
        }
        let requests = messages.transport.requests.lock().unwrap();
        assert!(requests.iter().all(|request| request.method == Method::Put));
        assert!(requests.iter().all(|request| request.url == RCM_URL));
        let bodies: Vec<_> = requests
            .iter()
            .map(|request| request.body.clone())
            .collect();
        assert_eq!(
            bodies,
            [
                Some(json!({"r": 1_797_667_200_000i64, "mid": 1791368000001u64})),
                Some(json!({"r": 0, "mid": 1791368000001u64})),
                Some(json!({"dr": true, "mid": 1791368000001u64})),
            ]
        );
    }

    #[tokio::test]
    async fn a_non_numeric_message_or_a_refusal_fails() {
        let messages = canned(200, json!({}));
        let delete = ReminderChange::Delete;
        assert!(
            messages
                .write_message_reminder("c", "1", "abc", delete)
                .await
                .is_err()
        );
        assert!(messages.transport.requests.lock().unwrap().is_empty());
        let failing = canned(403, json!({}));
        assert!(
            failing
                .write_message_reminder("c", "1", "1", ReminderChange::Complete)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn lists_open_reminders_soonest_first_and_completed_ones_after() {
        let body = json!({"messages": [
            entry(3, json!(1_797_700_000_000u64), None, false),
            entry(1, json!("1797600000000"), None, true),
            entry(1, json!(1_797_000_000_000u64), None, false),
            entry(2, json!(1_797_500_000_000u64), Some(json!(1_797_550_000_000u64)), false),
            entry(4, json!(0), None, false),
            entry(4, json!(1_797_400_000_000u64), None, false),
            json!({"messagetype": "Text", "properties": {"duedate": 1}}),
        ]});
        let messages = canned(200, body);
        let reminders = messages.list_message_reminders().await.unwrap();
        let ids: Vec<_> = reminders
            .iter()
            .map(|reminder| reminder.message_id.as_str())
            .collect();
        assert_eq!(ids, ["1", "3", "2"]);
        assert_eq!(reminders[0].due_at.timestamp_millis(), 1_797_600_000_000);
        assert_eq!(reminders[0].root_id, "1791368000000");
        assert_eq!(reminders[0].author_name.as_deref(), Some("Ada"));
        assert_eq!(reminders[0].preview, "hello");
        assert_eq!(reminders[0].completed_at, None);
        assert_eq!(
            reminders[2].completed_at.map(|at| at.timestamp_millis()),
            Some(1_797_550_000_000)
        );
        let requests = messages.transport.requests.lock().unwrap();
        assert_eq!(
            requests[0].url,
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/48%3Areminders/messages?view=msnp24Equivalent&pageSize=200&startTime=1"
        );
    }

    #[tokio::test]
    async fn a_list_without_messages_is_unexpected() {
        assert!(matches!(
            canned(200, json!({})).list_message_reminders().await,
            Err(Error::UnexpectedAnswer(_))
        ));
    }
}
