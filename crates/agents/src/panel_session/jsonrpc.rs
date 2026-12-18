use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::ChildStdin;
use tokio::sync::mpsc;

use crate::panel_session::{PanelTurnOutcome, SessionCommand};

pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const INTERRUPT_WRITE_TIMEOUT: Duration = Duration::from_secs(3);

/// How long the interrupt of a turn may take to write: [`INTERRUPT_WRITE_TIMEOUT`], and not past
/// `deadline`, the end of the time the agent has to stop. Stop can be asked while a reply to the
/// agent is written and be told only later, close to that end.
pub(crate) fn interrupt_write_limit(deadline: Option<tokio::time::Instant>) -> Duration {
    deadline.map_or(INTERRUPT_WRITE_TIMEOUT, |deadline| {
        INTERRUPT_WRITE_TIMEOUT.min(deadline.saturating_duration_since(tokio::time::Instant::now()))
    })
}

pub enum WriteInterrupt {
    Interrupted { should_exit: bool },
    Failed(String),
}

/// Why waiting for a JSON-RPC response failed. Only a `Rejected` answer leaves the transport
/// usable; anything else (EOF, timeout, read or write failure) means the process must be dropped,
/// never reused for a fallback request such as starting a fresh session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WaitError {
    /// The agent answered the request with a JSON-RPC error.
    Rejected(String),
    /// The transport failed before an answer arrived.
    Transport(String),
}

impl WaitError {
    pub(crate) fn is_rejection(&self) -> bool {
        matches!(self, Self::Rejected(_))
    }
}

impl std::fmt::Display for WaitError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(message) | Self::Transport(message) => formatter.write_str(message),
        }
    }
}

/// A failed write, or an answer that makes no sense: nothing an agent rejected.
impl From<String> for WaitError {
    fn from(message: String) -> Self {
        Self::Transport(message)
    }
}

impl From<WaitError> for String {
    fn from(error: WaitError) -> Self {
        match error {
            WaitError::Rejected(message) | WaitError::Transport(message) => message,
        }
    }
}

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
    /// An answer to request `id` that carries both or neither of `result` and `error`, or an
    /// `error` that is no JSON-RPC error object. It is a protocol violation, never a usable result: the request it answers has failed.
    MalformedResponse {
        id: Value,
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
            // JSON-RPC 2.0 requires exactly one of `result` (which may be null) and `error` (an
            // object with an integer code and a message). Anything else is not a rejection.
            let answer = match (value.get("result"), value.get("error")) {
                (Some(result), None) => Some((Some(result.clone()), None)),
                (None, Some(error)) => parse_error(error).map(|error| (None, Some(error))),
                _ => None,
            };
            Some(match answer {
                Some((result, error)) => IncomingMessage::Response { id, result, error },
                None => IncomingMessage::MalformedResponse { id },
            })
        }
        (None, None) => None,
    }
}

fn parse_error(error: &Value) -> Option<JsonRpcError> {
    Some(JsonRpcError {
        code: error.get("code")?.as_i64()?,
        message: error.get("message")?.as_str()?.to_owned(),
    })
}

pub struct JsonRpcWriter {
    stdin: ChildStdin,
    next_id: u64,
    /// Set after a write failed, timed out or was abandoned mid-frame. The stream may then hold a
    /// partial line, so every later write fails instead of appending to a corrupt frame.
    poisoned: Option<String>,
}

impl JsonRpcWriter {
    pub fn new(stdin: ChildStdin) -> Self {
        Self {
            stdin,
            next_id: 1,
            poisoned: None,
        }
    }

    pub fn is_poisoned(&self) -> bool {
        self.poisoned.is_some()
    }

    /// Marks the connection unusable after a write was abandoned before it finished: part of the
    /// frame may already be on the pipe.
    pub(crate) fn mark_abandoned(&mut self) {
        self.poisoned
            .get_or_insert_with(|| "a write was abandoned midway".to_owned());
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

    pub async fn send_request_cancellable(
        &mut self,
        method: &str,
        params: Value,
        commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
        session_id: Option<&str>,
    ) -> Result<Value, WriteInterrupt> {
        let id = Value::from(self.next_id);
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let started = AtomicBool::new(false);
        let outcome = {
            let write = async {
                started.store(true, Ordering::SeqCst);
                self.write_line_with_timeout(&payload, WRITE_TIMEOUT).await
            };
            tokio::pin!(write);
            loop {
                tokio::select! {
                    biased;
                    command = commands.recv() => match command {
                        Some(SessionCommand::Interrupt) => {
                            break Err(WriteInterrupt::Interrupted { should_exit: false });
                        }
                        Some(SessionCommand::Shutdown) | None => {
                            break Err(WriteInterrupt::Interrupted { should_exit: true });
                        }
                        Some(SessionCommand::Ask { done, .. }) => {
                            let _ = done.send(PanelTurnOutcome::Failed {
                                message: "another question is already running".to_owned(),
                                session_id: session_id.map(str::to_owned),
                            });
                        }
                    },
                    result = &mut write => match result {
                        Ok(()) => break Ok(id),
                        Err(message) => break Err(WriteInterrupt::Failed(message)),
                    }
                }
            }
        };
        if matches!(outcome, Err(WriteInterrupt::Interrupted { .. }))
            && started.load(Ordering::SeqCst)
        {
            // The write was abandoned after it began: part of the frame may already be on the pipe.
            self.poisoned
                .get_or_insert_with(|| "a write was cancelled midway".to_owned());
        }
        outcome
    }

    pub async fn send_notification(&mut self, method: &str, params: Value) -> Result<(), String> {
        self.send_notification_with_timeout(method, params, WRITE_TIMEOUT)
            .await
    }

    pub async fn send_notification_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<(), String> {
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
        self.write_line_with_timeout(&payload, timeout).await
    }

    pub async fn send_request_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = Value::from(self.next_id);
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.write_line_with_timeout(&payload, timeout).await?;
        Ok(id)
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
        self.write_line_with_timeout(payload, WRITE_TIMEOUT).await
    }

    async fn write_line_with_timeout(
        &mut self,
        payload: &Value,
        timeout: Duration,
    ) -> Result<(), String> {
        if let Some(reason) = &self.poisoned {
            return Err(format!(
                "the agent connection is unusable after an earlier write failed ({reason})"
            ));
        }
        let mut line = serde_json::to_string(payload).map_err(|error| error.to_string())?;
        line.push('\n');
        let result = tokio::time::timeout(timeout, async {
            self.stdin
                .write_all(line.as_bytes())
                .await
                .map_err(|error| format!("failed to write to agent stdin: {error}"))?;
            self.stdin
                .flush()
                .await
                .map_err(|error| format!("failed to flush agent stdin: {error}"))
        })
        .await
        .map_err(|_| "timed out writing to agent stdin".to_owned())
        .and_then(|written| written);
        if let Err(error) = &result {
            self.poisoned = Some(error.clone());
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process that never reads its stdin, so a large enough write fills the pipe and stalls.
    fn non_reading_child() -> Option<tokio::process::Child> {
        let python = ["python3", "python"].into_iter().find_map(|name| {
            let path = crate::catalog::resolve_program(name)?;
            std::process::Command::new(&path)
                .arg("--version")
                .output()
                .is_ok_and(|out| out.status.success())
                .then_some(path)
        })?;
        tokio::process::Command::new(python)
            .args(["-c", "import time; time.sleep(60)"])
            .stdin(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .ok()
    }

    #[tokio::test]
    async fn an_interrupt_is_not_written_past_the_end_of_the_stop() {
        let now = tokio::time::Instant::now();
        assert_eq!(interrupt_write_limit(None), INTERRUPT_WRITE_TIMEOUT);
        let far = now + INTERRUPT_WRITE_TIMEOUT * 2;
        assert_eq!(interrupt_write_limit(Some(far)), INTERRUPT_WRITE_TIMEOUT);
        let near = now + Duration::from_millis(20);
        assert!(interrupt_write_limit(Some(near)) <= Duration::from_millis(20));
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(interrupt_write_limit(Some(near)), Duration::ZERO);
    }

    #[tokio::test]
    async fn a_stalled_write_poisons_the_writer_for_every_later_write() {
        let Some(mut child) = non_reading_child() else {
            eprintln!("skipping: python3/python not available");
            return;
        };
        let mut writer = JsonRpcWriter::new(child.stdin.take().unwrap());
        // Far larger than any pipe buffer: the write cannot finish while nobody reads.
        let payload = json!({ "data": "x".repeat(8 * 1024 * 1024) });
        let stalled = writer
            .send_notification_with_timeout("big", payload, Duration::from_millis(300))
            .await;
        assert_eq!(stalled.unwrap_err(), "timed out writing to agent stdin");
        assert!(writer.is_poisoned());
        // Part of the frame may be on the pipe: nothing is appended to it, not even a tiny write.
        let next = writer.send_notification("small", Value::Null).await;
        assert!(next.unwrap_err().contains("unusable"));
        let _ = child.kill().await;
    }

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
        // A null result is still a result.
        assert_eq!(
            parse_incoming(r#"{"jsonrpc":"2.0","id":3,"result":null}"#),
            Some(IncomingMessage::Response {
                id: json!(3),
                result: Some(Value::Null),
                error: None,
            })
        );
    }

    #[test]
    fn a_response_without_exactly_one_of_result_and_error_is_malformed() {
        assert_eq!(
            parse_incoming(r#"{"jsonrpc":"2.0","id":4}"#),
            Some(IncomingMessage::MalformedResponse { id: json!(4) })
        );
        assert_eq!(
            parse_incoming(
                r#"{"jsonrpc":"2.0","id":5,"result":{},"error":{"code":1,"message":"x"}}"#
            ),
            Some(IncomingMessage::MalformedResponse { id: json!(5) })
        );
    }

    #[test]
    fn an_error_that_is_no_error_object_is_malformed_not_a_rejection() {
        for error in [
            "null",
            "\"boom\"",
            "{}",
            r#"{"code":-32000}"#,
            r#"{"message":"x"}"#,
            r#"{"code":"-32000","message":"x"}"#,
            r#"{"code":1.5,"message":"x"}"#,
            r#"{"code":-32000,"message":null}"#,
        ] {
            assert_eq!(
                parse_incoming(&format!(r#"{{"jsonrpc":"2.0","id":6,"error":{error}}}"#)),
                Some(IncomingMessage::MalformedResponse { id: json!(6) }),
                "{error}"
            );
        }
    }
}
