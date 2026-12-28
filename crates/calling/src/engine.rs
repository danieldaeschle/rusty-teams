use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chatsvc::sounds::RingtoneCallType;
use chatsvc::{
    CallbackReplier, Confirmed, InstanceNames, Liveness, Realtime, RealtimeConfig, RealtimeEvent,
    StatusEvent, TrouterCallback, TrouterEndpoint,
};
use session::Session;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::call::{AcceptMode, CallOptions, CallSpec, IncomingCall, Plan};
use crate::control::{CallControl, CallHandle, call_channel};
use crate::devices::DeviceChoice;
use crate::end::EndKind;
use crate::error::{Error, Result};
use crate::mic_processing::MicSettings;
use crate::push::{CallNotification, Caller, PushEvent, decode_push};
use crate::relay::{DEFAULT_RELAY_HOST, RelayCache};
use crate::ring::RING_TIMEOUT;
use crate::signaling::{
    AttachRequest, Attached, LeaveReason, MeetingTarget, Participant, SelfIdentity, Signaling,
    TenantRouting, fetch_self,
};
use crate::timeline::Timeline;
use crate::trouter_events::{
    CallEvent, CallbackLinks, acceptance_acknowledgement, callback_call_id, classify, decode_body,
    is_acceptance_callback,
};

const ENDPOINT_WAIT: Duration = Duration::from_secs(30);
const PRESENCE_SUFFIX: &str = "unifiedPresenceService";
const SEEN_WINDOW: Duration = Duration::from_secs(120);
const RING_ID_START: u64 = 1;
/// Extra grace beyond `RING_TIMEOUT` before a ring task cleans itself up if Teams
/// never delivers an `End` callback and no command drops it.
const RING_TASK_GRACE: Duration = Duration::from_secs(30);
pub const TRACE_ENV: &str = "CALLING_TRACE";

pub fn calling_instance_names() -> InstanceNames {
    InstanceNames {
        global: "__callingTrouter".into(),
        binding: "__callingRealtime".into(),
        endpoint_storage_key: "__callingEpid".into(),
    }
}

/// The proof wait (4 s) plus an immediate reconnect: token, socket, handshake and registrar.
/// Past it the call joins anyway.
const CALLBACK_SOCKET_WAIT: Duration = Duration::from_secs(12);
/// The new address reaches the engine through the event pump, just after the proof.
const ENDPOINT_SWITCH_WAIT: Duration = Duration::from_secs(2);

fn log_calling_endpoints(endpoints: &chatsvc::endpoints::ServiceEndpoints) {
    let line = format!(
        "calling: trouter host {}, registrar host {}, conversation {}",
        endpoints
            .trouter_host
            .as_deref()
            .unwrap_or(chatsvc::realtime::DEFAULT_TROUTER_HOST),
        chatsvc::endpoints::registrar_host(&endpoints.registrar),
        endpoints.conversation_service_url
    );
    log::info!("{line}");
}

pub fn calling_realtime_config(ringable: bool, instance: InstanceNames) -> RealtimeConfig {
    RealtimeConfig {
        instance,
        forward_callbacks: true,
        ringable,
        outlast_refused_login: true,
        ..RealtimeConfig::default()
    }
}

pub fn personal_calling_realtime_config(ringable: bool, instance: InstanceNames) -> RealtimeConfig {
    RealtimeConfig {
        instance,
        forward_callbacks: true,
        ringable,
        host: Some(chatsvc::realtime::PERSONAL_TROUTER_HOST.to_owned()),
        default_host: chatsvc::realtime::PERSONAL_TROUTER_HOST.to_owned(),
        ..RealtimeConfig::personal()
    }
}

pub(crate) fn callback_base(trouter_uri: &str) -> String {
    let trimmed = trouter_uri
        .strip_suffix(PRESENCE_SUFFIX)
        .unwrap_or(trouter_uri)
        .trim_end_matches('/');
    format!("{trimmed}/")
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub ringable: bool,
    /// When true, use personal Teams Free calling (`cpconv`, `edge.skype.com/trap/tokens`,
    /// `X-Skypetoken` via `PersonalCookieTransport`).
    pub personal: bool,
    /// The app sends an explicit background choice, even when effects are off.
    pub wait_for_background: bool,
    pub routing: TenantRouting,
    pub relay_host: String,
    pub trace: bool,
    pub dump_dir: Option<std::path::PathBuf>,
    /// Page globals of the Trouter client; a second engine in the same tab needs its own.
    pub instance: InstanceNames,
}

const KEPT_CALL_DUMPS: usize = 5;

fn next_call_dump_dir(base: &std::path::Path) -> std::path::PathBuf {
    let mut earlier: Vec<std::path::PathBuf> = std::fs::read_dir(base)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    earlier.sort();
    for old in earlier
        .iter()
        .take((earlier.len() + 1).saturating_sub(KEPT_CALL_DUMPS))
    {
        let _ = std::fs::remove_dir_all(old);
    }
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    base.join(format!("{:015}", started.as_millis()))
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            ringable: true,
            personal: false,
            wait_for_background: false,
            routing: TenantRouting::default(),
            relay_host: DEFAULT_RELAY_HOST.to_owned(),
            trace: std::env::var_os(TRACE_ENV).is_some(),
            dump_dir: None,
            instance: calling_instance_names(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IncomingRing {
    pub ring_id: u64,
    pub caller: Caller,
    pub thread_id: Option<String>,
    pub message_id: Option<String>,
    pub video: bool,
    pub is_group: bool,
    pub subject: Option<String>,
    pub call_type: RingtoneCallType,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EngineEvent {
    Incoming(IncomingRing),
    RingEnded {
        ring_id: u64,
        kind: EndKind,
        answered_by: Option<String>,
    },
    /// The calling Trouter socket changed state, with the reason it gave, for the diagnostics
    /// log: a dead callback socket leaves a join on "Joining" (#363).
    CallbackSocket(StatusEvent),
}

enum RingCommand {
    Accept {
        mode: AcceptMode,
        concurrent: bool,
        answer: oneshot::Sender<Option<CallHandle>>,
    },
    Decline,
    Drop,
}

struct Route {
    sender: mpsc::UnboundedSender<TrouterCallback>,
    acceptance_reply: String,
}

struct CallbackEndpoint {
    announced: watch::Sender<TrouterEndpoint>,
    recovery: watch::Sender<()>,
}

impl CallbackEndpoint {
    fn new(endpoint: TrouterEndpoint) -> Self {
        Self {
            announced: watch::channel(endpoint).0,
            recovery: watch::channel(()).0,
        }
    }

    fn announce(&self, endpoint: TrouterEndpoint) {
        self.announced.send_replace(endpoint);
        self.recovery.send_replace(());
    }

    fn message_loss(&self) {
        // Repair subscriptions, but don't release a probe waiting for a new socket.
        self.recovery.send_replace(());
    }

    fn links(&self, call_id: &str) -> CallbackLinks {
        let base = callback_base(&self.announced.borrow().trouter_uri);
        CallbackLinks::new(&base, call_id)
    }
}

pub(crate) struct Inner {
    pub(crate) session: Session,
    pub(crate) poll_session: Session,
    pub(crate) config: EngineConfig,
    pub(crate) identity: SelfIdentity,
    pub(crate) gate: Arc<tokio::sync::Mutex<()>>,
    pub(crate) relay: RelayCache,
    pub(crate) conversation_service_url: String,
    endpoint: CallbackEndpoint,
    liveness: Liveness,
    realtime_retry: Option<Arc<tokio::sync::Notify>>,
    routes: Mutex<HashMap<String, Route>>,
    rings: Mutex<HashMap<u64, mpsc::UnboundedSender<RingCommand>>>,
    seen: Mutex<HashMap<(String, String), Instant>>,
    next_ring_id: AtomicU64,
    default_camera: Mutex<DeviceChoice>,
    default_mic: Mutex<MicSettings>,
    runtime: tokio::runtime::Handle,
    events: mpsc::UnboundedSender<EngineEvent>,
    recovery: broadcast::Sender<&'static str>,
    stopped: watch::Sender<bool>,
    stop: Mutex<Option<oneshot::Sender<()>>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl Inner {
    /// The callbacks of a personal call arrive through its page, which must not navigate from the
    /// first ring to the end of the call. A work call has a socket of its own.
    pub(crate) fn hold_page(&self) -> Option<session::TabHold> {
        self.config
            .personal
            .then(|| self.session.hold_tab(session::App::Personal))
    }

    pub(crate) fn endpoint(&self) -> TrouterEndpoint {
        self.endpoint.announced.borrow().clone()
    }

    pub(crate) fn callback_changes(&self) -> watch::Receiver<()> {
        self.endpoint.recovery.subscribe()
    }

    pub(crate) fn announce_endpoint(&self, endpoint: TrouterEndpoint) {
        self.endpoint.announce(endpoint);
    }

    /// A half-open socket would swallow the media answer, both on join and on ICE restart.
    pub(crate) async fn probe_callback_socket(&self) -> Confirmed {
        let mut endpoints = self.endpoint.announced.subscribe();
        let outcome = self.liveness.confirm(CALLBACK_SOCKET_WAIT).await;
        if outcome == Confirmed::Reconnected {
            // The socket proves itself just before the event pump installs its new URL.
            let _ = timeout(ENDPOINT_SWITCH_WAIT, endpoints.changed()).await;
        }
        outcome
    }

    pub(crate) async fn confirm_callback_socket(&self) -> String {
        let before = self.endpoint().trouter_uri;
        let started = Instant::now();
        let label = match self.probe_callback_socket().await {
            Confirmed::Alive => "answered",
            Confirmed::Unsupported => "in-page socket, not checked",
            Confirmed::Unconfirmed => "no answer and no new socket, joining anyway",
            Confirmed::Reconnected => {
                if self.endpoint().trouter_uri == before {
                    "silent, reconnected, address unchanged"
                } else {
                    "silent, reconnected, new address"
                }
            }
        };
        format!("{label} in {} ms", started.elapsed().as_millis())
    }

    pub(crate) fn register_route(
        &self,
        links: &CallbackLinks,
    ) -> mpsc::UnboundedReceiver<TrouterCallback> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let route = Route {
            sender,
            acceptance_reply: acceptance_acknowledgement(links).to_string(),
        };
        self.routes
            .lock()
            .expect("routes lock")
            .insert(links.call_id().to_owned(), route);
        receiver
    }

    pub(crate) fn unregister_route(&self, call_id: &str) {
        self.routes.lock().expect("routes lock").remove(call_id);
    }

    pub(crate) fn refresh_route(&self, call_id: &str) -> CallbackLinks {
        let links = self.endpoint.links(call_id);
        if let Some(route) = self.routes.lock().expect("routes lock").get_mut(call_id) {
            route.acceptance_reply = acceptance_acknowledgement(&links).to_string();
        }
        links
    }

    pub(crate) fn own_mri(&self) -> String {
        if self.config.personal {
            if self.identity.object_id.starts_with("8:") {
                self.identity.object_id.clone()
            } else if let Some(rest) = self.identity.object_id.strip_prefix("live:") {
                format!("8:live:{rest}")
            } else {
                format!("8:live:{}", self.identity.object_id)
            }
        } else {
            format!("8:orgid:{}", self.identity.object_id)
        }
    }

    pub(crate) fn participant(&self, participant_id: &str) -> Participant {
        Participant {
            mri: self.own_mri(),
            display_name: self.identity.display_name.clone(),
            endpoint_id: self.endpoint().endpoint_id,
            participant_id: participant_id.to_owned(),
            language_id: "en-gb".into(),
        }
    }

    pub(crate) fn callback_links(&self) -> CallbackLinks {
        self.endpoint.links(&uuid::Uuid::new_v4().to_string())
    }

    pub(crate) fn signaling(&self, timeline: Timeline) -> Signaling {
        if self.config.personal {
            Signaling::with_personal(
                self.session.clone(),
                self.poll_session.clone(),
                self.config.routing.clone(),
                timeline,
            )
        } else {
            Signaling::with_epconv(
                self.session.clone(),
                self.poll_session.clone(),
                self.config.routing.clone(),
                timeline,
                self.conversation_service_url.clone(),
            )
        }
    }

    pub(crate) fn call_options(&self) -> CallOptions {
        CallOptions {
            relay_host: self.config.relay_host.clone(),
            routing: self.config.routing.clone(),
            trace: self.config.trace,
            sdp_dump_dir: self.config.dump_dir.as_deref().map(next_call_dump_dir),
            camera: self
                .default_camera
                .lock()
                .expect("default camera lock")
                .clone(),
            mic: *self.default_mic.lock().expect("default mic lock"),
            ..CallOptions::default()
        }
    }

    fn route(&self, callback: TrouterCallback, replier: &CallbackReplier) {
        let Some(call_id) = callback_call_id(&callback.path) else {
            replier.reply(callback.request_id, 200, "");
            return;
        };
        let route = self
            .routes
            .lock()
            .expect("routes lock")
            .get(&call_id)
            .map(|route| {
                let reply = if is_acceptance_callback(&callback.path) {
                    route.acceptance_reply.clone()
                } else {
                    String::new()
                };
                (route.sender.clone(), reply)
            });
        match route {
            Some((sender, reply)) => {
                replier.reply(callback.request_id, 200, reply);
                let _ = sender.send(callback);
            }
            None => replier.reply(callback.request_id, 200, ""),
        }
    }

    fn already_seen(&self, notification: &CallNotification) -> bool {
        let mut seen = self.seen.lock().expect("seen lock");
        let now = Instant::now();
        seen.retain(|_, at| now.duration_since(*at) < SEEN_WINDOW);
        seen.insert(notification.dedupe_key(), now).is_some()
    }

    pub(crate) fn emit(&self, event: EngineEvent) {
        let _ = self.events.send(event);
    }

    pub(crate) fn record_recovery(&self, detail: &'static str) {
        let _ = self.recovery.send(detail);
    }
}

#[derive(Clone)]
pub struct CallEngine {
    pub(crate) inner: Arc<Inner>,
}

impl CallEngine {
    /// Best-effort diagnostics, separate from call and socket state events.
    /// Fixed text only; never includes callback URLs or meeting data.
    pub fn subscribe_recovery(&self) -> broadcast::Receiver<&'static str> {
        self.inner.recovery.subscribe()
    }

    pub async fn start(
        session: Session,
        poll_session: Session,
        config: EngineConfig,
    ) -> Result<(CallEngine, mpsc::UnboundedReceiver<EngineEvent>)> {
        let endpoints = chatsvc::endpoints::resolve(&session).await;
        log_calling_endpoints(&endpoints);
        let realtime_retry = Arc::new(tokio::sync::Notify::new());
        let mut realtime_config = calling_realtime_config(config.ringable, config.instance.clone());
        realtime_config.retry = Some(realtime_retry.clone());
        let mut realtime = Realtime::start_with(&session, realtime_config).await?;
        let callbacks = realtime
            .take_callbacks()
            .ok_or_else(|| Error::Callback("callback stream already taken".into()))?;
        let replier = realtime.callback_replier();
        let mut last_status = None;
        let trouter_host = realtime.host().to_owned();
        let registrar_host = chatsvc::endpoints::registrar_host(realtime.registrar());
        let endpoint = timeout(ENDPOINT_WAIT, async {
            while let Some(event) = realtime.recv().await {
                match event {
                    RealtimeEvent::Endpoint(endpoint) => return Some(endpoint),
                    RealtimeEvent::Status(status) => {
                        last_status = Some(format!("{:?} {}", status.kind, status.detail))
                    }
                    _ => {}
                }
            }
            None
        })
        .await
        .ok()
        .flatten();
        let Some(endpoint) = endpoint else {
            realtime.stop().await;
            let seen = last_status.map_or_else(
                || "no status".to_owned(),
                |status| format!("last status: {status}"),
            );
            return Err(Error::Callback(format!(
                "Trouter socket never announced its endpoint ({seen}; host {trouter_host}; registrar {registrar_host})"
            )));
        };
        let identity = match fetch_self(&session).await {
            Ok(identity) => identity,
            Err(error) => {
                realtime.stop().await;
                return Err(error);
            }
        };
        let (engine, event_receiver, stop_receiver) = Self::with_endpoint(
            session,
            poll_session,
            config,
            identity,
            endpoint,
            realtime.liveness(),
            Some(realtime_retry),
            endpoints.conversation_service_url,
        );
        let inner = &engine.inner;
        let pump = tokio::spawn(pump_realtime(realtime, inner.clone(), stop_receiver));
        let router = tokio::spawn(route_callbacks(callbacks, engine.clone(), replier));
        let relay = prefetch_relay(inner.clone());
        inner
            .tasks
            .lock()
            .expect("tasks lock")
            .extend([pump, router, relay]);
        Ok((engine, event_receiver))
    }

    /// Starts the calling engine for a personal Teams Free (`teams.live.com`) account.
    /// Reuses the exact same WebRTC, audio, camera, mute, screenshare, and callback pipeline
    /// while routing signaling through `cpconv` / `/api/v2/cp/` and relay tokens through
    /// `edge.skype.com/trap/tokens` using `X-Skypetoken` inside the personal tab (ADR 0031).
    pub async fn start_personal(
        session: Session,
        poll_session: Session,
        mut config: EngineConfig,
        identity: SelfIdentity,
    ) -> Result<(CallEngine, mpsc::UnboundedReceiver<EngineEvent>)> {
        config.personal = true;
        let realtime_retry = Arc::new(tokio::sync::Notify::new());
        let mut realtime_config =
            personal_calling_realtime_config(config.ringable, config.instance.clone());
        realtime_config.retry = Some(realtime_retry.clone());
        let mut realtime = Realtime::start_with(&session, realtime_config).await?;
        let callbacks = realtime
            .take_callbacks()
            .ok_or_else(|| Error::Callback("callback stream already taken".into()))?;
        let replier = realtime.callback_replier();
        let mut last_status = None;
        let trouter_host = realtime.host().to_owned();
        let registrar_host = chatsvc::endpoints::registrar_host(realtime.registrar());
        let endpoint = timeout(ENDPOINT_WAIT, async {
            while let Some(event) = realtime.recv().await {
                match event {
                    RealtimeEvent::Endpoint(endpoint) => return Some(endpoint),
                    RealtimeEvent::Status(status) => {
                        last_status = Some(format!("{:?} {}", status.kind, status.detail))
                    }
                    _ => {}
                }
            }
            None
        })
        .await
        .ok()
        .flatten();
        let Some(endpoint) = endpoint else {
            realtime.stop().await;
            let seen = last_status.map_or_else(
                || "no status".to_owned(),
                |status| format!("last status: {status}"),
            );
            return Err(Error::Callback(format!(
                "Personal Trouter socket never announced its endpoint ({seen}; host {trouter_host}; registrar {registrar_host})"
            )));
        };
        let (engine, event_receiver, stop_receiver) = Self::with_endpoint(
            session,
            poll_session,
            config,
            identity,
            endpoint,
            realtime.liveness(),
            Some(realtime_retry),
            crate::signaling::PERSONAL_CPCONV_URL,
        );
        let inner = &engine.inner;
        let pump = tokio::spawn(pump_realtime(realtime, inner.clone(), stop_receiver));
        let router = tokio::spawn(route_callbacks(callbacks, engine.clone(), replier));
        let relay = prefetch_relay(inner.clone());
        inner
            .tasks
            .lock()
            .expect("tasks lock")
            .extend([pump, router, relay]);
        Ok((engine, event_receiver))
    }

    pub(crate) fn with_endpoint(
        session: Session,
        poll_session: Session,
        config: EngineConfig,
        identity: SelfIdentity,
        endpoint: TrouterEndpoint,
        liveness: Liveness,
        realtime_retry: Option<Arc<tokio::sync::Notify>>,
        conversation_service_url: impl Into<String>,
    ) -> (
        Self,
        mpsc::UnboundedReceiver<EngineEvent>,
        oneshot::Receiver<()>,
    ) {
        let (events, event_receiver) = mpsc::unbounded_channel();
        let (stop, stop_receiver) = oneshot::channel();
        let inner = Arc::new(Inner {
            session,
            poll_session,
            config,
            identity,
            gate: Arc::new(tokio::sync::Mutex::new(())),
            conversation_service_url: conversation_service_url.into(),
            endpoint: CallbackEndpoint::new(endpoint),
            liveness,
            realtime_retry,
            routes: Mutex::default(),
            rings: Mutex::default(),
            seen: Mutex::default(),
            next_ring_id: AtomicU64::new(RING_ID_START),
            relay: RelayCache::default(),
            default_camera: Mutex::new(DeviceChoice::SystemDefault),
            default_mic: Mutex::new(MicSettings::default()),
            runtime: tokio::runtime::Handle::current(),
            events,
            recovery: broadcast::Sender::new(64),
            stopped: watch::channel(false).0,
            stop: Mutex::new(Some(stop)),
            tasks: Mutex::default(),
        });
        (Self { inner }, event_receiver, stop_receiver)
    }

    pub fn session(&self) -> Session {
        self.inner.session.clone()
    }

    pub fn user_id(&self) -> &str {
        &self.inner.identity.object_id
    }

    pub fn start_call(&self, spec: CallSpec) -> CallHandle {
        self.start_call_with(spec, false, false)
    }

    pub fn start_video_call(&self, spec: CallSpec) -> CallHandle {
        self.start_call_with(spec, false, true)
    }

    pub fn start_consult(&self, spec: CallSpec) -> CallHandle {
        self.start_call_with(spec, true, false)
    }

    fn start_call_with(&self, spec: CallSpec, concurrent: bool, start_camera: bool) -> CallHandle {
        let (handle, control) = call_channel();
        self.start_call_on(spec, concurrent, start_camera, control);
        handle
    }

    pub fn start_call_on(
        &self,
        spec: CallSpec,
        concurrent: bool,
        start_camera: bool,
        control: CallControl,
    ) {
        let engine = self.clone();
        self.inner.runtime.spawn(async move {
            let options = CallOptions {
                concurrent,
                start_camera,
                ..engine.inner.call_options()
            };
            let _ = engine.run(Plan::Outgoing(spec), options, control).await;
        });
    }

    /// Gets a meeting join ready while the user still looks at the preview. It does not hold up
    /// other calls, and nobody in the meeting sees it before the click.
    pub fn prepare_meeting(&self, target: MeetingTarget) -> crate::PreparedCall {
        let (prepared, control) = crate::PreparedCall::new();
        self.start_call_on(CallSpec::Meeting(target), true, false, control);
        prepared
    }

    pub async fn accept_ring(
        &self,
        ring_id: u64,
        mode: AcceptMode,
        concurrent: bool,
    ) -> Option<CallHandle> {
        let commands = self
            .inner
            .rings
            .lock()
            .expect("rings lock")
            .get(&ring_id)
            .cloned()?;
        let (answer, handle) = oneshot::channel();
        commands
            .send(RingCommand::Accept {
                mode,
                concurrent,
                answer,
            })
            .ok()?;
        handle.await.ok().flatten()
    }

    /// Only for a click on Decline: it ends the call for all of the user's devices.
    pub fn set_default_camera(&self, camera: DeviceChoice) {
        *self
            .inner
            .default_camera
            .lock()
            .expect("default camera lock") = camera;
    }

    pub fn set_default_mic(&self, mic: MicSettings) {
        *self.inner.default_mic.lock().expect("default mic lock") = mic;
    }

    pub fn decline_ring(&self, ring_id: u64) {
        self.send_ring_command(ring_id, RingCommand::Decline);
    }

    /// Stops ringing locally without telling Teams; the call keeps ringing elsewhere.
    pub fn drop_ring(&self, ring_id: u64) {
        self.send_ring_command(ring_id, RingCommand::Drop);
    }

    fn send_ring_command(&self, ring_id: u64, command: RingCommand) {
        let commands = self
            .inner
            .rings
            .lock()
            .expect("rings lock")
            .get(&ring_id)
            .cloned();
        if let Some(commands) = commands {
            let _ = commands.send(command);
        }
    }

    pub async fn resolve_meeting(&self, meeting_data: &serde_json::Value) -> Result<MeetingTarget> {
        let signaling = self.inner.signaling(Timeline::new(self.inner.config.trace));
        let from = self.inner.participant(&uuid::Uuid::new_v4().to_string());
        let (target, conversation) = signaling
            .resolve_meeting(&from, &self.inner.callback_links(), meeting_data)
            .await?;
        let _ = signaling
            .leave(&conversation, &from, LeaveReason::Cancel)
            .await;
        Ok(target)
    }

    /// Stop the realtime transport. Call and ring tasks release their own routes.
    pub async fn stop(&self) {
        self.inner.stopped.send_replace(true);
        let stop = self.inner.stop.lock().expect("stop lock").take();
        if let Some(stop) = stop {
            let _ = stop.send(());
        }
        let tasks: Vec<JoinHandle<()>> =
            std::mem::take(&mut *self.inner.tasks.lock().expect("tasks lock"));
        for task in tasks {
            let _ = task.await;
        }
    }

    pub fn is_stopped(&self) -> bool {
        *self.inner.stopped.borrow()
    }

    pub fn stopped(&self) -> watch::Receiver<bool> {
        self.inner.stopped.subscribe()
    }

    pub fn has_active_call(&self) -> bool {
        !self.inner.routes.lock().expect("routes lock").is_empty()
            || !self.inner.rings.lock().expect("rings lock").is_empty()
    }

    /// Confirms the calling Trouter socket still delivers after system wake.
    /// Forces a real round-trip frame so a paused monotonic clock cannot hide a half-open socket.
    /// Active calls are untouched when the socket proves `Alive`; if it reconnects, the existing
    /// callback-change watcher refreshes callback links and roster.
    pub async fn probe_after_wake(&self, wait: Duration) -> Confirmed {
        self.probe_after_wake_with(|| self.inner.liveness.confirm_after_wake(wait))
            .await
    }

    async fn probe_after_wake_with<F>(&self, confirm: impl FnOnce() -> F) -> Confirmed
    where
        F: std::future::Future<Output = Confirmed>,
    {
        if self.is_stopped() {
            return Confirmed::Unconfirmed;
        }
        let active_call = self.has_active_call();
        let mut endpoints = self.inner.endpoint.announced.subscribe();
        let mut stopped = self.stopped();
        let outcome = tokio::select! {
            outcome = confirm() => outcome,
            _ = stopped.wait_for(|stopped| *stopped) => return Confirmed::Unconfirmed,
        };
        if outcome == Confirmed::Unsupported
            && let Some(retry) = &self.inner.realtime_retry
        {
            retry.notify_one();
        }
        if outcome == Confirmed::Reconnected {
            let _ = timeout(ENDPOINT_SWITCH_WAIT, endpoints.changed()).await;
            self.inner.record_recovery(if active_call {
                "wake probe reconnected during call"
            } else {
                "wake probe reconnected while idle"
            });
        }
        outcome
    }
}

async fn pump_realtime(mut realtime: Realtime, inner: Arc<Inner>, mut stop: oneshot::Receiver<()>) {
    let mut last_status = None;
    loop {
        tokio::select! {
            event = realtime.recv() => match event {
                Some(RealtimeEvent::Endpoint(endpoint)) => {
                    // Each connected socket announces its endpoint, even if the URL was reused.
                    inner.announce_endpoint(endpoint);
                }
                Some(RealtimeEvent::Status(status)) => {
                    if status.kind == chatsvc::StatusKind::MessageLoss {
                        inner.endpoint.message_loss();
                    }
                    if last_status.as_ref() != Some(&status) {
                        inner.emit(EngineEvent::CallbackSocket(status.clone()));
                        last_status = Some(status);
                    }
                }
                Some(_) => {}
                None => return,
            },
            _ = &mut stop => {
                realtime.stop().await;
                return;
            }
        }
    }
}

async fn route_callbacks(
    mut callbacks: mpsc::UnboundedReceiver<TrouterCallback>,
    engine: CallEngine,
    replier: CallbackReplier,
) {
    while let Some(callback) = callbacks.recv().await {
        if callback.path.is_empty() {
            replier.reply(callback.request_id, 200, "");
            engine.handle_push(callback);
        } else {
            engine.inner.route(callback, &replier);
        }
    }
}

impl CallEngine {
    fn handle_push(&self, callback: TrouterCallback) {
        if !self.inner.config.ringable {
            return;
        }
        let Ok(PushEvent::IncomingCall(notification)) = decode_push(&callback.body) else {
            return;
        };
        let notification = *notification;
        if self.inner.already_seen(&notification) {
            return;
        }
        self.start_ring(notification);
    }

    fn start_ring(&self, notification: CallNotification) {
        let ring_id = self.inner.next_ring_id.fetch_add(1, Ordering::SeqCst);
        let (commands, receiver) = mpsc::unbounded_channel();
        self.inner
            .rings
            .lock()
            .expect("rings lock")
            .insert(ring_id, commands);
        // Held here, not in the task: the page could move before the task runs.
        let page_stays = self.inner.hold_page();
        let engine = self.clone();
        tokio::spawn(async move {
            let _page_stays = page_stays;
            ring_task(engine, notification, ring_id, receiver).await;
        });
    }
}

fn prefetch_relay(inner: Arc<Inner>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let (_grant, _selection) = tokio::join!(
            inner.relay.grant_for(&inner.session, inner.config.personal),
            inner.relay.resolve_host(&inner.config.relay_host),
        );
    })
}

async fn ring_task(
    engine: CallEngine,
    notification: CallNotification,
    ring_id: u64,
    commands: mpsc::UnboundedReceiver<RingCommand>,
) {
    let inner = engine.inner.clone();
    prefetch_relay(inner.clone());
    let callback_changes = inner.callback_changes();
    let links = inner.callback_links();
    let route_id = links.call_id().to_owned();
    let callbacks = inner.register_route(&links);
    let timeline = Timeline::new(inner.config.trace);
    let signaling = inner.signaling(timeline.clone());
    let participant_id = if notification.participant_id.is_empty() {
        uuid::Uuid::new_v4().to_string()
    } else {
        notification.participant_id.clone()
    };
    let participant = inner.participant(&participant_id);
    let cleanup = |inner: &Inner| {
        inner.unregister_route(&route_id);
        inner.rings.lock().expect("rings lock").remove(&ring_id);
    };
    let Some(attach_url) = notification.links.get("attach") else {
        cleanup(&inner);
        return;
    };
    let request = AttachRequest {
        from: &participant,
        callbacks: &links,
        controller: notification.conversation_controller.as_deref(),
        needs_media: notification.offer_sdp.is_none(),
    };
    let mut attached = match signaling.attach(attach_url, &request).await {
        Ok(attached) => attached,
        Err(error) => {
            timeline.record("attach failed", error.to_string());
            cleanup(&inner);
            return;
        }
    };
    if attached.offer_sdp.is_none() {
        attached.offer_sdp = notification.offer_sdp.clone();
    }
    if let Some(progress) = attached.links.get("progress")
        && let Err(error) = signaling.send_ringing(progress, &participant).await
    {
        timeline.record("ringing progress failed", error.to_string());
    }
    let (thread_id, message_id) =
        incoming_group_chat(attached.conversation.as_ref(), &notification);
    inner.emit(EngineEvent::Incoming(IncomingRing {
        ring_id,
        caller: notification.caller.clone(),
        thread_id,
        message_id,
        video: notification.video,
        is_group: notification.is_multi_party,
        subject: notification.subject.clone(),
        call_type: notification.call_type,
    }));
    ring_wait_loop(
        engine,
        notification,
        attached,
        links,
        participant,
        ring_id,
        callbacks,
        callback_changes,
        commands,
        signaling,
        timeline,
        RING_TIMEOUT + RING_TASK_GRACE,
    )
    .await;
}

fn incoming_group_chat(
    conversation: Option<&crate::signaling::Conversation>,
    notification: &CallNotification,
) -> (Option<String>, Option<String>) {
    let notification_thread = notification
        .thread_id
        .as_deref()
        .filter(|thread| notification.is_multi_party || thread.trim() != notification.caller.mri);
    crate::signaling::merge_group_chat(
        conversation.and_then(|conversation| conversation.chat_thread.as_deref()),
        conversation.and_then(|conversation| conversation.chat_message_id.as_deref()),
        notification_thread,
        notification.message_id.as_deref(),
    )
}

#[allow(clippy::too_many_arguments)]
async fn ring_wait_loop(
    engine: CallEngine,
    notification: CallNotification,
    attached: Attached,
    links: CallbackLinks,
    participant: Participant,
    ring_id: u64,
    mut callbacks: mpsc::UnboundedReceiver<TrouterCallback>,
    callback_changes: watch::Receiver<()>,
    mut commands: mpsc::UnboundedReceiver<RingCommand>,
    signaling: Signaling,
    timeline: Timeline,
    limit: Duration,
) {
    let inner = engine.inner.clone();
    let route_id = links.call_id().to_owned();
    let deadline = tokio::time::Instant::now() + limit;
    let sleep = tokio::time::sleep_until(deadline);
    tokio::pin!(sleep);
    let mut remaining_callbacks = None;
    loop {
        // Drain callbacks that were already queued at the deadline, but don't allow a
        // continual stream of nonterminal events to extend the ring's lifetime.
        if remaining_callbacks.is_none() && tokio::time::Instant::now() >= deadline {
            remaining_callbacks = Some(callbacks.len());
        }
        tokio::select! {
            biased;
            command = commands.recv() => match command {
                Some(RingCommand::Accept { answer, .. }) if answer.is_closed() => {
                    if let Some(call_leg) = attached.links.get("callLeg")
                        && let Err(error) = signaling.decline(call_leg).await
                    {
                        timeline.record("decline failed", error.to_string());
                    }
                    break;
                }
                Some(RingCommand::Accept { mode: accept, concurrent, answer }) => {
                    let (handle, control) = call_channel();
                    let incoming = IncomingCall {
                        callback_changes,
                        accept,
                        notification,
                        attached,
                        links,
                        participant,
                        callbacks,
                    };
                    let _ = answer.send(Some(handle));
                    inner.rings.lock().expect("rings lock").remove(&ring_id);
                    let mut options = inner.call_options();
                    options.concurrent = concurrent;
                    let page_stays = inner.hold_page();
                    tokio::spawn(async move {
                        let _page_stays = page_stays;
                        let _ = engine.run(Plan::Incoming(Box::new(incoming)), options, control).await;
                    });
                    return;
                }
                Some(RingCommand::Decline) => {
                    if let Some(call_leg) = attached.links.get("callLeg")
                        && let Err(error) = signaling.decline(call_leg).await
                    {
                        timeline.record("decline failed", error.to_string());
                    }
                    break;
                }
                Some(RingCommand::Drop) | None => break,
            },
            callback = callbacks.recv(), if remaining_callbacks != Some(0) => {
                let Some(callback) = callback else { break };
                if let Some(remaining) = &mut remaining_callbacks {
                    *remaining -= 1;
                }
                let event = decode_body(&callback).and_then(|body| classify(&callback.path, body));
                if let Ok((_, CallEvent::End(end))) = event {
                    inner.emit(EngineEvent::RingEnded {
                        ring_id,
                        kind: end.kind(),
                        answered_by: end.accepted_elsewhere_by,
                    });
                    break;
                }
            }
            () = &mut sleep => {
                // Teams never ended the ring: tell the UI too, so no toast outlives the task.
                inner.emit(EngineEvent::RingEnded {
                    ring_id,
                    kind: EndKind::NoAnswer,
                    answered_by: None,
                });
                break;
            }
        }
    }
    inner.unregister_route(&route_id);
    inner.rings.lock().expect("rings lock").remove(&ring_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint_at(address: &str) -> TrouterEndpoint {
        TrouterEndpoint {
            endpoint_id: "device".into(),
            trouter_uri: format!("https://example.test/{address}/unifiedPresenceService"),
        }
    }

    #[test]
    fn message_loss_triggers_recovery_without_proving_an_endpoint_switch() {
        let socket = CallbackEndpoint::new(endpoint_at("a"));
        let announcements = socket.announced.subscribe();
        let mut changes = socket.recovery.subscribe();
        socket.message_loss();
        // drive clones the receiver that ring_task subscribed before attach.
        assert!(changes.clone().has_changed().unwrap());
        assert!(!announcements.has_changed().unwrap());
        changes.borrow_and_update();

        // A fresh socket can reuse the URL and still needs to release the probe.
        socket.announce(endpoint_at("a"));
        assert!(announcements.has_changed().unwrap());
        assert!(changes.has_changed().unwrap());
    }

    #[test]
    fn incoming_acceptance_after_reconnect_keeps_the_route_at_the_new_address() {
        let socket = CallbackEndpoint::new(endpoint_at("ring"));
        let attached = socket.links("incoming");
        socket.announce(endpoint_at("answer"));
        let accepted = socket.links(attached.call_id());
        assert_ne!(attached, accepted);
        let reply = acceptance_acknowledgement(&accepted);
        let links = &reply["callAcceptanceAcknowledgement"]["links"];
        assert!(
            links["mediaRenegotiation"]
                .as_str()
                .unwrap()
                .starts_with("https://example.test/answer/callAgent/incoming/")
        );
    }

    #[test]
    fn a_new_call_dump_keeps_only_the_newest_earlier_ones() {
        let base = std::env::temp_dir().join(format!("call-dumps-test-{}", std::process::id()));
        for millis in 1..=6 {
            std::fs::create_dir_all(base.join(format!("{millis:015}"))).unwrap();
        }
        let next = next_call_dump_dir(&base);
        let mut left: Vec<String> = std::fs::read_dir(&base)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(
            left,
            (3..=6)
                .map(|millis| format!("{millis:015}"))
                .collect::<Vec<_>>()
        );
        assert!(next.file_name().unwrap().to_string_lossy().into_owned() > format!("{:015}", 6));
    }

    #[test]
    fn callback_base_comes_from_the_presence_uri() {
        assert_eq!(
            callback_base(
                "https://pub-ent-euwe-02-f.trouter.teams.microsoft.com:3443/v4/f/abc//unifiedPresenceService"
            ),
            "https://pub-ent-euwe-02-f.trouter.teams.microsoft.com:3443/v4/f/abc/"
        );
        assert_eq!(
            callback_base("https://h/v4/f/abc/unifiedPresenceService"),
            "https://h/v4/f/abc/"
        );
    }

    #[test]
    fn only_the_ringable_engine_registers_for_calls() {
        assert!(calling_realtime_config(true, calling_instance_names()).ringable);
        assert!(!calling_realtime_config(false, calling_instance_names()).ringable);
        assert!(calling_realtime_config(true, calling_instance_names()).forward_callbacks);
    }

    #[test]
    fn the_call_socket_outlasts_a_refused_login() {
        assert!(calling_realtime_config(true, calling_instance_names()).outlast_refused_login);
    }

    #[derive(Default)]
    struct DummyTransport {
        holds: Mutex<Vec<(session::App, bool)>>,
    }

    impl session::Transport for DummyTransport {
        fn hold(&self, app: session::App, held: bool) {
            self.holds.lock().unwrap().push((app, held));
        }

        fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn open(
            &self,
            _app: session::App,
            _with_events: bool,
        ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
            Box::pin(async { Ok(None) })
        }

        fn wake(&self, _app: session::App) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn diagnose(
            &self,
            _: &'static [session::App],
        ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
            Box::pin(async { Ok(session::Diagnosis::default()) })
        }
    }

    async fn test_engine() -> CallEngine {
        test_engine_with_events().await.0
    }

    async fn test_engine_with_events() -> (CallEngine, mpsc::UnboundedReceiver<EngineEvent>) {
        let transport: Arc<dyn session::Transport> = Arc::new(DummyTransport::default());
        let session = Session::with_transport(transport.clone(), session::SessionConfig::default())
            .await
            .expect("dummy session");
        let poll_session = Session::with_transport(transport, session::SessionConfig::default())
            .await
            .expect("dummy poll session");
        let (events, event_rx) = mpsc::unbounded_channel();
        let inner = Arc::new(Inner {
            session,
            poll_session,
            config: EngineConfig::default(),
            identity: SelfIdentity {
                object_id: "00000000-0000-0000-0000-000000000001".into(),
                display_name: "Test User".into(),
            },
            gate: Arc::new(tokio::sync::Mutex::new(())),
            conversation_service_url: chatsvc::endpoints::DEFAULT_CONVERSATION_SERVICE.to_owned(),
            endpoint: CallbackEndpoint::new(endpoint_at("test")),
            liveness: Liveness::default(),
            realtime_retry: None,
            routes: Mutex::default(),
            rings: Mutex::default(),
            seen: Mutex::default(),
            next_ring_id: AtomicU64::new(RING_ID_START),
            relay: RelayCache::default(),
            default_camera: Mutex::new(DeviceChoice::SystemDefault),
            default_mic: Mutex::new(MicSettings::default()),
            runtime: tokio::runtime::Handle::current(),
            events,
            recovery: broadcast::Sender::new(1),
            stopped: watch::channel(false).0,
            stop: Mutex::new(None),
            tasks: Mutex::default(),
        });
        (CallEngine { inner }, event_rx)
    }

    fn dummy_notification() -> CallNotification {
        CallNotification {
            call_id: "call-1".into(),
            participant_id: "part-1".into(),
            caller: Caller {
                mri: "8:orgid:caller".into(),
                display_name: "Caller".into(),
            },
            links: std::collections::BTreeMap::new(),
            offer_sdp: None,
            controller_name: None,
            conversation_controller: None,
            is_multi_party: false,
            subject: None,
            thread_id: None,
            message_id: None,
            video: false,
            call_type: RingtoneCallType::Regular,
        }
    }

    fn dummy_attached() -> Attached {
        Attached {
            offer_sdp: None,
            from_mixer: false,
            modalities: Vec::new(),
            links: std::collections::BTreeMap::new(),
            conversation: None,
        }
    }

    #[tokio::test]
    async fn stop_preserves_routes_owned_by_active_calls() {
        let engine = test_engine().await;
        let links = engine.inner.callback_links();
        let mut callbacks = engine.inner.register_route(&links);

        engine.stop().await;

        assert!(matches!(
            callbacks.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        engine.inner.unregister_route(links.call_id());
        assert!(matches!(
            callbacks.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        ));
    }

    #[tokio::test]
    async fn wake_probe_checks_idle_engine_and_leaves_active_call_untouched_when_alive() {
        let (engine, _events) = test_engine_with_events().await;
        let mut recovery = engine.subscribe_recovery();
        assert!(!engine.has_active_call());
        // With the default unchecked liveness handle, probe_after_wake returns Unsupported cleanly
        // and notifies `realtime_retry` so a page-backed socket probes via `confirmAlive()`.
        let page_retry = Arc::new(tokio::sync::Notify::new());
        let mut engine_with_retry = test_engine_with_events().await.0;
        if let Some(inner) = Arc::get_mut(&mut engine_with_retry.inner) {
            inner.realtime_retry = Some(page_retry.clone());
        }
        assert_eq!(
            engine_with_retry
                .probe_after_wake(Duration::from_millis(50))
                .await,
            Confirmed::Unsupported
        );
        timeout(Duration::from_millis(50), page_retry.notified())
            .await
            .expect("Unsupported wake probe notifies page realtime retry");
        assert_eq!(
            engine.probe_after_wake(Duration::from_millis(50)).await,
            Confirmed::Unsupported
        );

        // Idle reconnect waits for endpoint update and records recovery.
        let engine_for_announce = engine.clone();
        let probe = tokio::spawn(async move {
            engine_for_announce
                .probe_after_wake_with(|| async {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    Confirmed::Reconnected
                })
                .await
        });
        let mut new_endpoint = engine.inner.endpoint();
        new_endpoint.trouter_uri = "https://example.test/new/unifiedPresenceService".into();
        engine.inner.announce_endpoint(new_endpoint);
        assert_eq!(probe.await.unwrap(), Confirmed::Reconnected);
        assert_eq!(
            recovery.try_recv().unwrap(),
            "wake probe reconnected while idle"
        );

        // Register an active call route: Alive probe leaves routes and engine untouched.
        let links = engine.inner.callback_links();
        let mut callbacks = engine.inner.register_route(&links);
        assert!(engine.has_active_call());
        assert_eq!(
            engine
                .probe_after_wake_with(|| async { Confirmed::Alive })
                .await,
            Confirmed::Alive
        );
        assert!(engine.has_active_call());
        assert!(!engine.is_stopped());
        assert!(recovery.try_recv().is_err());
        assert!(matches!(
            callbacks.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));

        // Reconnect during an active call records the call label and preserves the route.
        let engine_for_announce = engine.clone();
        let probe = tokio::spawn(async move {
            engine_for_announce
                .probe_after_wake_with(|| async {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    Confirmed::Reconnected
                })
                .await
        });
        let mut newer_endpoint = engine.inner.endpoint();
        newer_endpoint.trouter_uri = "https://example.test/newer/unifiedPresenceService".into();
        engine.inner.announce_endpoint(newer_endpoint);
        assert_eq!(probe.await.unwrap(), Confirmed::Reconnected);
        assert_eq!(
            recovery.try_recv().unwrap(),
            "wake probe reconnected during call"
        );
        assert!(engine.has_active_call());
        assert!(matches!(
            callbacks.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));

        engine.inner.unregister_route(links.call_id());
        assert!(!engine.has_active_call());
        let mut stopped = engine.stopped();
        engine.stop().await;
        assert!(engine.is_stopped());
        assert!(*stopped.borrow_and_update());
        assert_eq!(
            engine
                .probe_after_wake_with(|| async { Confirmed::Alive })
                .await,
            Confirmed::Unconfirmed
        );
    }

    #[tokio::test]
    async fn queued_ring_end_or_drop_takes_priority_over_deadline() {
        for remote_end in [true, false] {
            let (engine, mut events) = test_engine_with_events().await;
            let (commands_tx, commands_rx) = mpsc::unbounded_channel();
            let (callbacks_tx, callbacks_rx) = mpsc::unbounded_channel();
            let links = engine.inner.callback_links();
            let participant = engine.inner.participant("part-1");
            let timeline = Timeline::new(false);
            let signaling = engine.inner.signaling(timeline.clone());
            if remote_end {
                for (path, body) in [
                    ("callAgent/abc/1/call/csrcInfo/", "{}"),
                    (
                        "callAgent/abc/1/call/end/",
                        r#"{"callEnd":{"code":450,"subCode":0,"acceptedElsewhereBy":{"displayName":"Test User"}}}"#,
                    ),
                ] {
                    callbacks_tx
                        .send(TrouterCallback {
                            request_id: 1,
                            path: path.into(),
                            content_encoding: None,
                            body: body.into(),
                        })
                        .unwrap();
                }
            } else {
                commands_tx.send(RingCommand::Drop).unwrap();
            }
            ring_wait_loop(
                engine.clone(),
                dummy_notification(),
                dummy_attached(),
                links,
                participant,
                1,
                callbacks_rx,
                engine.inner.callback_changes(),
                commands_rx,
                signaling,
                timeline,
                Duration::ZERO,
            )
            .await;

            if remote_end {
                assert!(matches!(
                    events.try_recv(),
                    Ok(EngineEvent::RingEnded {
                        kind: EndKind::AnsweredElsewhere,
                        answered_by: Some(answered_by),
                        ..
                    }) if answered_by == "Test User"
                ));
            }
            assert!(matches!(
                events.try_recv(),
                Err(mpsc::error::TryRecvError::Empty)
            ));
        }
    }

    #[tokio::test]
    async fn a_personal_call_keeps_its_page_from_the_ring_to_the_end() {
        for personal in [true, false] {
            let transport = Arc::new(DummyTransport::default());
            let (mut engine, _events) = test_engine_with_events().await;
            let inner = Arc::get_mut(&mut engine.inner).expect("only one engine");
            inner.config.personal = personal;
            inner.session =
                Session::with_transport(transport.clone(), session::SessionConfig::default())
                    .await
                    .unwrap();
            let holds = || transport.holds.lock().unwrap().clone();
            let held = (session::App::Personal, true);
            let released = (session::App::Personal, false);

            // Without an attach link the ring ends at once.
            let mut notification = dummy_notification();
            notification.links = Default::default();
            engine.start_ring(notification);
            assert_eq!(!holds().is_empty(), personal, "before the ring's task ran");
            let ended = || engine.inner.rings.lock().unwrap().is_empty();
            while !ended() || holds().len() % 2 == 1 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            let ring = if personal {
                vec![held, released]
            } else {
                vec![]
            };
            assert_eq!(holds(), ring);

            let (handle, control) = call_channel();
            handle.commands.send(crate::CallCommand::Hangup).unwrap();
            let _ = engine
                .run(
                    Plan::Outgoing(CallSpec::Echo),
                    CallOptions::default(),
                    control,
                )
                .await;
            let call = if personal {
                vec![held, released, held, released]
            } else {
                vec![]
            };
            assert_eq!(holds(), call);
        }
    }

    #[tokio::test]
    async fn ring_wait_loop_times_out_after_stop_without_end_callback() {
        let (engine, mut events) = test_engine_with_events().await;
        let weak = Arc::downgrade(&engine.inner);
        let ring_id = engine.inner.next_ring_id.fetch_add(1, Ordering::SeqCst);
        let (commands_tx, commands_rx) = mpsc::unbounded_channel();
        engine
            .inner
            .rings
            .lock()
            .expect("rings lock")
            .insert(ring_id, commands_tx);
        let links = engine.inner.callback_links();
        let callbacks = engine.inner.register_route(&links);
        let participant = engine.inner.participant("part-1");
        let timeline = Timeline::new(false);
        let signaling = engine.inner.signaling(timeline.clone());

        let ring_handle = tokio::spawn(ring_wait_loop(
            engine.clone(),
            dummy_notification(),
            dummy_attached(),
            links,
            participant,
            ring_id,
            callbacks,
            engine.inner.callback_changes(),
            commands_rx,
            signaling,
            timeline,
            Duration::from_millis(30),
        ));

        engine.stop().await;
        timeout(Duration::from_secs(2), ring_handle)
            .await
            .expect("ring task should exit after safety timeout")
            .expect("ring task should not panic");
        assert!(matches!(
            events.try_recv(),
            Ok(EngineEvent::RingEnded {
                ring_id: ended,
                kind: EndKind::NoAnswer,
                answered_by: None,
            }) if ended == ring_id
        ));
        assert!(engine.inner.routes.lock().expect("routes lock").is_empty());
        assert!(engine.inner.rings.lock().expect("rings lock").is_empty());
        drop(engine);
        assert!(
            weak.upgrade().is_none(),
            "Inner should be dropped once the timed-out ring task exits"
        );
    }

    #[test]
    fn group_chat_merge_keeps_thread_and_message_paired() {
        use crate::signaling::merge_group_chat;
        // Attach answer supplies a separate meeting chat: must not inherit the push's channel post id.
        assert_eq!(
            merge_group_chat(
                Some("19:meeting_sep@thread.v2"),
                None,
                Some("19:channel@thread.tacv2"),
                Some("1735100000000"),
            ),
            (Some("19:meeting_sep@thread.v2".into()), None)
        );
        // Same channel thread in attach and push: falls back to push messageId when attach lacks one.
        assert_eq!(
            merge_group_chat(
                Some("19:channel@thread.tacv2"),
                Some("0"),
                Some("19:channel@thread.tacv2"),
                Some("1735100000000"),
            ),
            (
                Some("19:channel@thread.tacv2".into()),
                Some("1735100000000".into()),
            )
        );
        // Attach conversation carries both threadId and messageId.
        assert_eq!(
            merge_group_chat(
                Some("19:channel@thread.tacv2"),
                Some("1735200000000"),
                Some("19:channel@thread.tacv2"),
                Some("1735100000000"),
            ),
            (
                Some("19:channel@thread.tacv2".into()),
                Some("1735200000000".into()),
            )
        );
        // Missing attach conversation falls back to push thread + message (rejecting zero/whitespace).
        assert_eq!(
            merge_group_chat(
                None,
                None,
                Some(" 19:channel@thread.tacv2 "),
                Some(" 1735100000000 "),
            ),
            (
                Some("19:channel@thread.tacv2".into()),
                Some("1735100000000".into()),
            )
        );
        assert_eq!(
            merge_group_chat(None, None, Some("19:channel@thread.tacv2"), Some("0")),
            (Some("19:channel@thread.tacv2".into()), None)
        );
        assert_eq!(
            merge_group_chat(None, None, None, Some("1735100000000")),
            (None, None)
        );

        // One-to-one ring whose push repeats caller MRI as threadId must not emit caller MRI.
        let mut direct_ring = dummy_notification();
        direct_ring.thread_id = Some(direct_ring.caller.mri.clone());
        assert_eq!(incoming_group_chat(None, &direct_ring), (None, None));
    }
}
