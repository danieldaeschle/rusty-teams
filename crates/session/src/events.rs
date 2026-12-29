use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::{SinkExt, Stream, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::connect_async_with_config;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::error::{Error, Result};
use crate::transport::PageLease;

const EVALUATE_TIMEOUT: Duration = Duration::from_secs(30);
/// The time limit of a request in `personal_cookie_fetch.js` that names none. One that does ends
/// before its caller here does.
const PAGE_REQUEST_LIMIT: Duration = Duration::from_secs(180);
/// On top of its request limit a script can renew its sign-in token twice, 20 seconds each. The
/// usual sum stays below the four minutes before a sign-in ends, when the page has to change.
const PAGE_ANSWER_MARGIN: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, PartialEq)]
pub struct TabEvent {
    pub method: String,
    pub params: Value,
}

impl TabEvent {
    pub fn binding_payload(&self, binding_name: &str) -> Option<&str> {
        if self.method != "Runtime.bindingCalled"
            || self.params.get("name")?.as_str()? != binding_name
        {
            return None;
        }
        self.params.get("payload")?.as_str()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CallReason {
    #[default]
    Normal,
    /// Native HTTP path asking the browser solely for an access token.
    BackgroundTokenLookup,
}

pub struct TabCommand {
    pub method: String,
    pub params: Value,
    pub reason: CallReason,
    dispatch: Option<oneshot::Sender<()>>,
    /// Set once a write went out.
    written: Arc<AtomicBool>,
    reply: oneshot::Sender<Result<Value>>,
}

impl TabCommand {
    /// Call immediately before sending. Skip a write if its caller already timed out.
    #[must_use]
    pub fn begin_dispatch(&mut self) -> bool {
        let Some(started) = self.dispatch.take() else {
            return true;
        };
        let goes_out = started.send(()).is_ok();
        self.written.store(goes_out, Ordering::SeqCst);
        goes_out
    }

    pub fn respond(self, outcome: Result<Value>) {
        let _ = self.reply.send(outcome);
    }
}

/// Both ends of a tab connection, for a transport that serves the commands itself.
pub struct TabChannel {
    pub control: TabControl,
    pub events: Option<TabEvents>,
    pub commands: mpsc::UnboundedReceiver<TabCommand>,
    pub event_sink: Option<mpsc::UnboundedSender<TabEvent>>,
}

impl TabChannel {
    pub fn new(with_events: bool) -> Self {
        let (commands_sender, commands) = mpsc::unbounded_channel();
        let (event_sink, events) = if with_events {
            let (sender, receiver) = mpsc::unbounded_channel();
            (Some(sender), Some(TabEvents { receiver }))
        } else {
            (None, None)
        };
        TabChannel {
            control: TabControl {
                commands: commands_sender,
            },
            events,
            commands,
            event_sink,
        }
    }
}

#[derive(Clone)]
pub struct TabControl {
    commands: mpsc::UnboundedSender<TabCommand>,
}

pub struct TabEvents {
    receiver: mpsc::UnboundedReceiver<TabEvent>,
}

impl TabEvents {
    pub async fn recv(&mut self) -> Option<TabEvent> {
        self.receiver.recv().await
    }
}

impl Stream for TabEvents {
    type Item = TabEvent;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<TabEvent>> {
        self.receiver.poll_recv(context)
    }
}

impl TabControl {
    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        Self::answer(self.enqueue(method, params, CallReason::Normal, None, Arc::default())?).await
    }

    fn enqueue(
        &self,
        method: &str,
        params: Value,
        reason: CallReason,
        dispatch: Option<oneshot::Sender<()>>,
        written: Arc<AtomicBool>,
    ) -> Result<oneshot::Receiver<Result<Value>>> {
        let (reply, answer) = oneshot::channel();
        let command = TabCommand {
            method: method.to_owned(),
            params,
            reason,
            dispatch,
            written,
            reply,
        };
        self.commands
            .send(command)
            .map_err(|_| Error::Cdp("tab connection closed".into()))?;
        Ok(answer)
    }

    async fn answer(answer: oneshot::Receiver<Result<Value>>) -> Result<Value> {
        answer
            .await
            .map_err(|_| Error::Cdp("tab connection closed".into()))?
    }

    pub async fn enable_events(&self) -> Result<()> {
        self.call("Runtime.enable", json!({})).await?;
        self.call("Page.enable", json!({})).await?;
        Ok(())
    }

    pub async fn add_binding(&self, name: &str) -> Result<()> {
        self.call("Runtime.addBinding", json!({"name": name}))
            .await
            .map(drop)
    }

    pub async fn evaluate(&self, expression: &str) -> Result<Value> {
        self.evaluate_within(expression, EVALUATE_TIMEOUT).await
    }

    pub async fn evaluate_within(&self, expression: &str, timeout: Duration) -> Result<Value> {
        self.evaluate_request(expression, timeout, false, None)
            .await
    }

    pub(crate) async fn evaluate_request(
        &self,
        expression: &str,
        timeout: Duration,
        has_write: bool,
        lease: Option<PageLease>,
    ) -> Result<Value> {
        let reason = CallReason::Normal;
        self.evaluate_request_with_reason(expression, timeout, has_write, lease, reason)
            .await
    }

    pub(crate) async fn evaluate_request_with_reason(
        &self,
        expression: &str,
        timeout: Duration,
        has_write: bool,
        lease: Option<PageLease>,
        reason: CallReason,
    ) -> Result<Value> {
        let params = json!({"expression": expression, "awaitPromise": true, "returnByValue": true});
        let (dispatch, started) = has_write.then(oneshot::channel).unzip();
        let written = Arc::<AtomicBool>::default();
        let mut answer = self.enqueue(
            "Runtime.evaluate",
            params,
            reason,
            dispatch,
            written.clone(),
        )?;
        if let Some(lease) = lease {
            answer = self.hold_until_settled(answer, lease, written, has_write, timeout);
        }
        Self::evaluation_result(answer, timeout)
            .await
            .map_err(|error| {
                // A loading document can refuse storage before the script body runs. That is
                // not an ambiguous write: the session runs it again once the tab has loaded.
                if error.is_loading_document_denial() {
                    return error;
                }
                if started.is_some_and(|mut started| {
                    // Close before checking so a queued write cannot start after a timeout.
                    started.close();
                    started.try_recv().is_ok()
                }) {
                    Error::WriteInterrupted(error.to_string())
                } else {
                    error
                }
            })
    }

    /// A script that only reads can be cut once its caller timed out or went away. One that writes
    /// goes on in the page, so its lease ends with the script's answer. The page script limits its
    /// own requests, so it answers in time; one that never does must not keep the page from its
    /// next sign-in for ever. The clone keeps the connection open for that answer. When the
    /// connection is lost all the same, a write that went out can go on unseen, so the lease stays
    /// for as long as its requests can run.
    fn hold_until_settled(
        &self,
        answer: oneshot::Receiver<Result<Value>>,
        lease: PageLease,
        written: Arc<AtomicBool>,
        has_write: bool,
        timeout: Duration,
    ) -> oneshot::Receiver<Result<Value>> {
        let (mut forward, forwarded) = oneshot::channel();
        let connection = self.clone();
        tokio::spawn(async move {
            let limit = timeout.max(PAGE_REQUEST_LIMIT);
            let settled = tokio::select! {
                settled = tokio::time::timeout(limit + PAGE_ANSWER_MARGIN, answer) => settled,
                () = forward.closed(), if !has_write => return,
            };
            drop(connection);
            let Ok(outcome) = settled else {
                log::warn!("a page script never answered, its page is free again");
                return;
            };
            let lost = !matches!(outcome, Ok(Ok(_)));
            match outcome {
                Ok(outcome) => drop(forward.send(outcome)),
                Err(_) => drop(forward),
            }
            if lost && written.load(Ordering::SeqCst) {
                tokio::time::sleep(limit).await;
            }
            drop(lease);
        });
        forwarded
    }

    async fn evaluation_result(
        answer: oneshot::Receiver<Result<Value>>,
        timeout: Duration,
    ) -> Result<Value> {
        let result = tokio::time::timeout(timeout, Self::answer(answer))
            .await
            .map_err(|_| Error::Cdp("Runtime.evaluate timed out".into()))??;
        if let Some(details) = result.get("exceptionDetails") {
            let text = details
                .pointer("/exception/description")
                .or_else(|| details.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            return Err(Error::Cdp(format!("page script failed: {text}")));
        }
        Ok(result
            .pointer("/result/value")
            .cloned()
            .unwrap_or(Value::Null))
    }

    /// Runs `source` in every future document of the tab and once in the current one.
    pub async fn inject_script(&self, source: &str) -> Result<String> {
        struct InjectedScriptGuard {
            control: TabControl,
            identifier: Option<String>,
        }
        impl Drop for InjectedScriptGuard {
            fn drop(&mut self) {
                let Some(identifier) = self.identifier.take() else {
                    return;
                };
                if identifier.is_empty() {
                    return;
                }
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    let control = self.control.clone();
                    handle.spawn(async move {
                        let _ = control.remove_injected_script(&identifier).await;
                    });
                }
            }
        }
        let added = self
            .call(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source": source}),
            )
            .await?;
        let identifier = added
            .get("identifier")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let mut guard = InjectedScriptGuard {
            control: self.clone(),
            identifier: Some(identifier.clone()),
        };
        self.evaluate(source).await?;
        guard.identifier = None;
        Ok(identifier)
    }

    pub async fn remove_injected_script(&self, identifier: &str) -> Result<()> {
        self.call(
            "Page.removeScriptToEvaluateOnNewDocument",
            json!({"identifier": identifier}),
        )
        .await
        .map(drop)
    }
}

pub(crate) async fn open(
    websocket_url: &str,
    with_events: bool,
) -> Result<(TabControl, Option<TabEvents>)> {
    let (stream, _) = connect_async_with_config(websocket_url, Some(websocket_config()), false)
        .await
        .map_err(|error| Error::Cdp(format!("websocket connect failed: {error}")))?;
    let channel = TabChannel::new(with_events);
    tokio::spawn(pump(stream, channel.commands, channel.event_sink));
    Ok((channel.control, channel.events))
}

/// A downloaded picture arrives as one base64 frame, up to the 60 MiB download cap.
const MAX_ANSWER_BYTES: usize = 128 * 1024 * 1024;

fn websocket_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_ANSWER_BYTES))
        .max_frame_size(Some(MAX_ANSWER_BYTES))
}

async fn events_closed(events: &Option<mpsc::UnboundedSender<TabEvent>>) {
    match events {
        Some(sender) => sender.closed().await,
        None => std::future::pending().await,
    }
}

async fn pump<S>(
    mut stream: S,
    mut commands: mpsc::UnboundedReceiver<TabCommand>,
    events: Option<mpsc::UnboundedSender<TabEvent>>,
) where
    S: Stream<Item = std::result::Result<Message, tokio_tungstenite::tungstenite::Error>>
        + futures_util::Sink<Message>
        + Unpin,
{
    let mut pending: HashMap<u64, oneshot::Sender<Result<Value>>> = HashMap::new();
    let mut next_id: u64 = 1;
    let mut commands_open = true;
    loop {
        tokio::select! {
            command = commands.recv(), if commands_open => {
                let Some(mut command) = command else {
                    if events.is_none() {
                        break;
                    }
                    commands_open = false;
                    continue;
                };
                let call_id = next_id;
                next_id += 1;
                let frame = json!({"id": call_id, "method": command.method, "params": command.params});
                if !command.begin_dispatch() {
                    continue;
                }
                if stream.send(Message::text(frame.to_string())).await.is_err() {
                    let _ = command.reply.send(Err(Error::Cdp("websocket send failed".into())));
                    break;
                }
                pending.insert(call_id, command.reply);
            }
            message = stream.next() => {
                let Some(Ok(message)) = message else { break };
                let Message::Text(text) = message else {
                    if matches!(message, Message::Close(_)) {
                        break;
                    }
                    continue;
                };
                let Ok(frame) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                if let Some(call_id) = frame.get("id").and_then(Value::as_u64) {
                    if let Some(reply) = pending.remove(&call_id) {
                        let _ = reply.send(answer_of(&frame));
                    }
                } else if let Some(events) = &events
                    && let Some(method) = frame.get("method").and_then(Value::as_str)
                {
                    let event = TabEvent {
                        method: method.to_owned(),
                        params: frame.get("params").cloned().unwrap_or(Value::Null),
                    };
                    if events.send(event).is_err() {
                        break;
                    }
                }
            }
            _ = events_closed(&events) => break,
        }
    }
    for (_, reply) in pending {
        let _ = reply.send(Err(Error::Cdp("websocket closed".into())));
    }
}

pub(crate) fn answer_of(frame: &Value) -> Result<Value> {
    if let Some(failure) = frame.get("error") {
        let reason = failure
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        return Err(Error::Cdp(reason.to_owned()));
    }
    Ok(frame.get("result").cloned().unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn closing_the_queue_only_interrupts_dispatched_writes() {
        let mut tab = TabChannel::new(false);
        let first = tab
            .control
            .evaluate_request("hold()", EVALUATE_TIMEOUT, true, None);
        let second = tab
            .control
            .evaluate_request("resume()", EVALUATE_TIMEOUT, true, None);
        let close = async move {
            let mut command = tab.commands.recv().await.unwrap();
            assert!(command.begin_dispatch());
            assert_eq!(tab.commands.len(), 1);
            drop(tab.commands);
            drop(command);
        };
        let (sent, queued, ()) = tokio::join!(biased; first, second, close);
        assert!(matches!(sent, Err(Error::WriteInterrupted(_))));
        assert!(matches!(queued, Err(Error::Cdp(_))));
    }

    #[tokio::test(start_paused = true)]
    async fn a_timed_out_queued_write_cannot_dispatch_later() {
        let mut tab = TabChannel::new(false);
        let outcome = tab
            .control
            .evaluate_request("resume()", EVALUATE_TIMEOUT, true, None)
            .await;
        assert!(matches!(outcome, Err(Error::Cdp(_))));
        assert!(!tab.commands.recv().await.unwrap().begin_dispatch());
    }

    #[tokio::test(start_paused = true)]
    async fn a_dispatched_write_keeps_its_page_until_it_settles() {
        let page = std::sync::Arc::new(tokio::sync::RwLock::new(()));
        for answered in [true, false] {
            let mut tab = TabChannel::new(false);
            let lease = page.clone().read_owned().await;
            let control = tab.control.clone();
            let caller = tokio::spawn(async move {
                control
                    .evaluate_request("send()", EVALUATE_TIMEOUT, true, Some(lease))
                    .await
            });
            let mut command = tab.commands.recv().await.unwrap();
            assert!(command.begin_dispatch());
            if answered {
                caller.abort();
                let _ = caller.await;
            } else {
                let outcome = caller.await.unwrap();
                assert!(matches!(outcome, Err(Error::WriteInterrupted(_))));
            }
            tokio::time::sleep(PAGE_REQUEST_LIMIT).await;
            assert!(page.try_write().is_err(), "the write still runs");
            if answered {
                command.respond(Ok(json!({})));
            } else {
                drop(command);
                tokio::time::sleep(PAGE_REQUEST_LIMIT / 2).await;
                assert!(page.try_write().is_err(), "nobody saw the write end");
                tokio::time::sleep(PAGE_REQUEST_LIMIT / 2).await;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
            assert!(page.try_write().is_ok());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_script_that_never_answers_gives_its_page_back() {
        let page = std::sync::Arc::new(tokio::sync::RwLock::new(()));
        let mut tab = TabChannel::new(false);
        let lease = page.clone().read_owned().await;
        let outcome = tab
            .control
            .evaluate_request("hang()", EVALUATE_TIMEOUT, true, Some(lease))
            .await;
        assert!(outcome.is_err());
        let _unanswered = tab.commands.recv().await.unwrap();
        assert!(page.try_write().is_err(), "the script may still run");
        tokio::time::sleep(PAGE_REQUEST_LIMIT + PAGE_ANSWER_MARGIN).await;
        assert!(page.try_write().is_ok());

        let lease = page.clone().read_owned().await;
        let read = tab
            .control
            .evaluate_request("read()", EVALUATE_TIMEOUT, false, Some(lease));
        assert!(read.await.is_err());
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert!(page.try_write().is_ok(), "nobody waits for this read");
    }

    #[tokio::test]
    async fn a_write_keeps_the_loading_document_denial() {
        let mut tab = TabChannel::new(false);
        let eval = tab
            .control
            .evaluate_request("write()", EVALUATE_TIMEOUT, true, None);
        let answer = async {
            let mut command = tab.commands.recv().await.unwrap();
            assert!(command.begin_dispatch());
            command.respond(Err(Error::Cdp(
                crate::error::LOADING_DOCUMENT_DENIAL.to_owned(),
            )));
        };
        let (outcome, ()) = tokio::join!(eval, answer);
        let error = outcome.expect_err("cold document refuses the write");
        assert!(error.is_loading_document_denial(), "{error:?}");
        assert!(matches!(error, Error::Cdp(_)), "{error:?}");
    }

    #[tokio::test]
    async fn a_write_keeps_the_page_exception_for_a_loading_document() {
        let mut tab = TabChannel::new(false);
        let eval = tab
            .control
            .evaluate_request("write()", EVALUATE_TIMEOUT, true, None);
        let answer = async {
            let mut command = tab.commands.recv().await.unwrap();
            assert!(command.begin_dispatch());
            command.respond(Ok(json!({
                "exceptionDetails": {
                    "exception": {
                        "description": format!(
                            "SecurityError: {}",
                            crate::error::LOADING_DOCUMENT_DENIAL
                        )
                    }
                }
            })));
        };
        let (outcome, ()) = tokio::join!(eval, answer);
        let error = outcome.expect_err("cold document throws before the write body");
        assert!(error.is_loading_document_denial(), "{error:?}");
        assert!(matches!(error, Error::Cdp(_)), "{error:?}");
    }

    #[tokio::test]
    async fn a_dispatched_write_still_marks_other_protocol_errors_interrupted() {
        let mut tab = TabChannel::new(false);
        let eval = tab
            .control
            .evaluate_request("write()", EVALUATE_TIMEOUT, true, None);
        let answer = async {
            let mut command = tab.commands.recv().await.unwrap();
            assert!(command.begin_dispatch());
            command.respond(Err(Error::Cdp("websocket closed".into())));
        };
        let (outcome, ()) = tokio::join!(eval, answer);
        assert!(
            matches!(outcome, Err(Error::WriteInterrupted(_))),
            "{outcome:?}"
        );
    }

    #[tokio::test]
    async fn an_answer_larger_than_sixteen_megabytes_arrives() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let picture = "A".repeat(27 * 1024 * 1024);
        let expected = picture.clone();
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut stream = tokio_tungstenite::accept_async(socket).await.unwrap();
            while let Some(Ok(Message::Text(text))) = stream.next().await {
                let id = serde_json::from_str::<Value>(&text).unwrap()["id"].clone();
                let answer = json!({"id": id, "result": {"base64": picture}});
                stream
                    .send(Message::text(answer.to_string()))
                    .await
                    .unwrap();
            }
        });
        let (control, _) = open(&format!("ws://{address}"), false).await.unwrap();
        let answer = control.call("Runtime.evaluate", json!({})).await.unwrap();
        assert_eq!(
            answer["base64"].as_str().map(str::len),
            Some(expected.len())
        );
    }

    #[test]
    fn binding_payload_matches_name_only() {
        let event = TabEvent {
            method: "Runtime.bindingCalled".into(),
            params: json!({"name": "sink", "payload": "{}"}),
        };
        assert_eq!(event.binding_payload("sink"), Some("{}"));
        assert_eq!(event.binding_payload("other"), None);
        let navigation = TabEvent {
            method: "Page.frameNavigated".into(),
            params: json!({}),
        };
        assert_eq!(navigation.binding_payload("sink"), None);
    }
}
