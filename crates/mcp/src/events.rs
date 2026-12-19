//! MCP Events extension (`io.modelcontextprotocol/events`, SEP-3415), poll delivery.
//!
//! The server advertises the event types the MCP connection can watch from the in-memory AgentHub
//! and lets a client pull occurrences with `events/poll`. Poll mode is stateless on the server:
//! the cursor is the hub's event sequence number, and `events/list` describes the payloads.

use chrono::{DateTime, SecondsFormat, Utc};
use rmcp::model::{CustomRequest, CustomResult, ErrorCode, ErrorData};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::hub::{AgentHub, Event, EventKind};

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
    payload_schema: fn() -> Value,
}

const EVENT_TYPES: &[EventType] = &[
    EventType {
        name: "teams.message_received",
        title: "Message received",
        description: "A new message arrived in an allowed chat, channel or meeting chat.",
        kind: "message_received",
        payload_schema: message_payload,
    },
    EventType {
        name: "teams.user_typing",
        title: "User typing",
        description: "Someone started typing in an allowed conversation.",
        kind: "user_typing",
        payload_schema: conversation_payload,
    },
    EventType {
        name: "teams.user_sent",
        title: "Message sent",
        description: "A message was sent in an allowed conversation.",
        kind: "user_sent",
        payload_schema: conversation_payload,
    },
    EventType {
        name: "teams.proposal_resolved",
        title: "Draft resolved",
        description: "The user sent, edited, discarded or rejected a proposed message.",
        kind: "proposal_resolved",
        payload_schema: proposal_payload,
    },
    EventType {
        name: "teams.reaction_proposal_resolved",
        title: "Reaction proposal resolved",
        description: "The user accepted, discarded or replaced a proposed reaction.",
        kind: "reaction_resolved",
        payload_schema: reaction_proposal_payload,
    },
    EventType {
        name: "teams.reaction_changed",
        title: "Reaction changed",
        description: "The reactions on one of the user's own recent messages changed.",
        kind: "reaction_changed",
        payload_schema: reaction_changed_payload,
    },
    EventType {
        name: "teams.free_writing_changed",
        title: "Free writing changed",
        description: "The user granted or ended a review-free writing window.",
        kind: "free_writing_changed",
        payload_schema: free_writing_payload,
    },
    EventType {
        name: "teams.meeting_resolved",
        title: "Meeting proposal resolved",
        description: "The user accepted or discarded a proposed meeting.",
        kind: "meeting_resolved",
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
            "inputSchema": input_schema(),
            "payloadSchema": (self.payload_schema)(),
        })
    }
}

fn input_schema() -> Value {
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

fn reaction_changed_payload() -> Value {
    json!({
        "type": "object",
        "properties": {
            "conversation_id": {"type": "string"},
            "message_id": {"type": "string"},
            "reactions": {"type": "array"}
        },
        "required": ["conversation_id", "message_id", "reactions"]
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
        EventKind::ReactionResolved { .. } => "reaction_resolved",
        EventKind::ReactionChanged { .. } => "reaction_changed",
        EventKind::FreeWritingChanged { .. } => "free_writing_changed",
        EventKind::MeetingResolved { .. } => "meeting_resolved",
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

fn cursor_from_seq(seq: u64) -> String {
    format!("seq:{seq}")
}

fn seq_from_cursor(cursor: &str) -> Option<u64> {
    cursor.strip_prefix("seq:")?.parse().ok()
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

fn conversation_argument(arguments: Option<&Value>) -> Result<Option<String>, ErrorData> {
    let Some(arguments) = arguments else {
        return Ok(None);
    };
    if arguments.is_null() {
        return Ok(None);
    }
    let Some(object) = arguments.as_object() else {
        return Err(ErrorData::invalid_params(
            "arguments must be an object",
            None,
        ));
    };
    if let Some(unknown) = object.keys().find(|key| key.as_str() != "conversation_id") {
        return Err(ErrorData::invalid_params(
            format!("unknown subscription argument: {unknown}"),
            None,
        ));
    }
    match object.get("conversation_id") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(id)) if !id.is_empty() => Ok(Some(id.clone())),
        Some(_) => Err(ErrorData::invalid_params(
            "conversation_id must be a non-empty string",
            None,
        )),
    }
}

fn occurrence(event: &Event, name: &str) -> Value {
    let mut data = serde_json::to_value(&event.kind).unwrap_or(Value::Null);
    if let Some(object) = data.as_object_mut() {
        object.remove("type");
    }
    json!({
        "eventId": format!("teams:{}", event.seq),
        "name": name,
        "timestamp": event.at.to_rfc3339_opts(SecondsFormat::Secs, true),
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
    let conversation_id = conversation_argument(params.arguments.as_ref())?;
    if !hub.events_authorized(conversation_id.as_deref()) {
        return Err(forbidden("conversation not allowed"));
    }
    let cursor = match params.cursor {
        None => {
            return Ok(poll_result(
                Vec::new(),
                event_type.name,
                &cursor_from_seq(hub.events_cursor()),
                false,
                false,
            ));
        }
        Some(cursor) => cursor,
    };
    let since = seq_from_cursor(&cursor)
        .ok_or_else(|| ErrorData::invalid_params("cursor is invalid", None))?;
    let cutoff = params
        .max_age_ms
        .and_then(|age| i64::try_from(age).ok())
        .and_then(chrono::Duration::try_milliseconds)
        .map(|age| now - age);
    let (raw, raw_next, mut truncated) = hub.events_since(since);
    let mut matching = Vec::new();
    for event in raw {
        if kind_name(&event.kind) != event_type.kind {
            continue;
        }
        if conversation_id
            .as_deref()
            .is_some_and(|wanted| event.kind.conversation_id() != wanted)
        {
            continue;
        }
        if cutoff.is_some_and(|cutoff| event.at < cutoff) {
            truncated = true;
            continue;
        }
        matching.push(event);
    }
    let limit = params
        .max_events
        .unwrap_or(DEFAULT_MAX_EVENTS)
        .clamp(1, MAX_MAX_EVENTS);
    let has_more = matching.len() > limit;
    let next_seq = if has_more {
        matching[limit - 1].seq
    } else {
        raw_next
    };
    matching.truncate(limit);
    Ok(poll_result(
        matching,
        event_type.name,
        &cursor_from_seq(next_seq),
        truncated,
        has_more,
    ))
}

pub fn handle_custom(
    request: &CustomRequest,
    hub: &AgentHub,
    supported: bool,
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
            poll_result_for(hub, &params, Utc::now())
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
                "cursor": cursor_from_seq(start),
                "maxEvents": 10
            }),
            Utc::now(),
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
                "cursor": cursor_from_seq(start),
                "maxEvents": 2
            }),
            Utc::now(),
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
            poll_result_for(&hub, &json!({"name": "teams.missing"}), Utc::now()).unwrap_err();
        assert_eq!(error.code, ErrorCode(NOT_FOUND_CODE));
        let error = poll_result_for(
            &hub,
            &json!({"name": "teams.message_received", "arguments": {"bad": 1}, "cursor": "seq:0"}),
            Utc::now(),
        )
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        let error = poll_result_for(
            &hub,
            &json!({"name": "teams.message_received", "cursor": "nope"}),
            Utc::now(),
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
                "cursor": cursor_from_seq(start),
                "maxAgeMs": 0
            }),
            Utc::now() + chrono::Duration::seconds(1),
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
                "cursor": cursor_from_seq(start),
                "maxAgeMs": u64::MAX
            }),
            Utc::now(),
        )
        .unwrap()
        .0;
        assert_eq!(huge["truncated"], false);
    }

    #[test]
    fn null_cursor_starts_from_now_without_events() {
        let hub = hub();
        hub.message_arrived("c1", "m1", false, Utc::now(), None, "hi");
        let result = poll_result_for(
            &hub,
            &json!({"name": "teams.message_received", "cursor": null}),
            Utc::now(),
        )
        .unwrap()
        .0;
        assert!(result["events"].as_array().unwrap().is_empty());
        assert_eq!(result["truncated"], false);
        assert_eq!(result["hasMore"], false);
    }
}
