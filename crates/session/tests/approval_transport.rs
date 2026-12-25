//! Integration tests for the Chrome 144+ approval-mode transport.
//!
//! The mock approval-mode browser speaks the CDP dialect Chrome uses in approval
//! mode: no HTTP discovery, `Target.getTargets` over the browser socket, flattened
//! `Target.attachToTarget`, and `sessionId`-routed commands and events. The consent
//! paths (timeout, denial) are driven by listeners that misbehave at the handshake.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, Stream, StreamExt};
use serde_json::{Value, json};
use session::{App, ApprovalTransport, Error, Transport};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::{accept_async, tungstenite::Message};

type Calls = Arc<Mutex<Vec<(Option<String>, String)>>>;

#[derive(Clone)]
struct Mock {
    calls: Calls,
    targets: Arc<Mutex<Vec<Value>>>,
    connections: Arc<AtomicUsize>,
    /// WebSocket handshakes the server completed; a bare TCP probe does not count.
    handshakes: Arc<AtomicUsize>,
    closed: Arc<AtomicUsize>,
    close_after: Arc<Mutex<Option<String>>>,
    /// When set, the server drops the connection after receiving this method
    /// without answering it.
    drop_on: Arc<Mutex<Option<String>>>,
    /// When set, `Target.attachToTarget` answers with a CDP error instead of a
    /// `sessionId`.
    attach_error: Arc<Mutex<bool>>,
    /// When set, the server ends each session right after attaching with a
    /// browser-level `Target.detachedFromTarget`, the way Chrome does when the
    /// tab closes or its renderer crashes.
    auto_detach: Arc<Mutex<bool>>,
    /// Sessions the server reported as detached; calls routed to them get the
    /// error Chrome returns for an unknown session.
    detached: Arc<Mutex<Vec<String>>>,
    /// Hands out "S1", "S2", … per attach, like real Chrome.
    next_session: Arc<AtomicUsize>,
    /// When set, the server trickles this many session events to the caller of
    /// any non-`Target.*` method, 1 ms apart, the way a busy tab does.
    burst: Arc<Mutex<Option<usize>>>,
    /// `params` of every `Target.detachFromTarget` the browser received.
    detaches: Arc<Mutex<Vec<Value>>>,
    /// When set, this method is never answered while the socket stays open.
    silent_on: Arc<Mutex<Option<String>>>,
    attach_delay: Arc<Mutex<Duration>>,
    /// The page the tab shows by now, else the first target's.
    shown_url: Arc<Mutex<Option<String>>>,
}

impl Mock {
    fn methods(&self) -> Vec<(Option<String>, String)> {
        self.calls.lock().unwrap().clone()
    }

    fn detaches(&self) -> Vec<Value> {
        self.detaches.lock().unwrap().clone()
    }
}

fn page(url: &str, target_id: &str) -> Value {
    json!({"type": "page", "url": url, "targetId": target_id})
}

/// Starts a mock approval-mode browser. Unlike the `--endpoint` mock there is no
/// HTTP server at all: discovery happens over the one WebSocket.
async fn start_mock(targets: Vec<Value>) -> (Mock, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mock = Mock {
        calls: Arc::new(Mutex::new(Vec::new())),
        targets: Arc::new(Mutex::new(targets)),
        connections: Arc::new(AtomicUsize::new(0)),
        handshakes: Arc::new(AtomicUsize::new(0)),
        closed: Arc::new(AtomicUsize::new(0)),
        close_after: Arc::new(Mutex::new(None)),
        drop_on: Arc::new(Mutex::new(None)),
        attach_error: Arc::new(Mutex::new(false)),
        auto_detach: Arc::new(Mutex::new(false)),
        detached: Arc::new(Mutex::new(Vec::new())),
        next_session: Arc::new(AtomicUsize::new(0)),
        burst: Arc::new(Mutex::new(None)),
        detaches: Arc::new(Mutex::new(Vec::new())),
        silent_on: Arc::default(),
        attach_delay: Arc::default(),
        shown_url: Arc::default(),
    };
    let accepted = mock.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            accepted.connections.fetch_add(1, Ordering::SeqCst);
            let connection = accepted.clone();
            let closer = accepted.clone();
            let handshake_counter = accepted.handshakes.clone();
            tokio::spawn(async move {
                let Ok(ws) = accept_async(stream).await else {
                    return;
                };
                handshake_counter.fetch_add(1, Ordering::SeqCst);
                serve(ws, connection).await;
                closer.closed.fetch_add(1, Ordering::SeqCst);
            });
        }
    });
    (mock, port)
}

async fn serve<S>(mut ws: S, mock: Mock)
where
    S: Stream<Item = std::result::Result<Message, tokio_tungstenite::tungstenite::Error>>
        + futures_util::Sink<Message>
        + Unpin,
{
    while let Some(Ok(message)) = ws.next().await {
        let Message::Text(text) = message else {
            continue;
        };
        let Ok(frame) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let id = frame.get("id").and_then(Value::as_u64).unwrap_or(0);
        let method = frame
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let session = frame
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        // A call to a session Chrome already detached gets the error Chrome
        // returns for an unknown session, not a successful echo.
        let session_gone = session.as_deref().is_some_and(|session| {
            mock.detached
                .lock()
                .unwrap()
                .iter()
                .any(|known| known == session)
        });
        let session_for_burst = session.clone();
        mock.calls.lock().unwrap().push((session, method.clone()));
        if method == "Target.detachFromTarget" {
            mock.detaches
                .lock()
                .unwrap()
                .push(frame.get("params").cloned().unwrap_or(Value::Null));
        }
        if session_gone {
            let _ = ws
                .send(Message::text(
                    json!({"id": id, "error": {"code": -32000,
                        "message": "Session with given id not found."}})
                    .to_string(),
                ))
                .await;
            continue;
        }
        if mock.silent_on.lock().unwrap().as_deref() == Some(method.as_str()) {
            continue;
        }
        if method == "Target.attachToTarget" {
            let delay = *mock.attach_delay.lock().unwrap();
            tokio::time::sleep(delay).await;
        }
        let asks_for_url =
            frame.pointer("/params/expression").and_then(Value::as_str) == Some("location.href");
        let response = match method.as_str() {
            "Runtime.evaluate" if asks_for_url => {
                let shown = mock.shown_url.lock().unwrap().clone().map(Value::String);
                let url = shown.unwrap_or_else(|| mock.targets.lock().unwrap()[0]["url"].clone());
                json!({"id": id, "result": {"result": {"type": "string", "value": url}}})
            }
            "Target.getTargets" => json!({
                "id": id,
                "result": {"targetInfos": mock.targets.lock().unwrap().clone()},
            }),
            "Target.attachToTarget" if *mock.attach_error.lock().unwrap() => json!({
                "id": id,
                "error": {"code": -32000, "message": "attach rejected by test"},
            }),
            "Target.attachToTarget" => {
                let session_id =
                    format!("S{}", mock.next_session.fetch_add(1, Ordering::SeqCst) + 1);
                json!({"id": id, "result": {"sessionId": session_id}})
            }
            _ => json!({"id": id, "result": {"echo": method}}),
        };
        if mock.drop_on.lock().unwrap().as_deref() == Some(method.as_str()) {
            // Kill the connection without answering: an in-flight call must surface
            // an error when the link dies, not hang.
            break;
        }
        if ws.send(Message::text(response.to_string())).await.is_err() {
            break;
        }
        if method == "Target.attachToTarget" {
            // One event for the tab's session and one browser-level event that has
            // no sessionId and must not reach the tab.
            let session_id = response
                .pointer("/result/sessionId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let _ = ws
                .send(Message::text(
                    json!({"method": "Page.loadEventFired", "sessionId": session_id,
                        "params": {"timestamp": 1.0}})
                    .to_string(),
                ))
                .await;
            let _ = ws
                .send(Message::text(
                    json!({"method": "Browser.targetCrashed", "params": {}}).to_string(),
                ))
                .await;
            if *mock.auto_detach.lock().unwrap() {
                // Chrome ends a flattened session with a browser-level
                // `Target.detachedFromTarget` naming the session when the target
                // closes or crashes.
                mock.detached.lock().unwrap().push(session_id.clone());
                let _ = ws
                    .send(Message::text(
                        json!({"method": "Target.detachedFromTarget",
                            "params": {"sessionId": session_id}})
                        .to_string(),
                    ))
                    .await;
            }
        }
        if !method.starts_with("Target.") {
            // Bound before the loop: a guard held across the `send` awaits below
            // would make the connection task !Send.
            let burst = *mock.burst.lock().unwrap();
            if let Some(count) = burst {
                let session_id = session_for_burst.unwrap_or_default();
                for index in 0..count {
                    let _ = ws
                        .send(Message::text(
                            json!({"method": "Test.burstEvent", "sessionId": session_id,
                                "params": {"index": index}})
                            .to_string(),
                        ))
                        .await;
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }
        }
        let close = mock.close_after.lock().unwrap().as_deref() == Some(method.as_str());
        if close {
            break;
        }
    }
}

/// Accepts connections and never completes the WebSocket handshake: the consent
/// dialog that is never clicked. Returns the port and a counter of the connections
/// the listener accepted.
async fn start_silent_listener() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = accepted.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            counter.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buffer = [0u8; 4096];
                while stream.read(&mut buffer).await.is_ok_and(|read| read > 0) {}
                std::future::pending::<()>().await;
            });
        }
    });
    (port, accepted)
}

/// Answers the WebSocket upgrade with 403: the consent dialog was denied.
/// Returns the port and a counter of handshakes the listener served.
async fn start_denying_listener() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handshakes = Arc::new(AtomicUsize::new(0));
    let counter = handshakes.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            counter.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    )
                    .await;
                let _ = stream.shutdown().await;
            });
        }
    });
    (port, handshakes)
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rusty-teams-approval-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_port_file(dir: &Path, port: u16) {
    std::fs::write(
        dir.join("DevToolsActivePort"),
        format!("{port}\n/devtools/browser/test-uuid\n"),
    )
    .unwrap();
}

fn no_browser_reason(error: Error) -> String {
    match error {
        Error::NoBrowser { reason, .. } => reason,
        other => panic!("expected NoBrowser, got {other:?}"),
    }
}

#[tokio::test]
async fn a_missing_port_file_points_at_the_inspect_page() {
    let dir = temp_dir("missing");
    let transport = ApprovalTransport::new(Some(dir.clone()));
    let error = transport.check().await.unwrap_err();
    let reason = no_browser_reason(error);
    assert!(
        reason.contains("chrome://inspect/#remote-debugging"),
        "reason: {reason}"
    );
    let error = match transport.open(App::Teams, false).await {
        Ok(_) => panic!("expected NoBrowser without a port file"),
        Err(error) => error,
    };
    assert!(no_browser_reason(error).contains("chrome://inspect"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_stale_port_file_is_reported_as_such() {
    let dir = temp_dir("stale");
    // Port 1 on loopback refuses connections immediately; nothing is listening.
    write_port_file(&dir, 1);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    let error = transport.check().await.unwrap_err();
    assert!(
        no_browser_reason(error).contains("stale DevToolsActivePort"),
        "check should report a stale port file"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn open_attaches_and_routes_calls_with_the_session_id() {
    let dir = temp_dir("attach");
    let (mock, port) = start_mock(vec![
        page("about:blank", "T0"),
        page("https://teams.cloud.microsoft/v2/", "T1"),
    ])
    .await;
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    transport.check().await.unwrap();

    let (control, _events) = transport
        .open(App::Teams, false)
        .await
        .unwrap()
        .expect("the mock has an app tab");
    let result = control
        .call("Runtime.evaluate", json!({"expression": "1+1"}))
        .await
        .unwrap();
    assert_eq!(
        result.get("echo").and_then(Value::as_str),
        Some("Runtime.evaluate")
    );

    assert_eq!(
        mock.methods(),
        vec![
            (None, "Target.getTargets".to_owned()),
            (None, "Target.attachToTarget".to_owned()),
            (Some("S1".to_owned()), "Runtime.evaluate".to_owned()),
        ]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn open_returns_none_without_an_app_tab() {
    let dir = temp_dir("no-tab");
    let (mock, port) = start_mock(vec![
        page("about:blank", "T0"),
        json!({"type": "service_worker", "url": "https://example.com/sw.js", "targetId": "T2"}),
    ])
    .await;
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    let opened = transport.open(App::Teams, false).await.unwrap();
    assert!(opened.is_none());
    assert_eq!(
        mock.methods(),
        vec![(None, "Target.getTargets".to_owned())],
        "no attach without an app tab"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn events_route_only_to_their_own_session() {
    let dir = temp_dir("events");
    let (_mock, port) = start_mock(vec![page("https://teams.cloud.microsoft/v2/", "T1")]).await;
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    // This test is about event routing; the session (and its events) live until
    // the TabEvents receiver drops, so the control only keeps the tab's command
    // end engaged. See events_survive_dropping_the_control for the contract.
    let (control, events) = transport
        .open(App::Teams, true)
        .await
        .unwrap()
        .expect("the mock has an app tab");
    let mut events = events.expect("opened with events");
    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("the session event arrives")
        .expect("the channel stays open");
    assert_eq!(event.method, "Page.loadEventFired");
    // The browser-level frame carries no sessionId and must not be delivered.
    let nothing = tokio::time::timeout(Duration::from_millis(300), events.recv()).await;
    assert!(
        nothing.is_err(),
        "browser-level events must not reach the tab"
    );
    drop(control);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn events_survive_dropping_the_control() {
    let dir = temp_dir("events-survive");
    let (mock, port) = start_mock(vec![page("https://teams.cloud.microsoft/v2/", "T1")]).await;
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    let (control, events) = transport
        .open(App::Teams, true)
        .await
        .unwrap()
        .expect("the mock has an app tab");
    let mut events = events.expect("opened with events");
    let _event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("the session event arrives")
        .expect("the channel stays open");
    drop(control);
    // The pump contract in events.rs: the connection lives while event subscribers
    // do. Dropping the last TabControl must not end the TabEvents stream or detach
    // the Chrome-side session, or subscribers that keep only the events would go
    // silent under --chrome-approval while the other transports keep them fed.
    let nothing = tokio::time::timeout(Duration::from_millis(300), events.recv()).await;
    assert!(
        nothing.is_err(),
        "dropping the TabControl ended the TabEvents stream"
    );
    assert!(
        mock.detaches().is_empty(),
        "dropping the TabControl detached the session: {:?}",
        mock.detaches()
    );
    drop(events);
    // Once the last subscriber is gone the transport releases the session itself.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while mock.detaches().is_empty() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !mock.detaches().is_empty(),
        "dropping TabEvents never detached: {:?}",
        mock.methods()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Pins the detach contract under event flow: the subscriber drops while the
/// mock is still streaming events into the session, and the detach must reach
/// the browser anyway. The watcher's `select!` is `biased` because a failed
/// send ends the session at the same moment the receiver drops, leaving both
/// branches ready; without the bias the pick is scheduler-dependent and can
/// lose the detach, leaving Chrome attached for the life of the connection.
/// Measured: on this 2-worker harness the losing interleaving does not
/// reproduce (0/30 runs fail without the bias), because the receiver drop
/// always wakes the watcher before the next event is processed. The race needs
/// the watcher descheduled mid-flight, which only the app's busier runtime
/// produces. So this test guards the contract, not the interleaving.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_detach_is_sent_when_events_keep_arriving_after_the_subscriber_drops() {
    let dir = temp_dir("burst-detach");
    let (mock, port) = start_mock(vec![page("https://teams.cloud.microsoft/v2/", "T1")]).await;
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    let (control, events) = transport
        .open(App::Teams, true)
        .await
        .unwrap()
        .expect("the mock has an app tab");
    let mut events = events.expect("opened with events");
    let _event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("the session event arrives")
        .expect("the channel stays open");
    *mock.burst.lock().unwrap() = Some(64);
    // Start the burst, let events flow for a moment, then drop the subscriber
    // mid-stream: the remaining events arrive at a dead receiver.
    let call = control.call("Test.burst", json!({}));
    tokio::pin!(call);
    // Poll the call until its reply arrives, capped at 20 ms; the mock streams
    // the burst after replying, so the subscriber drops right as the burst
    // begins and the remaining events reach a dead receiver. The call future
    // must not be awaited again (an `async fn` future cannot resume after
    // completion); the wait loop below carries the remaining time.
    let _ = tokio::time::timeout(Duration::from_millis(20), &mut call).await;
    drop(events);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while mock.detaches().is_empty() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !mock.detaches().is_empty(),
        "the detach was lost while events were still arriving: {:?}",
        mock.methods()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_event_stream_ends_when_the_link_dies() {
    let dir = temp_dir("link-death-stream");
    let (mock, port) = start_mock(vec![page("https://teams.cloud.microsoft/v2/", "T1")]).await;
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    let (control, events) = transport
        .open(App::Teams, true)
        .await
        .unwrap()
        .expect("the mock has an app tab");
    let mut events = events.expect("opened with events");
    let _event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("the session event arrives")
        .expect("the channel stays open");
    *mock.drop_on.lock().unwrap() = Some("Test.drop".to_owned());
    // The call itself errors out when the socket dies; what matters is the stream.
    let _ = control.call("Test.drop", json!({})).await;
    // The realtime runner notices a dead tab only through `recv() == None`. The
    // transport must not hold the last event-sink copy once the session is gone,
    // or live messages stop silently until the app restarts.
    let closed = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("the event stream never ended after the link died");
    assert!(
        closed.is_none(),
        "the event stream stayed open after the link died"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_session_chrome_ends_itself_closes_the_event_stream() {
    let dir = temp_dir("chrome-detach");
    let (mock, port) = start_mock(vec![page("https://teams.cloud.microsoft/v2/", "T1")]).await;
    write_port_file(&dir, port);
    *mock.auto_detach.lock().unwrap() = true;
    let transport = ApprovalTransport::new(Some(dir.clone()));
    let (control, events) = transport
        .open(App::Teams, true)
        .await
        .unwrap()
        .expect("the mock has an app tab");
    let mut events = events.expect("opened with events");
    let _event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("the session event arrives")
        .expect("the channel stays open");
    // Chrome ends a flattened session with a browser-level
    // `Target.detachedFromTarget` when the tab closes or crashes. The stream
    // must end after that frame so the caller reattaches, and later calls
    // must surface the session-gone error instead of hanging.
    let closed = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("the event stream never ended after Chrome detached the session");
    assert!(
        closed.is_none(),
        "the event stream stayed open after Target.detachedFromTarget"
    );
    match control
        .call("Runtime.evaluate", json!({"expression": "1"}))
        .await
    {
        Err(Error::Cdp(reason)) => assert!(reason.contains("not found"), "reason: {reason}"),
        other => panic!("expected the session-gone error, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn check_never_completes_a_websocket_handshake() {
    let dir = temp_dir("check-no-handshake");
    let (mock, port) = start_mock(vec![page("https://teams.cloud.microsoft/v2/", "T1")]).await;
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    transport.check().await.unwrap();
    // check() is a port-file read plus a plain TCP probe. It must not start a
    // WebSocket handshake, which would block on Chrome's consent dialog.
    assert_eq!(
        mock.handshakes.load(Ordering::SeqCst),
        0,
        "check() started a WebSocket handshake"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_consent_timeout_names_the_dialog_to_click() {
    let dir = temp_dir("timeout");
    let (port, _accepted) = start_silent_listener().await;
    write_port_file(&dir, port);
    let transport =
        ApprovalTransport::new(Some(dir.clone())).with_consent_timeout(Duration::from_millis(500));
    let error = match transport.open(App::Teams, false).await {
        Ok(_) => panic!("expected the consent timeout"),
        Err(error) => error,
    };
    let reason = no_browser_reason(error);
    assert!(
        reason.contains("did not get approval") && reason.contains("Allow"),
        "reason: {reason}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_denied_consent_is_reported_as_denied() {
    let dir = temp_dir("denied");
    let (port, handshakes) = start_denying_listener().await;
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    let error = match transport.open(App::Teams, false).await {
        Ok(_) => panic!("expected the denial to surface"),
        Err(error) => error,
    };
    let reason = no_browser_reason(error);
    assert!(reason.contains("consent denied"), "reason: {reason}");
    assert_eq!(handshakes.load(Ordering::SeqCst), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_denial_suppresses_re_prompts_for_the_backoff_window() {
    let dir = temp_dir("backoff");
    let (port, handshakes) = start_denying_listener().await;
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    let first = match transport.open(App::Teams, false).await {
        Ok(_) => panic!("the first attempt must reach Chrome and be denied"),
        Err(error) => error,
    };
    let reason = no_browser_reason(first);
    assert!(reason.contains("consent denied"), "reason: {reason}");
    // The supervisor retries every ~8 s; without the backoff that would re-pop
    // Chrome's consent dialog on every retry. Inside the window the transport
    // must fail fast without touching Chrome at all.
    for _ in 0..3 {
        let error = match transport.open(App::Teams, false).await {
            Ok(_) => panic!("the backoff window must keep failing"),
            Err(error) => error,
        };
        let reason = no_browser_reason(error);
        assert!(reason.contains("recently"), "reason: {reason}");
    }
    assert_eq!(
        handshakes.load(Ordering::SeqCst),
        1,
        "the backoff window re-prompted Chrome's dialog"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn concurrent_opens_after_a_denial_prompt_once() {
    let dir = temp_dir("concurrent-denial");
    let (port, handshakes) = start_denying_listener().await;
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    // Both callers can pass the fast-path check before either records the denial;
    // only the one holding the link lock may reach Chrome, so the dialog appears
    // once, not once per caller.
    let (first, second) = tokio::join!(
        transport.open(App::Teams, false),
        transport.open(App::Teams, false),
    );
    for outcome in [first, second] {
        let error = match outcome {
            Ok(_) => panic!("the denial must surface"),
            Err(error) => error,
        };
        let reason = no_browser_reason(error);
        assert!(
            reason.contains("consent denied") || reason.contains("recently"),
            "reason: {reason}"
        );
    }
    assert_eq!(
        handshakes.load(Ordering::SeqCst),
        1,
        "the denial raced Chrome into a second dialog"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn an_ignored_prompt_starts_the_backoff_too() {
    let dir = temp_dir("timeout-backoff");
    let (port, accepted) = start_silent_listener().await;
    write_port_file(&dir, port);
    let transport =
        ApprovalTransport::new(Some(dir.clone())).with_consent_timeout(Duration::from_millis(500));
    let first_reason = match transport.open(App::Teams, false).await {
        Ok(_) => panic!("expected the consent timeout"),
        Err(error) => no_browser_reason(error),
    };
    assert!(
        first_reason.contains("did not get approval"),
        "reason: {first_reason}"
    );
    // A dialog nobody clicked must not be re-popped by the supervisor's next retry.
    let second_reason = match transport.open(App::Teams, false).await {
        Ok(_) => panic!("the backoff window must keep failing"),
        Err(error) => no_browser_reason(error),
    };
    assert!(
        second_reason.contains("recently"),
        "reason: {second_reason}"
    );
    assert_eq!(
        accepted.load(Ordering::SeqCst),
        1,
        "the backoff window re-prompted Chrome"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_link_reconnects_after_it_dies() {
    let dir = temp_dir("reconnect");
    let (mock, port) = start_mock(vec![page("https://teams.cloud.microsoft/v2/", "T1")]).await;
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    let (control, _events) = transport
        .open(App::Teams, false)
        .await
        .unwrap()
        .expect("the mock has an app tab");
    *mock.close_after.lock().unwrap() = Some("Test.sentinel".to_owned());
    control.call("Test.sentinel", json!({})).await.unwrap();
    // Wait until the server side sees the connection end, then reopen: the first
    // attempt may still hit the dying link, so retry until the reconnect lands.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while mock.closed.load(Ordering::SeqCst) == 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        mock.closed.load(Ordering::SeqCst) > 0,
        "server never saw the close"
    );
    let mut reopened = None;
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(tab)) = transport.open(App::Teams, false).await {
            reopened = Some(tab);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(reopened.is_some(), "the transport did not reconnect");
    let (control, _events) = reopened.unwrap();
    control
        .call("Runtime.evaluate", json!({"expression": "1"}))
        .await
        .unwrap();
    assert!(
        mock.connections.load(Ordering::SeqCst) >= 2,
        "a second browser connection was never made"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn dropping_the_control_detaches_the_session() {
    let dir = temp_dir("detach");
    let (mock, port) = start_mock(vec![page("https://teams.cloud.microsoft/v2/", "T1")]).await;
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    let (control, _events) = transport
        .open(App::Teams, false)
        .await
        .unwrap()
        .expect("the mock has an app tab");
    drop(control);
    // The shared browser socket outlives the tab, so the transport must release the
    // Chrome-side session itself once the last TabControl is gone.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let detached = loop {
        if !mock.detaches().is_empty() {
            break true;
        }
        if tokio::time::Instant::now() >= deadline {
            break false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(
        detached,
        "dropping the TabControl never detached: {:?}",
        mock.methods()
    );
    // The real CDP method is Target.detachFromTarget, sent as a browser-level
    // frame (no frame-level sessionId) that names the session in its params.
    assert_eq!(
        mock.detaches()[0].get("sessionId"),
        Some(&json!("S1")),
        "detach params: {:?}",
        mock.detaches()
    );
    assert!(
        mock.methods()
            .iter()
            .any(|(session, method)| session.is_none() && method == "Target.detachFromTarget"),
        "detach must be a browser-level frame: {:?}",
        mock.methods()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn an_in_flight_call_fails_when_the_link_dies() {
    let dir = temp_dir("mid-call-death");
    let (mock, port) = start_mock(vec![page("https://teams.cloud.microsoft/v2/", "T1")]).await;
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    let (control, _events) = transport
        .open(App::Teams, false)
        .await
        .unwrap()
        .expect("the mock has an app tab");
    *mock.drop_on.lock().unwrap() = Some("Test.drop".to_owned());
    let caller = tokio::spawn(async move { control.call("Test.drop", json!({})).await });
    // Wait until the browser saw the command; the mock then kills the connection
    // without answering, so the caller must get an error instead of hanging.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !mock
        .methods()
        .iter()
        .any(|(_, method)| method == "Test.drop")
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let outcome = tokio::time::timeout(Duration::from_secs(5), caller)
        .await
        .expect("the call hung after the socket died");
    match outcome.unwrap().unwrap_err() {
        Error::Cdp(reason) => assert!(reason.contains("websocket closed"), "reason: {reason}"),
        other => panic!("expected a Cdp error, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn an_attach_error_surfaces_to_the_caller() {
    let dir = temp_dir("attach-error");
    let (mock, port) = start_mock(vec![page("https://teams.cloud.microsoft/v2/", "T1")]).await;
    write_port_file(&dir, port);
    *mock.attach_error.lock().unwrap() = true;
    let transport = ApprovalTransport::new(Some(dir.clone()));
    let error = match transport.open(App::Teams, false).await {
        Ok(_) => panic!("expected the attach error to surface"),
        Err(error) => error,
    };
    match error {
        Error::Cdp(reason) => assert!(reason.contains("attach rejected"), "reason: {reason}"),
        other => panic!("expected a Cdp error, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn concurrent_opens_share_one_browser_connection() {
    let dir = temp_dir("concurrent");
    let (mock, port) = start_mock(vec![page("https://teams.cloud.microsoft/v2/", "T1")]).await;
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    // The headline claim: racing opens reuse one connection and see one consent
    // dialog, not one per caller.
    let (first, second) = tokio::join!(
        transport.open(App::Teams, false),
        transport.open(App::Teams, false),
    );
    let (first, second) = (
        first.unwrap().expect("the mock has an app tab"),
        second.unwrap().expect("the mock has an app tab"),
    );
    assert_eq!(
        mock.connections.load(Ordering::SeqCst),
        1,
        "two concurrent opens made more than one browser connection"
    );
    first
        .0
        .call("Runtime.evaluate", json!({"expression": "1"}))
        .await
        .unwrap();
    second
        .0
        .call("Runtime.evaluate", json!({"expression": "2"}))
        .await
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn wake_reloads_an_open_tab_and_navigates_a_parked_one() {
    let dir = temp_dir("wake");
    let (mock, port) = start_mock(vec![
        page("https://teams.cloud.microsoft/v2/", "T1"),
        page("https://teams.cloud.microsoft/robots.txt", "T2"),
    ])
    .await;
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    transport.wake(App::Teams).await.unwrap();
    assert!(
        mock.methods()
            .iter()
            .any(|(_, method)| method == "Page.reload"),
        "an open app tab is reloaded: {:?}",
        mock.methods()
    );
    let _ = std::fs::remove_dir_all(&dir);

    // A parked tab is navigated back to the app instead of reloaded.
    let dir = temp_dir("wake-parked");
    let (mock, port) =
        start_mock(vec![page("https://teams.cloud.microsoft/robots.txt", "T2")]).await;
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    transport.wake(App::Teams).await.unwrap();
    assert!(
        mock.methods()
            .iter()
            .any(|(_, method)| method == "Page.navigate"),
        "a parked tab is navigated: {:?}",
        mock.methods()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn wake_leaves_a_tab_alone_that_shows_another_page_by_now() {
    let dir = temp_dir("wake-foreign");
    let (mock, port) = start_mock(vec![page("https://teams.cloud.microsoft/v2/", "T1")]).await;
    *mock.shown_url.lock().unwrap() = Some("https://example.com/".into());
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    transport.wake(App::Teams).await.unwrap();
    let methods = mock.methods();
    assert!(
        !methods
            .iter()
            .any(|(_, method)| method == "Page.reload" || method == "Page.navigate"),
        "{methods:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_chrome_that_stops_answering_is_connected_again() {
    for silent in ["Target.getTargets", "Target.attachToTarget"] {
        let dir = temp_dir("silent");
        let (mock, port) = start_mock(vec![page("https://teams.cloud.microsoft/v2/", "T1")]).await;
        *mock.silent_on.lock().unwrap() = Some(silent.into());
        write_port_file(&dir, port);
        let transport = ApprovalTransport::new(Some(dir.clone()))
            .with_reply_timeout(Duration::from_millis(100));
        let opened = tokio::time::timeout(Duration::from_secs(5), transport.open(App::Teams, true));
        assert!(opened.await.expect("does not hang").is_err(), "{silent}");
        *mock.silent_on.lock().unwrap() = None;
        assert!(transport.open(App::Teams, true).await.unwrap().is_some());
        assert_eq!(mock.handshakes.load(Ordering::SeqCst), 2, "{silent}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[tokio::test]
async fn a_caller_that_gives_up_leaves_the_consent_question_open() {
    let dir = temp_dir("give-up");
    let (port, accepted) = start_silent_listener().await;
    write_port_file(&dir, port);
    let transport =
        ApprovalTransport::new(Some(dir.clone())).with_consent_timeout(Duration::from_millis(400));
    for _ in 0..3 {
        let opened =
            tokio::time::timeout(Duration::from_millis(50), transport.open(App::Teams, false));
        assert!(opened.await.is_err(), "the question is still open");
    }
    tokio::time::sleep(Duration::from_millis(600)).await;
    let Err(error) = transport.open(App::Teams, false).await else {
        panic!("nobody allowed the connection");
    };
    assert!(no_browser_reason(error).contains("refused or ignored recently"));
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_session_whose_caller_gave_up_is_detached() {
    let dir = temp_dir("abandoned");
    let (mock, port) = start_mock(vec![page("https://teams.cloud.microsoft/v2/", "T1")]).await;
    *mock.attach_delay.lock().unwrap() = Duration::from_millis(200);
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    let opened =
        tokio::time::timeout(Duration::from_millis(100), transport.open(App::Teams, true)).await;
    assert!(opened.is_err());
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(mock.detaches(), [json!({"sessionId": "S1"})]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn diagnose_looks_for_the_apps_of_the_session() {
    let dir = temp_dir("diagnose-personal");
    let (_mock, port) = start_mock(vec![page("https://teams.live.com/v2/", "T1")]).await;
    write_port_file(&dir, port);
    let transport = ApprovalTransport::new(Some(dir.clone()));
    let personal = transport.diagnose(&App::PERSONAL).await.unwrap();
    assert!(personal.app_tab_open);
    assert!(!transport.diagnose(&App::ALL).await.unwrap().app_tab_open);
    let _ = std::fs::remove_dir_all(&dir);
}
