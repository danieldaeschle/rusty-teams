use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chatsvc::{
    CallbackReplier, Confirmed, InstanceNames, Liveness, Realtime, RealtimeConfig, RealtimeEvent,
    StatusEvent, TrouterCallback, TrouterEndpoint,
};
use session::Session;
use tokio::sync::{mpsc, oneshot};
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
const ENDPOINT_SWITCH_POLL: Duration = Duration::from_millis(25);

pub fn calling_realtime_config(ringable: bool, instance: InstanceNames) -> RealtimeConfig {
    RealtimeConfig {
        instance,
        forward_callbacks: true,
        ringable,
        ..RealtimeConfig::default()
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
    pub video: bool,
    pub is_group: bool,
    pub subject: Option<String>,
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
    Accept(AcceptMode, oneshot::Sender<Option<CallHandle>>),
    Decline,
    Drop,
}

struct Route {
    sender: mpsc::UnboundedSender<TrouterCallback>,
    acceptance_reply: String,
}

pub(crate) struct Inner {
    pub(crate) session: Session,
    pub(crate) poll_session: Session,
    pub(crate) config: EngineConfig,
    pub(crate) identity: SelfIdentity,
    replier: Option<CallbackReplier>,
    pub(crate) gate: Arc<tokio::sync::Mutex<()>>,
    pub(crate) relay: RelayCache,
    endpoint: Mutex<TrouterEndpoint>,
    liveness: Liveness,
    routes: Mutex<HashMap<String, Route>>,
    rings: Mutex<HashMap<u64, mpsc::UnboundedSender<RingCommand>>>,
    seen: Mutex<HashMap<(String, String), Instant>>,
    next_ring_id: AtomicU64,
    default_camera: Mutex<DeviceChoice>,
    default_mic: Mutex<MicSettings>,
    runtime: tokio::runtime::Handle,
    events: mpsc::UnboundedSender<EngineEvent>,
    stop: Mutex<Option<oneshot::Sender<()>>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl Inner {
    pub(crate) fn endpoint(&self) -> TrouterEndpoint {
        self.endpoint.lock().expect("endpoint lock").clone()
    }

    /// Makes sure the callback socket still delivers before a call hands out its address: a
    /// socket that died without a close would swallow the media answer and leave the call on
    /// "Joining" (#363). A dead one reconnects, and this waits for the new address.
    pub(crate) async fn confirm_callback_socket(&self) -> String {
        let before = self.endpoint().trouter_uri;
        let started = Instant::now();
        let outcome = self.liveness.confirm(CALLBACK_SOCKET_WAIT).await;
        let label = match outcome {
            Confirmed::Alive => "answered",
            Confirmed::Unsupported => "in-page socket, not checked",
            Confirmed::Unconfirmed => "no answer and no new socket, joining anyway",
            Confirmed::Reconnected => {
                let deadline = Instant::now() + ENDPOINT_SWITCH_WAIT;
                while self.endpoint().trouter_uri == before && Instant::now() < deadline {
                    tokio::time::sleep(ENDPOINT_SWITCH_POLL).await;
                }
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

    pub(crate) fn participant(&self, participant_id: &str) -> Participant {
        Participant {
            mri: format!("8:orgid:{}", self.identity.object_id),
            display_name: self.identity.display_name.clone(),
            endpoint_id: self.endpoint().endpoint_id,
            participant_id: participant_id.to_owned(),
            language_id: "en-gb".into(),
        }
    }

    pub(crate) fn callback_links(&self) -> CallbackLinks {
        CallbackLinks::new(
            &callback_base(&self.endpoint().trouter_uri),
            &uuid::Uuid::new_v4().to_string(),
        )
    }

    pub(crate) fn signaling(&self, timeline: Timeline) -> Signaling {
        Signaling::new(
            self.session.clone(),
            self.poll_session.clone(),
            self.config.routing.clone(),
            timeline,
        )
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

    fn reply(&self, request_id: i64, status: u16, body: impl Into<String>) {
        if let Some(replier) = &self.replier {
            replier.reply(request_id, status, body);
        }
    }

    fn route(&self, callback: TrouterCallback) {
        let Some(call_id) = callback_call_id(&callback.path) else {
            self.reply(callback.request_id, 200, "");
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
                self.reply(callback.request_id, 200, reply);
                let _ = sender.send(callback);
            }
            None => self.reply(callback.request_id, 200, ""),
        }
    }

    fn already_seen(&self, notification: &CallNotification) -> bool {
        let mut seen = self.seen.lock().expect("seen lock");
        let now = Instant::now();
        seen.retain(|_, at| now.duration_since(*at) < SEEN_WINDOW);
        seen.insert(notification.dedupe_key(), now).is_some()
    }

    fn emit(&self, event: EngineEvent) {
        let _ = self.events.send(event);
    }
}

#[derive(Clone)]
pub struct CallEngine {
    pub(crate) inner: Arc<Inner>,
}

impl CallEngine {
    pub async fn start(
        session: Session,
        poll_session: Session,
        config: EngineConfig,
    ) -> Result<(CallEngine, mpsc::UnboundedReceiver<EngineEvent>)> {
        let mut realtime = Realtime::start_with(
            &session,
            calling_realtime_config(config.ringable, config.instance.clone()),
        )
        .await?;
        let callbacks = realtime
            .take_callbacks()
            .ok_or_else(|| Error::Callback("callback stream already taken".into()))?;
        let replier = realtime.callback_replier();
        let mut last_status = None;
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
                "Trouter socket never announced its endpoint ({seen})"
            )));
        };
        let identity = match fetch_self(&session).await {
            Ok(identity) => identity,
            Err(error) => {
                realtime.stop().await;
                return Err(error);
            }
        };
        let (events, event_receiver) = mpsc::unbounded_channel();
        let (stop, stop_receiver) = oneshot::channel();
        let inner = Arc::new(Inner {
            session,
            poll_session,
            config,
            identity,
            replier: Some(replier),
            gate: Arc::new(tokio::sync::Mutex::new(())),
            endpoint: Mutex::new(endpoint),
            liveness: realtime.liveness(),
            routes: Mutex::default(),
            rings: Mutex::default(),
            seen: Mutex::default(),
            next_ring_id: AtomicU64::new(RING_ID_START),
            relay: RelayCache::default(),
            default_camera: Mutex::new(DeviceChoice::SystemDefault),
            default_mic: Mutex::new(MicSettings::default()),
            runtime: tokio::runtime::Handle::current(),
            events,
            stop: Mutex::new(Some(stop)),
            tasks: Mutex::default(),
        });
        let engine = CallEngine {
            inner: inner.clone(),
        };
        let pump = tokio::spawn(pump_realtime(realtime, inner.clone(), stop_receiver));
        let router = tokio::spawn(route_callbacks(callbacks, engine.clone()));
        let relay = prefetch_relay(inner.clone());
        inner
            .tasks
            .lock()
            .expect("tasks lock")
            .extend([pump, router, relay]);
        Ok((engine, event_receiver))
    }

    pub fn session(&self) -> Session {
        self.inner.session.clone()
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

    pub async fn accept_ring(&self, ring_id: u64, mode: AcceptMode) -> Option<CallHandle> {
        let commands = self
            .inner
            .rings
            .lock()
            .expect("rings lock")
            .get(&ring_id)
            .cloned()?;
        let (answer, handle) = oneshot::channel();
        commands.send(RingCommand::Accept(mode, answer)).ok()?;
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

    pub async fn stop(&self) {
        let stop = self.inner.stop.lock().expect("stop lock").take();
        if let Some(stop) = stop {
            let _ = stop.send(());
        }
        // Clear active ring routes and command senders so waiting ring tasks wake up,
        // exit, and release their Arc<Inner> references.
        self.inner.routes.lock().expect("routes lock").clear();
        self.inner.rings.lock().expect("rings lock").clear();
        let tasks: Vec<JoinHandle<()>> =
            std::mem::take(&mut *self.inner.tasks.lock().expect("tasks lock"));
        for task in tasks {
            let _ = task.await;
        }
        // Clear again once router/pump tasks have stopped in case a push raced shutdown.
        self.inner.routes.lock().expect("routes lock").clear();
        self.inner.rings.lock().expect("rings lock").clear();
    }
}

async fn pump_realtime(mut realtime: Realtime, inner: Arc<Inner>, mut stop: oneshot::Receiver<()>) {
    let mut last_status = None;
    loop {
        tokio::select! {
            event = realtime.recv() => match event {
                Some(RealtimeEvent::Endpoint(endpoint)) => *inner.endpoint.lock().expect("endpoint lock") = endpoint,
                Some(RealtimeEvent::Status(status)) => {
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
) {
    while let Some(callback) = callbacks.recv().await {
        if callback.path.is_empty() {
            engine.handle_push(callback);
        } else {
            engine.inner.route(callback);
        }
    }
}

impl CallEngine {
    fn handle_push(&self, callback: TrouterCallback) {
        self.inner.reply(callback.request_id, 200, "");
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
        let ring_id = self.inner.next_ring_id.fetch_add(1, Ordering::SeqCst);
        let (commands, receiver) = mpsc::unbounded_channel();
        self.inner
            .rings
            .lock()
            .expect("rings lock")
            .insert(ring_id, commands);
        tokio::spawn(ring_task(self.clone(), notification, ring_id, receiver));
    }
}

fn prefetch_relay(inner: Arc<Inner>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let (_grant, _selection) = tokio::join!(
            inner.relay.grant(&inner.session),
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
    inner.emit(EngineEvent::Incoming(IncomingRing {
        ring_id,
        caller: notification.caller.clone(),
        thread_id: notification.thread_id.clone(),
        video: notification.video,
        is_group: notification.is_multi_party,
        subject: notification.subject.clone(),
    }));
    ring_wait_loop(
        engine,
        notification,
        attached,
        links,
        participant,
        ring_id,
        callbacks,
        commands,
        signaling,
        timeline,
        RING_TIMEOUT + RING_TASK_GRACE,
    )
    .await;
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
    mut commands: mpsc::UnboundedReceiver<RingCommand>,
    signaling: Signaling,
    timeline: Timeline,
    limit: Duration,
) {
    let inner = engine.inner.clone();
    let route_id = links.call_id().to_owned();
    let sleep = tokio::time::sleep(limit);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            () = &mut sleep => {
                // Teams never ended the ring: tell the UI too, so no toast outlives the task.
                inner.emit(EngineEvent::RingEnded {
                    ring_id,
                    kind: EndKind::NoAnswer,
                    answered_by: None,
                });
                break;
            }
            callback = callbacks.recv() => {
                let Some(callback) = callback else { break };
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
            command = commands.recv() => match command {
                Some(RingCommand::Accept(_, answer)) if answer.is_closed() => {
                    if let Some(call_leg) = attached.links.get("callLeg")
                        && let Err(error) = signaling.decline(call_leg).await
                    {
                        timeline.record("decline failed", error.to_string());
                    }
                    break;
                }
                Some(RingCommand::Accept(accept, answer)) => {
                    let (handle, control) = call_channel();
                    let incoming = IncomingCall {
                        accept,
                        notification,
                        attached,
                        links,
                        participant,
                        callbacks,
                    };
                    let _ = answer.send(Some(handle));
                    inner.rings.lock().expect("rings lock").remove(&ring_id);
                    let options = inner.call_options();
                    tokio::spawn(async move {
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
            }
        }
    }
    inner.unregister_route(&route_id);
    inner.rings.lock().expect("rings lock").remove(&ring_id);
}

#[cfg(test)]
mod tests {
    use super::*;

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

    struct DummyTransport;

    impl session::Transport for DummyTransport {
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

        fn diagnose(&self) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
            Box::pin(async { Ok(session::Diagnosis::default()) })
        }
    }

    async fn test_engine() -> CallEngine {
        test_engine_with_events().await.0
    }

    async fn test_engine_with_events() -> (CallEngine, mpsc::UnboundedReceiver<EngineEvent>) {
        let transport: Arc<dyn session::Transport> = Arc::new(DummyTransport);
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
            replier: None,
            gate: Arc::new(tokio::sync::Mutex::new(())),
            endpoint: Mutex::new(TrouterEndpoint {
                endpoint_id: "test-ep".into(),
                trouter_uri: "https://example.invalid/v4/f/abc/unifiedPresenceService".into(),
            }),
            liveness: Liveness::default(),
            routes: Mutex::default(),
            rings: Mutex::default(),
            seen: Mutex::default(),
            next_ring_id: AtomicU64::new(RING_ID_START),
            relay: RelayCache::default(),
            default_camera: Mutex::new(DeviceChoice::SystemDefault),
            default_mic: Mutex::new(MicSettings::default()),
            runtime: tokio::runtime::Handle::current(),
            events,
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
            video: false,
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
    async fn stop_terminates_active_ring_tasks_and_drops_inner() {
        let engine = test_engine().await;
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
            commands_rx,
            signaling,
            timeline,
            Duration::from_secs(60),
        ));
        tokio::task::yield_now().await;

        engine.stop().await;
        timeout(Duration::from_secs(2), ring_handle)
            .await
            .expect("ring task should finish promptly on stop")
            .expect("ring task should not panic");
        drop(engine);
        assert!(
            weak.upgrade().is_none(),
            "Inner should be dropped with no leaked Arc cycle"
        );
    }

    #[tokio::test]
    async fn ring_wait_loop_times_out_and_cleans_up_without_end_callback() {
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
            commands_rx,
            signaling,
            timeline,
            Duration::from_millis(30),
        ));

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
}
