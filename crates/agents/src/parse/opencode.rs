use serde_json::Value;

use super::{RunEvent, truncate};

const DETAIL_LIMIT: usize = 60;

pub(super) fn parse_line(
    line: &str,
    last_text: &mut Option<String>,
    saw_final: &mut bool,
) -> Vec<RunEvent> {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let mut events = Vec::new();
    if let Some(session_id) = value
        .get("sessionID")
        .or_else(|| value.get("sessionId"))
        .and_then(Value::as_str)
    {
        events.push(RunEvent::SessionId(session_id.to_owned()));
    }
    match value.get("type").and_then(Value::as_str) {
        Some("tool_use") => {
            if let Some(label) = tool_label(&value) {
                events.push(RunEvent::Step(label));
            }
        }
        Some("text") => {
            if let Some(text) = value
                .pointer("/part/text")
                .or_else(|| value.get("text"))
                .and_then(Value::as_str)
                && !text.trim().is_empty()
            {
                *last_text = Some(text.to_owned());
                events.push(RunEvent::Text(text.to_owned()));
            }
        }
        Some("step_finish") => {
            // Without text when the agent only used tools, such as writing the message itself.
            if value.pointer("/part/reason").and_then(Value::as_str) == Some("stop") {
                *saw_final = true;
                events.push(RunEvent::Final(last_text.take().unwrap_or_default()));
            }
        }
        Some("error") => {
            let message = value
                .pointer("/error/message")
                .or_else(|| value.pointer("/error/data/message"))
                .or_else(|| value.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("opencode error")
                .to_owned();
            *saw_final = true;
            events.push(RunEvent::Failed(message));
        }
        _ => {}
    }
    events
}

pub(super) fn finish(last_text: &mut Option<String>, saw_final: bool) -> Vec<RunEvent> {
    if saw_final {
        return Vec::new();
    }
    match last_text.take() {
        Some(text) => vec![RunEvent::Final(text)],
        None => Vec::new(),
    }
}

fn tool_label(value: &Value) -> Option<String> {
    let part = value.get("part")?;
    let tool = part.get("tool").and_then(Value::as_str).unwrap_or("Tool");
    let detail = part
        .pointer("/state/input")
        .and_then(Value::as_object)
        .and_then(|input| {
            ["path", "filePath", "command", "pattern"]
                .iter()
                .find_map(|key| input.get(*key).and_then(Value::as_str))
                .or_else(|| input.values().find_map(Value::as_str))
        });
    Some(match detail {
        Some(detail) => format!("{tool}: {}", truncate(detail, DETAIL_LIMIT)),
        None => tool.to_owned(),
    })
}
