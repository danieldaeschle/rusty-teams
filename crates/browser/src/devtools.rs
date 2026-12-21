//! The DevTools operations [`crate::Browser`] needs, over whichever channel the browser was
//! started with: the private debugging pipe (Chromium on Linux and macOS) or a loopback port
//! (a developer's `TEAMS_DEBUG_PORT`, and the HTTP endpoints `/json/*` behind it).

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

use crate::error::BrowserError;
use crate::http;
use crate::pipe::PipeConnection;
use crate::targets;

const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
const VERSION_TIMEOUT: Duration = Duration::from_secs(2);
const CLOSE_CONNECT: Duration = Duration::from_secs(3);
const CLOSE_ANSWER: Duration = Duration::from_secs(2);
const DETACH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub(crate) enum Devtools {
    Port(u16),
    Pipe(PipeConnection),
}

impl Devtools {
    /// Whether the browser answers at all.
    pub(crate) async fn answers(&self) -> bool {
        match self {
            Devtools::Port(port) => version(*port).await.is_some(),
            Devtools::Pipe(pipe) => {
                !pipe.is_closed()
                    && tokio::time::timeout(
                        VERSION_TIMEOUT,
                        pipe.call("Browser.getVersion", json!({}), None),
                    )
                    .await
                    .is_ok_and(|answer| answer.is_ok())
            }
        }
    }

    /// The browser's targets in the shape of `/json/list`, which [`targets::parse_tabs`] reads.
    pub(crate) async fn target_list(&self) -> Result<Vec<u8>, BrowserError> {
        match self {
            Devtools::Port(port) => Ok(http::request(*port, "GET", "/json/list", HTTP_TIMEOUT)
                .await?
                .body),
            Devtools::Pipe(pipe) => {
                let answer = within(
                    HTTP_TIMEOUT,
                    "Target.getTargets",
                    pipe.call("Target.getTargets", json!({}), None),
                )
                .await?;
                Ok(as_json_list(&answer).to_string().into_bytes())
            }
        }
    }

    /// `method` on the page of target `id`.
    pub(crate) async fn page_call(
        &self,
        id: &str,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, BrowserError> {
        match self {
            Devtools::Port(port) => {
                let url = format!("ws://127.0.0.1:{port}/devtools/page/{id}");
                cdp_call(&url, method, params, timeout).await
            }
            Devtools::Pipe(pipe) => {
                // Its own task: a caller that gives up still leaves no session attached.
                let task = tokio::spawn(page_call(
                    pipe.clone(),
                    id.to_owned(),
                    method.to_owned(),
                    params,
                    timeout,
                ));
                within(timeout, method, async {
                    task.await
                        .unwrap_or_else(|error| Err(BrowserError::Cdp(error.to_string())))
                })
                .await
                .map_err(|error| prefixed(method, error))
            }
        }
    }

    /// `method` on the browser itself, not on one page.
    pub(crate) async fn browser_call(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, BrowserError> {
        match self {
            Devtools::Port(port) => {
                let info = version(*port)
                    .await
                    .ok_or_else(|| BrowserError::NoBrowser(port.to_string()))?;
                cdp_call(&info.websocket_url, method, params, timeout).await
            }
            Devtools::Pipe(pipe) => within(timeout, method, pipe.call(method, params, None))
                .await
                .map_err(|error| prefixed(method, error)),
        }
    }

    pub(crate) async fn open_url(&self, url: &str, timeout: Duration) -> Result<(), BrowserError> {
        match self {
            Devtools::Port(port) => {
                let path = format!("/json/new?{url}");
                let response = http::request(*port, "PUT", &path, timeout).await?;
                if response.status != 200 {
                    return Err(BrowserError::Http(format!(
                        "PUT /json/new returned {}",
                        response.status
                    )));
                }
                Ok(())
            }
            Devtools::Pipe(pipe) => within(
                timeout,
                "Target.createTarget",
                pipe.call("Target.createTarget", json!({ "url": url }), None),
            )
            .await
            .map(drop),
        }
    }

    pub(crate) async fn close_tab(&self, id: &str) -> Result<(), BrowserError> {
        match self {
            Devtools::Port(port) => {
                let path = format!("/json/close/{id}");
                http::request(*port, "GET", &path, HTTP_TIMEOUT)
                    .await
                    .map(drop)
            }
            Devtools::Pipe(pipe) => within(
                HTTP_TIMEOUT,
                "Target.closeTarget",
                pipe.call("Target.closeTarget", json!({ "targetId": id }), None),
            )
            .await
            .map(drop),
        }
    }

    /// Asks the browser to quit. Best effort: the caller waits for it to be gone and kills it
    /// when it is not.
    pub(crate) async fn close_browser(&self) {
        match self {
            Devtools::Port(port) => {
                if let Some(info) = version(*port).await {
                    close_over_cdp(&info.websocket_url).await;
                }
            }
            Devtools::Pipe(pipe) => {
                // The browser may quit before it answers, which closes the pipe: fine either way.
                let _ =
                    tokio::time::timeout(CLOSE_ANSWER, pipe.call("Browser.close", json!({}), None))
                        .await;
            }
        }
    }
}

/// Attaches a flat session to target `id`, runs `method` in it for at most `timeout`, and
/// detaches again, so no session outlives the call, not even one whose caller gave up.
async fn page_call(
    pipe: PipeConnection,
    id: String,
    method: String,
    params: Value,
    timeout: Duration,
) -> Result<Value, BrowserError> {
    let attached = pipe
        .call(
            "Target.attachToTarget",
            json!({ "targetId": id, "flatten": true }),
            None,
        )
        .await?;
    let session = attached
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or_else(|| BrowserError::Parse("Target.attachToTarget: no sessionId".into()))?
        .to_owned();
    let outcome = within(timeout, &method, pipe.call(&method, params, Some(&session))).await;
    let _ = within(
        DETACH_TIMEOUT,
        "Target.detachFromTarget",
        pipe.call(
            "Target.detachFromTarget",
            json!({ "sessionId": session }),
            None,
        ),
    )
    .await;
    outcome
}

/// `Target.getTargets` as the list `/json/list` gives, with the fields the parsers read.
fn as_json_list(answer: &Value) -> Value {
    let targets = answer
        .get("targetInfos")
        .and_then(Value::as_array)
        .map(|infos| {
            infos
                .iter()
                .map(|info| {
                    json!({
                        "id": info.get("targetId").cloned().unwrap_or(Value::Null),
                        "type": info.get("type").cloned().unwrap_or(Value::Null),
                        "url": info.get("url").cloned().unwrap_or(Value::Null),
                        "title": info.get("title").cloned().unwrap_or(Value::Null),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Value::Array(targets)
}

async fn within<T>(
    timeout: Duration,
    method: &str,
    call: impl std::future::Future<Output = Result<T, BrowserError>>,
) -> Result<T, BrowserError> {
    tokio::time::timeout(timeout, call)
        .await
        .map_err(|_| BrowserError::Cdp(format!("{method} timed out")))?
}

/// Errors read as the port path's do: `<method>: <message>`.
fn prefixed(method: &str, error: BrowserError) -> BrowserError {
    match error {
        BrowserError::Cdp(message) if !message.starts_with(method) => {
            BrowserError::Cdp(format!("{method}: {message}"))
        }
        other => other,
    }
}

pub(crate) async fn version(port: u16) -> Option<targets::VersionInfo> {
    let response = http::request(port, "GET", "/json/version", VERSION_TIMEOUT)
        .await
        .ok()?;
    targets::parse_version(&response.body).ok()
}

pub(crate) async fn cdp_call(
    websocket_url: &str,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value, BrowserError> {
    let exchange = async {
        let (mut socket, _) = tokio_tungstenite::connect_async(websocket_url)
            .await
            .map_err(|error| BrowserError::Cdp(error.to_string()))?;
        let request = json!({ "id": 1, "method": method, "params": params });
        socket
            .send(Message::text(request.to_string()))
            .await
            .map_err(|error| BrowserError::Cdp(error.to_string()))?;
        while let Some(message) = socket.next().await {
            let Message::Text(text) =
                message.map_err(|error| BrowserError::Cdp(error.to_string()))?
            else {
                continue;
            };
            let Ok(reply) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if reply["id"] != 1 {
                continue;
            }
            if let Some(error) = reply.get("error") {
                return Err(BrowserError::Cdp(format!(
                    "{method}: {}",
                    error["message"].as_str().unwrap_or("error")
                )));
            }
            return Ok(reply["result"].clone());
        }
        Err(BrowserError::Cdp(format!("{method}: connection closed")))
    };
    tokio::time::timeout(timeout, exchange)
        .await
        .map_err(|_| BrowserError::Cdp(format!("{method} timed out")))?
}

async fn close_over_cdp(websocket_url: &str) {
    let Ok(Ok((mut socket, _))) = tokio::time::timeout(
        CLOSE_CONNECT,
        tokio_tungstenite::connect_async(websocket_url),
    )
    .await
    else {
        return;
    };
    let _ = socket
        .send(Message::text(r#"{"id":1,"method":"Browser.close"}"#))
        .await;
    let _ = tokio::time::timeout(CLOSE_ANSWER, socket.next()).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_targets_reads_like_json_list() {
        let answer = json!({"targetInfos": [
            {"targetId": "A", "type": "page", "url": "https://teams.cloud.microsoft/v2/", "title": "Teams", "attached": true},
            {"targetId": "B", "type": "service_worker", "url": "https://teams.cloud.microsoft/sw.js"},
        ]});
        let list = as_json_list(&answer).to_string().into_bytes();
        let tabs = targets::parse_tabs(&list).unwrap();
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].id, "A");
        assert_eq!(tabs[0].app, Some(crate::targets::App::Teams));
    }

    #[test]
    fn an_answer_without_targets_is_an_empty_list() {
        assert_eq!(as_json_list(&json!({})), json!([]));
    }

    #[test]
    fn pipe_errors_name_their_method_once() {
        let named = prefixed("Runtime.evaluate", BrowserError::Cdp("boom".into()));
        assert_eq!(named.to_string(), "devtools: Runtime.evaluate: boom");
        let already = prefixed(
            "Runtime.evaluate",
            BrowserError::Cdp("Runtime.evaluate timed out".into()),
        );
        assert_eq!(already.to_string(), "devtools: Runtime.evaluate timed out");
    }

    /// A browser that answers everything at once except `Runtime.evaluate`, and passes each
    /// command on.
    fn slow_evaluate_browser() -> (PipeConnection, tokio::sync::mpsc::UnboundedReceiver<Value>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (app, browser) = tokio::io::duplex(1 << 16);
        let (app_reader, app_writer) = tokio::io::split(app);
        let (mut reader, mut writer) = tokio::io::split(browser);
        let (seen, commands) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut buffer = Vec::new();
            let mut chunk = [0_u8; 4096];
            while let Ok(count) = reader.read(&mut chunk).await {
                if count == 0 {
                    return;
                }
                buffer.extend_from_slice(&chunk[..count]);
                while let Some(end) = buffer.iter().position(|byte| *byte == 0) {
                    let frame: Value = serde_json::from_slice(&buffer[..end]).unwrap();
                    buffer.drain(..=end);
                    let _ = seen.send(frame.clone());
                    if frame["method"] == "Runtime.evaluate" {
                        continue;
                    }
                    let result = match frame["method"].as_str() {
                        Some("Target.attachToTarget") => json!({"sessionId": "S1"}),
                        _ => json!({}),
                    };
                    let mut answer = json!({"id": frame["id"], "result": result})
                        .to_string()
                        .into_bytes();
                    answer.push(0);
                    writer.write_all(&answer).await.unwrap();
                }
            }
        });
        (PipeConnection::new(app_reader, app_writer), commands)
    }

    #[tokio::test]
    async fn a_page_call_that_times_out_still_detaches_its_session() {
        let (pipe, mut commands) = slow_evaluate_browser();
        let outcome = Devtools::Pipe(pipe)
            .page_call(
                "TAB",
                "Runtime.evaluate",
                json!({"expression": "1"}),
                Duration::from_millis(200),
            )
            .await;
        assert!(
            matches!(outcome, Err(BrowserError::Cdp(message)) if message.contains("timed out"))
        );
        let detached = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(frame) = commands.recv().await {
                if frame["method"] == "Target.detachFromTarget" {
                    return frame;
                }
            }
            panic!("the pipe closed before the detach");
        })
        .await
        .expect("no detach after the timeout");
        assert_eq!(detached["params"]["sessionId"], "S1");
    }
}
