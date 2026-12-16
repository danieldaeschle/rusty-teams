use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::ChildStdin;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum IncomingMessage {
    Response {
        id: Value,
        result: Option<Value>,
        error: Option<JsonRpcError>,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
}

pub fn parse_incoming(line: &str) -> Option<IncomingMessage> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let value: Value = serde_json::from_str(trimmed).ok()?;
    let method = value.get("method").and_then(Value::as_str);
    let id = value.get("id").filter(|id| !id.is_null()).cloned();
    match (id, method) {
        (Some(id), Some(method)) => Some(IncomingMessage::Request {
            id,
            method: method.to_owned(),
            params: value.get("params").cloned().unwrap_or(Value::Null),
        }),
        (None, Some(method)) => Some(IncomingMessage::Notification {
            method: method.to_owned(),
            params: value.get("params").cloned().unwrap_or(Value::Null),
        }),
        (Some(id), None) => {
            let error = value.get("error").map(|err| JsonRpcError {
                code: err.get("code").and_then(Value::as_i64).unwrap_or(-1),
                message: err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("JSON-RPC error")
                    .to_owned(),
            });
            Some(IncomingMessage::Response {
                id,
                result: value.get("result").cloned(),
                error,
            })
        }
        (None, None) => None,
    }
}

pub struct JsonRpcWriter {
    stdin: ChildStdin,
    next_id: u64,
}

impl JsonRpcWriter {
    pub fn new(stdin: ChildStdin) -> Self {
        Self { stdin, next_id: 1 }
    }

    pub async fn send_request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = Value::from(self.next_id);
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.write_line(&payload).await?;
        Ok(id)
    }

    pub async fn send_notification(&mut self, method: &str, params: Value) -> Result<(), String> {
        let payload = if params.is_null() {
            json!({
                "jsonrpc": "2.0",
                "method": method,
            })
        } else {
            json!({
                "jsonrpc": "2.0",
                "method": method,
                "params": params,
            })
        };
        self.write_line(&payload).await
    }

    pub async fn send_response(&mut self, id: Value, result: Value) -> Result<(), String> {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        });
        self.write_line(&payload).await
    }

    pub async fn send_error(&mut self, id: Value, code: i64, message: &str) -> Result<(), String> {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": code,
                "message": message,
            },
        });
        self.write_line(&payload).await
    }

    async fn write_line(&mut self, payload: &Value) -> Result<(), String> {
        let mut line = serde_json::to_string(payload).map_err(|error| error.to_string())?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|error| format!("failed to write to agent stdin: {error}"))?;
        self.stdin
            .flush()
            .await
            .map_err(|error| format!("failed to flush agent stdin: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_requests_notifications_and_responses() {
        assert_eq!(
            parse_incoming(
                r#"{"jsonrpc":"2.0","id":7,"method":"session/request_permission","params":{"a":1}}"#
            ),
            Some(IncomingMessage::Request {
                id: json!(7),
                method: "session/request_permission".to_owned(),
                params: json!({"a": 1}),
            })
        );
        assert_eq!(
            parse_incoming(
                r#"{"jsonrpc":"2.0","method":"item/agentMessage/delta","params":{"delta":"hi"}}"#
            ),
            Some(IncomingMessage::Notification {
                method: "item/agentMessage/delta".to_owned(),
                params: json!({"delta": "hi"}),
            })
        );
        assert_eq!(
            parse_incoming(r#"{"jsonrpc":"2.0","id":"req-1","result":{"ok":true}}"#),
            Some(IncomingMessage::Response {
                id: json!("req-1"),
                result: Some(json!({"ok": true})),
                error: None,
            })
        );
        assert_eq!(
            parse_incoming(
                r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32601,"message":"missing"}}"#
            ),
            Some(IncomingMessage::Response {
                id: json!(2),
                result: None,
                error: Some(JsonRpcError {
                    code: -32601,
                    message: "missing".to_owned(),
                }),
            })
        );
        assert_eq!(parse_incoming("not json at all"), None);
    }
}
