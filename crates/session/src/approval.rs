//! Experimental transport for Chrome 144+ approval-mode remote debugging.
//!
//! Since Chrome 136 `--remote-debugging-port` is ignored on the default user data
//! directory; the replacement is the approval-mode DevTools server started from
//! `chrome://inspect/#remote-debugging`. It has no HTTP discovery (`/json/*` returns
//! 404) and every browser-socket connection needs a human click in Chrome's consent
//! dialog. This transport reads the port from `<user data dir>\DevToolsActivePort`,
//! holds ONE browser-socket connection for the process lifetime, and multiplexes all
//! tab traffic over it with `Target.attachToTarget` + `sessionId` routing, so the
//! user approves once. It never sends `Browser.close` and never exports auth material.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, Stream, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, Notify, mpsc, oneshot};
use tokio_tungstenite::{connect_async, tungstenite::Message};

use crate::app::{App, Target, has_login_tab};
use crate::error::{Error, Result};
use crate::events::{TabChannel, TabCommand, TabControl, TabEvent, TabEvents, answer_of};
use crate::transport::{BoxFuture, Diagnosis, ExpectedUser, OpenedTab, Transport};

const CONSENT_TIMEOUT: Duration = Duration::from_secs(120);
const CHECK_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// Chrome answers these at once. Without an answer the socket is of no use any more.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
const PAGE_TIMEOUT: Duration = Duration::from_secs(60);
const PORT_FILE_NAME: &str = "DevToolsActivePort";
/// Error `endpoint` label: the full port-file path would embed the OS username,
/// and the label is all a caller can act on anyway.
const ENDPOINT_LABEL: &str = "Chrome approval-mode DevTools";
/// After a denied or ignored consent do not re-prompt: the session supervisor retries
/// on `NoBrowser` every few seconds, and each attempt would pop Chrome's dialog again.
const DENIAL_BACKOFF: Duration = Duration::from_secs(30);

/// Attaches to an already running Chrome whose approval-mode DevTools server is on.
pub struct ApprovalTransport {
    connector: Arc<Connector>,
    reply_timeout: Duration,
    user: Option<ExpectedUser>,
}

/// Owns the connection to Chrome and the one question for consent, apart from the callers: one
/// that gives up waiting does not take the open question with it.
struct Connector {
    user_data_dir: Option<PathBuf>,
    consent_timeout: Duration,
    link: Mutex<Option<BrowserLink>>,
    /// Never held across an await, so a plain mutex is enough.
    denied_at: std::sync::Mutex<Option<std::time::Instant>>,
}

/// Handle to the one shared browser-socket connection. `dead` lets every holder
/// notice a dropped socket without a wakeup channel; reconnect = call `ensure_link`
/// again, the session supervisor already retries on error.
#[derive(Clone)]
struct BrowserLink {
    dead: Arc<AtomicBool>,
    retired: Arc<Notify>,
    sender: mpsc::UnboundedSender<LinkCommand>,
}

impl BrowserLink {
    /// Waits for Chrome's answer. When none comes the link ends for everybody, so the next call
    /// connects again instead of waiting on the same silent socket.
    async fn answer<T>(
        &self,
        answer: oneshot::Receiver<Result<T>>,
        timeout: Duration,
    ) -> Result<T> {
        match tokio::time::timeout(timeout, answer).await {
            Ok(answer) => answer.map_err(|_| Error::Cdp("browser link closed".into()))?,
            Err(_) => {
                self.dead.store(true, Ordering::Release);
                self.retired.notify_one();
                Err(Error::Cdp("Chrome stopped answering".into()))
            }
        }
    }
}

/// A flattened session nobody has taken over yet. Dropped before that, it detaches: Chrome would
/// keep the session for the life of the connection.
struct AttachedSession {
    session_id: Option<String>,
    sender: mpsc::WeakUnboundedSender<LinkCommand>,
}

impl AttachedSession {
    fn take(mut self) -> String {
        self.session_id.take().unwrap_or_default()
    }
}

impl Drop for AttachedSession {
    fn drop(&mut self) {
        if let Some(session_id) = self.session_id.take()
            && let Some(sender) = self.sender.upgrade()
        {
            let _ = sender.send(LinkCommand::Detach { session_id });
        }
    }
}

enum LinkCommand {
    /// Browser-level call without a tab session, e.g. `Target.getTargets`.
    Browser {
        method: String,
        params: Value,
        reply: oneshot::Sender<Result<Value>>,
    },
    Attach {
        target_id: String,
        session_sink: Option<mpsc::UnboundedSender<TabEvent>>,
        /// Dropped by the link when the session entry goes away; the tab's
        /// watcher waits on the matching receiver so it lets go of its own
        /// sink copy and the event stream ends.
        ended: oneshot::Sender<()>,
        reply: oneshot::Sender<Result<AttachedSession>>,
    },
    /// A tab command from a `TabControl`, routed with the tab's `sessionId`.
    Call {
        command: TabCommand,
        session_id: String,
    },
    /// Released when the tab's last `TabControl` drops, so Chrome does not keep
    /// the flattened session alive forever. Fire-and-forget: the reply is ignored.
    Detach { session_id: String },
}

enum Pending {
    Browser(oneshot::Sender<Result<Value>>),
    Attach {
        reply: oneshot::Sender<Result<AttachedSession>>,
        sink: Option<mpsc::UnboundedSender<TabEvent>>,
        ended: oneshot::Sender<()>,
    },
    Call {
        command: TabCommand,
        session_id: String,
    },
}

/// A live flattened session with events: the tab's sink plus the handle that
/// tells the tab's watcher the session is over, however it ends.
struct Session {
    sink: mpsc::UnboundedSender<TabEvent>,
    /// Never read, only dropped: dropping it with the entry wakes the tab's
    /// watcher so it lets go of its own sink copy and the event stream ends.
    #[allow(
        dead_code,
        reason = "read only through its Drop, which ends the stream"
    )]
    ended: oneshot::Sender<()>,
}

impl ApprovalTransport {
    pub fn new(user_data_dir: Option<PathBuf>) -> Self {
        ApprovalTransport {
            connector: Arc::new(Connector {
                user_data_dir,
                consent_timeout: CONSENT_TIMEOUT,
                link: Mutex::new(None),
                denied_at: std::sync::Mutex::new(None),
            }),
            reply_timeout: REPLY_TIMEOUT,
            user: None,
        }
    }

    pub fn for_user(mut self, user: ExpectedUser) -> Self {
        self.user = Some(user);
        self
    }

    /// Shortens the wait for the human click in Chrome's consent dialog. Tests use
    /// this; the default is long enough for a user to notice and approve.
    pub fn with_consent_timeout(mut self, timeout: Duration) -> Self {
        if let Some(connector) = Arc::get_mut(&mut self.connector) {
            connector.consent_timeout = timeout;
        }
        self
    }

    pub fn with_reply_timeout(mut self, timeout: Duration) -> Self {
        self.reply_timeout = timeout;
        self
    }

    async fn ensure_link(&self) -> Result<BrowserLink> {
        let connector = self.connector.clone();
        tokio::spawn(async move { connector.ensure_link().await })
            .await
            .map_err(|error| Error::Cdp(format!("browser link task failed: {error}")))?
    }
}

impl Connector {
    fn user_data_dir(&self) -> Option<PathBuf> {
        self.user_data_dir.clone().or_else(default_user_data_dir)
    }

    fn port_file(&self) -> Option<PathBuf> {
        Some(self.user_data_dir()?.join(PORT_FILE_NAME))
    }

    /// `Some` while a denied or ignored consent is inside its backoff window, so the
    /// supervisor's retry loop fails fast instead of re-popping Chrome's dialog.
    fn recent_denial(&self) -> Option<Error> {
        let denied = self
            .denied_at
            .lock()
            .unwrap()
            .is_some_and(|at| at.elapsed() < DENIAL_BACKOFF);
        denied.then(|| Error::NoBrowser {
            endpoint: ENDPOINT_LABEL.into(),
            reason: "Chrome's debug-connection prompt was refused or ignored recently — allow \
                     it when Chrome asks, then try again"
                .into(),
        })
    }

    /// The shared browser connection, connecting (and waiting for the consent click)
    /// if needed. The lock is held across the handshake so racing callers reuse one
    /// connection and see one consent dialog, not several.
    async fn ensure_link(&self) -> Result<BrowserLink> {
        if let Some(error) = self.recent_denial() {
            return Err(error);
        }
        let mut guard = self.link.lock().await;
        if let Some(link) = guard
            .as_ref()
            .filter(|link| !link.dead.load(Ordering::Acquire))
        {
            return Ok(link.clone());
        }
        // Re-check under the lock: a racing caller may have been denied while this
        // one waited, and connecting again would pop Chrome's dialog a second time.
        if let Some(error) = self.recent_denial() {
            return Err(error);
        }
        let port_file = self.port_file().ok_or_else(no_user_data)?;
        let (port, path) = read_port_file(&port_file)?;
        let url = format!("ws://127.0.0.1:{port}{path}");
        let stream = match tokio::time::timeout(self.consent_timeout, connect_async(&url)).await {
            Err(_) => {
                // An ignored prompt counts like a denial: do not re-pop it right away.
                *self.denied_at.lock().unwrap() = Some(std::time::Instant::now());
                return Err(Error::NoBrowser {
                    endpoint: ENDPOINT_LABEL.into(),
                    reason: format!(
                        "Chrome did not get approval within {:?} — click Allow in Chrome's \
                         debug-connection dialog",
                        self.consent_timeout
                    ),
                });
            }
            Ok(Err(error)) => {
                if is_denial(&error) {
                    *self.denied_at.lock().unwrap() = Some(std::time::Instant::now());
                }
                return Err(handshake_error(error));
            }
            Ok(Ok((stream, _))) => {
                *self.denied_at.lock().unwrap() = None;
                stream
            }
        };
        let (sender, commands) = mpsc::unbounded_channel();
        let link = BrowserLink {
            dead: Arc::default(),
            retired: Arc::default(),
            sender,
        };
        let (dead, retired) = (link.dead.clone(), link.retired.clone());
        let detacher = link.sender.downgrade();
        tokio::spawn(async move {
            // Ending the task drops what still waits for an answer, which fails those calls.
            tokio::select! {
                _ = link_task(stream, commands, detacher, dead.clone()) => {}
                _ = retired.notified() => {}
            }
            dead.store(true, Ordering::Release);
        });
        *guard = Some(link.clone());
        Ok(link)
    }
}

impl ApprovalTransport {
    async fn targets(&self, link: &BrowserLink) -> Result<Vec<Target>> {
        let (reply, answer) = oneshot::channel();
        link.sender
            .send(LinkCommand::Browser {
                method: "Target.getTargets".into(),
                params: json!({}),
                reply,
            })
            .map_err(|_| Error::Cdp("browser link closed".into()))?;
        let result = link.answer(answer, self.reply_timeout).await?;
        let infos = result.get("targetInfos").cloned().unwrap_or(Value::Null);
        serde_json::from_value(infos)
            .map_err(|error| Error::Cdp(format!("cannot read target list: {error}")))
    }

    /// Attaches to `target` on the shared link and wires a `TabChannel` whose commands
    /// are forwarded with the tab's `sessionId`.
    async fn open_tab(
        &self,
        link: &BrowserLink,
        target: &Target,
        with_events: bool,
    ) -> Result<(TabControl, Option<TabEvents>)> {
        let channel = TabChannel::new(with_events);
        let sink = channel.event_sink;
        let target_id = target.target_id.clone().unwrap_or_default();
        let (ended, session_ended) = oneshot::channel();
        let (reply, answer) = oneshot::channel();
        link.sender
            .send(LinkCommand::Attach {
                target_id,
                session_sink: sink.clone(),
                ended,
                reply,
            })
            .map_err(|_| Error::Cdp("browser link closed".into()))?;
        let session_id = link.answer(answer, self.reply_timeout).await?.take();
        tokio::spawn(forward(
            link.sender.clone(),
            channel.commands,
            session_id.clone(),
            sink.is_some(),
        ));
        if let Some(sink) = sink {
            // Mirror `pump` in events.rs: the Chrome-side session lives while event
            // subscribers do, even after the last TabControl drops. Detaching here
            // would silently end the TabEvents stream that the other transports keep.
            let sender = link.sender.clone();
            tokio::spawn(async move {
                // Biased: a failed send ends the session the moment the receiver
                // drops, so both branches can be ready at once. The subscriber-gone
                // branch must win or the detach is lost and Chrome keeps the session
                // attached for the life of the connection. A redundant detach for a
                // session that already ended is harmless: Chrome answers it with an
                // id nobody waits for, which link_task skips.
                tokio::select! {
                    biased;
                    _ = sink.closed() => {
                        let _ = sender.send(LinkCommand::Detach { session_id });
                    }
                    // The session ended on the Chrome side: an explicit detach,
                    // Chrome ending it (tab closed or crashed), or the browser
                    // link dying. This task then holds the last sink copy, so it
                    // must let go: a stream that never closes hides the dead tab
                    // from callers like the realtime runner, which reattaches
                    // only when `recv()` returns `None`.
                    _ = session_ended => {}
                }
            });
        }
        Ok((channel.control, channel.events))
    }
}

impl Transport for ApprovalTransport {
    fn expected_user(&self) -> Option<String> {
        self.user.as_ref().and_then(|user| user())
    }

    /// Cheap and never hanging: port-file read plus a short TCP probe. No WebSocket
    /// handshake here — it would block on the consent dialog.
    fn check(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let port_file = self.connector.port_file().ok_or_else(no_user_data)?;
            let (port, _path) = read_port_file(&port_file)?;
            let probe =
                tokio::time::timeout(CHECK_PROBE_TIMEOUT, TcpStream::connect(("127.0.0.1", port)))
                    .await;
            match probe {
                Ok(Ok(_stream)) => Ok(()),
                _ => Err(Error::NoBrowser {
                    endpoint: ENDPOINT_LABEL.into(),
                    reason:
                        "stale DevToolsActivePort — restart Chrome after enabling remote debugging"
                            .into(),
                }),
            }
        })
    }

    fn open(&self, app: App, with_events: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
        Box::pin(async move {
            let link = self.ensure_link().await?;
            let targets = self.targets(&link).await?;
            let Some(target) = app_page(&targets, app) else {
                return Ok(None);
            };
            let (control, events) = self.open_tab(&link, target, with_events).await?;
            Ok(Some((control, events)))
        })
    }

    fn wake(&self, app: App) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let link = self.ensure_link().await?;
            let targets = self.targets(&link).await?;
            let Some(target) = app_page(&targets, app) else {
                return Ok(());
            };
            let (control, _) = self.open_tab(&link, target, false).await?;
            let work = async {
                // The person uses this Chrome too: the tab can show another page by now.
                let page = control
                    .call(
                        "Runtime.evaluate",
                        json!({"expression": "location.href", "returnByValue": true}),
                    )
                    .await?;
                let url = page
                    .pointer("/result/value")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !app.is_app_url(url) {
                    return Ok(());
                }
                let (method, params) = if app.is_park_url(url) {
                    ("Page.navigate", json!({"url": app.start_url_like(url)}))
                } else {
                    ("Page.reload", json!({"ignoreCache": false}))
                };
                control.call(method, params).await.map(drop)
            };
            // A slow page is no dead link, so only this call ends.
            tokio::time::timeout(PAGE_TIMEOUT, work)
                .await
                .map_err(|_| Error::Cdp("the Teams tab did not answer".into()))?
        })
    }

    fn diagnose(&self, apps: &'static [App]) -> BoxFuture<'_, Result<Diagnosis>> {
        Box::pin(async move {
            let link = self.ensure_link().await?;
            let targets = self.targets(&link).await?;
            Ok(Diagnosis {
                login_pending: has_login_tab(&targets),
                app_tab_open: apps.iter().any(|&app| app_page(&targets, app).is_some()),
            })
        })
    }
}

/// Approval mode has no `webSocketDebuggerUrl`, so `find_app_tab` cannot be reused:
/// a candidate is a page target on the app origin that carries a `targetId` to attach to.
fn app_page(targets: &[Target], app: App) -> Option<&Target> {
    targets.iter().find(|target| {
        target.kind == "page" && target.target_id.is_some() && app.is_app_url(&target.url)
    })
}

/// Line 1 is the port, line 2 the browser path (`/devtools/browser/<uuid>`).
/// The path is spliced into a `ws://127.0.0.1:{port}{path}` URL: a leading `@`
/// would parse as userinfo and redirect the connection to another host, so only
/// a plain path without `@` is accepted, and port 0 is never a real server.
fn parse_port_file(text: &str) -> Option<(u16, String)> {
    let mut lines = text.lines();
    let port = lines.next()?.trim().parse().ok()?;
    if port == 0 {
        return None;
    }
    let path = lines.next()?.trim();
    let valid = path.starts_with('/') && !path.contains('@');
    valid.then_some((port, path.to_owned()))
}

fn read_port_file(path: &Path) -> Result<(u16, String)> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        let reason = if error.kind() == std::io::ErrorKind::NotFound {
            "Chrome DevTools remote debugging is off. Enable it at chrome://inspect/#remote-debugging, then allow the connection when Chrome asks.".to_owned()
        } else {
            format!("cannot read DevToolsActivePort: {error}")
        };
        Error::NoBrowser {
            endpoint: ENDPOINT_LABEL.into(),
            reason,
        }
    })?;
    parse_port_file(&text).ok_or_else(|| Error::NoBrowser {
        endpoint: ENDPOINT_LABEL.into(),
        reason: "DevToolsActivePort is malformed — restart Chrome after enabling remote debugging"
            .into(),
    })
}

fn no_user_data() -> Error {
    Error::NoBrowser {
        endpoint: ENDPOINT_LABEL.into(),
        reason: "no Chrome user data directory; pass one with --chrome-user-data".into(),
    }
}

fn is_denial(error: &tokio_tungstenite::tungstenite::Error) -> bool {
    matches!(
        error,
        tokio_tungstenite::tungstenite::Error::Http(response)
            if response.status().as_u16() == 403
    )
}

fn handshake_error(error: tokio_tungstenite::tungstenite::Error) -> Error {
    if is_denial(&error) {
        return Error::NoBrowser {
            endpoint: ENDPOINT_LABEL.into(),
            reason: "Chrome refused the debug connection (consent denied)".into(),
        };
    }
    Error::Cdp(format!("websocket connect failed: {error}"))
}

fn default_user_data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let dir = std::env::var_os("LOCALAPPDATA").map(|base| {
        PathBuf::from(base)
            .join("Google")
            .join("Chrome")
            .join("User Data")
    });
    #[cfg(target_os = "linux")]
    let dir = {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
        Some(config.join("google-chrome"))
    };
    #[cfg(target_os = "macos")]
    let dir = std::env::var_os("HOME").map(|home| {
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("Google")
            .join("Chrome")
    });
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    let dir: Option<PathBuf> = None;
    dir
}

/// Owns the one browser WebSocket: routes commands with their `sessionId`, resolves
/// call responses, and forwards session-scoped events to the registered tab sinks.
/// Browser-level frames (no `sessionId`) are ignored except
/// `Target.detachedFromTarget`, which ends the session it names. On socket death it
/// marks the link dead and drains every pending caller with an error.
async fn link_task<S>(
    mut stream: S,
    mut commands: mpsc::UnboundedReceiver<LinkCommand>,
    detacher: mpsc::WeakUnboundedSender<LinkCommand>,
    dead: Arc<AtomicBool>,
) where
    S: Stream<Item = std::result::Result<Message, tokio_tungstenite::tungstenite::Error>>
        + futures_util::Sink<Message>
        + Unpin,
{
    let mut pending: HashMap<u64, Pending> = HashMap::new();
    let mut sessions: HashMap<String, Session> = HashMap::new();
    let mut next_id: u64 = 1;
    loop {
        tokio::select! {
            command = commands.recv() => {
                let Some(mut command) = command else { break };
                if let LinkCommand::Call { command, .. } = &mut command
                    && !command.begin_dispatch()
                {
                    continue;
                }
                let call_id = next_id;
                next_id += 1;
                let frame = match &command {
                    LinkCommand::Browser { method, params, .. } => {
                        json!({"id": call_id, "method": method, "params": params})
                    }
                    LinkCommand::Attach { target_id, .. } => {
                        json!({"id": call_id, "method": "Target.attachToTarget",
                            "params": {"targetId": target_id, "flatten": true}})
                    }
                    LinkCommand::Call { command, session_id } => {
                        json!({"id": call_id, "sessionId": session_id,
                            "method": command.method, "params": command.params})
                    }
                    LinkCommand::Detach { session_id } => {
                        json!({"id": call_id, "method": "Target.detachFromTarget",
                            "params": {"sessionId": session_id}})
                    }
                };
                if stream.send(Message::text(frame.to_string())).await.is_err() {
                    match command {
                        LinkCommand::Browser { reply, .. } => {
                            let _ = reply.send(Err(Error::Cdp("websocket send failed".into())));
                        }
                        LinkCommand::Attach { reply, .. } => {
                            let _ = reply.send(Err(Error::Cdp("websocket send failed".into())));
                        }
                        LinkCommand::Call { command, .. } => {
                            command.respond(Err(Error::Cdp("websocket send failed".into())));
                        }
                        LinkCommand::Detach { .. } => {}
                    }
                    break;
                }
                match command {
                    LinkCommand::Browser { reply, .. } => {
                        pending.insert(call_id, Pending::Browser(reply));
                    }
                    LinkCommand::Attach {
                        reply,
                        session_sink,
                        ended,
                        ..
                    } => {
                        pending.insert(
                            call_id,
                            Pending::Attach {
                                reply,
                                sink: session_sink,
                                ended,
                            },
                        );
                    }
                    LinkCommand::Call { command, session_id } => {
                        pending.insert(call_id, Pending::Call { command, session_id });
                    }
                    // Not tracked: the reply arrives with an id nobody waits for and
                    // is skipped by the `pending.remove` above.
                    LinkCommand::Detach { session_id } => {
                        end_session(&mut sessions, &mut pending, &session_id);
                    }
                }
            }
            message = stream.next() => {
                let Some(Ok(message)) = message else { break };
                let Message::Text(text) = message else {
                    if matches!(message, Message::Close(_)) { break; }
                    continue;
                };
                let Ok(frame) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                if let Some(call_id) = frame.get("id").and_then(Value::as_u64) {
                    let Some(entry) = pending.remove(&call_id) else { continue };
                    match entry {
                        Pending::Browser(reply) => {
                            let _ = reply.send(answer_of(&frame));
                        }
                        Pending::Attach {
                            reply,
                            sink,
                            ended,
                        } => {
                            match frame
                                .pointer("/result/sessionId")
                                .and_then(Value::as_str)
                            {
                                Some(session_id) => {
                                    if let Some(sink) = sink {
                                        sessions.insert(
                                            session_id.to_owned(),
                                            Session { sink, ended },
                                        );
                                    }
                                    let _ = reply.send(Ok(AttachedSession {
                                        session_id: Some(session_id.to_owned()),
                                        sender: detacher.clone(),
                                    }));
                                }
                                None => {
                                    let reason = answer_of(&frame)
                                        .err()
                                        .map(|error| error.to_string())
                                        .unwrap_or_else(|| "attach response has no sessionId".into());
                                    let _ = reply.send(Err(Error::Cdp(reason)));
                                }
                            }
                        }
                        Pending::Call { command, .. } => {
                            command.respond(answer_of(&frame));
                        }
                    }
                    continue;
                }
                let Some(method) = frame.get("method").and_then(Value::as_str) else {
                    continue;
                };
                let Some(session_id) = frame.get("sessionId").and_then(Value::as_str) else {
                    // Chrome ends a flattened session on the browser connection when
                    // its target closes or crashes: a `Target.detachedFromTarget`
                    // naming the session in params. Without this the entry, its sink
                    // and its pending calls would linger and the event stream would
                    // never close, hiding the dead tab from the caller.
                    if method == "Target.detachedFromTarget"
                        && let Some(detached) =
                            frame.pointer("/params/sessionId").and_then(Value::as_str)
                    {
                        end_session(&mut sessions, &mut pending, detached);
                    }
                    continue;
                };
                let Some(sink) = sessions.get(session_id).map(|session| session.sink.clone())
                else {
                    continue;
                };
                let event = TabEvent {
                    method: method.to_owned(),
                    params: frame.get("params").cloned().unwrap_or(Value::Null),
                };
                if sink.send(event).is_err() {
                    // The subscriber is gone; release the session like a detach.
                    end_session(&mut sessions, &mut pending, session_id);
                }
            }
        }
    }
    dead.store(true, Ordering::Release);
    for (_, entry) in pending {
        match entry {
            Pending::Browser(reply) => {
                let _ = reply.send(Err(Error::Cdp("websocket closed".into())));
            }
            Pending::Attach { reply, .. } => {
                let _ = reply.send(Err(Error::Cdp("websocket closed".into())));
            }
            Pending::Call { command, .. } => {
                command.respond(Err(Error::Cdp("websocket closed".into())));
            }
        }
    }
}

/// Ends one flattened session: removes its entry — dropping the event sink and
/// the `ended` handle that wakes the tab's watcher — and fails its in-flight
/// calls, which can never be answered. Called when we detach, when Chrome ends
/// the session itself, and when a send to the tab fails.
fn end_session(
    sessions: &mut HashMap<String, Session>,
    pending: &mut HashMap<u64, Pending>,
    session_id: &str,
) {
    sessions.remove(session_id);
    let abandoned: Vec<u64> = pending
        .iter()
        .filter_map(|(id, entry)| match entry {
            Pending::Call {
                session_id: pending_session,
                ..
            } if pending_session.as_str() == session_id => Some(*id),
            _ => None,
        })
        .collect();
    for id in abandoned {
        if let Some(Pending::Call { command, .. }) = pending.remove(&id) {
            command.respond(Err(Error::Cdp("tab session detached".into())));
        }
    }
}

/// Routes one tab's commands to the shared link with its `sessionId`. Without event
/// subscribers the session ends with the tab's last `TabControl`; with them it lives
/// on until the subscribers drop (a watcher in `open_tab` then detaches), matching
/// the `pump` contract in events.rs. A command queued after the link died is dropped
/// with it, which surfaces to the caller as "tab connection closed" — the session
/// layer then reopens the tab, which reconnects the link.
async fn forward(
    sender: mpsc::UnboundedSender<LinkCommand>,
    mut commands: mpsc::UnboundedReceiver<TabCommand>,
    session_id: String,
    has_events: bool,
) {
    while let Some(command) = commands.recv().await {
        if sender
            .send(LinkCommand::Call {
                command,
                session_id: session_id.clone(),
            })
            .is_err()
        {
            break;
        }
    }
    if !has_events {
        // The shared browser socket outlives the tab, so the transport must release
        // the Chrome-side session itself once the last TabControl is gone.
        let _ = sender.send(LinkCommand::Detach { session_id });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_valid_port_file() {
        let (port, path) = parse_port_file("9223\n/devtools/browser/abc-123\n").unwrap();
        assert_eq!(port, 9223);
        assert_eq!(path, "/devtools/browser/abc-123");
    }

    #[test]
    fn a_port_file_without_a_browser_path_is_rejected() {
        assert!(parse_port_file("9223\n").is_none());
        assert!(parse_port_file("9223\n\n").is_none());
    }

    #[test]
    fn garbage_port_files_are_rejected() {
        assert!(parse_port_file("").is_none());
        assert!(parse_port_file("not-a-port\n/devtools/browser/x").is_none());
        assert!(parse_port_file("65536\n/devtools/browser/x").is_none());
        // Port 0 is never a real server.
        assert!(parse_port_file("0\n/devtools/browser/x").is_none());
    }

    #[test]
    fn tampered_port_files_cannot_redirect_the_connection() {
        // The path is spliced into `ws://127.0.0.1:{port}{path}`: a `@` before
        // the first `/` parses as userinfo and would send the connection to
        // another host, so paths with `@` or without a leading `/` are refused.
        assert!(parse_port_file("9223\n@evil.example/").is_none());
        assert!(parse_port_file("9223\n/devtools/browser/x@evil.example/").is_none());
        assert!(parse_port_file("9223\ndevtools/browser/x").is_none());
    }
}
