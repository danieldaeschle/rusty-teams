use app_base::diagnostics::SessionDiagnostics;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use std::time::Duration;
use tokio::sync::{Notify, OnceCell, watch};
use tokio::time::Instant;

use calling::camera::CameraStart;
use calling::{
    AcceptMode, BackgroundCache, CallControl, CallEngine, CallHandle, CallSpec, CallState,
    CallUpdate, DefaultBackground, DeviceChoice, EndReason, EngineConfig, EngineEvent,
    MeetingTarget, MicSettings, PreparedCall, call_channel,
};
use session::{Session, SessionConfig, Transport};

use super::planned_rooms::InvitedPeople;
use super::schedule::{Invitee, MeetingDraft, attendee_for, invite_once};

const START_RETRY_STEPS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
];
const NEW_MEETING_WAITS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];
const NEW_MEETING_LIMIT: Duration = Duration::from_secs(20);
const START_RETRY_STEADY: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq)]
enum NewMeetingLink {
    Named(MeetingTarget),
    /// A short link (`/meet/<code>?p=<passcode>`): Teams has to say which meeting it is.
    Code(serde_json::Value),
}

fn new_meeting_link(join_url: &str) -> Result<NewMeetingLink, &'static str> {
    if let Some(target) = calling::breakout::target_from_join_url(join_url) {
        return Ok(NewMeetingLink::Named(target));
    }
    match teams_core::parse_meeting_link(join_url) {
        Some(teams_core::MeetingLink::Code(code)) => Ok(NewMeetingLink::Code(code.meeting_data())),
        _ => Err("the join link does not name the meeting"),
    }
}

async fn new_meeting_options(
    engine: &CallEngine,
    event_id: Option<&str>,
    join_url: Option<&str>,
) -> Result<(calling::MeetingTarget, calling::MeetingOptions), String> {
    let session = &engine.session();
    let join_url = match (join_url, event_id) {
        (Some(join_url), _) => join_url.to_owned(),
        (None, Some(event_id)) => {
            let event = chatsvc::Calendar::new(session)
                .event_details(event_id, None)
                .await
                .map_err(|error| error.to_string())?;
            let join_url = event["onlineMeeting"]["joinUrl"].as_str();
            join_url.ok_or("no join link yet")?.to_owned()
        }
        (None, None) => return Err("no join link".to_owned()),
    };
    let target = match new_meeting_link(&join_url)? {
        NewMeetingLink::Named(target) => target,
        NewMeetingLink::Code(meeting_data) => engine
            .resolve_meeting(&meeting_data)
            .await
            .map_err(|error| error.to_string())?,
    };
    let current = calling::meeting_options::fetch(session, &target)
        .await
        .map_err(|error| error.to_string())?;
    Ok((target, current))
}

pub(super) fn not_ready() -> String {
    app_base::ui_locale::tr("calls.notice.service_unreachable")
}
/// What a call says when Microsoft refuses the session: waiting cannot help, a sign-in can.
pub(super) fn sign_in_needed() -> String {
    app_base::ui_locale::tr("calls.notice.sign_in_needed")
}
const READY_WAIT: Duration = Duration::from_secs(30);
/// Why a call cannot start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NotReady {
    Unreachable,
    SignInNeeded,
}

impl NotReady {
    fn text(self) -> String {
        match self {
            NotReady::Unreachable => not_ready(),
            NotReady::SignInNeeded => sign_in_needed(),
        }
    }
}

/// Microsoft refused the session at an engine start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Refused {
    /// Teams may still renew the session on its own (`renewal_wait`).
    expired: bool,
    /// Teams web itself asks for the sign-in, so the sign-in window stays open until it is done.
    teams_asks: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct StartState {
    /// Starts begun so far, and the number of the last one that failed.
    begun: u64,
    failed: u64,
    refused: Option<Refused>,
    /// Since when the session counts as expired. Another failure keeps it: live updates can fail
    /// before the start gets to the refused token.
    expired_since: Option<Instant>,
    sign_in: bool,
}

/// How the engine starts go, for the calls that wait for one.
#[derive(Debug, Default)]
struct Starts {
    state: watch::Sender<StartState>,
    /// Cuts the pause before the next start short.
    wake: Notify,
    /// Set by `CallLauncher::shutdown` so in-flight attempts stop or drop their engine.
    cancelled: AtomicBool,
    /// Handle to the currently running `start_with_retry` attempt.
    attempt: Mutex<Option<tokio::task::AbortHandle>>,
    /// Signals `true` once the currently running attempt future has finished unwinding
    /// (including after abort), so `shutdown` drains cleanup only after drops register.
    attempt_done: Mutex<Option<watch::Receiver<bool>>>,
    log: SessionDiagnostics,
}

impl Starts {
    fn begin(&self) {
        self.state.send_modify(|state| state.begun += 1);
    }

    fn failed(&self, refused: Option<Refused>) {
        self.state.send_modify(|state| {
            state.failed = state.begun;
            state.refused = refused;
            state.sign_in = match refused {
                Some(Refused { expired: true, .. }) => {
                    let since = *state.expired_since.get_or_insert_with(Instant::now);
                    since.elapsed() >= crate::renewal_wait::WAIT
                }
                Some(_) => {
                    state.expired_since = None;
                    true
                }
                None => false,
            };
        });
    }
}

pub struct CallLauncher {
    engine: watch::Sender<Option<CallEngine>>,
    rejected_engine: Arc<Mutex<Option<CallEngine>>>,
    starts: Arc<Starts>,
    default_camera: Mutex<DeviceChoice>,
    default_mic: Mutex<MicSettings>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Signals `true` once any predecessor launcher's teardown has finished, shared with
    /// `shutdown()` so aborting a waiting launcher never drops the predecessor chain.
    predecessor_done: watch::Receiver<bool>,
    home_tenant_id: OnceCell<String>,
}

impl CallLauncher {
    /// Stops the startup/event loop, cancels any in-flight start attempt, and stops the engine.
    /// Returns a handle that completes once both any predecessor teardown and this launcher's
    /// engine cleanup have finished.
    pub fn shutdown(&self) -> Option<tokio::task::JoinHandle<()>> {
        let (previous, attempt_done) = {
            let mut attempt = self.starts.attempt.lock().expect("attempt lock");
            self.starts.cancelled.store(true, Ordering::SeqCst);
            if let Some(attempt) = attempt.take() {
                attempt.abort();
            }
            let attempt_done = self
                .starts
                .attempt_done
                .lock()
                .expect("attempt_done lock")
                .take();
            let previous = self.engine.borrow().clone();
            self.engine.send_replace(None);
            (previous, attempt_done)
        };
        let rejected_engine = self.rejected_engine.clone();
        self.starts.wake.notify_waiters();
        let task = self.task.lock().expect("launcher task lock").take();
        if let Some(task) = task.as_ref() {
            task.abort();
        }
        let mut predecessor_done = self.predecessor_done.clone();
        let predecessor_pending = !*predecessor_done.borrow();
        Some(crate::runtime::handle().spawn(async move {
            if predecessor_pending {
                let _ = predecessor_done.wait_for(|done| *done).await;
            }
            if let Some(task) = task {
                let _ = task.await;
            }
            if let Some(mut attempt_done) = attempt_done {
                let _ = attempt_done.wait_for(|done| *done).await;
            }
            if let Some(engine) = previous {
                engine.stop().await;
            }
            let rejected = rejected_engine.lock().expect("rejected engine lock").take();
            if let Some(engine) = rejected {
                engine.stop().await;
            }
            chatsvc::realtime::wait_pending_cleanup().await;
        }))
    }

    fn publish_started_engine(&self, engine: &CallEngine) -> bool {
        let _guard = self.starts.attempt.lock().expect("attempt lock");
        if self.starts.cancelled.load(Ordering::SeqCst) {
            *self.rejected_engine.lock().expect("rejected engine lock") = Some(engine.clone());
            return false;
        }
        // Apply saved device preferences before publishing so calls started right at
        // readiness never observe engine defaults.
        engine.set_default_camera(self.default_camera.lock().expect("camera lock").clone());
        engine.set_default_mic(*self.default_mic.lock().expect("mic lock"));
        self.engine.send_replace(Some(engine.clone()));
        true
    }

    /// `on_consumer_refusal` runs when Microsoft refuses the account as a personal one: the
    /// engine never starts, and it may be the only part of the app that sees the refusal.
    pub fn start(
        transport: Arc<dyn Transport>,
        ringable: bool,
        log: SessionDiagnostics,
        on_event: impl Fn(EngineEvent) + Send + 'static,
        on_consumer_refusal: impl Future<Output = ()> + Send + 'static,
    ) -> Arc<CallLauncher> {
        Self::start_in_tenant(
            transport,
            None,
            ringable,
            log,
            on_event,
            on_consumer_refusal,
        )
    }

    /// Starts the work calling engine, optionally pinned to a guest `tenant` when the account's
    /// home tenant is the consumer tenant.
    pub fn start_in_tenant(
        transport: Arc<dyn Transport>,
        tenant: Option<String>,
        ringable: bool,
        log: SessionDiagnostics,
        on_event: impl Fn(EngineEvent) + Send + 'static,
        on_consumer_refusal: impl Future<Output = ()> + Send + 'static,
    ) -> Arc<CallLauncher> {
        let launcher = Arc::new(CallLauncher {
            engine: watch::channel(None).0,
            rejected_engine: Arc::new(Mutex::new(None)),
            starts: Arc::new(Starts {
                log: log.clone(),
                ..Starts::default()
            }),
            default_camera: Mutex::new(DeviceChoice::SystemDefault),
            default_mic: Mutex::new(MicSettings::default()),
            task: Mutex::new(None),
            predecessor_done: watch::channel(true).1,
            home_tenant_id: OnceCell::new(),
        });
        let running = launcher.clone();
        // Kept across retries: a fresh session would forget the token cooldown and reload the tabs each try.
        let sessions = Arc::new(OnceCell::new());
        let handle = crate::runtime::handle().spawn(async move {
            let Some((engine, mut events)) = start_with_retry(
                || {
                    start_engine(
                        transport.clone(),
                        tenant.clone(),
                        sessions.clone(),
                        ringable,
                        log.clone(),
                    )
                },
                &running.starts,
                start_refused,
                &START_RETRY_STEPS,
                START_RETRY_STEADY,
            )
            .await
            else {
                on_consumer_refusal.await;
                return;
            };
            if running.starts.cancelled.load(Ordering::SeqCst) {
                engine.stop().await;
                return;
            }
            let endpoints = chatsvc::endpoints::resolve(&engine.session()).await;
            log.record(format!(
                "calls: engine ready, registered with the registrar (host {}, registrar {})",
                endpoints
                    .trouter_host
                    .as_deref()
                    .unwrap_or(chatsvc::realtime::DEFAULT_TROUTER_HOST),
                chatsvc::endpoints::registrar_host(&endpoints.registrar)
            ));
            engine.set_default_camera(running.default_camera.lock().expect("camera lock").clone());
            engine.set_default_mic(*running.default_mic.lock().expect("mic lock"));
            running.engine.send_replace(Some(engine));
            while let Some(event) = events.recv().await {
                on_event(event);
            }
        });
        *launcher.task.lock().expect("launcher task lock") = Some(handle);
        launcher
    }

    /// Starts the personal Teams Free calling engine from an already-verified personal
    /// `Session` (e.g. from `BackendEvent::PersonalSession`), preserving the shared revocation
    /// flag while giving `poll_session` its own page queue via `with_independent_page_queue()`.
    pub fn start_personal_from_session(
        session: Session,
        ringable: bool,
        identity: calling::signaling::SelfIdentity,
        log: SessionDiagnostics,
        on_event: impl Fn(EngineEvent) + Send + 'static,
    ) -> Arc<CallLauncher> {
        Self::start_personal_from_session_after(session, ringable, identity, None, log, on_event)
    }

    /// Like `start_personal_from_session`, but waits for `after` (a previous launcher's
    /// shutdown task) to finish cleaning up its page runner before starting the replacement.
    pub fn start_personal_from_session_after(
        session: Session,
        ringable: bool,
        identity: calling::signaling::SelfIdentity,
        after: Option<tokio::task::JoinHandle<()>>,
        log: SessionDiagnostics,
        on_event: impl Fn(EngineEvent) + Send + 'static,
    ) -> Arc<CallLauncher> {
        let (after_tx, after_rx) = watch::channel(after.is_none());
        if let Some(previous_stop) = after {
            crate::runtime::handle().spawn(async move {
                let _ = previous_stop.await;
                let _ = after_tx.send(true);
            });
        }
        let launcher = Arc::new(CallLauncher {
            engine: watch::channel(None).0,
            rejected_engine: Arc::new(Mutex::new(None)),
            starts: Arc::new(Starts {
                log: log.clone(),
                ..Starts::default()
            }),
            default_camera: Mutex::new(DeviceChoice::SystemDefault),
            default_mic: Mutex::new(MicSettings::default()),
            task: Mutex::new(None),
            predecessor_done: after_rx.clone(),
            home_tenant_id: OnceCell::new(),
        });
        let running = launcher.clone();
        let poll_session = session.with_independent_page_queue();
        let handle = crate::runtime::handle().spawn(async move {
            let mut predecessor_done = after_rx;
            let _ = predecessor_done.wait_for(|done| *done).await;
            if running.starts.cancelled.load(Ordering::SeqCst) {
                return;
            }
            let Some((_engine, mut events)) = start_with_retry(
                || {
                    let session = session.clone();
                    let poll_session = poll_session.clone();
                    let identity = identity.clone();
                    let running_for_attempt = running.clone();
                    let log = log.clone();
                    async move {
                        let (engine, events) = start_personal_engine_with_sessions(
                            session,
                            poll_session,
                            ringable,
                            identity,
                            log,
                        )
                        .await?;
                        if !running_for_attempt.publish_started_engine(&engine) {
                            return Err(calling::Error::Signaling("launcher cancelled".into()));
                        }
                        Ok((engine, events))
                    }
                },
                &running.starts,
                start_refused,
                &START_RETRY_STEPS,
                START_RETRY_STEADY,
            )
            .await
            else {
                return;
            };
            // `publish_started_engine` already handed this engine to `shutdown()`, which owns its
            // teardown; stopping it here too would race for the shared realtime task handles.
            if running.starts.cancelled.load(Ordering::SeqCst) {
                return;
            }
            log.record("calls: personal engine ready (personal trouter / cpconv)");
            while let Some(event) = events.recv().await {
                on_event(event);
            }
        });
        *launcher.task.lock().expect("launcher task lock") = Some(handle);
        launcher
    }

    fn engine(&self) -> Option<CallEngine> {
        self.engine.borrow().clone()
    }

    async fn ready_engine(&self) -> Result<CallEngine, String> {
        wait_until_ready(self.engine.subscribe(), &self.starts, READY_WAIT)
            .await
            .map_err(NotReady::text)
    }

    /// Whether the sign-in window helps. Without Teams web asking for the sign-in, the window
    /// would take the chat token that still works for a finished sign-in and close at once.
    pub fn teams_asks_for_sign_in(&self) -> bool {
        let refused = self.starts.state.borrow().refused;
        refused.is_some_and(|refused| refused.teams_asks)
    }

    pub(super) fn start_when_ready(
        &self,
        spec: CallSpec,
        concurrent: bool,
        camera: CameraStart,
    ) -> CallHandle {
        let (handle, mut control) = call_channel();
        let start_camera = camera != CameraStart::Off;
        match camera {
            CameraStart::Preview(binding) => control.bind_preview_camera(binding),
            CameraStart::Running(running) => control.hand_over_camera(running),
            CameraStart::Off | CameraStart::Saved => {}
        }
        if let Some(engine) = self.engine() {
            engine.start_call_on(spec, concurrent, start_camera, control);
            return handle;
        }
        let (ready, starts) = (self.engine.subscribe(), self.starts.clone());
        crate::runtime::handle().spawn(async move {
            queue_outgoing(
                ready,
                &starts,
                READY_WAIT,
                spec,
                concurrent,
                start_camera,
                control,
            )
            .await
        });
        handle
    }

    /// `None` until the calling engine runs; the click then joins the normal way.
    pub(super) fn prepare_meeting(&self, target: MeetingTarget) -> Option<PreparedCall> {
        Some(self.engine()?.prepare_meeting(target))
    }

    pub fn set_default_camera(&self, camera: DeviceChoice) {
        // Not while a started engine takes over the saved choice: it would keep the old one.
        let _publishing = self.starts.attempt.lock().expect("attempt lock");
        *self.default_camera.lock().expect("camera lock") = camera.clone();
        if let Some(engine) = self.engine() {
            engine.set_default_camera(camera);
        }
    }

    pub fn set_default_mic(&self, mic: MicSettings) {
        let _publishing = self.starts.attempt.lock().expect("attempt lock");
        *self.default_mic.lock().expect("mic lock") = mic;
        if let Some(engine) = self.engine() {
            engine.set_default_mic(mic);
        }
    }

    pub fn start_call(&self, spec: CallSpec) -> CallHandle {
        self.start_when_ready(spec, false, CameraStart::Off)
    }

    pub fn start_video_call(&self, spec: CallSpec) -> CallHandle {
        self.start_when_ready(spec, false, CameraStart::Saved)
    }

    pub fn start_consult(&self, spec: CallSpec) -> CallHandle {
        self.start_when_ready(spec, true, CameraStart::Off)
    }

    pub async fn accept_ring(
        &self,
        ring_id: u64,
        mode: AcceptMode,
        concurrent: bool,
    ) -> Option<CallHandle> {
        self.ready_engine()
            .await
            .ok()?
            .accept_ring(ring_id, mode, concurrent)
            .await
    }

    pub fn decline_ring(&self, ring_id: u64) {
        if let Some(engine) = self.engine() {
            engine.decline_ring(ring_id);
        }
    }

    pub fn drop_ring(&self, ring_id: u64) {
        if let Some(engine) = self.engine() {
            engine.drop_ring(ring_id);
        }
    }

    pub async fn refresh_backgrounds(
        &self,
        cache: &BackgroundCache,
        thumbnails: usize,
    ) -> Option<Vec<DefaultBackground>> {
        let session = self.ready_engine().await.ok()?.session();
        let catalog = cache.refresh_catalog(&session).await.ok()?;
        for image in catalog.iter().take(thumbnails) {
            let _ = cache.ensure_thumbnail(&session, image).await;
        }
        Some(catalog)
    }

    pub async fn download_background(
        &self,
        cache: &BackgroundCache,
        image: &DefaultBackground,
    ) -> Option<std::path::PathBuf> {
        let session = self.ready_engine().await.ok()?.session();
        cache.ensure_image(&session, image).await.ok()
    }

    pub async fn resolve_meeting(
        &self,
        meeting_data: &serde_json::Value,
    ) -> Result<MeetingTarget, String> {
        self.ready_engine()
            .await?
            .resolve_meeting(meeting_data)
            .await
            .map_err(|error| error.to_string())
    }

    pub(super) async fn watch_attendance(
        &self,
        target: MeetingTarget,
        source: calling::call::prejoin::RosterSource,
        updates: watch::Sender<Arc<calling::call::prejoin::Attendance>>,
    ) {
        use calling::call::prejoin::RosterSource;
        let (view, live) = match &source {
            RosterSource::Banner(..) => ("banner", true),
            RosterSource::Prejoin(url) => ("prejoin", url.is_some()),
        };
        let started = std::time::Instant::now();
        let report = |status: &str| {
            self.starts.log.record(format!(
                "calls: {view} roster live_url={live} {status} after {} ms",
                started.elapsed().as_millis()
            ));
        };
        let engine = tokio::select! {
            _ = updates.closed() => return,
            engine = self.ready_engine() => engine,
        };
        if let Ok(engine) = engine {
            engine
                .watch_attendance(&target, source, updates, report)
                .await;
        } else {
            report("engine unavailable");
        }
    }

    pub async fn create_meet_now(&self, subject: &str) -> Result<String, String> {
        let session = self.ready_engine().await?.session();
        chatsvc::Calendar::new(&session)
            .create_meet_now(subject)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn resolve_new_event(
        &self,
        draft: MeetingDraft,
    ) -> Result<chatsvc::NewEvent, String> {
        let session = self.ready_engine().await?.session();
        let graph = graph::Graph::new(session);
        let mut attendees = Vec::with_capacity(draft.people.len() + draft.optional_people.len());
        for invitee in draft.people.iter().chain(&draft.optional_people) {
            let looked_up = match invitee.mail {
                Some(_) => None,
                None => graph.user_mail(&invitee.user_id).await.ok().flatten(),
            };
            attendees.push(attendee_for(invitee, looked_up)?);
        }
        let mut optional_attendees = attendees.split_off(draft.people.len());
        invite_once(&mut attendees, &mut optional_attendees);
        Ok(chatsvc::NewEvent {
            subject: draft.subject,
            start: draft.start,
            end: draft.end,
            local_start: draft.local_start,
            local_end: draft.local_end,
            time_zone_name: draft.time_zone_name,
            day_shift: draft.day_shift,
            attendees,
            optional_attendees,
            repeat: draft.repeat,
            details: draft.details,
            show_as: draft.show_as,
            rooms: draft
                .rooms
                .into_iter()
                .map(|room| chatsvc::Attendee {
                    name: room.name,
                    address: room.address,
                })
                .collect(),
            location: draft.location,
            options: draft.options,
        })
    }

    pub async fn create_meeting(
        &self,
        draft: MeetingDraft,
    ) -> Result<chatsvc::CreatedEvent, String> {
        let session = self.ready_engine().await?.session();
        let event = self.resolve_new_event(draft).await?;
        chatsvc::Calendar::new(&session)
            .create_event(&event)
            .await
            .map_err(|error| error.to_string())
    }

    /// Writes the event with the Teams link it already has, or without one.
    pub async fn create_resolved_meeting(
        &self,
        event: &chatsvc::NewEvent,
        join_url: Option<&str>,
    ) -> Result<chatsvc::CreatedEvent, String> {
        let session = self.ready_engine().await?.session();
        let calendar = chatsvc::Calendar::new(&session);
        match join_url {
            Some(join_url) => calendar.create_event_with_join(event, join_url).await,
            None => calendar.create_event(event).await,
        }
        .map_err(|error| error.to_string())
    }

    pub async fn meeting_rooms(&self) -> Result<Vec<graph::MeetingRoom>, String> {
        let session = self.ready_engine().await?.session();
        graph::Graph::new(session)
            .meeting_rooms()
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn room_user_id(&self, address: &str) -> Result<Option<String>, String> {
        let session = self.ready_engine().await?.session();
        graph::Graph::new(session)
            .room_user_id(address)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn room_of(&self, user_id: &str) -> Option<graph::MeetingRoom> {
        let session = self.ready_engine().await.ok()?.session();
        let room = graph::Graph::new(session).room_of(user_id).await;
        room.ok().flatten()
    }

    pub async fn schedules(
        &self,
        addresses: &[String],
        start: chrono::DateTime<chrono::Utc>,
        end: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<chatsvc::PersonSchedule>, String> {
        let session = self.ready_engine().await?.session();
        chatsvc::Calendar::new(&session)
            .schedules(addresses, start, end)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn mail_of(&self, invitee: &Invitee) -> Option<String> {
        if invitee.mail.is_some() {
            return invitee.mail.clone();
        }
        let session = self.engine()?.session();
        graph::Graph::new(session)
            .user_mail(&invitee.user_id)
            .await
            .ok()
            .flatten()
    }

    pub async fn time_zone_name(&self, mail: &str) -> Option<String> {
        let session = self.engine()?.session();
        graph::Graph::new(session)
            .time_zone_name(mail)
            .await
            .ok()
            .flatten()
    }

    pub async fn respond_to_event(
        &self,
        event_id: &str,
        ical_uid: Option<&str>,
        reply: chatsvc::Reply,
        send_response: bool,
        comment: &str,
    ) -> Result<(), String> {
        let session = self.ready_engine().await?.session();
        chatsvc::Calendar::new(&session)
            .respond(event_id, ical_uid, reply, send_response, comment)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn forward_event(
        &self,
        event_id: &str,
        ical_uid: Option<&str>,
        people: &[Invitee],
        comment: &str,
    ) -> Result<(), String> {
        let session = self.ready_engine().await?.session();
        let graph = graph::Graph::new(session.clone());
        let mut recipients = Vec::with_capacity(people.len());
        for invitee in people {
            let looked_up = match invitee.mail {
                Some(_) => None,
                None => graph.user_mail(&invitee.user_id).await.ok().flatten(),
            };
            recipients.push(attendee_for(invitee, looked_up)?);
        }
        chatsvc::Calendar::new(&session)
            .forward(event_id, ical_uid, &recipients, comment)
            .await
            .map_err(|error| error.to_string())
    }

    /// Saves `changes`, or only reads when there are none.
    pub async fn meeting_options(
        &self,
        target: &calling::MeetingTarget,
        changes: &[calling::OptionWrite],
    ) -> Result<calling::MeetingOptions, String> {
        let session = self.ready_engine().await?.session();
        calling::meeting_options::save(&session, target, changes)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn event_rooms(
        &self,
        target: &MeetingTarget,
        request: &calling::RoomsRequest,
    ) -> Result<calling::MeetingRooms, String> {
        let session = self.ready_engine().await?.session();
        calling::breakout_rooms::run(&session, target, request)
            .await
            .map_err(|error| error.to_string())
    }

    /// The people who can get a room, as Teams web finds them: who is invited, their profiles by
    /// address, and the options for who runs the meeting.
    pub async fn invited_people(
        &self,
        target: &MeetingTarget,
        event: &calling::breakout_rooms::MeetingEvent,
    ) -> Result<InvitedPeople, String> {
        let session = self.ready_engine().await?.session();
        let (invited, options) = tokio::join!(
            calling::breakout_rooms::invited(&session, target, event),
            calling::meeting_options::fetch(&session, target),
        );
        let invited = invited.map_err(|error| error.to_string())?;
        let options = options.map_err(|error| error.to_string())?;
        let emails: Vec<String> = invited.iter().map(|person| person.email.clone()).collect();
        let profiles = match emails.is_empty() {
            true => Ok(Vec::new()),
            false => {
                let profiles = chatsvc::UserProfiles::new(&session);
                profiles.fetch_by_email(&emails).await
            }
        };
        let profiles = match profiles {
            Ok(profiles) => profiles,
            // Only the names are missing then: the addresses stand in for them.
            Err(_) if invited.iter().all(|person| person.mri.is_some()) => Vec::new(),
            Err(error) => return Err(error.to_string()),
        };
        Ok(InvitedPeople::new(
            &invited,
            &profiles,
            &options,
            &target.organizer_id,
        ))
    }

    /// Sets the picked options of a meeting that was just created. Teams may not know a new
    /// meeting for a moment, and Outlook may add its link later, so reading is tried again.
    pub async fn set_new_meeting_options(
        &self,
        event_id: Option<&str>,
        join_url: Option<&str>,
        picks: &calling::OptionPicks,
    ) -> Result<(), String> {
        let work = async {
            let engine = self.ready_engine().await?;
            let mut waits = NEW_MEETING_WAITS.into_iter();
            let (target, current) = loop {
                match new_meeting_options(&engine, event_id, join_url).await {
                    Ok(found) => break found,
                    Err(error) => match waits.next() {
                        Some(wait) => tokio::time::sleep(wait).await,
                        None => return Err(error),
                    },
                }
            };
            calling::meeting_options::save_picks(&engine.session(), &target, &current, picks)
                .await
                .map_err(|error| error.to_string())
        };
        // The form waits for this, and the meeting exists already.
        tokio::time::timeout(NEW_MEETING_LIMIT, work)
            .await
            .unwrap_or_else(|_| Err("setting the options took too long".to_owned()))
    }

    pub async fn change_calendar_event(
        &self,
        event_id: &str,
        ical_uid: Option<&str>,
        change: &chatsvc::EventChange,
    ) -> Result<(), String> {
        let session = self.ready_engine().await?.session();
        chatsvc::Calendar::new(&session)
            .change_event(event_id, ical_uid, change)
            .await
            .map_err(|error| error.to_string())
    }

    async fn home_call_identity(&self) -> Result<(Session, String, String), String> {
        let engine = self.ready_engine().await?;
        let session = engine.session();
        let user_id = engine.user_id().to_owned();
        let tenant_id = self
            .home_tenant_id
            .get_or_try_init(|| async {
                let tenants = chatsvc::list_tenants(&session)
                    .await
                    .map_err(|error| error.to_string())?;
                chatsvc::settle_home(tenants, Some(&user_id))
                    .into_iter()
                    .find(|tenant| tenant.home)
                    .map(|tenant| tenant.id)
                    .ok_or_else(|| "home tenant not found".to_owned())
            })
            .await?
            .clone();
        Ok((session, tenant_id, user_id))
    }

    /// Reads both the tenant speaker-attribution policy and the user's transcript setting from
    /// the home account used for calls (including when browsing a guest org). Both reads must
    /// succeed so an unreadable policy never falls back to an unconfirmed default.
    pub async fn caption_attribution(
        &self,
    ) -> Result<(chatsvc::RecordingPolicy, chatsvc::TranscriptMeetingSettings), String> {
        let (session, tenant_id, user_id) = self.home_call_identity().await?;
        let policy_client = chatsvc::LanguageSettingsClient::new(&session);
        let settings_client = chatsvc::TranscriptSettingsClient::new(&session);
        let (policy, settings) = tokio::try_join!(
            async {
                policy_client
                    .read_recording_policy()
                    .await
                    .map_err(|error| error.to_string())
            },
            async {
                settings_client
                    .read(&tenant_id, &user_id)
                    .await
                    .map_err(|error| error.to_string())
            }
        )?;
        Ok((policy, settings))
    }

    /// Saves the user's speaker-attribution preference to the home account used for calls.
    pub async fn save_caption_attribution(&self, identify_me: bool) -> Result<(), String> {
        let (session, tenant_id, user_id) = self.home_call_identity().await?;
        chatsvc::TranscriptSettingsClient::new(&session)
            .write(&tenant_id, &user_id, identify_me)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn busy_on_busy(&self) -> Result<Option<chatsvc::busy_on_busy::BusyOnBusy>, String> {
        let session = self.ready_engine().await?.session();
        chatsvc::busy_on_busy::BusyOnBusyClient::new(&session)
            .read()
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn save_busy_on_busy(
        &self,
        choice: chatsvc::busy_on_busy::BusyOnBusy,
    ) -> Result<(), String> {
        let session = self.ready_engine().await?.session();
        chatsvc::busy_on_busy::BusyOnBusyClient::new(&session)
            .write(choice)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn propose_new_time(
        &self,
        event_id: &str,
        ical_uid: Option<&str>,
        reply: chatsvc::Reply,
        time: chatsvc::ProposedTime,
        comment: &str,
    ) -> Result<(), String> {
        let session = self.ready_engine().await?.session();
        chatsvc::Calendar::new(&session)
            .propose_new_time(event_id, ical_uid, reply, time, comment)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn calendar_event_details(
        &self,
        event_id: &str,
        ical_uid: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let session = self.ready_engine().await?.session();
        chatsvc::Calendar::new(&session)
            .event_details(event_id, ical_uid)
            .await
            .map_err(|error| error.to_string())
    }

    /// Reads the meeting again right before the PATCH, so the join block and the attendee roles in
    /// it are the server's current ones, not what the form opened with. When that read is not
    /// enough to replace the details or people safely, nothing is written.
    pub async fn update_meeting(
        &self,
        event_id: &str,
        lookup_uid: Option<&str>,
        original: MeetingDraft,
        edited: MeetingDraft,
    ) -> Result<(), String> {
        let original = self.resolve_new_event(original).await?;
        let edited = self.resolve_new_event(edited).await?;
        let session = self.ready_engine().await?.session();
        let calendar = chatsvc::Calendar::new(&session);
        let (graph_id, current) = calendar
            .event_for_update(event_id, lookup_uid)
            .await
            .map_err(|error| error.to_string())?;
        let patch = chatsvc::event_update_body(&original, &edited, &current)
            .ok_or_else(|| app_base::ui_locale::tr("calls.meeting.err_edit_outdated"))?;
        calendar
            .update_event(&graph_id, patch)
            .await
            .map_err(|error| error.to_string())
    }

    /// The master is read first: its own start and zone say where the new time of day goes.
    pub async fn move_series(
        &self,
        master_id: &str,
        from: chrono::DateTime<chrono::Utc>,
        to: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), String> {
        let session = self.ready_engine().await?.session();
        let calendar = chatsvc::Calendar::new(&session);
        let (graph_id, master) = calendar
            .event_for_update(master_id, None)
            .await
            .map_err(|error| error.to_string())?;
        let patch = chatsvc::series_move_body(&master, from, to)
            .ok_or_else(|| app_base::ui_locale::tr("calendar.actions.err_failed"))?;
        calendar
            .update_event(&graph_id, patch)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn delete_calendar_event(
        &self,
        event_id: &str,
        ical_uid: Option<&str>,
        cancel_note: Option<&str>,
    ) -> Result<(), String> {
        let session = self.ready_engine().await?.session();
        let calendar = chatsvc::Calendar::new(&session);
        match cancel_note {
            Some(note) => calendar.cancel_event(event_id, ical_uid, note).await,
            None => calendar.delete_event(event_id, ical_uid).await,
        }
        .map_err(|error| error.to_string())
    }

    pub async fn calendar_view(
        &self,
        start: chrono::DateTime<chrono::Utc>,
        end: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<chatsvc::CalendarEvent>, String> {
        let session = self.ready_engine().await?.session();
        chatsvc::Calendar::new(&session)
            .calendar_view(start, end)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn reminder_view(
        &self,
        start: chrono::DateTime<chrono::Utc>,
        end: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<chatsvc::Reminder>, String> {
        let session = self.engine().ok_or_else(|| not_ready())?.session();
        chatsvc::Calendar::new(&session)
            .reminder_view(start, end)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn snooze_reminder(
        &self,
        event_id: &str,
        until: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), String> {
        let session = self.ready_engine().await?.session();
        chatsvc::Calendar::new(&session)
            .snooze_reminder(event_id, until)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn dismiss_reminder(&self, event_id: &str) -> Result<(), String> {
        let session = self.ready_engine().await?.session();
        chatsvc::Calendar::new(&session)
            .dismiss_reminder(event_id)
            .await
            .map_err(|error| error.to_string())
    }
}

fn start_refused(error: &calling::Error) -> Option<Refused> {
    let (calling::Error::Session(error) | calling::Error::Realtime(chatsvc::Error::Session(error))) =
        error
    else {
        return None;
    };
    // A personal account has its own way out, see `start_with_retry`.
    if session::is_consumer_token_refused(&error.to_string()) {
        return None;
    }
    let refused = error.refresh_refused() || matches!(error, session::Error::LoginRequired(_));
    refused.then(|| Refused {
        expired: error.teams_session_expired(),
        teams_asks: error.teams_asks_for_sign_in(),
    })
}

/// Retries until the engine starts. `None` when Microsoft refuses the account as a personal one:
/// that refusal is permanent, so retrying would only spin.
async fn start_with_retry<T, E, F, S>(
    mut start: S,
    starts: &Starts,
    refused: impl Fn(&E) -> Option<Refused>,
    steps: &[Duration],
    steady: Duration,
) -> Option<T>
where
    T: Send + 'static,
    E: std::fmt::Display + Send + 'static,
    F: Future<Output = Result<T, E>> + Send + 'static,
    S: FnMut() -> F,
{
    let mut last_failure = String::new();
    let mut failures = 0usize;
    loop {
        if starts.cancelled.load(Ordering::SeqCst) {
            return None;
        }
        starts.begin();
        let (done_tx, done_rx) = watch::channel(false);
        let fut = start();
        let handle = {
            let mut attempt = starts.attempt.lock().expect("attempt lock");
            if starts.cancelled.load(Ordering::SeqCst) {
                return None;
            }
            let handle = tokio::spawn(async move {
                struct DoneGuard(watch::Sender<bool>);
                impl Drop for DoneGuard {
                    fn drop(&mut self) {
                        let _ = self.0.send(true);
                    }
                }
                let _guard = DoneGuard(done_tx);
                fut.await
            });
            *attempt = Some(handle.abort_handle());
            *starts.attempt_done.lock().expect("attempt_done lock") = Some(done_rx);
            handle
        };
        let outcome = handle.await;
        {
            *starts.attempt.lock().expect("attempt lock") = None;
            *starts.attempt_done.lock().expect("attempt_done lock") = None;
        }
        let (failure, refusal) = match outcome {
            Ok(Ok(started)) => return Some(started),
            Ok(Err(error)) => (error.to_string(), refused(&error)),
            Err(join_error) => (format!("start task panicked: {join_error}"), None),
        };
        if starts.cancelled.load(Ordering::SeqCst) {
            return None;
        }
        starts.failed(refusal);
        if session::is_consumer_token_refused(&failure) {
            starts
                .log
                .record("calls: engine not started: personal account");
            return None;
        }
        let delay = steps.get(failures).copied().unwrap_or(steady);
        failures += 1;
        if failure != last_failure {
            starts.log.record(format!(
                "calls: engine start failed, retrying in {}s: {failure}",
                delay.as_secs()
            ));
            last_failure = failure;
        }
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = starts.wake.notified() => {}
        }
    }
}

async fn start_engine(
    transport: Arc<dyn Transport>,
    tenant: Option<String>,
    sessions: Arc<OnceCell<(Session, Session)>>,
    ringable: bool,
    log: SessionDiagnostics,
) -> calling::Result<(
    CallEngine,
    tokio::sync::mpsc::UnboundedReceiver<EngineEvent>,
)> {
    let (session, poll_session) = sessions
        .get_or_try_init(|| async move {
            let session =
                Session::with_transport(transport.clone(), SessionConfig::for_app()).await?;
            let poll_session = Session::with_transport(transport, SessionConfig::for_app()).await?;
            let (session, poll_session) = match tenant.as_deref() {
                Some(tenant) => (session.in_tenant(tenant), poll_session.in_tenant(tenant)),
                None => (session, poll_session),
            };
            Ok::<_, calling::Error>((session, poll_session))
        })
        .await?
        .clone();
    let dump_dir = log.call_dumps_dir();
    let config = EngineConfig {
        ringable,
        wait_for_background: true,
        dump_dir,
        ..EngineConfig::default()
    };
    let (engine, events) = CallEngine::start(session, poll_session, config).await?;
    let mut recovery = engine.subscribe_recovery();
    let recovery_log = log.clone();
    tokio::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            match recovery.recv().await {
                Ok(detail) => recovery_log.record(format!("calls: trouter recovery: {detail}")),
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    });
    probe_after_wakes(engine.clone(), log);
    Ok((engine, events))
}

/// Checks the call socket each time the computer wakes up, until the engine stops.
fn probe_after_wakes(wake_engine: CallEngine, log: SessionDiagnostics) {
    let mut wake_rx = crate::wake::subscribe();
    let mut stopped_rx = wake_engine.stopped();
    tokio::spawn(async move {
        let mut probe_task: Option<crate::wake::AbortOnDrop> = None;
        loop {
            let event = tokio::select! {
                _ = stopped_rx.wait_for(|stopped| *stopped) => break,
                wake = crate::wake::next(&mut wake_rx) => match wake {
                    Some(event) => event,
                    None => break,
                },
            };
            if probe_task.as_ref().is_some_and(|task| !task.is_finished()) {
                log.record("wake: calling probe skipped (already in flight)");
                continue;
            }
            let engine = wake_engine.clone();
            let log = log.clone();
            probe_task = Some(crate::wake::AbortOnDrop(tokio::spawn(async move {
                let active = engine.has_active_call();
                let started = Instant::now();
                let outcome = engine.probe_after_wake(crate::wake::CONFIRM_WAIT).await;
                log.record(format!(
                    "wake: calling probe {outcome:?} in {}ms (source={}, active_call={active})",
                    started.elapsed().as_millis(),
                    event.source
                ));
            })));
        }
        drop(probe_task);
    });
}

async fn start_personal_engine_with_sessions(
    session: Session,
    poll_session: Session,
    ringable: bool,
    identity: calling::signaling::SelfIdentity,
    log: SessionDiagnostics,
) -> calling::Result<(
    CallEngine,
    tokio::sync::mpsc::UnboundedReceiver<EngineEvent>,
)> {
    let dump_dir = log.call_dumps_dir();
    let config = EngineConfig {
        ringable,
        personal: true,
        wait_for_background: true,
        dump_dir,
        ..EngineConfig::default()
    };
    let (engine, events) =
        CallEngine::start_personal(session, poll_session, config, identity).await?;
    let mut recovery = engine.subscribe_recovery();
    let recovery_log = log.clone();
    tokio::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            match recovery.recv().await {
                Ok(detail) => {
                    recovery_log.record(format!("calls: personal trouter recovery: {detail}"))
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    });
    probe_after_wakes(engine.clone(), log);
    Ok((engine, events))
}

/// Asks for a new start right away and goes by that one: an earlier refusal may be out of date,
/// for example just after a sign-in.
async fn wait_until_ready<T: Clone>(
    mut ready: watch::Receiver<Option<T>>,
    starts: &Starts,
    timeout: Duration,
) -> Result<T, NotReady> {
    let mut states = starts.state.subscribe();
    let begun = states.borrow().begun;
    starts.wake.notify_one();
    tokio::select! {
        biased;
        value = ready.wait_for(Option::is_some) => value
            .ok()
            .and_then(|value| value.clone())
            .ok_or(NotReady::Unreachable),
        _ = states.wait_for(|state| state.failed > begun && state.sign_in) => {
            Err(NotReady::SignInNeeded)
        }
        _ = tokio::time::sleep(timeout) => {
            let state = *starts.state.borrow();
            Err(if state.failed > begun && state.refused.is_some() {
                NotReady::SignInNeeded
            } else {
                NotReady::Unreachable
            })
        }
    }
}

async fn queue_outgoing(
    ready: watch::Receiver<Option<CallEngine>>,
    starts: &Starts,
    timeout: Duration,
    spec: CallSpec,
    concurrent: bool,
    start_camera: bool,
    mut control: CallControl,
) {
    let ended = |reason| CallUpdate::State(CallState::Ended { reason });
    match control
        .until_hangup(wait_until_ready(ready, starts, timeout))
        .await
    {
        Err(_) => control.send(ended(EndReason::Cancelled)),
        Ok(Err(reason)) => control.send(ended(EndReason::Failed(reason.text()))),
        Ok(Ok(engine)) => {
            engine.start_call_on(spec, concurrent, start_camera, control);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use calling::CallCommand;

    use super::*;

    #[test]
    fn a_new_meeting_is_found_by_its_long_and_its_short_link() {
        let long = "https://teams.microsoft.com/l/meetup-join/19%3ameeting_x%40thread.v2/0?context=%7b%22Tid%22%3a%22t%22%2c%22Oid%22%3a%22o%22%7d";
        let NewMeetingLink::Named(target) = new_meeting_link(long).unwrap() else {
            panic!("the long link names the meeting");
        };
        assert_eq!(target.thread_id, "19:meeting_x@thread.v2");
        let short = "https://teams.microsoft.com/meet/234567890123?p=pw";
        let NewMeetingLink::Code(data) = new_meeting_link(short).unwrap() else {
            panic!("the short link has only a code");
        };
        assert_eq!(data["meetingCode"], "234567890123");
        assert_eq!(data["passcode"], "pw");
        assert!(new_meeting_link("https://example.com/call").is_err());
    }

    #[test]
    fn engine_start_survives_errors_and_panics() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let attempts = Arc::new(AtomicU32::new(0));
        let counter = attempts.clone();
        let started = runtime.block_on(start_with_retry(
            move || {
                let attempt = counter.fetch_add(1, Ordering::SeqCst);
                async move {
                    match attempt {
                        0 => panic!("boom"),
                        1 => Err("registrar_http_500".to_owned()),
                        _ => Ok(attempt),
                    }
                }
            },
            &Starts::default(),
            |_| None,
            &[Duration::ZERO],
            Duration::ZERO,
        ));
        assert_eq!(started, Some(2));
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_personal_account_refusal_stops_the_retries() {
        let attempts = Arc::new(AtomicU32::new(0));
        let counter = attempts.clone();
        let started = start_with_retry(
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
                async {
                    Err::<u32, _>(
                        "no fresh token (token refresh failed in teams: invalid_request: \
                         AADSTS9002332: Application is configured for use by Azure Active \
                         Directory users only. Please do not use the /consumers endpoint)",
                    )
                }
            },
            &Starts::default(),
            |_| None,
            &[Duration::ZERO],
            Duration::ZERO,
        )
        .await;
        assert_eq!(started, None);
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    /// A browser whose Teams page refuses the account as a personal one.
    struct PersonalAccount;

    impl Transport for PersonalAccount {
        fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async {
                Err(session::Error::LoginRequired(
                    "AADSTS9002332: Please do not use the /consumers endpoint".into(),
                ))
            })
        }

        fn open(
            &self,
            _: session::App,
            _: bool,
        ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
            Box::pin(async { Ok(None) })
        }

        fn wake(&self, _: session::App) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn diagnose(
            &self,
            _: &'static [session::App],
        ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
            Box::pin(async { Ok(session::Diagnosis::default()) })
        }
    }

    #[tokio::test]
    async fn the_launcher_hands_a_personal_account_refusal_on() {
        let (refused, heard) = tokio::sync::oneshot::channel();
        let launcher = CallLauncher::start(
            Arc::new(PersonalAccount),
            false,
            SessionDiagnostics::default(),
            |_| {},
            async move {
                let _ = refused.send(());
            },
        );
        tokio::time::timeout(Duration::from_secs(5), heard)
            .await
            .expect("the refusal reaches the backend")
            .unwrap();
        assert!(launcher.engine().is_none());
    }

    #[tokio::test]
    async fn waiting_resolves_once_value_arrives() {
        let (sender, receiver) = watch::channel(None);
        let waiter = tokio::spawn(wait_ready(receiver, Duration::from_secs(5)));
        sender.send_replace(Some(7u32));
        assert_eq!(waiter.await.unwrap(), Ok(7));
    }

    #[tokio::test]
    async fn waiting_returns_immediately_when_already_ready() {
        let (_sender, receiver) = watch::channel(Some(3u32));
        assert_eq!(wait_ready(receiver, Duration::ZERO).await, Ok(3));
    }

    #[tokio::test]
    async fn waiting_gives_up_after_the_timeout() {
        let (_sender, receiver) = watch::channel(None::<u32>);
        assert_eq!(
            wait_ready(receiver, Duration::from_millis(20)).await,
            Err(NotReady::Unreachable)
        );
    }

    #[tokio::test]
    async fn waiting_gives_up_when_the_launcher_is_gone() {
        let (sender, receiver) = watch::channel(None::<u32>);
        drop(sender);
        assert_eq!(
            wait_ready(receiver, Duration::from_secs(5)).await,
            Err(NotReady::Unreachable)
        );
    }

    #[tokio::test]
    async fn queued_call_fails_with_notice_after_the_timeout() {
        let (_sender, receiver) = watch::channel(None);
        let (mut handle, control) = call_channel();
        queue_outgoing(
            receiver,
            &Starts::default(),
            Duration::from_millis(20),
            CallSpec::Echo,
            false,
            false,
            control,
        )
        .await;
        assert_eq!(
            handle.updates.recv().await,
            Some(CallUpdate::State(CallState::Ended {
                reason: EndReason::Failed(not_ready())
            }))
        );
    }

    #[tokio::test]
    async fn queued_call_is_cancelled_by_hangup() {
        let (_sender, receiver) = watch::channel(None);
        let (mut handle, control) = call_channel();
        handle.commands.send(CallCommand::Hangup).unwrap();
        queue_outgoing(
            receiver,
            &Starts::default(),
            Duration::from_secs(30),
            CallSpec::Echo,
            false,
            true,
            control,
        )
        .await;
        assert_eq!(
            handle.updates.recv().await,
            Some(CallUpdate::State(CallState::Ended {
                reason: EndReason::Cancelled
            }))
        );
    }

    async fn wait_ready<T: Clone>(
        ready: watch::Receiver<Option<T>>,
        timeout: Duration,
    ) -> Result<T, NotReady> {
        wait_until_ready(ready, &Starts::default(), timeout).await
    }

    const REFUSED: Refused = Refused {
        expired: false,
        teams_asks: true,
    };
    const EXPIRED: Refused = Refused {
        expired: true,
        teams_asks: true,
    };

    /// Runs starts that end as `outcomes` says, one each 10 s, then start for good. Returns how
    /// a call that comes after `pause` ends, and how long it waited.
    async fn call_during(
        outcomes: Vec<Option<Refused>>,
        pause: Duration,
    ) -> (Result<u32, NotReady>, Duration) {
        let starts = Arc::new(Starts::default());
        let (engine, ready) = watch::channel(None);
        let running = starts.clone();
        let retries = tokio::spawn(async move {
            let mut left = outcomes.into_iter();
            let started = start_with_retry(
                move || {
                    let outcome = left.next();
                    async move {
                        match outcome {
                            Some(refused) => Err(format!("{refused:?}")),
                            None => Ok(7),
                        }
                    }
                },
                &running,
                |failure: &String| match failure.as_str() {
                    text if text == format!("{:?}", Some(REFUSED)) => Some(REFUSED),
                    text if text == format!("{:?}", Some(EXPIRED)) => Some(EXPIRED),
                    _ => None,
                },
                &[],
                START_RETRY_STEADY,
            )
            .await;
            engine.send_replace(started);
            engine.closed().await;
        });
        tokio::time::sleep(pause).await;
        let since = Instant::now();
        let outcome = wait_until_ready(ready, &starts, READY_WAIT).await;
        let waited = since.elapsed();
        retries.abort();
        (outcome, waited)
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_session_ends_the_wait_at_the_next_start() {
        let (outcome, waited) = call_during(vec![Some(REFUSED); 50], Duration::from_secs(1)).await;
        assert_eq!(outcome, Err(NotReady::SignInNeeded));
        assert!(waited < Duration::from_secs(1), "{waited:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_right_after_the_sign_in_starts() {
        let (outcome, waited) = call_during(vec![Some(REFUSED)], Duration::from_secs(1)).await;
        assert_eq!(outcome, Ok(7));
        assert!(waited < Duration::from_secs(1), "{waited:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn an_expired_session_gets_time_to_renew() {
        let second = Duration::from_secs(1);
        let (outcome, waited) = call_during(vec![Some(EXPIRED); 3], second).await;
        assert_eq!(outcome, Ok(7));
        assert!(waited >= Duration::from_secs(10), "{waited:?}");

        // Still refused at the end of the wait: the connection is not to blame.
        let (outcome, waited) = call_during(vec![Some(EXPIRED); 50], second).await;
        assert_eq!(outcome, Err(NotReady::SignInNeeded));
        assert_eq!(waited, READY_WAIT);

        // Teams had its time to renew before the call.
        let (outcome, waited) =
            call_during(vec![Some(EXPIRED); 50], crate::renewal_wait::WAIT + second).await;
        assert_eq!(outcome, Err(NotReady::SignInNeeded));
        assert!(waited < second, "{waited:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_start_that_hangs_after_the_sign_in_does_not_ask_for_it_again() {
        let starts = Starts::default();
        let (_engine, ready) = watch::channel(None::<u32>);
        starts.begin();
        starts.failed(Some(REFUSED));
        starts.begin();
        assert_eq!(
            wait_until_ready(ready, &starts, READY_WAIT).await,
            Err(NotReady::Unreachable)
        );
    }

    #[test]
    fn a_refusal_by_microsoft_restarts_the_time_to_renew() {
        let starts = Starts::default();
        let sign_in = |refused| {
            starts.failed(refused);
            let state = *starts.state.borrow();
            (state.sign_in, state.expired_since.is_some())
        };
        assert_eq!(sign_in(Some(EXPIRED)), (false, true));
        assert_eq!(sign_in(None), (false, true));
        assert_eq!(sign_in(Some(REFUSED)), (true, false));
    }

    #[tokio::test(start_paused = true)]
    async fn another_failure_still_blames_the_connection() {
        let (outcome, waited) = call_during(vec![None; 50], Duration::from_secs(1)).await;
        assert_eq!(outcome, Err(NotReady::Unreachable));
        assert_eq!(waited, READY_WAIT);
    }

    #[test]
    fn only_a_refused_session_asks_for_a_sign_in() {
        let no_token = |detail: &str| session::Error::NoFreshToken {
            scope: "graph".into(),
            detail: detail.into(),
        };
        let asks = "(token refresh failed in teams: interaction_required: Teams web asks to sign in again)";
        assert_eq!(
            start_refused(&calling::Error::Session(no_token(asks))),
            Some(EXPIRED)
        );
        assert_eq!(
            start_refused(&calling::Error::Realtime(chatsvc::Error::Session(
                no_token("(token refresh failed in teams: invalid_grant)")
            ))),
            Some(Refused {
                expired: false,
                teams_asks: false,
            })
        );
        let personal = session::Error::LoginRequired("AADSTS9002332".into());
        assert_eq!(start_refused(&calling::Error::Session(personal)), None);
        assert_eq!(start_refused(&calling::Error::Session(no_token(""))), None);
        assert_eq!(
            start_refused(&calling::Error::Callback("no status".into())),
            None
        );
    }
}
