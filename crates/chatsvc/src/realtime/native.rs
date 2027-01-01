use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use rustls_platform_verifier::ConfigVerifierExt as _;
use serde_json::{Map, Value, json};
use session::{App, Method, Request, Session};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::time::{MissedTickBehavior, interval, sleep, sleep_until, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream, client_async_tls_with_config};

use super::RealtimeConfig;
use super::callback::{CallbackReply, decode_callback};
use super::event::{RealtimeEvent, StatusEvent, StatusKind, decode_payload};
use super::host::ic3_scope;
use super::liveness::Liveness;
use super::proxy::{connect_through, proxy_for};
use super::runner::CallbackPipes;

const UI_VERSION: &str = "1415/26091712213";
const CLIENT_VERSION: &str = "2026.36.01.1";
const PING_EVERY: Duration = Duration::from_secs(30);
const SILENCE_LIMIT: Duration = Duration::from_secs(100);
/// A frame this recent already proves the socket delivers.
const FRESH_FRAME: Duration = Duration::from_secs(3);
/// How long the proof request may go unanswered before the socket counts as dead.
const PROOF_WAIT: Duration = Duration::from_secs(4);
/// The loss reason when the socket did not answer the proof request; the reconnect skips the backoff.
const NO_PROOF: &str = "no_answer_to_probe";
/// The loss reason when Trouter refused the token of the connection.
const UNAUTHORIZED: &str = "unauthorized";
/// After a refresh, the next refusal asks for another one only this much later: when Trouter
/// refuses fresh tokens too, the retries must not keep asking the sign-in service.
const REFUSED_REFRESH_EVERY: Duration = Duration::from_secs(2 * 60);
const REREGISTER_AFTER: Duration = Duration::from_secs(40 * 60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const ADDRESS_TIMEOUT: Duration = Duration::from_secs(5);
/// Short enough that a direct connection still gets its turn within the connect budget.
const PROXY_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// The loss reason while Microsoft refuses a token until the user signs in or Teams renews the login.
const LOGIN_REFUSED: &str = "login_refused";
const ACTIVITY_DEBOUNCE: Duration = Duration::from_secs(1);
const ACTIVITY_ACK_TIMEOUT: Duration = Duration::from_secs(10);
const CALLBACK_REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// Longer than the wait for a token, which is part of a registration.
const REGISTER_TIMEOUT: Duration = Duration::from_secs(75);
/// A lookup in a browser that stopped answering never ends by itself.
const TOKEN_TIMEOUT: Duration = Duration::from_secs(75);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const STOP_STEP_TIMEOUT: Duration = Duration::from_secs(10);
const CALLBACK_PREFIX: &str = "callAgent/";
const MAX_PRESENCE_ENTRIES: usize = 1000;
const MAX_PRESENCE_FIELD: usize = 128;
const MAX_SENDER_NAME: usize = 256;
const MAX_SUGGESTED_REPLIES: usize = 256 * 1024;
const MAX_RESOURCE_TYPE: usize = 64;
const MAX_LOSS_DETAIL: usize = 200;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// One Trouter frame: `type:id:endpoint:data`.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Frame<'a> {
    pub kind: char,
    pub data: &'a str,
}

pub(super) fn parse_frame(text: &str) -> Option<Frame<'_>> {
    let mut parts = text.splitn(4, ':');
    let kind = parts.next()?;
    let (Some(_id), Some(_endpoint)) = (parts.next(), parts.next()) else {
        return None;
    };
    let mut chars = kind.chars();
    let kind = chars
        .next()
        .filter(|kind| kind.is_ascii_digit() && chars.next().is_none())?;
    Some(Frame {
        kind,
        data: parts.next().unwrap_or(""),
    })
}

pub(super) fn socket_url(host: &str, endpoint_id: &str, correlation: &str, now_ms: u128) -> String {
    let client_info =
        json!({"cv": CLIENT_VERSION, "ua": "TeamsCDL", "hr": "", "v": UI_VERSION}).to_string();
    format!(
        "wss://{host}/v4/c?tc={}&timeout=40&epid={endpoint_id}&ccid=&cor_id={correlation}&con_num={now_ms}_0",
        percent_encode(&client_info)
    )
}

const URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

fn percent_encode(text: &str) -> String {
    utf8_percent_encode(text, URI_COMPONENT).to_string()
}

pub(super) fn registration_body(ringable: bool, endpoint_id: &str, surl: &str) -> Value {
    let (app_id, template_key) = if ringable {
        ("SkypeSpacesWeb", "SkypeSpacesWeb_2.6")
    } else {
        ("TeamsCDLWebWorker", "TeamsCDLWebWorker_2.6")
    };
    let mut description = json!({
        "appId": app_id, "aesKey": "", "languageId": "en-US", "platform": "chrome",
        "templateKey": template_key, "platformUIVersion": UI_VERSION,
    });
    if ringable {
        description["productContext"] = json!("");
    }
    json!({
        "clientDescription": description,
        "registrationId": endpoint_id, "nodeId": "",
        "transports": {"TROUTER": [{"context": "", "path": surl, "ttl": 3600}]},
    })
}

fn header_value(headers: &Value, name: &str) -> Option<String> {
    let headers = headers.as_object()?;
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        })
}

/// Headers a callback reply echoes back to Trouter.
pub(super) fn echoed_headers(headers: &Value) -> Value {
    let mut echoed = Map::new();
    for name in ["X-Microsoft-Skype-Chain-ID", "trouter-request"] {
        if let Some(value) = header_value(headers, name) {
            echoed.insert(name.to_owned(), Value::String(value));
        }
    }
    if let Some(correlation) = header_value(headers, "MS-CV") {
        echoed.insert(
            "MS-CV".to_owned(),
            Value::String(format!("{correlation}.0")),
        );
    }
    Value::Object(echoed)
}

fn request_path(url: &str) -> String {
    let Some(rest) = url.strip_prefix("/v4/f/") else {
        return url.to_owned();
    };
    match rest.split_once('/') {
        Some((_, path)) => path.to_owned(),
        None => url.to_owned(),
    }
}

fn conversation_of(resource: &Value) -> String {
    let link = ["conversationLink", "to", "id"]
        .iter()
        .find_map(|key| {
            resource
                .get(key)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
        })
        .unwrap_or("");
    let raw = match link.find("conversations/") {
        Some(start) => {
            let after = &link[start + "conversations/".len()..];
            after.split([';', '/', '?']).next().unwrap_or("")
        }
        None => link.split(';').next().unwrap_or(""),
    };
    percent_decode(raw).unwrap_or_else(|| raw.to_owned())
}

fn percent_decode(text: &str) -> Option<String> {
    percent_decode_str(text)
        .decode_utf8()
        .ok()
        .map(|decoded| decoded.into_owned())
}

fn classify(resource_type: &str, message_type: &str) -> &'static str {
    match resource_type {
        "NewMessage" => {
            if message_type.starts_with("Control/Typing")
                || message_type.starts_with("Control/ClearTyping")
            {
                "typing"
            } else if message_type == "ThreadActivity/MemberConsumptionHorizonUpdate" {
                "read_receipt"
            } else if message_type == "ThreadActivity/PinnedItemsUpdate" {
                "pins_changed"
            } else if message_type.starts_with("ThreadActivity/") {
                "thread_activity"
            } else if message_type.starts_with("Control/") {
                "control"
            } else {
                "new_message"
            }
        }
        "MessageUpdate" => "message_update",
        "ThreadUpdate" => "thread_update",
        "NewDraft" | "UpdateDraft" | "DeleteDraft" => "drafts_changed",
        _ => "other",
    }
}

fn cut(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn typing_sender(from: &str) -> Option<String> {
    let lower = from.to_ascii_lowercase();
    let start = lower.rfind("/contacts/8:orgid:")? + "/contacts/8:orgid:".len();
    let id = from[start..].trim_end_matches('/');
    (!id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|character| character.is_ascii_hexdigit() || character == '-'))
    .then(|| id.to_owned())
}

/// The same message the page worker forwards for a Trouter notification.
pub(super) fn notification_payload(
    path: &str,
    body: Option<&Value>,
    received_at_ms: i64,
) -> Option<Value> {
    if path == "unifiedPresenceService" {
        let entries: Vec<Value> = body
            .and_then(|body| body.get("presence"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .take(MAX_PRESENCE_ENTRIES)
            .filter_map(|entry| {
                let text = |pointer: &str| entry.pointer(pointer).and_then(Value::as_str).map(|value| cut(value, MAX_PRESENCE_FIELD));
                let mri = text("/mri")?;
                let availability = text("/presence/availability")?;
                Some(json!({
                    "mri": mri, "availability": availability, "activity": text("/presence/activity"),
                    "outOfOffice": entry.pointer("/presence/calendarData/isOutOfOffice").and_then(Value::as_bool).unwrap_or(false),
                }))
            })
            .collect();
        return (!entries.is_empty()).then(|| json!({"channel": "presence", "entries": entries}));
    }
    let resource = body
        .and_then(|body| body.get("resource"))
        .filter(|resource| !resource.is_null());
    let resource_type = body
        .and_then(|body| body.get("resourceType"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or(if path.is_empty() { "unknown" } else { path });
    let resource_type = cut(resource_type, MAX_RESOURCE_TYPE);
    if path == "messaging"
        && resource_type == "ConversationUpdate"
        && let Some(resource) = resource
        && let Some(augmentation) = crate::suggested_replies_of(resource)
        && augmentation.len() <= MAX_SUGGESTED_REPLIES
    {
        return Some(json!({
            "channel": "suggested_replies", "conversationId": conversation_of(resource),
            "augmentation": augmentation,
        }));
    }
    let message_type = resource
        .and_then(|resource| resource.get("messagetype"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let event_kind = if path == "messaging" {
        classify(&resource_type, message_type)
    } else {
        "other"
    };
    let message_like = matches!(event_kind, "new_message" | "message_update");
    let mut payload = json!({
        "channel": "event", "resourceType": resource_type, "eventKind": event_kind, "receivedAt": received_at_ms,
        "conversationId": resource.map(conversation_of).filter(|id| !id.is_empty()),
        "messageId": resource.filter(|_| message_like).and_then(|resource| resource.get("id")).map(|id| match id {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        }),
    });
    if event_kind == "typing"
        && let Some(resource) = resource
    {
        payload["typing"] = json!(if message_type.starts_with("Control/ClearTyping") {
            "clear"
        } else {
            "start"
        });
        payload["senderId"] = json!(
            resource
                .get("from")
                .and_then(Value::as_str)
                .and_then(typing_sender)
        );
        payload["senderName"] = json!(
            resource
                .get("imdisplayname")
                .and_then(Value::as_str)
                .map(|name| cut(name, MAX_SENDER_NAME))
        );
    }
    Some(payload)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

fn status_payload(kind: &str, detail: &str) -> String {
    json!({"channel": "status", "kind": kind, "detail": detail}).to_string()
}

struct PendingReply {
    headers: Value,
    deadline: tokio::time::Instant,
}

enum ConnectStop {
    Retry,
    AuthRefused {
        /// No sign-in helps this account.
        permanent: bool,
    },
    Stopped(Option<oneshot::Sender<()>>),
}

#[derive(Debug)]
enum Ended {
    Stopped(Option<oneshot::Sender<()>>),
    Lost {
        was_ready: bool,
        reason: &'static str,
    },
}

/// Trouter over a websocket of its own; only the token lookup and the registrar calls run in the app tab, which may stay parked.
pub(super) struct NativeTrouter {
    pub session: Session,
    pub config: RealtimeConfig,
    pub host: String,
    registrar: String,
    pub output: mpsc::UnboundedSender<RealtimeEvent>,
    pub callbacks: CallbackPipes,
    pub activity: watch::Receiver<bool>,
    pub resend: Arc<Notify>,
    pub endpoint_id: String,
    force_refresh: bool,
    /// When a refusal last asked for a fresh token.
    refused_refresh_at: Option<tokio::time::Instant>,
    retry: u32,
    retry_signal: Option<Arc<Notify>>,
    ack_counter: u64,
    surl: String,
    registered_at: Option<tokio::time::Instant>,
    registration_may_exist: bool,
    liveness: Liveness,
    #[cfg(test)]
    test_plain_ws: bool,
}

struct Connection {
    socket: Socket,
    token: String,
    ready: bool,
    last_frame: Instant,
    sent_activity: Option<bool>,
    activity_ack_id: u64,
    activity_due: Option<tokio::time::Instant>,
    activity_resend_due: Option<tokio::time::Instant>,
    pending: HashMap<i64, PendingReply>,
    proof_due: Option<tokio::time::Instant>,
}

fn far_future() -> tokio::time::Instant {
    tokio::time::Instant::now() + Duration::from_secs(365 * 24 * 3600)
}

impl NativeTrouter {
    pub(super) fn new(
        session: Session,
        config: RealtimeConfig,
        host: String,
        registrar: String,
        output: mpsc::UnboundedSender<RealtimeEvent>,
        callbacks: CallbackPipes,
        activity: watch::Receiver<bool>,
        resend: Arc<Notify>,
        liveness: Liveness,
    ) -> Self {
        let retry_signal = config.retry.clone();
        NativeTrouter {
            session,
            config,
            host,
            registrar,
            output,
            callbacks,
            activity,
            resend,
            endpoint_id: uuid::Uuid::new_v4().to_string(),
            force_refresh: false,
            refused_refresh_at: None,
            retry: 0,
            retry_signal,
            ack_counter: 0,
            surl: String::new(),
            registered_at: None,
            registration_may_exist: false,
            liveness,
            #[cfg(test)]
            test_plain_ws: false,
        }
    }

    pub(super) async fn token(&mut self) -> session::Result<String> {
        // Held in Rust like the registrar's token for the same scope, so a reconnect or a
        // restarted start does not run another lookup in the tab.
        // A forced lookup skips the app's token cache. After one that failed, the next connect
        // reads it again: Teams may have renewed the token itself. If the token there is refused,
        // the refusal forces a lookup again.
        let forced = std::mem::take(&mut self.force_refresh);
        let token = self
            .session
            .access_token(App::Teams, &ic3_scope(), forced)
            .await;
        if token.is_err() {
            self.refused_refresh_at = None;
        }
        token
    }

    pub(super) async fn run(mut self, mut stop: oneshot::Receiver<oneshot::Sender<()>>) {
        let retry_signal = self.retry_signal.clone();
        let output = self.output.clone();
        loop {
            let connected = tokio::select! {
                connected = self.connect() => connected,
                done = &mut stop => Err(ConnectStop::Stopped(done.ok())),
                _ = output.closed() => Err(ConnectStop::Stopped(None)),
            };
            let ended = match connected {
                Ok(connection) => self.drive(connection, &mut stop).await,
                Err(ConnectStop::Stopped(done)) => Ended::Stopped(done),
                Err(ConnectStop::AuthRefused { permanent })
                    if permanent || !self.config.outlast_refused_login =>
                {
                    self.unregister().await;
                    return;
                }
                Err(ConnectStop::AuthRefused { .. }) => Ended::Lost {
                    was_ready: false,
                    reason: LOGIN_REFUSED,
                },
                Err(ConnectStop::Retry) => Ended::Lost {
                    was_ready: false,
                    reason: "not_connected",
                },
            };
            match ended {
                Ended::Stopped(done) => {
                    self.unregister().await;
                    if let Some(done) = done {
                        let _ = done.send(());
                    }
                    return;
                }
                Ended::Lost { was_ready, reason } => {
                    if was_ready {
                        self.forward(&status_payload("disconnected", reason));
                    }
                    // A caller waits for proof: the new socket gives it, so connect at once.
                    let delay = if reason == NO_PROOF {
                        Duration::ZERO
                    } else if reason == LOGIN_REFUSED {
                        MAX_BACKOFF
                    } else {
                        self.retry += 1;
                        Duration::from_secs(1u64 << self.retry.min(5)).min(MAX_BACKOFF)
                    };
                    tokio::select! {
                        _ = sleep(delay) => {}
                        done = &mut stop => {
                            self.unregister().await;
                            if let Ok(done) = done {
                                let _ = done.send(());
                            }
                            return;
                        }
                        _ = async {
                            match &retry_signal {
                                Some(signal) => signal.notified().await,
                                None => std::future::pending().await,
                            }
                        } => self.retry = 0,
                        // Someone waits for proof: reconnect now, the new socket gives it.
                        _ = self.liveness.asked() => self.retry = 0,
                        _ = self.output.closed() => {
                            self.unregister().await;
                            return;
                        },
                    }
                }
            }
        }
    }

    async fn connect(&mut self) -> Result<Connection, ConnectStop> {
        if !self.registration_may_exist
            && self.retry > 0
            && self.config.discover_host
            && let Ok((host, registrar)) = timeout(
                CONNECT_TIMEOUT,
                super::host::resolve(&self.session, &self.config),
            )
            .await
        {
            self.host = host;
            self.registrar = registrar;
        }
        let Ok(token) = timeout(TOKEN_TIMEOUT, self.token()).await else {
            self.forward(&status_payload("disconnected", "token_failed: timed out"));
            return Err(ConnectStop::Retry);
        };
        let token = match token {
            Ok(token) => token,
            Err(error) => {
                let auth_refused =
                    error.refresh_refused() || matches!(error, session::Error::LoginRequired(_));
                self.forward(&status_payload(
                    "disconnected",
                    &format!("token_failed: {}", short(&error.to_string())),
                ));
                return Err(if auth_refused {
                    ConnectStop::AuthRefused {
                        permanent: error.account_removed()
                            || session::is_consumer_token_refused(&error.to_string()),
                    }
                } else {
                    ConnectStop::Retry
                });
            }
        };
        session::ensure_crypto_provider();
        let url = socket_url(
            &self.host,
            &self.endpoint_id,
            &uuid::Uuid::new_v4().to_string(),
            now_ms() as u128,
        );
        let socket = match timeout(CONNECT_TIMEOUT, async {
            #[cfg(test)]
            if self.test_plain_ws {
                let stream = TcpStream::connect(&self.host).await?;
                let (socket, _) = tokio_tungstenite::client_async(
                    format!("ws://{}/", self.host),
                    MaybeTlsStream::Plain(stream),
                )
                .await?;
                return Ok::<_, tokio_tungstenite::tungstenite::Error>(socket);
            }
            open_socket(&self.host, &url).await
        })
        .await
        {
            Ok(Ok(socket)) => socket,
            Ok(Err(error)) => {
                self.forward(&status_payload(
                    "disconnected",
                    &format!("connect_failed: {}", short(&error.to_string())),
                ));
                return Err(ConnectStop::Retry);
            }
            Err(_) => {
                self.forward(&status_payload("disconnected", "connect_failed: timed out"));
                return Err(ConnectStop::Retry);
            }
        };
        Ok(Connection {
            socket,
            token,
            ready: false,
            last_frame: Instant::now(),
            sent_activity: None,
            activity_ack_id: 0,
            activity_due: None,
            activity_resend_due: None,
            pending: HashMap::new(),
            proof_due: None,
        })
    }

    async fn drive(
        &mut self,
        mut connection: Connection,
        stop: &mut oneshot::Receiver<oneshot::Sender<()>>,
    ) -> Ended {
        let mut ping = interval(PING_EVERY);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        ping.tick().await;
        let connect_deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
        loop {
            let next_reply = connection
                .pending
                .values()
                .map(|pending| pending.deadline)
                .min()
                .unwrap_or_else(far_future);
            tokio::select! {
                frame = connection.socket.next() => {
                    let Some(Ok(message)) = frame else { return Ended::Lost { was_ready: connection.ready, reason: "socket_ended" } };
                    // Any frame from the server, websocket pings included, shows the socket delivers.
                    connection.last_frame = Instant::now();
                    if connection.proof_due.take().is_some() {
                        self.liveness.prove(false, true);
                    }
                    let text = match message {
                        Message::Text(text) => text.to_string(),
                        Message::Close(_) => return Ended::Lost { was_ready: connection.ready, reason: "closed_by_server" },
                        _ => continue,
                    };
                    if let Err(reason) = self.on_frame(&mut connection, &text).await {
                        if matches!(reason, "frame_refused" | UNAUTHORIZED) {
                            close_socket(&mut connection).await;
                        }
                        return Ended::Lost { was_ready: connection.ready, reason };
                    }
                }
                _ = sleep_until(connect_deadline), if !connection.ready => {
                    close_socket(&mut connection).await;
                    return Ended::Lost { was_ready: false, reason: "connect_timed_out" };
                }
                force = self.liveness.asked() => {
                    // This uses up the request. Not ready yet: the coming trouter.connected proves
                    // the socket. Otherwise the activity state is sent again, because Trouter
                    // acknowledges it (see the activity ack handling); any frame back proves it.
                    // Wake probes pass `force = true` so a pre-sleep `last_frame` timestamp (e.g.
                    // on a paused monotonic clock) cannot hide a half-open socket.
                    if connection.ready {
                        if !force && connection.last_frame.elapsed() < FRESH_FRAME {
                            self.liveness.prove(false, false);
                        } else if force || connection.proof_due.is_none() {
                            if let Err(reason) = self.transmit_activity(&mut connection, true).await {
                                return Ended::Lost { was_ready: connection.ready, reason };
                            }
                            connection.proof_due = Some(tokio::time::Instant::now() + PROOF_WAIT);
                        }
                    }
                }
                _ = sleep_until(connection.proof_due.unwrap_or_else(far_future)), if connection.proof_due.is_some() => {
                    close_socket(&mut connection).await;
                    return Ended::Lost { was_ready: connection.ready, reason: NO_PROOF };
                }
                _ = ping.tick() => {
                    if connection.last_frame.elapsed() > SILENCE_LIMIT {
                        close_socket(&mut connection).await;
                        return Ended::Lost { was_ready: connection.ready, reason: "silent_too_long" };
                    }
                    if let Err(reason) = self.send_event(&mut connection, "ping", json!([])).await {
                        return Ended::Lost { was_ready: connection.ready, reason };
                    }
                    if connection.ready && self.registered_at.is_some_and(|at| at.elapsed() > REREGISTER_AFTER) {
                        let surl = self.surl.clone();
                        if let Err(detail) = self.register(&surl).await {
                            self.forward(&status_payload("error", &detail));
                            close_socket(&mut connection).await;
                            return Ended::Lost { was_ready: connection.ready, reason: "reregister_failed" };
                        }
                    }
                }
                changed = self.activity.changed() => {
                    if changed.is_ok() {
                        let wanted = *self.activity.borrow_and_update();
                        connection.activity_due = (connection.ready && connection.sent_activity != Some(wanted)).then(|| tokio::time::Instant::now() + ACTIVITY_DEBOUNCE);
                    }
                }
                _ = sleep_until(connection.activity_due.unwrap_or_else(far_future)), if connection.activity_due.is_some() => {
                    if let Err(reason) = self.transmit_activity(&mut connection, false).await {
                        return Ended::Lost { was_ready: connection.ready, reason };
                    }
                }
                _ = sleep_until(connection.activity_resend_due.unwrap_or_else(far_future)), if connection.activity_resend_due.is_some() => {
                    if let Err(reason) = self.transmit_activity(&mut connection, true).await {
                        return Ended::Lost { was_ready: connection.ready, reason };
                    }
                }
                _ = self.resend.notified() => {
                    if let Err(reason) = self.transmit_activity(&mut connection, false).await {
                        return Ended::Lost { was_ready: connection.ready, reason };
                    }
                }
                Some(reply) = self.callbacks.replies.recv() => {
                    if let Err(reason) = self.answer(&mut connection, reply).await {
                        return Ended::Lost { was_ready: connection.ready, reason };
                    }
                }
                _ = sleep_until(next_reply), if !connection.pending.is_empty() => {
                    let now = tokio::time::Instant::now();
                    let due: Vec<i64> = connection.pending.iter().filter(|(_, pending)| pending.deadline <= now).map(|(id, _)| *id).collect();
                    for request_id in due {
                        if let Err(reason) = self.answer(&mut connection, CallbackReply { request_id, status: 200, body: String::new() }).await {
                            return Ended::Lost { was_ready: connection.ready, reason };
                        }
                    }
                }
                done = &mut *stop => {
                    close_socket(&mut connection).await;
                    return Ended::Stopped(done.ok());
                }
                _ = self.output.closed() => {
                    close_socket(&mut connection).await;
                    return Ended::Stopped(None);
                }
            }
        }
    }

    /// Answers whether the connection should stay open, or returns the loss reason.
    async fn on_frame(
        &mut self,
        connection: &mut Connection,
        text: &str,
    ) -> Result<(), &'static str> {
        let Some(frame) = parse_frame(text) else {
            return Ok(());
        };
        match frame.kind {
            '1' => {
                let authenticate = json!({"name": "user.authenticate", "args": [{"headers": {
                    "X-Ms-Test-User": "False", "Authorization": format!("Bearer {}", connection.token), "X-MS-Migration": "True",
                }}]});
                send(connection, format!("5:::{authenticate}")).await?;
            }
            '2' => send(connection, "2::".to_owned()).await?,
            // Trouter refuses a stale or revoked IC3 token with `0:::{"reason":"unauthorized"}`
            // and closes the socket. Fetch a fresh token for the next connect instead of
            // presenting the refused one again on every retry.
            '0' if frame.data.contains(r#""reason":"unauthorized""#) => {
                if self
                    .refused_refresh_at
                    .is_none_or(|at| at.elapsed() >= REFUSED_REFRESH_EVERY)
                {
                    self.refused_refresh_at = Some(tokio::time::Instant::now());
                    self.force_refresh = true;
                }
                // `run` reports the loss of a ready connection.
                if !connection.ready {
                    self.forward(&status_payload("disconnected", UNAUTHORIZED));
                }
                return Err(UNAUTHORIZED);
            }
            '5' => {
                let Ok(event) = serde_json::from_str::<Value>(frame.data) else {
                    return Ok(());
                };
                match event.get("name").and_then(Value::as_str) {
                    Some("trouter.connected") => {
                        let surl = event
                            .pointer("/args/0/surl")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        if let Err(detail) = self.register(&surl).await {
                            self.forward(&status_payload("error", &detail));
                            return Err("frame_refused");
                        }
                        connection.ready = true;
                        self.retry = 0;
                        self.transmit_activity(connection, false).await?;
                        let endpoint = json!({"channel": "endpoint", "endpointId": self.endpoint_id, "trouterUri": format!("{}/unifiedPresenceService", self.surl)});
                        self.forward(&endpoint.to_string());
                        self.forward(&status_payload("connected", ""));
                        self.liveness.prove(true, true);
                    }
                    Some("trouter.message_loss") => {
                        let args = event.get("args").cloned().unwrap_or(Value::Null);
                        let dropped: Vec<String> = args
                            .pointer("/0/droppedIndicators")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .map(|indicator| {
                                indicator
                                    .get("tag")
                                    .map(|tag| {
                                        tag.as_str().map_or_else(|| tag.to_string(), str::to_owned)
                                    })
                                    .unwrap_or_default()
                            })
                            .collect();
                        let acknowledged = self
                            .send_event(connection, "trouter.processed_message_loss", args)
                            .await;
                        self.forward(&status_payload(
                            "message_loss",
                            &cut(&dropped.join(","), MAX_LOSS_DETAIL),
                        ));
                        acknowledged?;
                    }
                    _ => {}
                }
            }
            '6' => {
                if frame
                    .data
                    .split('+')
                    .next()
                    .and_then(|id| id.parse::<u64>().ok())
                    == Some(connection.activity_ack_id)
                {
                    connection.activity_resend_due = None;
                }
            }
            '3' => {
                let Ok(request) = serde_json::from_str::<Value>(frame.data) else {
                    return Ok(());
                };
                let Some(request_id) = request.get("id").and_then(Value::as_i64) else {
                    return Ok(());
                };
                let path = request_path(request.get("url").and_then(Value::as_str).unwrap_or(""));
                let raw_body = match request.get("body") {
                    Some(Value::String(text)) => text.clone(),
                    Some(Value::Null) | None => "null".to_owned(),
                    Some(other) => other.to_string(),
                };
                let headers = request.get("headers").cloned().unwrap_or(Value::Null);
                if self.config.forward_callbacks && path.starts_with(CALLBACK_PREFIX) {
                    connection.pending.insert(
                        request_id,
                        PendingReply {
                            headers: echoed_headers(&headers),
                            deadline: tokio::time::Instant::now() + CALLBACK_REPLY_TIMEOUT,
                        },
                    );
                    let callback = json!({"channel": "callback", "requestId": request_id, "path": path,
                        "contentEncoding": header_value(&headers, "X-Microsoft-Skype-Content-Encoding"), "body": raw_body});
                    self.forward(&callback.to_string());
                    return Ok(());
                }
                let acknowledged = send(
                    connection,
                    format!(
                        "3:::{}",
                        json!({"id": request_id, "status": 200, "headers": {}, "body": ""})
                    ),
                )
                .await;
                let body = serde_json::from_str::<Value>(&raw_body).ok();
                if self.config.forward_callbacks
                    && body
                        .as_ref()
                        .is_some_and(|body| body.get("evt").is_some_and(Value::is_number))
                {
                    let callback = json!({"channel": "callback", "requestId": request_id, "path": "", "contentEncoding": null, "body": raw_body});
                    self.forward(&callback.to_string());
                    return acknowledged;
                }
                if let Some(payload) = notification_payload(&path, body.as_ref(), now_ms()) {
                    self.forward(&payload.to_string());
                }
                acknowledged?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn answer(
        &mut self,
        connection: &mut Connection,
        reply: CallbackReply,
    ) -> Result<(), &'static str> {
        let Some(pending) = connection.pending.remove(&reply.request_id) else {
            return Ok(());
        };
        let frame = json!({"id": reply.request_id, "status": reply.status, "headers": pending.headers, "body": reply.body});
        send(connection, format!("3:::{frame}")).await
    }

    async fn send_event(
        &mut self,
        connection: &mut Connection,
        name: &str,
        args: Value,
    ) -> Result<(), &'static str> {
        self.ack_counter += 1;
        send(
            connection,
            format!(
                "5:{}+::{}",
                self.ack_counter,
                json!({"name": name, "args": args})
            ),
        )
        .await
    }

    async fn transmit_activity(
        &mut self,
        connection: &mut Connection,
        resend: bool,
    ) -> Result<(), &'static str> {
        connection.activity_due = None;
        connection.activity_resend_due = None;
        if self.output.is_closed() {
            return Err("stopped");
        }
        if !connection.ready {
            return Ok(());
        }
        let active = *self.activity.borrow();
        let label = if active { "active" } else { "inactive" };
        self.send_event(
            connection,
            "user.activity",
            json!([{"state": label, "cv": uuid::Uuid::new_v4().to_string()}]),
        )
        .await?;
        connection.sent_activity = Some(active);
        connection.activity_ack_id = self.ack_counter;
        if !resend {
            connection.activity_resend_due =
                Some(tokio::time::Instant::now() + ACTIVITY_ACK_TIMEOUT);
        }
        Ok(())
    }

    async fn register(&mut self, surl: &str) -> Result<(), String> {
        if !surl.is_empty() {
            self.surl = surl.to_owned();
        }
        let mut request = Request::with_body(
            Method::Post,
            self.registrar.clone(),
            registration_body(self.config.ringable, &self.endpoint_id, &self.surl),
        );
        request.headers.extend([
            ("X-MS-Migration".to_owned(), "True".to_owned()),
            (
                "Accept".to_owned(),
                "application/json, text/javascript".to_owned(),
            ),
        ]);
        let Ok(answer) = timeout(REGISTER_TIMEOUT, self.session.send(request, &ic3_scope())).await
        else {
            // A timed-out POST may have been accepted; do not change registrar before cleanup.
            self.registration_may_exist = true;
            return Err("registrar_timed_out".to_owned());
        };
        match answer {
            Ok(_) => {
                self.registration_may_exist = true;
                self.registered_at = Some(tokio::time::Instant::now());
                Ok(())
            }
            Err(session::Error::Api { status, .. }) => {
                if matches!(status, 401 | 403) {
                    self.force_refresh = true;
                }
                if status >= 500 || status == 408 {
                    self.registration_may_exist = true;
                }
                Err(format!("registrar_http_{status}"))
            }
            Err(_) => {
                self.registration_may_exist = true;
                Err("registrar_failed".to_owned())
            }
        }
    }

    async fn unregister(&self) {
        if !self.registration_may_exist {
            return;
        }
        let mut request = Request::get(format!("{}/{}", self.registrar, self.endpoint_id));
        request.method = Method::Delete;
        request
            .headers
            .push(("X-MS-Migration".to_owned(), "True".to_owned()));
        let _ = timeout(STOP_STEP_TIMEOUT, self.session.send(request, &ic3_scope())).await;
    }

    fn forward(&mut self, payload: &str) {
        if let Some(callback) = decode_callback(payload) {
            let _ = self.callbacks.output.send(callback);
            return;
        }
        if let Ok(event) = decode_payload(payload) {
            if let RealtimeEvent::Status(StatusEvent {
                kind: StatusKind::Error,
                detail,
            }) = &event
                && matches!(detail.as_str(), "registrar_http_401" | "registrar_http_403")
            {
                self.force_refresh = true;
            }
            let _ = self.output.send(event);
        }
    }
}

/// The operating system judges the certificate, as in a browser and in the other requests of the
/// app. A company proxy that opens TLS often has a certificate that only the system can check.
fn system_trust() -> Option<Connector> {
    static CONFIG: OnceLock<Option<Arc<rustls::ClientConfig>>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            session::ensure_crypto_provider();
            rustls::ClientConfig::with_platform_verifier()
                .inspect_err(|error| log::warn!("live connection: no system verifier: {error}"))
                .ok()
                .map(Arc::new)
        })
        .clone()
        .map(Connector::Rustls)
}

/// IPv4 first: on some networks the IPv6 address of the Trouter host takes longer than the whole connect budget to fail.
async fn open_socket(
    host: &str,
    url: &str,
) -> Result<Socket, tokio_tungstenite::tungstenite::Error> {
    let mut proxy_error = None;
    if let Some(proxy) = proxy_for(host) {
        match timeout(PROXY_TIMEOUT, connect_through(&proxy, host)).await {
            Ok(Ok(stream)) => {
                let (socket, _) =
                    client_async_tls_with_config(url, stream, None, system_trust()).await?;
                return Ok(socket);
            }
            Ok(Err(error)) => proxy_error = Some(error),
            Err(_) => {
                proxy_error = Some(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "proxy: timed out",
                ))
            }
        }
    }
    let mut addresses: Vec<std::net::SocketAddr> = match tokio::net::lookup_host((host, 443)).await
    {
        Ok(found) => found.collect(),
        Err(error) => return Err(proxy_error.unwrap_or(error).into()),
    };
    addresses.sort_by_key(|address| address.is_ipv6());
    let mut last_error = std::io::Error::new(std::io::ErrorKind::NotFound, "no address");
    for address in addresses {
        match timeout(ADDRESS_TIMEOUT, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => {
                let (socket, _) =
                    client_async_tls_with_config(url, stream, None, system_trust()).await?;
                return Ok(socket);
            }
            Ok(Err(error)) => last_error = error,
            Err(_) => {
                last_error = std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!(
                        "{} timed out",
                        if address.is_ipv6() { "IPv6" } else { "IPv4" }
                    ),
                )
            }
        }
    }
    Err(proxy_error.unwrap_or(last_error).into())
}

async fn send(connection: &mut Connection, text: String) -> Result<(), &'static str> {
    match timeout(
        SEND_TIMEOUT,
        connection.socket.send(Message::Text(text.into())),
    )
    .await
    {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err("send_failed"),
        Err(_) => Err("send_timed_out"),
    }
}

async fn close_socket(connection: &mut Connection) {
    let _ = timeout(CLOSE_TIMEOUT, connection.socket.close(None)).await;
}

fn short(text: &str) -> String {
    text.chars().take(120).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    mod drive {
        use super::super::*;
        use crate::realtime::Confirmed;
        use session::{BoxFuture, Diagnosis, OpenedTab, SessionConfig, Transport};
        use tokio::net::TcpListener;

        /// The drive loop under test never reaches the browser.
        struct NoBrowser;

        impl Transport for NoBrowser {
            fn check(&self) -> BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }
            fn open(&self, _: App, _: bool) -> BoxFuture<'_, session::Result<Option<OpenedTab>>> {
                Box::pin(async { Ok(None) })
            }
            fn wake(&self, _: App) -> BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }
            fn diagnose(
                &self,
                _apps: &'static [session::App],
            ) -> BoxFuture<'_, session::Result<Diagnosis>> {
                Box::pin(async { Ok(Diagnosis::default()) })
            }
        }

        struct Rig {
            trouter: NativeTrouter,
            connection: Connection,
            server: WebSocketStream<TcpStream>,
            liveness: Liveness,
            // Kept so the loop's channels stay open.
            _events: mpsc::UnboundedReceiver<RealtimeEvent>,
            _callbacks: mpsc::UnboundedReceiver<super::super::super::callback::TrouterCallback>,
            _replies: mpsc::UnboundedSender<CallbackReply>,
            _activity: watch::Sender<bool>,
        }

        /// A ready connection whose last frame came `quiet` ago, over a local websocket.
        async fn rig(quiet: Duration) -> Rig {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let accept = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                tokio_tungstenite::accept_async(stream).await.unwrap()
            });
            let stream = TcpStream::connect(address).await.unwrap();
            let (socket, _) = tokio_tungstenite::client_async(
                format!("ws://{address}/"),
                MaybeTlsStream::Plain(stream),
            )
            .await
            .unwrap();
            let server = accept.await.unwrap();
            let session = Session::with_transport(Arc::new(NoBrowser), SessionConfig::default())
                .await
                .unwrap();
            let (output, events) = mpsc::unbounded_channel();
            let (callback_output, callbacks) = mpsc::unbounded_channel();
            let (replies_sender, replies) = mpsc::unbounded_channel();
            let (activity_sender, activity) = watch::channel(true);
            let liveness = Liveness::checked();
            let trouter = NativeTrouter::new(
                session,
                RealtimeConfig::default(),
                address.to_string(),
                crate::endpoints::ServiceEndpoints::default().registrar,
                output,
                CallbackPipes {
                    output: callback_output,
                    replies,
                },
                activity,
                Arc::new(Notify::new()),
                liveness.clone(),
            );
            let connection = Connection {
                socket,
                token: String::new(),
                ready: true,
                last_frame: Instant::now() - quiet,
                sent_activity: Some(true),
                activity_ack_id: 0,
                activity_due: None,
                activity_resend_due: None,
                pending: HashMap::new(),
                proof_due: None,
            };
            Rig {
                trouter,
                connection,
                server,
                liveness,
                _events: events,
                _callbacks: callbacks,
                _replies: replies_sender,
                _activity: activity_sender,
            }
        }

        const REFUSED: &str = r#"0:::{"reason":"unauthorized","claims":"Bearer realm=\"\""}"#;

        #[tokio::test]
        async fn a_refused_token_ends_the_connection_and_is_refreshed() {
            for ready in [false, true] {
                let mut rig = rig(Duration::ZERO).await;
                rig.connection.ready = ready;
                rig.server.send(Message::text(REFUSED)).await.unwrap();
                let (_stop_sender, mut stop) = oneshot::channel();
                let ended = timeout(
                    Duration::from_secs(2),
                    rig.trouter.drive(rig.connection, &mut stop),
                )
                .await
                .expect("the refusal ends the connection");
                assert!(
                    matches!(ended, Ended::Lost { was_ready, reason: UNAUTHORIZED } if was_ready == ready),
                    "{ended:?}"
                );
                assert!(rig.trouter.force_refresh);
                // `run` reports the loss of a ready connection, so it is not reported twice.
                let expected = (!ready).then(|| {
                    RealtimeEvent::Status(StatusEvent {
                        kind: StatusKind::Disconnected,
                        detail: "unauthorized".to_owned(),
                    })
                });
                assert_eq!(rig._events.try_recv().ok(), expected);
                assert!(rig._events.is_empty());
            }
        }

        #[tokio::test(start_paused = true)]
        async fn a_failed_refresh_does_not_keep_skipping_the_token_caches() {
            let mut rig = rig(Duration::ZERO).await;
            let _ = rig.trouter.on_frame(&mut rig.connection, REFUSED).await;
            assert!(rig.trouter.force_refresh);
            // NoBrowser cannot supply a token.
            assert!(rig.trouter.token().await.is_err());
            assert!(!rig.trouter.force_refresh);
            // The next refusal asks again at once: no fresh token came out of the last try.
            let _ = rig.trouter.on_frame(&mut rig.connection, REFUSED).await;
            assert!(rig.trouter.force_refresh);
        }

        #[tokio::test(start_paused = true)]
        async fn a_token_refused_right_after_its_refresh_is_not_refreshed_again_at_once() {
            let mut rig = rig(Duration::ZERO).await;
            for (wait, refreshes) in [
                (Duration::ZERO, true),
                (REFUSED_REFRESH_EVERY / 2, false),
                (REFUSED_REFRESH_EVERY, true),
            ] {
                tokio::time::advance(wait).await;
                // What a finished token lookup leaves behind.
                rig.trouter.force_refresh = false;
                let refused = rig.trouter.on_frame(&mut rig.connection, REFUSED).await;
                assert_eq!(refused, Err(UNAUTHORIZED));
                assert_eq!(rig.trouter.force_refresh, refreshes, "after {wait:?}");
            }
        }

        #[tokio::test]
        async fn notification_is_forwarded_after_failed_acknowledgment() {
            let mut rig = rig(Duration::ZERO).await;
            rig.connection.socket.close(None).await.unwrap();
            let body = json!({"resourceType": "NewMessage", "resource": {
                "messagetype": "RichText/Html", "id": "177",
                "conversationLink": "https://example.test/conversations/19%3Aabc%40thread.v2"
            }});
            let frame = format!("3:::{}", json!({"id": 1, "url": "messaging", "body": body}));
            assert!(
                rig.trouter
                    .on_frame(&mut rig.connection, &frame)
                    .await
                    .is_err()
            );
            assert!(matches!(
                rig._events.try_recv(),
                Ok(RealtimeEvent::Message(_))
            ));
        }

        #[tokio::test]
        async fn message_loss_is_reported_after_a_failed_acknowledgment() {
            let mut rig = rig(Duration::ZERO).await;
            rig.connection.socket.close(None).await.unwrap();
            let loss = json!({"name": "trouter.message_loss", "args": [
                {"droppedIndicators": [{"tag": "messaging"}]}
            ]});
            let outcome = rig
                .trouter
                .on_frame(&mut rig.connection, &format!("5:::{loss}"))
                .await;
            assert!(outcome.is_err());
            assert!(matches!(
                rig._events.try_recv(),
                Ok(RealtimeEvent::Status(StatusEvent {
                    kind: StatusKind::MessageLoss,
                    ..
                }))
            ));
        }

        #[tokio::test]
        async fn a_socket_that_answers_the_probe_is_kept() {
            let Rig {
                mut trouter,
                connection,
                mut server,
                liveness,
                _events,
                _callbacks,
                _replies,
                _activity,
            } = rig(Duration::from_secs(20)).await;
            let (_stop_sender, mut stop) = oneshot::channel();
            let drive = tokio::spawn(async move { trouter.drive(connection, &mut stop).await });
            let confirm =
                tokio::spawn(async move { liveness.confirm(Duration::from_secs(10)).await });
            // The probe is the activity state, sent with an ack id; the server acknowledges it.
            let probe = server.next().await.unwrap().unwrap().into_text().unwrap();
            assert!(probe.contains("user.activity"), "{probe}");
            let id = probe[2..].split('+').next().unwrap().to_owned();
            server
                .send(Message::Text(format!("6:::{id}+[]").into()))
                .await
                .unwrap();
            assert_eq!(confirm.await.unwrap(), Confirmed::Alive);
            assert!(!drive.is_finished());
            drive.abort();
        }

        #[tokio::test]
        async fn a_recent_frame_proves_the_socket_without_a_probe() {
            let Rig {
                mut trouter,
                connection,
                server: _server,
                liveness,
                _events,
                _callbacks,
                _replies,
                _activity,
            } = rig(Duration::ZERO).await;
            let (_stop_sender, mut stop) = oneshot::channel();
            let drive = tokio::spawn(async move { trouter.drive(connection, &mut stop).await });
            assert_eq!(
                liveness.confirm(Duration::from_secs(1)).await,
                Confirmed::Alive
            );
            drive.abort();
        }

        #[tokio::test]
        async fn a_socket_that_stays_silent_is_dropped_for_a_reconnect() {
            let Rig {
                mut trouter,
                connection,
                server,
                liveness,
                _events,
                _callbacks,
                _replies,
                _activity,
            } = rig(Duration::from_secs(20)).await;
            let (_stop_sender, mut stop) = oneshot::channel();
            let started = Instant::now();
            let drive = tokio::spawn(async move { trouter.drive(connection, &mut stop).await });
            liveness.confirm(Duration::from_millis(100)).await;
            let ended = drive.await.unwrap();
            assert!(matches!(
                ended,
                Ended::Lost {
                    reason: NO_PROOF,
                    ..
                }
            ));
            assert!(started.elapsed() >= PROOF_WAIT);
            drop(server);
        }

        #[tokio::test]
        async fn wake_probe_does_not_trust_a_pre_sleep_fresh_frame() {
            let Rig {
                mut trouter,
                connection,
                mut server,
                liveness,
                _events,
                _callbacks,
                _replies,
                _activity,
            } = rig(Duration::ZERO).await;
            let (_stop_sender, mut stop) = oneshot::channel();
            let started = Instant::now();
            let drive = tokio::spawn(async move { trouter.drive(connection, &mut stop).await });
            let confirm =
                tokio::spawn(
                    async move { liveness.confirm_after_wake(Duration::from_secs(6)).await },
                );
            let probe = timeout(Duration::from_secs(2), server.next())
                .await
                .expect("wake probe must transmit even when last_frame is fresh")
                .unwrap()
                .unwrap()
                .into_text()
                .unwrap();
            assert!(probe.contains("user.activity"), "{probe}");
            // Server stays silent: must drop after PROOF_WAIT instead of returning Alive.
            let ended = drive.await.unwrap();
            assert!(matches!(
                ended,
                Ended::Lost {
                    was_ready: true,
                    reason: NO_PROOF,
                }
            ));
            assert!(started.elapsed() >= PROOF_WAIT);
            assert_eq!(confirm.await.unwrap(), Confirmed::Unconfirmed);
        }

        #[tokio::test]
        async fn wake_probe_keeps_a_healthy_socket_with_a_recent_frame() {
            let Rig {
                mut trouter,
                connection,
                mut server,
                liveness,
                _events,
                _callbacks,
                _replies,
                _activity,
            } = rig(Duration::ZERO).await;
            let (_stop_sender, mut stop) = oneshot::channel();
            let drive = tokio::spawn(async move { trouter.drive(connection, &mut stop).await });
            let confirm =
                tokio::spawn(
                    async move { liveness.confirm_after_wake(Duration::from_secs(5)).await },
                );
            let probe = timeout(Duration::from_secs(2), server.next())
                .await
                .expect("wake probe must send a real round-trip frame")
                .unwrap()
                .unwrap()
                .into_text()
                .unwrap();
            let id = probe[2..].split('+').next().unwrap().to_owned();
            server
                .send(Message::Text(format!("6:::{id}+[]").into()))
                .await
                .unwrap();
            assert_eq!(confirm.await.unwrap(), Confirmed::Alive);
            assert!(!drive.is_finished());
            drive.abort();
        }

        struct StuckBrowser {
            entered: Arc<Notify>,
        }

        impl Transport for StuckBrowser {
            fn check(&self) -> BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }
            fn open(&self, _: App, _: bool) -> BoxFuture<'_, session::Result<Option<OpenedTab>>> {
                let entered = self.entered.clone();
                Box::pin(async move {
                    entered.notify_one();
                    std::future::pending().await
                })
            }
            fn wake(&self, _: App) -> BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }
            fn diagnose(
                &self,
                _apps: &'static [session::App],
            ) -> BoxFuture<'_, session::Result<Diagnosis>> {
                Box::pin(async { Ok(Diagnosis::default()) })
            }
        }

        #[tokio::test]
        async fn dropping_stop_during_connect_exits_cleanly_without_panicking() {
            let entered = Arc::new(Notify::new());
            let session = Session::with_transport(
                Arc::new(StuckBrowser {
                    entered: entered.clone(),
                }),
                SessionConfig::default(),
            )
            .await
            .unwrap();
            let (output, _events) = mpsc::unbounded_channel();
            let (callback_output, _callbacks) = mpsc::unbounded_channel();
            let (_replies_sender, replies) = mpsc::unbounded_channel();
            let (_activity_sender, activity) = watch::channel(true);
            let trouter = NativeTrouter::new(
                session,
                RealtimeConfig::default(),
                "127.0.0.1:0".to_owned(),
                String::new(),
                output,
                CallbackPipes {
                    output: callback_output,
                    replies,
                },
                activity,
                Arc::new(Notify::new()),
                Liveness::checked(),
            );
            let (stop_sender, stop_receiver) = oneshot::channel();
            let task = tokio::spawn(trouter.run(stop_receiver));
            entered.notified().await;
            // Drop only `stop_sender` (keeping `_events` alive) to specifically exercise the
            // `done = &mut stop => Err(RecvError)` branch during `connect()`.
            drop(stop_sender);
            let joined = timeout(Duration::from_secs(2), task)
                .await
                .expect("run exited promptly");
            assert!(joined.is_ok(), "run must not panic: {joined:?}");
        }

        #[tokio::test(start_paused = true)]
        async fn a_token_lookup_that_never_ends_is_tried_again() {
            let entered = Arc::new(Notify::new());
            let session = Session::with_transport(
                Arc::new(StuckBrowser {
                    entered: entered.clone(),
                }),
                SessionConfig::default(),
            )
            .await
            .unwrap();
            let (output, mut events) = mpsc::unbounded_channel();
            let (callback_output, _callbacks) = mpsc::unbounded_channel();
            let (_replies_sender, replies) = mpsc::unbounded_channel();
            let (_activity_sender, activity) = watch::channel(true);
            let trouter = NativeTrouter::new(
                session,
                RealtimeConfig::default(),
                "127.0.0.1:0".to_owned(),
                String::new(),
                output,
                CallbackPipes {
                    output: callback_output,
                    replies,
                },
                activity,
                Arc::new(Notify::new()),
                Liveness::checked(),
            );
            let (_stop_sender, stop_receiver) = oneshot::channel();
            let _task = tokio::spawn(trouter.run(stop_receiver));
            entered.notified().await;
            timeout(TOKEN_TIMEOUT + MAX_BACKOFF, entered.notified())
                .await
                .expect("a second lookup");
            assert!(events.try_recv().is_ok(), "the app hears about the failure");
        }

        /// Refuses every token lookup and counts them.
        struct RefusedLogin {
            detail: &'static str,
            lookups: mpsc::UnboundedSender<tokio::time::Instant>,
        }

        impl Transport for RefusedLogin {
            fn check(&self) -> BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }
            fn open(&self, _: App, _: bool) -> BoxFuture<'_, session::Result<Option<OpenedTab>>> {
                let _ = self.lookups.send(tokio::time::Instant::now());
                Box::pin(async { Err(session::Error::LoginRequired(self.detail.to_owned())) })
            }
            fn wake(&self, _: App) -> BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }
            fn diagnose(
                &self,
                _apps: &'static [session::App],
            ) -> BoxFuture<'_, session::Result<Diagnosis>> {
                Box::pin(async { Ok(Diagnosis::default()) })
            }
        }

        /// Runs a client whose login is refused with `detail`.
        async fn run_refused(
            detail: &'static str,
            outlast_refused_login: bool,
        ) -> (
            tokio::task::JoinHandle<()>,
            mpsc::UnboundedReceiver<tokio::time::Instant>,
            oneshot::Sender<oneshot::Sender<()>>,
            Rig,
        ) {
            let mut rig = rig(Duration::ZERO).await;
            let (lookups, seen) = mpsc::unbounded_channel();
            rig.trouter.session = Session::with_transport(
                Arc::new(RefusedLogin { detail, lookups }),
                SessionConfig::default(),
            )
            .await
            .unwrap();
            rig.trouter.config.outlast_refused_login = outlast_refused_login;
            let spare = self::rig(Duration::ZERO).await;
            let client = std::mem::replace(&mut rig.trouter, spare.trouter);
            let (stop, stop_receiver) = oneshot::channel();
            (tokio::spawn(client.run(stop_receiver)), seen, stop, rig)
        }

        #[tokio::test(start_paused = true)]
        async fn a_refused_login_is_tried_again_until_the_client_stops() {
            let (task, mut lookups, stop, rig) = run_refused("sign in again", true).await;
            let first = lookups.recv().await.unwrap();
            let second = lookups.recv().await.unwrap();
            assert!(second - first >= MAX_BACKOFF, "{:?}", second - first);
            // A call waits for the socket: the client tries at once.
            tokio::time::sleep(Duration::from_secs(1)).await;
            rig.liveness.confirm(Duration::from_secs(1)).await;
            let third = lookups.recv().await.unwrap();
            assert!(third - second < MAX_BACKOFF, "{:?}", third - second);
            let (done, stopped) = oneshot::channel();
            stop.send(done).unwrap();
            stopped.await.unwrap();
            task.await.unwrap();
        }

        #[tokio::test(start_paused = true)]
        async fn a_refused_login_ends_the_client_when_waiting_is_off_or_useless() {
            for (detail, outlast) in [("sign in again", false), ("AADSTS9002332", true)] {
                let (task, mut lookups, _stop, _rig) = run_refused(detail, outlast).await;
                timeout(MAX_BACKOFF / 2, task)
                    .await
                    .expect("the client ends")
                    .unwrap();
                assert!(lookups.recv().await.is_some());
                assert!(lookups.recv().await.is_none(), "{detail}: tried again");
            }
        }

        #[tokio::test(start_paused = true)]
        async fn a_timed_out_registration_keeps_its_cleanup_obligation() {
            let mut rig = rig(Duration::ZERO).await;
            rig.trouter.session = Session::with_transport(
                Arc::new(StuckBrowser {
                    entered: Arc::new(Notify::new()),
                }),
                SessionConfig::default(),
            )
            .await
            .unwrap();
            assert_eq!(
                rig.trouter.register("https://example.test/").await,
                Err("registrar_timed_out".to_owned())
            );
            assert!(rig.trouter.registration_may_exist);
            assert!(rig.trouter.registered_at.is_none());
        }

        #[tokio::test]
        async fn a_stopped_receiver_prevents_an_activity_send() {
            let Rig {
                mut trouter,
                mut connection,
                _events,
                ..
            } = rig(Duration::ZERO).await;
            drop(_events);
            assert_eq!(
                trouter.transmit_activity(&mut connection, false).await,
                Err("stopped")
            );
        }

        #[tokio::test]
        async fn drive_returns_lost_when_websocket_send_fails() {
            let Rig {
                mut trouter,
                mut connection,
                server: _server,
                liveness: _liveness,
                _events,
                _callbacks,
                _replies,
                _activity,
            } = rig(Duration::ZERO).await;
            // Closing the client sink makes subsequent `send()` calls fail with AlreadyClosed
            // while the peer keeps the connection open (so `socket.next()` stays pending).
            let _ = connection.socket.close(None).await;
            let resend = trouter.resend.clone();
            let (_stop_sender, mut stop) = oneshot::channel();
            let drive = tokio::spawn(async move { trouter.drive(connection, &mut stop).await });
            resend.notify_one();
            let ended = timeout(Duration::from_secs(2), drive)
                .await
                .expect("drive exited promptly")
                .unwrap();
            assert!(
                matches!(
                    ended,
                    Ended::Lost {
                        was_ready: true,
                        reason: "send_failed"
                    }
                ),
                "{ended:?}"
            );
        }

        #[tokio::test(start_paused = true)]
        async fn failed_registration_renewal_reconnects_a_ready_socket() {
            let mut rig = rig(Duration::ZERO).await;
            rig.trouter.registered_at = Some(tokio::time::Instant::now());
            tokio::time::advance(REREGISTER_AFTER).await;
            let (_stop_sender, mut stop) = oneshot::channel();
            // NoBrowser cannot supply a token when the next ping renews the registration.
            let ended = timeout(
                PING_EVERY * 2 + SessionConfig::default().token_wait,
                rig.trouter.drive(rig.connection, &mut stop),
            )
            .await;
            assert_eq!(
                rig._events.try_recv().unwrap(),
                RealtimeEvent::Status(StatusEvent {
                    kind: StatusKind::Error,
                    detail: "registrar_failed".to_owned(),
                })
            );
            assert!(matches!(
                ended.expect("renewal failure should end the connection"),
                Ended::Lost {
                    was_ready: true,
                    reason: "reregister_failed",
                }
            ));
            assert!(rig._events.is_empty());
        }

        async fn start_mock_cdp() -> String {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    tokio::spawn(async move {
                        let mut peek = [0u8; 16];
                        let Ok(count) = stream.peek(&mut peek).await else {
                            return;
                        };
                        if !peek[..count].starts_with(b"GET /json") {
                            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                                return;
                            };
                            while let Some(Ok(Message::Text(text))) = ws.next().await {
                                let call: Value = serde_json::from_str(text.as_str()).unwrap();
                                let expression =
                                    call["params"]["expression"].as_str().unwrap_or("");
                                // `access_token` evaluates `return token;`; registrar calls use batch fetch (`results`).
                                let value = if expression.contains("return token;") {
                                    json!("dummy-test-token")
                                } else {
                                    json!({"results": [{"status": 200, "body": {}}]})
                                };
                                let answer = json!({
                                    "id": call["id"],
                                    "result": {"result": {"type": "object", "value": value}}
                                });
                                if ws
                                    .send(Message::Text(answer.to_string().into()))
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            return;
                        }
                        let mut discard = [0u8; 1024];
                        let _ = stream.read(&mut discard).await;
                        let body = json!([{
                            "type": "page",
                            "url": "https://teams.cloud.microsoft/v2/",
                            "webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}/devtools/page/0")
                        }])
                        .to_string();
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(response.as_bytes()).await;
                    });
                }
            });
            format!("http://127.0.0.1:{port}")
        }

        async fn handshake_trouter(server: &mut WebSocketStream<TcpStream>, surl: &str) {
            server.send(Message::Text("1::".into())).await.unwrap();
            let auth = timeout(Duration::from_secs(2), server.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .into_text()
                .unwrap();
            assert!(auth.contains("user.authenticate"), "{auth}");
            let connected = json!({"name": "trouter.connected", "args": [{"surl": surl}]});
            server
                .send(Message::Text(format!("5:::{connected}").into()))
                .await
                .unwrap();
            let activity = timeout(Duration::from_secs(2), server.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .into_text()
                .unwrap();
            assert!(activity.contains("user.activity"), "{activity}");
        }

        async fn next_status(events: &mut mpsc::UnboundedReceiver<RealtimeEvent>) -> StatusEvent {
            timeout(Duration::from_secs(10), async {
                loop {
                    if let Some(RealtimeEvent::Status(status)) = events.recv().await {
                        return status;
                    }
                }
            })
            .await
            .expect("expected status event")
        }

        async fn spawn_e2e_trouter() -> (
            TcpListener,
            Liveness,
            mpsc::UnboundedReceiver<RealtimeEvent>,
            oneshot::Sender<oneshot::Sender<()>>,
            tokio::task::JoinHandle<()>,
        ) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let cdp = start_mock_cdp().await;
            let session = Session::connect_with(&cdp, SessionConfig::default())
                .await
                .unwrap();
            let (output, events) = mpsc::unbounded_channel();
            let (callback_output, _callbacks) = mpsc::unbounded_channel();
            let (_replies_sender, replies) = mpsc::unbounded_channel();
            let (_activity_sender, activity) = watch::channel(true);
            let liveness = Liveness::checked();
            let config = RealtimeConfig {
                discover_host: false,
                native: true,
                ..RealtimeConfig::default()
            };
            let mut trouter = NativeTrouter::new(
                session,
                config,
                address.to_string(),
                // Trusted origin so `session::batch` sends the mocked registrar POST through CDP.
                "https://teams.microsoft.com/registrar/prod/V2/registrations".to_owned(),
                output,
                CallbackPipes {
                    output: callback_output,
                    replies,
                },
                activity,
                Arc::new(Notify::new()),
                liveness.clone(),
            );
            trouter.test_plain_ws = true;
            let (stop_tx, stop_rx) = oneshot::channel();
            let task = tokio::spawn(trouter.run(stop_rx));
            (listener, liveness, events, stop_tx, task)
        }

        #[tokio::test]
        async fn e2e_wake_reconnects_dead_socket_with_fresh_frame_in_proof_wait_and_zero_backoff() {
            let (listener, liveness, mut events, stop_tx, task) = spawn_e2e_trouter().await;

            let (stream1, _) = timeout(Duration::from_secs(5), listener.accept())
                .await
                .unwrap_or_else(|_| panic!("socket #1 accepted (events: {:?})", events.try_recv()))
                .unwrap();
            let mut server1 = tokio_tungstenite::accept_async(stream1).await.unwrap();
            handshake_trouter(&mut server1, "https://example.test/s1").await;
            assert_eq!(next_status(&mut events).await.kind, StatusKind::Connected);

            // Send a frame right before the simulated wake so `last_frame` is fresh (0 s ago).
            server1.send(Message::Text("2::".into())).await.unwrap();
            let pong = timeout(Duration::from_secs(2), server1.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .into_text()
                .unwrap();
            assert_eq!(pong, "2::");

            // Trigger wake probe while socket #1 stays completely silent.
            let started = Instant::now();
            let probe_liveness = liveness.clone();
            let confirm = tokio::spawn(async move {
                probe_liveness
                    .confirm_after_wake(Duration::from_secs(12))
                    .await
            });

            let probe = timeout(Duration::from_secs(2), server1.next())
                .await
                .expect("wake probe must transmit even with a fresh last_frame")
                .unwrap()
                .unwrap()
                .into_text()
                .unwrap();
            assert!(probe.contains("user.activity"), "{probe}");

            let disconnected = next_status(&mut events).await;
            assert_eq!(disconnected.kind, StatusKind::Disconnected);
            assert_eq!(disconnected.detail, NO_PROOF);
            let disconnected_at = started.elapsed();
            assert!(
                disconnected_at >= PROOF_WAIT,
                "disconnected too early: {disconnected_at:?}"
            );
            assert!(
                disconnected_at < PROOF_WAIT + Duration::from_secs(4),
                "disconnected too late: {disconnected_at:?}"
            );

            // Socket #2 must connect immediately with zero backoff.
            let (stream2, _) = timeout(Duration::from_secs(3), listener.accept())
                .await
                .expect("socket #2 accepted immediately")
                .unwrap();
            assert!(
                started.elapsed() < disconnected_at + Duration::from_secs(2),
                "reconnect should skip backoff: disconnected={disconnected_at:?}, total={:?}",
                started.elapsed()
            );
            let mut server2 = tokio_tungstenite::accept_async(stream2).await.unwrap();
            handshake_trouter(&mut server2, "https://example.test/s2").await;
            assert_eq!(next_status(&mut events).await.kind, StatusKind::Connected);
            assert_eq!(confirm.await.unwrap(), Confirmed::Reconnected);

            let (done_tx, done_rx) = oneshot::channel();
            let _ = stop_tx.send(done_tx);
            let _ = timeout(Duration::from_secs(5), done_rx).await;
            let _ = timeout(Duration::from_secs(5), task).await;
        }

        #[tokio::test]
        async fn e2e_wake_keeps_healthy_socket_with_fresh_frame_without_reconnect() {
            let (listener, liveness, mut events, stop_tx, task) = spawn_e2e_trouter().await;

            let (stream1, _) = timeout(Duration::from_secs(5), listener.accept())
                .await
                .unwrap_or_else(|_| panic!("socket #1 accepted (events: {:?})", events.try_recv()))
                .unwrap();
            let mut server1 = tokio_tungstenite::accept_async(stream1).await.unwrap();
            handshake_trouter(&mut server1, "https://example.test/s1").await;
            assert_eq!(next_status(&mut events).await.kind, StatusKind::Connected);

            server1.send(Message::Text("2::".into())).await.unwrap();
            let _ = timeout(Duration::from_secs(2), server1.next())
                .await
                .unwrap();

            let probe_liveness = liveness.clone();
            let confirm = tokio::spawn(async move {
                probe_liveness
                    .confirm_after_wake(Duration::from_secs(5))
                    .await
            });

            let probe = timeout(Duration::from_secs(2), server1.next())
                .await
                .expect("wake probe must send a round-trip frame")
                .unwrap()
                .unwrap()
                .into_text()
                .unwrap();
            assert!(probe.contains("user.activity"), "{probe}");
            let id = probe[2..].split('+').next().unwrap().to_owned();
            server1
                .send(Message::Text(format!("6:::{id}+[]").into()))
                .await
                .unwrap();

            assert_eq!(confirm.await.unwrap(), Confirmed::Alive);
            assert!(
                events.try_recv().is_err(),
                "healthy socket must not disconnect or emit error"
            );
            assert!(
                timeout(Duration::from_millis(200), listener.accept())
                    .await
                    .is_err(),
                "healthy socket must not open a second connection"
            );

            let (done_tx, done_rx) = oneshot::channel();
            let _ = stop_tx.send(done_tx);
            let _ = timeout(Duration::from_secs(5), done_rx).await;
            let _ = timeout(Duration::from_secs(5), task).await;
        }
    }

    #[test]
    fn frames_split_into_type_and_data() {
        assert_eq!(
            parse_frame("1::"),
            Some(Frame {
                kind: '1',
                data: ""
            })
        );
        assert_eq!(
            parse_frame("5:3+::{\"a\":1}"),
            Some(Frame {
                kind: '5',
                data: "{\"a\":1}"
            })
        );
        assert_eq!(
            parse_frame("3:::{\"x\":\"a:b\"}"),
            Some(Frame {
                kind: '3',
                data: "{\"x\":\"a:b\"}"
            })
        );
        assert_eq!(parse_frame("garbage"), None);
        assert_eq!(parse_frame("12::"), None);
    }

    #[test]
    fn the_socket_url_carries_the_endpoint_and_encoded_client_info() {
        let url = socket_url("go-eu.trouter.teams.microsoft.com", "ep-1", "cor-1", 42);
        assert!(
            url.starts_with("wss://go-eu.trouter.teams.microsoft.com/v4/c?tc=%7B%22cv%22"),
            "{url}"
        );
        assert!(
            url.ends_with("&timeout=40&epid=ep-1&ccid=&cor_id=cor-1&con_num=42_0"),
            "{url}"
        );
    }

    #[test]
    fn ringable_registration_uses_the_calling_app() {
        let calling = registration_body(true, "ep", "https://surl/");
        assert_eq!(calling["clientDescription"]["appId"], "SkypeSpacesWeb");
        assert_eq!(calling["clientDescription"]["productContext"], "");
        let worker = registration_body(false, "ep", "https://surl/");
        assert_eq!(
            worker["clientDescription"]["templateKey"],
            "TeamsCDLWebWorker_2.6"
        );
        assert!(worker["clientDescription"].get("productContext").is_none());
        assert_eq!(worker["transports"]["TROUTER"][0]["path"], "https://surl/");
    }

    #[test]
    fn callback_replies_echo_chain_request_and_correlation() {
        let echoed = echoed_headers(
            &json!({"x-microsoft-skype-chain-id": "c", "Trouter-Request": "r", "ms-cv": "abc", "Other": "o"}),
        );
        assert_eq!(
            echoed,
            json!({"X-Microsoft-Skype-Chain-ID": "c", "trouter-request": "r", "MS-CV": "abc.0"})
        );
    }

    #[test]
    fn request_paths_drop_the_forwarding_prefix() {
        assert_eq!(request_path("/v4/f/abc123/messaging"), "messaging");
        assert_eq!(request_path("/v4/f/abc/callAgent/x/y"), "callAgent/x/y");
        assert_eq!(request_path("messaging"), "messaging");
    }

    #[test]
    fn a_message_notification_becomes_the_page_event() {
        let body = json!({"resourceType": "NewMessage", "resource": {"messagetype": "RichText/Html", "id": "177",
            "conversationLink": "https://emea.ng.msg.teams.microsoft.com/v1/users/ME/conversations/19%3Aabc%40thread.v2"}});
        let payload = notification_payload("messaging", Some(&body), 5).unwrap();
        assert_eq!(payload["eventKind"], "new_message");
        assert_eq!(payload["conversationId"], "19:abc@thread.v2");
        assert_eq!(payload["messageId"], "177");
        assert!(matches!(
            decode_payload(&payload.to_string()),
            Ok(RealtimeEvent::Message(_))
        ));
    }

    #[test]
    fn a_changed_chat_brings_its_suggested_replies() {
        let update = |properties: Value| {
            let body = json!({"resourceType": "ConversationUpdate",
                "resource": {"id": "19:abc@thread.v2", "properties": properties}});
            let payload = notification_payload("messaging", Some(&body), 5).unwrap();
            decode_payload(&payload.to_string()).unwrap()
        };
        let RealtimeEvent::SuggestedReplies(event) =
            update(json!({"quickReplyAugmentation": "{\"suggestedActivities\":[]}"}))
        else {
            panic!("the suggestions are read");
        };
        assert_eq!(event.conversation_id, "19:abc@thread.v2");
        assert_eq!(event.augmentation, "{\"suggestedActivities\":[]}");
        assert!(matches!(update(json!({})), RealtimeEvent::Message(_)));
    }

    #[test]
    fn typing_names_the_sender() {
        let body = json!({"resourceType": "NewMessage", "resource": {"messagetype": "Control/Typing", "imdisplayname": "Ada",
            "from": "https://x/v1/users/ME/contacts/8:orgid:0a1b2c3d-0000-0000-0000-000000000000", "conversationLink": "conversations/19:t@thread.v2"}});
        let payload = notification_payload("messaging", Some(&body), 5).unwrap();
        assert_eq!(payload["eventKind"], "typing");
        assert_eq!(payload["typing"], "start");
        assert_eq!(payload["senderId"], "0a1b2c3d-0000-0000-0000-000000000000");
        assert_eq!(payload["senderName"], "Ada");
        assert!(payload["messageId"].is_null());
    }

    #[test]
    fn the_system_judges_the_certificate_of_the_live_connection() {
        assert!(matches!(system_trust(), Some(Connector::Rustls(_))));
    }

    #[test]
    fn presence_keeps_entries_with_an_availability() {
        let body = json!({"presence": [{"mri": "8:orgid:a", "presence": {"availability": "Available", "activity": "Available"}}, {"mri": "8:orgid:b"}]});
        let payload = notification_payload("unifiedPresenceService", Some(&body), 5).unwrap();
        assert_eq!(payload["entries"].as_array().unwrap().len(), 1);
        assert!(
            notification_payload("unifiedPresenceService", Some(&json!({"presence": []})), 5)
                .is_none()
        );
    }
}
