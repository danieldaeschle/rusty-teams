//! MCP Events extension (`io.modelcontextprotocol/events`, SEP-3415), poll delivery.
//!
//! The server advertises the event types the MCP connection can watch from the in-memory AgentHub
//! and lets a client pull occurrences with `events/poll`. Poll mode is stateless on the server:
//! cursors are opaque tokens over the hub's event sequence, and `events/list` describes the
//! payloads.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, SecondsFormat, Utc};
use rmcp::model::{CustomRequest, CustomResult, ErrorCode, ErrorData};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::hub::{AgentHub, Event, EventKind, EventVisibility};

pub const EVENTS_EXTENSION: &str = "io.modelcontextprotocol/events";
const NOT_FOUND_CODE: i32 = -32023;
const FORBIDDEN_CODE: i32 = -32024;
const DEFAULT_MAX_EVENTS: usize = 50;
const MAX_MAX_EVENTS: usize = 200;
const NEXT_POLL_MS: u64 = 5_000;

struct EventType {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    kind: &'static str,
    conversation_filter: bool,
    payload_schema: fn() -> Value,
}

const EVENT_TYPES: &[EventType] = &[
    EventType {
        name: "teams.message_received",
        title: "Message received",
        description: "A new message arrived in an allowed chat, channel or meeting chat.",
        kind: "message_received",
        conversation_filter: true,
        payload_schema: message_payload,
    },
    EventType {
        name: "teams.user_typing",
        title: "User typing",
        description: "Someone started typing in an allowed conversation.",
        kind: "user_typing",
        conversation_filter: true,
        payload_schema: conversation_payload,
    },
    EventType {
        name: "teams.user_sent",
        title: "Message sent",
        description: "A message was sent in an allowed conversation.",
        kind: "user_sent",
        conversation_filter: true,
        payload_schema: conversation_payload,
    },
    EventType {
        name: "teams.proposal_resolved",
        title: "Draft resolved",
        description: "The user sent, edited, discarded or rejected a proposed message.",
        kind: "proposal_resolved",
        conversation_filter: true,
        payload_schema: proposal_payload,
    },
    EventType {
        name: "teams.proposal_held",
        title: "Draft held for review",
        description: "A message that was on its way out waits for the user after all.",
        kind: "proposal_held",
        conversation_filter: true,
        payload_schema: held_payload,
    },
    EventType {
        name: "teams.message_batch",
        title: "Message batch finished",
        description: "Reports which messages of a multi-message draft were sent and which were held back.",
        kind: "message_batch",
        conversation_filter: true,
        payload_schema: message_batch_payload,
    },
    EventType {
        name: "teams.reaction_proposal_resolved",
        title: "Reaction proposal resolved",
        description: "The user accepted, discarded or replaced a proposed reaction.",
        kind: "reaction_resolved",
        conversation_filter: true,
        payload_schema: reaction_proposal_payload,
    },
    EventType {
        name: "teams.message_change_resolved",
        title: "Message change resolved",
        description: "The user accepted, discarded or replaced a proposed message edit, deletion or reaction removal.",
        kind: "message_change_resolved",
        conversation_filter: true,
        payload_schema: message_change_payload,
    },
    EventType {
        name: "teams.reaction_changed",
        title: "Reaction changed",
        description: "The reactions on one of the user's own recent messages changed.",
        kind: "reaction_changed",
        conversation_filter: true,
        payload_schema: reaction_changed_payload,
    },
    EventType {
        name: "teams.message_edited",
        title: "Message edited",
        description: "A recent message in an allowed conversation was edited.",
        kind: "message_edited",
        conversation_filter: true,
        payload_schema: message_edited_payload,
    },
    EventType {
        name: "teams.message_deleted",
        title: "Message deleted",
        description: "A recent message in an allowed conversation was deleted.",
        kind: "message_deleted",
        conversation_filter: true,
        payload_schema: message_deleted_payload,
    },
    EventType {
        name: "teams.own_message",
        title: "Own message",
        description: "The user wrote a message in an allowed conversation, here or in another Teams client.",
        kind: "own_message",
        conversation_filter: true,
        payload_schema: message_payload,
    },
    EventType {
        name: "teams.late_message",
        title: "Late message",
        description: "A message that was stored only after a newer one of the same allowed conversation, for example after a lost connection.",
        kind: "late_message",
        conversation_filter: true,
        payload_schema: late_message_payload,
    },
    EventType {
        name: "teams.connection_changed",
        title: "Connection changed",
        description: "Live updates from Teams stopped (lost), work again (restored) or some were dropped (messages_missed).",
        kind: "connection_changed",
        conversation_filter: false,
        payload_schema: connection_payload,
    },
    EventType {
        name: "teams.free_writing_changed",
        title: "Free writing changed",
        description: "The user granted or ended a review-free writing window.",
        kind: "free_writing_changed",
        conversation_filter: true,
        payload_schema: free_writing_payload,
    },
    EventType {
        name: "teams.meeting_resolved",
        title: "Meeting proposal resolved",
        description: "The user accepted or discarded a proposed meeting.",
        kind: "meeting_resolved",
        conversation_filter: false,
        payload_schema: meeting_payload,
    },
];

impl EventType {
    fn entry(&self) -> Value {
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "delivery": ["poll"],
            "inputSchema": input_schema(self.conversation_filter),
            "payloadSchema": (self.payload_schema)(),
        })
    }
}

fn input_schema(conversation_filter: bool) -> Value {
    if !conversation_filter {
        return json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        });
    }
    json!({
        "type": "object",
        "properties": {
            "conversation_id": {
                "type": "string",
                "description": "Only include events from this allowed conversation."
            }
        },
        "additionalProperties": false
    })
}

fn conversation_payload() -> Value {
    json!({
        "type": "object",
        "properties": {"conversation_id": {"type": "string"}},
        "required": ["conversation_id"]
    })
}

fn message_payload() -> Value {
    json!({
        "type": "object",
        "properties": {
            "conversation_id": {"type": "string"},
            "message_id": {"type": "string"},
            "sender": {"type": ["string", "null"]},
            "preview": {"type": "string"}
        },
        "required": ["conversation_id", "message_id", "preview"]
    })
}

fn proposal_payload() -> Value {
    json!({
        "type": "object",
        "properties": {
            "proposal_id": {"type": "string"},
            "conversation_id": {"type": "string"},
            "outcome": {"type": "string"},
            "feedback": {"type": ["string", "null"]}
        },
        "required": ["proposal_id", "conversation_id", "outcome"]
    })
}

fn held_payload() -> Value {
    json!({
        "type": "object",
        "properties": {
            "proposal_id": {"type": "string"},
            "conversation_id": {"type": "string"}
        },
        "required": ["proposal_id", "conversation_id"]
    })
}

fn reaction_proposal_payload() -> Value {
    json!({
        "type": "object",
        "properties": {
            "proposal_id": {"type": "string"},
            "conversation_id": {"type": "string"},
            "message_id": {"type": "string"},
            "outcome": {"type": "string"}
        },
        "required": ["proposal_id", "conversation_id", "message_id", "outcome"]
    })
}

fn message_change_payload() -> Value {
    json!({
        "type": "object",
        "properties": {
            "proposal_id": {"type": "string"},
            "conversation_id": {"type": "string"},
            "message_id": {"type": "string"},
            "action": {"type": "string"},
            "outcome": {"type": "string"}
        },
        "required": ["proposal_id", "conversation_id", "message_id", "action", "outcome"]
    })
}

fn reaction_changed_payload() -> Value {
    json!({
        "type": "object",
        "properties": {
            "conversation_id": {"type": "string"},
            "message_id": {"type": "string"},
            "reactions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "emoji": {"type": "string"},
                        "count": {"type": "integer"},
                        "mine": {"type": "boolean"}
                    },
                    "required": ["emoji", "count", "mine"]
                }
            }
        },
        "required": ["conversation_id", "message_id", "reactions"]
    })
}

fn message_edited_payload() -> Value {
    json!({
        "type": "object",
        "properties": {
            "conversation_id": {"type": "string"},
            "message_id": {"type": "string"},
            "sender": {"type": ["string", "null"]},
            "own": {"type": "boolean"},
            "edited_at": {"type": "string", "format": "date-time"},
            "preview": {"type": "string"}
        },
        "required": ["conversation_id", "message_id", "own", "edited_at", "preview"]
    })
}

fn message_deleted_payload() -> Value {
    json!({
        "type": "object",
        "properties": {
            "conversation_id": {"type": "string"},
            "message_id": {"type": "string"},
            "sender": {"type": ["string", "null"]},
            "own": {"type": "boolean"}
        },
        "required": ["conversation_id", "message_id", "own"]
    })
}

fn late_message_payload() -> Value {
    json!({
        "type": "object",
        "properties": {
            "conversation_id": {"type": "string"},
            "message_id": {"type": "string"},
            "sender": {"type": ["string", "null"]},
            "own": {"type": "boolean"},
            "sent_at": {"type": "string", "format": "date-time"},
            "preview": {"type": "string"}
        },
        "required": ["conversation_id", "message_id", "own", "sent_at", "preview"]
    })
}

fn connection_payload() -> Value {
    json!({
        "type": "object",
        "properties": {"state": {"type": "string", "enum": ["lost", "restored", "messages_missed"]}},
        "required": ["state"]
    })
}

fn message_batch_payload() -> Value {
    json!({
        "type": "object",
        "properties": {
            "proposal_id": {"type": "string"},
            "conversation_id": {"type": "string"},
            "sent": {"type": "array", "items": {"type": "string"}},
            "held": {"type": "array", "items": {"type": "string"}},
            "reason": {"type": ["string", "null"]}
        },
        "required": ["proposal_id", "conversation_id", "sent", "held"]
    })
}

fn free_writing_payload() -> Value {
    json!({
        "type": "object",
        "properties": {
            "conversation_id": {"type": "string"},
            "until": {"type": ["string", "null"], "format": "date-time"}
        },
        "required": ["conversation_id"]
    })
}

fn meeting_payload() -> Value {
    json!({
        "type": "object",
        "properties": {
            "proposal_id": {"type": "string"},
            "outcome": {"type": "string"},
            "join_url": {"type": ["string", "null"]}
        },
        "required": ["proposal_id", "outcome"]
    })
}

fn kind_name(kind: &EventKind) -> &'static str {
    match kind {
        EventKind::NewMessage { .. } => "message_received",
        EventKind::UserTyping { .. } => "user_typing",
        EventKind::UserSent { .. } => "user_sent",
        EventKind::ProposalResolved { .. } => "proposal_resolved",
        EventKind::MessageBatch { .. } => "message_batch",
        EventKind::ProposalHeld { .. } => "proposal_held",
        EventKind::ReactionResolved { .. } => "reaction_resolved",
        EventKind::MessageChangeResolved { .. } => "message_change_resolved",
        EventKind::ReactionChanged { .. } => "reaction_changed",
        EventKind::MessageEdited { .. } => "message_edited",
        EventKind::MessageDeleted { .. } => "message_deleted",
        EventKind::OwnMessage { .. } => "own_message",
        EventKind::LateMessage { .. } => "late_message",
        EventKind::ConnectionChanged { .. } => "connection_changed",
        EventKind::FreeWritingChanged { .. } => "free_writing_changed",
        EventKind::MeetingResolved { .. } => "meeting_resolved",
        EventKind::ChangeResolved { .. } => "change_resolved",
    }
}

pub fn extension_capability() -> Map<String, Value> {
    Map::new()
}

pub fn list_result() -> CustomResult {
    let events: Vec<Value> = EVENT_TYPES.iter().map(EventType::entry).collect();
    CustomResult::new(json!({
        "resultType": "complete",
        "events": events,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PollParams {
    name: Option<String>,
    arguments: Option<Value>,
    cursor: Option<String>,
    max_age_ms: Option<u64>,
    max_events: Option<usize>,
}

fn cursor_key(epoch: &str) -> [u8; 32] {
    Sha256::digest(format!("rusty-teams-events-cursor:{epoch}").as_bytes()).into()
}

pub(crate) fn epoch_tag(epoch: &str) -> String {
    let digest = Sha256::digest(epoch.as_bytes());
    URL_SAFE_NO_PAD.encode(&digest[..6])
}

pub(crate) fn cursor_from_seq(epoch: &str, seq: u64) -> String {
    let nonce = (uuid::Uuid::new_v4().as_u128() & u128::from(u64::MAX)) as u64;
    let key = cursor_key(epoch);
    let mask = Sha256::digest([&key[..], &nonce.to_le_bytes()[..]].concat());
    // XOR the sequence bytes with the nonce mask.
    let mut cipher = [0u8; 8];
    for index in 0..8 {
        cipher[index] = seq.to_le_bytes()[index] ^ mask[index];
    }
    let tag = Sha256::digest([&key[..], &nonce.to_le_bytes()[..], &cipher[..]].concat());
    let mut token = Vec::with_capacity(8 + 8 + 12);
    token.extend_from_slice(&nonce.to_le_bytes());
    token.extend_from_slice(&cipher);
    token.extend_from_slice(&tag[..12]);
    format!("v1:{}:{}", epoch_tag(epoch), URL_SAFE_NO_PAD.encode(token))
}

pub(crate) fn parse_cursor(epoch: &str, cursor: &str) -> Result<Option<u64>, ()> {
    let Some(rest) = cursor.strip_prefix("v1:") else {
        return Err(());
    };
    let Some((tag, token)) = rest.split_once(':') else {
        return Err(());
    };
    if tag != epoch_tag(epoch) {
        return Ok(None);
    }
    let token = URL_SAFE_NO_PAD.decode(token).map_err(|_| ())?;
    if token.len() != 28 {
        return Err(());
    }
    let nonce: [u8; 8] = token[..8].try_into().map_err(|_| ())?;
    let cipher: [u8; 8] = token[8..16].try_into().map_err(|_| ())?;
    let tag = &token[16..];
    let key = cursor_key(epoch);
    let expected = Sha256::digest([&key[..], &nonce[..], &cipher[..]].concat());
    if tag != &expected[..12] {
        return Err(());
    }
    let mask = Sha256::digest([&key[..], &nonce[..]].concat());
    let mut plain = [0u8; 8];
    for index in 0..8 {
        plain[index] = cipher[index] ^ mask[index];
    }
    Ok(Some(u64::from_le_bytes(plain)))
}
fn not_found() -> ErrorData {
    ErrorData::new(
        ErrorCode(NOT_FOUND_CODE),
        "NotFound",
        Some(json!({"kind": "event"})),
    )
}

fn forbidden(reason: &'static str) -> ErrorData {
    ErrorData::new(
        ErrorCode(FORBIDDEN_CODE),
        "Forbidden",
        Some(json!({"reason": reason})),
    )
}

fn conversation_argument(
    arguments: Option<&Value>,
    conversation_filter: bool,
) -> Result<Option<String>, ErrorData> {
    let Some(arguments) = arguments else {
        return Ok(None);
    };
    let Some(object) = arguments.as_object() else {
        return Err(ErrorData::invalid_params(
            "arguments must be an object",
            None,
        ));
    };
    if !conversation_filter {
        if object.is_empty() {
            return Ok(None);
        }
        return Err(ErrorData::invalid_params(
            "this event type takes no arguments",
            None,
        ));
    }
    if let Some(unknown) = object.keys().find(|key| key.as_str() != "conversation_id") {
        return Err(ErrorData::invalid_params(
            format!("unknown subscription argument: {unknown}"),
            None,
        ));
    }
    match object.get("conversation_id") {
        None => Ok(None),
        Some(Value::String(id)) if !id.is_empty() => Ok(Some(id.clone())),
        Some(_) => Err(ErrorData::invalid_params(
            "conversation_id must be a non-empty string",
            None,
        )),
    }
}

fn event_id(event: &Event) -> String {
    match &event.kind {
        EventKind::NewMessage {
            conversation_id,
            message_id,
            ..
        } => format!("teams:message:{conversation_id}:{message_id}"),
        EventKind::ProposalResolved { proposal_id, .. } => {
            format!("teams:proposal:{proposal_id}:{}", event.id)
        }
        EventKind::ReactionResolved { proposal_id, .. } => {
            format!("teams:reaction-proposal:{proposal_id}:{}", event.id)
        }
        // Non-message occurrences use an opaque per-event ID, not the hub sequence, so
        // scoped feeds do not reveal how many filtered or unrelated events fell between them.
        _ => format!("teams:{}", event.id),
    }
}

fn occurrence(event: &Event, name: &str) -> Value {
    let mut data = serde_json::to_value(&event.kind).unwrap_or(Value::Null);
    if let Some(object) = data.as_object_mut() {
        object.remove("type");
    }
    json!({
        "eventId": event_id(event),
        "name": name,
        "timestamp": event.at.to_rfc3339_opts(SecondsFormat::Millis, true),
        "data": data,
    })
}

fn poll_result(
    events: Vec<Event>,
    name: &str,
    cursor: &str,
    truncated: bool,
    has_more: bool,
) -> CustomResult {
    let occurrences: Vec<Value> = events.iter().map(|event| occurrence(event, name)).collect();
    CustomResult::new(json!({
        "resultType": "complete",
        "events": occurrences,
        "cursor": cursor,
        "truncated": truncated,
        "hasMore": has_more,
        "nextPollMs": NEXT_POLL_MS,
    }))
}

pub fn poll_result_for(
    hub: &AgentHub,
    params: &Value,
    now: DateTime<Utc>,
    writers: &[String],
) -> Result<CustomResult, ErrorData> {
    let params: PollParams = serde_json::from_value(params.clone()).map_err(|error| {
        ErrorData::invalid_params(format!("invalid events/poll params: {error}"), None)
    })?;
    let name = params
        .name
        .filter(|name| !name.is_empty())
        .ok_or_else(|| ErrorData::invalid_params("name is required", None))?;
    let event_type = EVENT_TYPES
        .iter()
        .find(|event| event.name == name)
        .ok_or_else(not_found)?;
    let conversation_id =
        conversation_argument(params.arguments.as_ref(), event_type.conversation_filter)?;
    let meeting_events = event_type.kind == "meeting_resolved";
    if !hub.events_authorized(conversation_id.as_deref(), meeting_events) {
        return Err(forbidden("conversation not allowed"));
    }
    if params.max_events == Some(0) {
        return Err(ErrorData::invalid_params(
            "maxEvents must be at least 1",
            None,
        ));
    }
    // A poll means the connection is still there, even when the answer is empty.
    hub.note_poll(writers);
    let epoch = hub.events_epoch().to_owned();
    let current = hub.events_cursor();
    let cursor = match params.cursor {
        None => {
            return Ok(poll_result(
                Vec::new(),
                event_type.name,
                &cursor_from_seq(&epoch, current),
                false,
                false,
            ));
        }
        Some(cursor) => cursor,
    };
    let since = match parse_cursor(&epoch, &cursor) {
        Ok(Some(since)) if since <= current => since,
        Ok(Some(_)) | Ok(None) => {
            return Ok(poll_result(
                Vec::new(),
                event_type.name,
                &cursor_from_seq(&epoch, current),
                true,
                false,
            ));
        }
        Err(()) => return Err(ErrorData::invalid_params("cursor is invalid", None)),
    };
    let cutoff = params
        .max_age_ms
        .and_then(|age| i64::try_from(age).ok())
        .and_then(chrono::Duration::try_milliseconds)
        .map(|age| {
            now.checked_sub_signed(age)
                .unwrap_or(DateTime::<Utc>::MIN_UTC)
        });
    let (scanned, mut truncated) = hub.events_since(since, Some(writers));
    let mut matching = Vec::new();
    let mut next_seq = since;
    let mut first_expired_seq = None;
    for item in scanned {
        let event = item.event;
        if kind_name(&event.kind) != event_type.kind {
            next_seq = event.seq;
            continue;
        }
        if conversation_id
            .as_deref()
            .is_some_and(|wanted| event.kind.conversation_id() != wanted)
        {
            next_seq = event.seq;
            continue;
        }
        // Definite denials come before the age cutoff: an expired event must not change
        // `truncated` for a subscription that may not see it.
        let expired = cutoff.is_some_and(|cutoff| event.at < cutoff);
        match item.visibility {
            EventVisibility::Hidden => {
                next_seq = event.seq;
                continue;
            }
            EventVisibility::Unknown if expired => {
                // Not definitely visible and too old to replay; do not block later occurrences.
                next_seq = event.seq;
                continue;
            }
            EventVisibility::Unknown => {
                // Fail closed for this in-scope occurrence, but leave it pending so a retry can
                // deliver it once the lookup succeeds. Report the incomplete scan.
                truncated = true;
                break;
            }
            EventVisibility::Visible => {}
        }
        if let EventKind::FreeWritingChanged {
            conversation_id,
            closes_access: true,
            ..
        } = &event.kind
        {
            match hub.conversation_access(conversation_id) {
                Ok(true) => {}
                Ok(false) => {
                    next_seq = event.seq;
                    continue;
                }
                Err(()) if expired => {
                    next_seq = event.seq;
                    continue;
                }
                Err(()) => {
                    truncated = true;
                    break;
                }
            }
        }
        if expired {
            // Expired occurrences never block replay. Truncation is decided later against the
            // final cursor, after capping.
            first_expired_seq.get_or_insert(event.seq);
            next_seq = event.seq;
            continue;
        }
        next_seq = event.seq;
        matching.push(event);
    }
    let limit = params
        .max_events
        .unwrap_or(DEFAULT_MAX_EVENTS)
        .min(MAX_MAX_EVENTS);
    let has_more = matching.len() > limit;
    if has_more {
        next_seq = matching[limit - 1].seq;
    }
    matching.truncate(limit);
    if first_expired_seq.is_some_and(|seq| seq <= next_seq) {
        truncated = true;
    }
    // A delivered outcome is seen, so a poll-only client does not get the same revision again
    // from a later tool call and no other writer takes the work over.
    let delivered: Vec<&str> = matching
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ProposalResolved {
                proposal_id,
                outcome: crate::hub::Outcome::RevisionRequested,
                ..
            } => Some(proposal_id.as_str()),
            _ => None,
        })
        .collect();
    if !delivered.is_empty() {
        hub.poll_delivered(&delivered, writers);
    }
    Ok(poll_result(
        matching,
        event_type.name,
        &cursor_from_seq(&epoch, next_seq),
        truncated,
        has_more,
    ))
}
pub fn handle_custom(
    request: &CustomRequest,
    hub: &AgentHub,
    supported: bool,
    writers: &[String],
) -> Result<CustomResult, ErrorData> {
    if !supported {
        return Err(ErrorData::new(
            ErrorCode::METHOD_NOT_FOUND,
            request.method.clone(),
            None,
        ));
    }
    match request.method.as_str() {
        "events/list" => Ok(list_result()),
        "events/poll" => {
            let params = request
                .params_as::<Value>()
                .ok()
                .flatten()
                .unwrap_or_else(|| json!({}));
            poll_result_for(hub, &params, Utc::now(), writers)
        }
        other => Err(ErrorData::new(
            ErrorCode::METHOD_NOT_FOUND,
            other.to_owned(),
            None,
        )),
    }
}

#[cfg(test)]
mod tests {
    use rmcp::model::ErrorCode;

    use super::*;

    fn hub() -> std::sync::Arc<AgentHub> {
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        store
            .upsert_chats(&[
                store::ChatRecord {
                    id: "c1".into(),
                    kind: "group".into(),
                    title: "One".into(),
                    ..store::ChatRecord::default()
                },
                store::ChatRecord {
                    id: "c2".into(),
                    kind: "group".into(),
                    title: "Two".into(),
                    ..store::ChatRecord::default()
                },
            ])
            .unwrap();
        let policy = crate::AgentPolicy {
            enabled: true,
            chats: crate::Access::All,
            channels: crate::Access::All,
            ..crate::AgentPolicy::default()
        };
        let (ui, _rx) = tokio::sync::mpsc::unbounded_channel();
        AgentHub::new(store, policy, ui)
    }

    #[test]
    fn the_connection_can_be_polled_without_the_right_to_organize_meetings() {
        let hub = hub();
        let poll = |cursor: Option<&Value>| {
            let params = json!({"name": "teams.connection_changed", "cursor": cursor});
            poll_result_for(&hub, &params, Utc::now(), &[]).unwrap().0
        };
        let start = poll(None);
        hub.connection_changed(crate::LiveConnection::Lost);
        let polled = poll(Some(&start["cursor"]));
        assert_eq!(polled["events"][0]["data"], json!({"state": "lost"}));
    }

    #[test]
    fn list_result_describes_poll_event_types() {
        let listed = list_result().0;
        assert_eq!(listed["resultType"], "complete");
        let events = listed["events"].as_array().unwrap();
        assert_eq!(events.len(), EVENT_TYPES.len());
        for event in events {
            assert_eq!(event["delivery"], json!(["poll"]));
            assert_eq!(event["inputSchema"]["type"], "object");
            assert_eq!(event["payloadSchema"]["type"], "object");
        }
        assert!(
            events
                .iter()
                .any(|event| event["name"] == "teams.message_received")
        );
    }

    #[test]
    fn poll_returns_new_visible_events_and_advances_the_cursor() {
        let hub = hub();
        let start = hub.events_cursor();
        hub.message_arrived("c1", "m1", false, Utc::now(), Some("Ada".into()), "hi");
        let result = poll_result_for(
            &hub,
            &json!({
                "name": "teams.message_received",
                "cursor": cursor_from_seq(hub.events_epoch(), start),
                "maxEvents": 10
            }),
            Utc::now(),
            &[],
        )
        .unwrap()
        .0;
        assert_eq!(result["resultType"], "complete");
        let events = result["events"].as_array().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["name"], "teams.message_received");
        assert_eq!(events[0]["data"]["message_id"], "m1");
        assert!(events[0].get("cursor").is_none());
        assert_eq!(result["hasMore"], false);
        let next = result["cursor"].as_str().unwrap();
        let empty = poll_result_for(
            &hub,
            &json!({"name": "teams.message_received", "cursor": next}),
            Utc::now(),
            &[],
        )
        .unwrap()
        .0;
        assert!(empty["events"].as_array().unwrap().is_empty());
    }

    #[test]
    fn poll_caps_batches_and_filters_by_conversation() {
        let hub = hub();
        let start = hub.events_cursor();
        for index in 0..3 {
            hub.message_arrived("c1", &format!("m{index}"), false, Utc::now(), None, "hi");
        }
        hub.message_arrived("c2", "other", false, Utc::now(), None, "other");
        let first = poll_result_for(
            &hub,
            &json!({
                "name": "teams.message_received",
                "arguments": {"conversation_id": "c1"},
                "cursor": cursor_from_seq(hub.events_epoch(), start),
                "maxEvents": 2
            }),
            Utc::now(),
            &[],
        )
        .unwrap()
        .0;
        assert_eq!(first["hasMore"], true);
        assert_eq!(first["events"].as_array().unwrap().len(), 2);
        let rest = poll_result_for(
            &hub,
            &json!({
                "name": "teams.message_received",
                "arguments": {"conversation_id": "c1"},
                "cursor": first["cursor"]
            }),
            Utc::now(),
            &[],
        )
        .unwrap()
        .0;
        assert_eq!(rest["hasMore"], false);
        assert_eq!(rest["events"].as_array().unwrap().len(), 1);
        assert_eq!(rest["events"][0]["data"]["conversation_id"], "c1");
    }

    #[test]
    fn poll_validates_name_arguments_and_cursor() {
        let hub = hub();
        let error =
            poll_result_for(&hub, &json!({"name": "teams.missing"}), Utc::now(), &[]).unwrap_err();
        assert_eq!(error.code, ErrorCode(NOT_FOUND_CODE));
        let error = poll_result_for(
            &hub,
            &json!({"name": "teams.message_received", "arguments": {"bad": 1}, "cursor": "seq:0"}),
            Utc::now(),
            &[],
        )
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        let error = poll_result_for(
            &hub,
            &json!({"name": "teams.message_received", "cursor": "nope"}),
            Utc::now(),
            &[],
        )
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    }

    #[test]
    fn max_age_skips_old_events_and_reports_truncation() {
        let hub = hub();
        let start = hub.events_cursor();
        hub.message_arrived("c1", "m1", false, Utc::now(), None, "hi");
        let result = poll_result_for(
            &hub,
            &json!({
                "name": "teams.message_received",
                "cursor": cursor_from_seq(hub.events_epoch(), start),
                "maxAgeMs": 0
            }),
            Utc::now() + chrono::Duration::seconds(1),
            &[],
        )
        .unwrap()
        .0;
        assert!(result["events"].as_array().unwrap().is_empty());
        assert_eq!(result["truncated"], true);
        assert!(result["cursor"].as_str().is_some());
        let huge = poll_result_for(
            &hub,
            &json!({
                "name": "teams.message_received",
                "cursor": cursor_from_seq(hub.events_epoch(), start),
                "maxAgeMs": u64::MAX
            }),
            Utc::now(),
            &[],
        )
        .unwrap()
        .0;
        assert_eq!(huge["truncated"], false);
    }

    #[test]
    fn revision_feedback_only_reaches_the_writer_that_asked() {
        let hub = hub();
        let start = hub.events_cursor();
        let proposal = hub
            .add_proposal(crate::hub::NewProposal {
                conversation_id: "c1".to_owned(),
                text: "hi".to_owned(),
                writer: Some("connection:a".to_owned()),
                ..crate::hub::NewProposal::default()
            })
            .unwrap();
        hub.request_revision(&proposal.id, "shorter").unwrap();
        let poll = |writers: &[String]| {
            poll_result_for(
                &hub,
                &json!({
                    "name": "teams.proposal_resolved",
                    "cursor": cursor_from_seq(hub.events_epoch(), start)
                }),
                Utc::now(),
                writers,
            )
            .unwrap()
            .0
        };
        let other = poll(&["connection:b".to_owned()]);
        assert!(other["events"].as_array().unwrap().is_empty());
        let mine = poll(&["connection:a".to_owned()]);
        let events = mine["events"].as_array().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["data"]["outcome"], "revision_requested");
        // Delivering it by poll counts as seen, so a later tool call does not repeat it.
        assert!(hub.take_outcomes(&["connection:a".to_owned()]).is_empty());
    }

    #[test]
    fn feedback_for_another_writer_does_not_pin_the_cursor() {
        let hub = hub();
        let start = hub.events_cursor();
        let other = hub
            .add_proposal(crate::hub::NewProposal {
                conversation_id: "c1".to_owned(),
                text: "hi".to_owned(),
                writer: Some("connection:b".to_owned()),
                ..crate::hub::NewProposal::default()
            })
            .unwrap();
        hub.request_revision(&other.id, "shorter").unwrap();
        let mine = ["connection:a".to_owned()];
        let first = poll_result_for(
            &hub,
            &json!({
                "name": "teams.proposal_resolved",
                "cursor": cursor_from_seq(hub.events_epoch(), start)
            }),
            Utc::now(),
            &mine,
        )
        .unwrap()
        .0;
        assert!(first["events"].as_array().unwrap().is_empty());
        let second = poll_result_for(
            &hub,
            &json!({
                "name": "teams.proposal_resolved",
                "cursor": first["cursor"]
            }),
            Utc::now(),
            &mine,
        )
        .unwrap()
        .0;
        assert!(second["events"].as_array().unwrap().is_empty());
    }

    #[test]
    fn polling_keeps_the_connection_listening() {
        let hub = hub();
        let writers = vec!["connection:a".to_owned()];
        poll_result_for(
            &hub,
            &json!({"name": "teams.message_received", "cursor": null}),
            Utc::now(),
            &writers,
        )
        .unwrap();
        assert!(hub.listening(&writers[0]));
    }

    #[test]
    fn exhausted_truncated_scan_advances_the_cursor() {
        let hub = hub();
        let start = hub.events_cursor();
        for _ in 0..1001 {
            hub.user_typing("c1");
        }
        let first = poll_result_for(
            &hub,
            &json!({
                "name": "teams.message_received",
                "cursor": cursor_from_seq(hub.events_epoch(), start)
            }),
            Utc::now(),
            &[],
        )
        .unwrap()
        .0;
        assert!(first["events"].as_array().unwrap().is_empty());
        assert_eq!(first["truncated"], true);
        assert_eq!(first["hasMore"], false);
        let second = poll_result_for(
            &hub,
            &json!({
                "name": "teams.message_received",
                "cursor": first["cursor"]
            }),
            Utc::now(),
            &[],
        )
        .unwrap()
        .0;
        assert!(second["events"].as_array().unwrap().is_empty());
        assert_eq!(second["truncated"], false);
    }

    #[test]
    fn age_truncation_only_counts_expired_events_passed_by_the_cursor() {
        let hub = hub();
        let start = hub.events_cursor();
        let now = Utc::now() + chrono::Duration::seconds(2);
        hub.message_arrived("c1", "fresh-1", false, now, None, "one");
        hub.message_arrived("c1", "fresh-2", false, now, None, "two");
        hub.message_arrived("c1", "fresh-3", false, now, None, "three");
        hub.message_arrived(
            "c1",
            "expired",
            false,
            now - chrono::Duration::seconds(120),
            None,
            "old",
        );
        let first = poll_result_for(
            &hub,
            &json!({
                "name": "teams.message_received",
                "cursor": cursor_from_seq(hub.events_epoch(), start),
                "maxEvents": 2,
                "maxAgeMs": 60_000
            }),
            now,
            &[],
        )
        .unwrap()
        .0;
        let events = first["events"].as_array().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["data"]["message_id"], "fresh-1");
        assert_eq!(events[1]["data"]["message_id"], "fresh-2");
        assert_eq!(first["hasMore"], true);
        assert_eq!(first["truncated"], false);
        let second = poll_result_for(
            &hub,
            &json!({
                "name": "teams.message_received",
                "cursor": first["cursor"],
                "maxEvents": 2,
                "maxAgeMs": 60_000
            }),
            now,
            &[],
        )
        .unwrap()
        .0;
        let second_events = second["events"].as_array().unwrap();
        assert_eq!(second_events.len(), 1);
        assert_eq!(second_events[0]["data"]["message_id"], "fresh-3");
        assert_eq!(second["hasMore"], false);
        assert_eq!(second["truncated"], true);
    }

    #[test]
    fn stale_cursor_from_another_epoch_is_truncated_and_reset() {
        let first = hub();
        let old_cursor = cursor_from_seq(first.events_epoch(), 1);
        let restarted = hub();
        restarted.message_arrived("c1", "m1", false, Utc::now(), None, "hi");
        let result = poll_result_for(
            &restarted,
            &json!({"name": "teams.message_received", "cursor": old_cursor}),
            Utc::now(),
            &[],
        )
        .unwrap()
        .0;
        assert_eq!(result["truncated"], true);
        assert!(result["events"].as_array().unwrap().is_empty());
        let fresh = result["cursor"].as_str().unwrap().to_owned();
        restarted.message_arrived("c1", "m2", false, Utc::now(), None, "new");
        let after = poll_result_for(
            &restarted,
            &json!({"name": "teams.message_received", "cursor": fresh}),
            Utc::now(),
            &[],
        )
        .unwrap()
        .0;
        assert_eq!(after["truncated"], false);
        assert_eq!(after["events"][0]["data"]["message_id"], "m2");
    }

    #[test]
    fn message_event_uses_the_message_occurrence_time() {
        let hub = hub();
        let start = hub.events_cursor();
        let when = Utc::now() - chrono::Duration::minutes(60);
        hub.message_arrived("c1", "m1", false, when, None, "hi");
        let result = poll_result_for(
            &hub,
            &json!({
                "name": "teams.message_received",
                "cursor": cursor_from_seq(hub.events_epoch(), start)
            }),
            Utc::now(),
            &[],
        )
        .unwrap()
        .0;
        assert_eq!(
            result["events"][0]["timestamp"],
            when.to_rfc3339_opts(SecondsFormat::Millis, true)
        );
        let huge = poll_result_for(
            &hub,
            &json!({
                "name": "teams.message_received",
                "cursor": cursor_from_seq(hub.events_epoch(), start),
                "maxAgeMs": 10_000_000_000_000_000u64
            }),
            Utc::now(),
            &[],
        );
        assert!(huge.is_ok());
    }

    #[test]
    fn meeting_events_require_meeting_permission_and_take_no_filter() {
        let hub = hub();
        let start = hub.events_cursor();
        // The hub policy from tests has no meeting permission.
        let error = poll_result_for(
            &hub,
            &json!({
                "name": "teams.meeting_resolved",
                "cursor": crate::events::tests::cursor_from_seq(hub.events_epoch(), start)
            }),
            Utc::now(),
            &[],
        )
        .unwrap_err();
        assert_eq!(error.code, ErrorCode(FORBIDDEN_CODE));
        let invalid = poll_result_for(
            &hub,
            &json!({
                "name": "teams.message_received",
                "arguments": {"conversation_id": null},
                "cursor": null
            }),
            Utc::now(),
            &[],
        )
        .unwrap_err();
        assert_eq!(invalid.code, ErrorCode::INVALID_PARAMS);
    }

    #[test]
    fn channel_only_access_does_not_expose_denied_chats() {
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        store
            .upsert_chats(&[store::ChatRecord {
                id: "chat-1".into(),
                kind: "group".into(),
                title: "Hidden chat".into(),
                ..store::ChatRecord::default()
            }])
            .unwrap();
        store
            .upsert_teams(&[store::TeamRecord {
                id: "team-1".into(),
                name: "Team".into(),
            }])
            .unwrap();
        store
            .upsert_channels(&[store::ChannelRecord {
                id: "chan-1".into(),
                team_id: "team-1".into(),
                name: "General".into(),
                membership_type: None,
                last_message_at: None,
                unread: false,
            }])
            .unwrap();
        let policy = crate::AgentPolicy {
            enabled: true,
            chats: crate::Access::None,
            channels: crate::Access::All,
            ..crate::AgentPolicy::default()
        };
        let (ui, _rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = AgentHub::new(store, policy, ui);
        let start = hub.events_cursor();
        hub.message_arrived("chat-1", "m-chat", false, Utc::now(), None, "secret");
        hub.message_arrived("chan-1", "m-chan", false, Utc::now(), None, "channel");
        let result = poll_result_for(
            &hub,
            &json!({
                "name": "teams.message_received",
                "cursor": cursor_from_seq(hub.events_epoch(), start)
            }),
            Utc::now(),
            &[],
        )
        .unwrap()
        .0;
        let events = result["events"].as_array().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["data"]["conversation_id"], "chan-1");
        let hidden = poll_result_for(
            &hub,
            &json!({
                "name": "teams.message_received",
                "arguments": {"conversation_id": "chat-1"},
                "cursor": cursor_from_seq(hub.events_epoch(), start)
            }),
            Utc::now(),
            &[],
        )
        .unwrap_err();
        assert_eq!(hidden.code, ErrorCode(FORBIDDEN_CODE));
    }

    #[test]
    fn null_cursor_starts_from_now_without_events() {
        let hub = hub();
        hub.message_arrived("c1", "m1", false, Utc::now(), None, "hi");
        let result = poll_result_for(
            &hub,
            &json!({"name": "teams.message_received", "cursor": null}),
            Utc::now(),
            &[],
        )
        .unwrap()
        .0;
        assert!(result["events"].as_array().unwrap().is_empty());
        assert_eq!(result["truncated"], false);
        assert_eq!(result["hasMore"], false);
    }
}
