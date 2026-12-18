use std::future::Future;
use std::sync::{Arc, Mutex};

use std::time::Duration;
use tokio::sync::{OnceCell, watch};

use calling::meeting::{LiveMeeting, fetch_live_meeting};
use calling::{
    AcceptMode, BackgroundCache, CallControl, CallEngine, CallHandle, CallSpec, CallState,
    CallUpdate, DefaultBackground, DeviceChoice, EndReason, EngineConfig, EngineEvent,
    MeetingTarget, MicSettings, call_channel,
};
use session::{Session, SessionConfig, Transport};

use super::schedule::{Invitee, MeetingDraft, attendee_for};

const START_RETRY_STEPS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
];
const START_RETRY_STEADY: Duration = Duration::from_secs(10);
pub(super) fn not_ready() -> String {
    app_base::ui_locale::tr("calls.notice.service_unreachable")
}
const READY_WAIT: Duration = Duration::from_secs(30);

pub struct CallLauncher {
    engine: watch::Sender<Option<CallEngine>>,
    default_camera: Mutex<DeviceChoice>,
    default_mic: Mutex<MicSettings>,
}

impl CallLauncher {
    /// `on_consumer_refusal` runs when Microsoft refuses the account as a personal one: the
    /// engine never starts, and it may be the only part of the app that sees the refusal.
    pub fn start(
        transport: Arc<dyn Transport>,
        ringable: bool,
        on_event: impl Fn(EngineEvent) + Send + 'static,
        on_consumer_refusal: impl Future<Output = ()> + Send + 'static,
    ) -> Arc<CallLauncher> {
        let launcher = Arc::new(CallLauncher {
            engine: watch::channel(None).0,
            default_camera: Mutex::new(DeviceChoice::SystemDefault),
            default_mic: Mutex::new(MicSettings::default()),
        });
        let running = launcher.clone();
        // Kept across retries: a fresh session would forget the token cooldown and reload the tabs each try.
        let sessions = Arc::new(OnceCell::new());
        crate::runtime::handle().spawn(async move {
            let Some((engine, mut events)) = start_with_retry(
                || start_engine(transport.clone(), sessions.clone(), ringable),
                &START_RETRY_STEPS,
                START_RETRY_STEADY,
            )
            .await
            else {
                on_consumer_refusal.await;
                return;
            };
            crate::diagnostics::record("calls: engine ready, registered with the registrar");
            engine.set_default_camera(running.default_camera.lock().expect("camera lock").clone());
            engine.set_default_mic(*running.default_mic.lock().expect("mic lock"));
            running.engine.send_replace(Some(engine));
            while let Some(event) = events.recv().await {
                on_event(event);
            }
        });
        launcher
    }

    fn engine(&self) -> Option<CallEngine> {
        self.engine.borrow().clone()
    }

    async fn ready_engine(&self) -> Option<CallEngine> {
        wait_until_ready(self.engine.subscribe(), READY_WAIT).await
    }

    fn start_when_ready(&self, spec: CallSpec, kind: OutgoingKind) -> CallHandle {
        let (handle, control) = call_channel();
        let ready = self.engine.subscribe();
        crate::runtime::handle().spawn(queue_outgoing(ready, READY_WAIT, spec, kind, control));
        handle
    }

    pub fn set_default_camera(&self, camera: DeviceChoice) {
        *self.default_camera.lock().expect("camera lock") = camera.clone();
        if let Some(engine) = self.engine() {
            engine.set_default_camera(camera);
        }
    }

    pub fn set_default_mic(&self, mic: MicSettings) {
        *self.default_mic.lock().expect("mic lock") = mic;
        if let Some(engine) = self.engine() {
            engine.set_default_mic(mic);
        }
    }

    pub fn start_call(&self, spec: CallSpec) -> CallHandle {
        match self.engine() {
            Some(engine) => engine.start_call(spec),
            None => self.start_when_ready(spec, OutgoingKind::Audio),
        }
    }

    pub fn start_video_call(&self, spec: CallSpec) -> CallHandle {
        match self.engine() {
            Some(engine) => engine.start_video_call(spec),
            None => self.start_when_ready(spec, OutgoingKind::Video),
        }
    }

    pub fn start_consult(&self, spec: CallSpec) -> CallHandle {
        match self.engine() {
            Some(engine) => engine.start_consult(spec),
            None => self.start_when_ready(spec, OutgoingKind::Consult),
        }
    }

    pub async fn accept_ring(&self, ring_id: u64, mode: AcceptMode) -> Option<CallHandle> {
        self.ready_engine().await?.accept_ring(ring_id, mode).await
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
        let session = self.ready_engine().await?.session();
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
        let session = self.ready_engine().await?.session();
        cache.ensure_image(&session, image).await.ok()
    }

    pub async fn resolve_meeting(
        &self,
        meeting_data: &serde_json::Value,
    ) -> Result<MeetingTarget, String> {
        self.ready_engine()
            .await
            .ok_or_else(|| not_ready())?
            .resolve_meeting(meeting_data)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn create_meet_now(&self, subject: &str) -> Result<String, String> {
        let session = self
            .ready_engine()
            .await
            .ok_or_else(|| not_ready())?
            .session();
        chatsvc::Calendar::new(&session)
            .create_meet_now(subject)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn resolve_new_event(
        &self,
        draft: MeetingDraft,
    ) -> Result<chatsvc::NewEvent, String> {
        let session = self
            .ready_engine()
            .await
            .ok_or_else(|| not_ready())?
            .session();
        let graph = graph::Graph::new(session);
        let mut attendees = Vec::with_capacity(draft.people.len());
        for invitee in &draft.people {
            let looked_up = match invitee.mail {
                Some(_) => None,
                None => graph.user_mail(&invitee.user_id).await.ok().flatten(),
            };
            attendees.push(attendee_for(invitee, looked_up)?);
        }
        Ok(chatsvc::NewEvent {
            subject: draft.subject,
            start: draft.start,
            end: draft.end,
            local_start: draft.local_start,
            local_end: draft.local_end,
            time_zone_name: draft.time_zone_name,
            day_shift: draft.day_shift,
            attendees,
            repeat: draft.repeat,
            details: draft.details,
            show_as: draft.show_as,
        })
    }

    pub async fn create_meeting(
        &self,
        draft: MeetingDraft,
    ) -> Result<chatsvc::CreatedEvent, String> {
        let session = self
            .ready_engine()
            .await
            .ok_or_else(|| not_ready())?
            .session();
        let event = self.resolve_new_event(draft).await?;
        chatsvc::Calendar::new(&session)
            .create_event(&event)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn create_meeting_with_join(
        &self,
        event: chatsvc::NewEvent,
        join_url: &str,
    ) -> Result<chatsvc::CreatedEvent, String> {
        let session = self
            .ready_engine()
            .await
            .ok_or_else(|| not_ready())?
            .session();
        chatsvc::Calendar::new(&session)
            .create_event_with_join(&event, join_url)
            .await
            .map_err(|error| error.to_string())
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
        let session = self
            .ready_engine()
            .await
            .ok_or_else(|| not_ready())?
            .session();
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
        let session = self
            .ready_engine()
            .await
            .ok_or_else(|| not_ready())?
            .session();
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

    pub async fn calendar_event_details(
        &self,
        event_id: &str,
        ical_uid: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let session = self
            .ready_engine()
            .await
            .ok_or_else(|| not_ready())?
            .session();
        chatsvc::Calendar::new(&session)
            .event_details(event_id, ical_uid)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn delete_calendar_event(
        &self,
        event_id: &str,
        ical_uid: Option<&str>,
    ) -> Result<(), String> {
        let session = self
            .ready_engine()
            .await
            .ok_or_else(|| not_ready())?
            .session();
        chatsvc::Calendar::new(&session)
            .delete_event(event_id, ical_uid)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn calendar_view(
        &self,
        start: chrono::DateTime<chrono::Utc>,
        end: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<chatsvc::CalendarEvent>, String> {
        let session = self
            .ready_engine()
            .await
            .ok_or_else(|| not_ready())?
            .session();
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
        let session = self
            .ready_engine()
            .await
            .ok_or_else(|| not_ready())?
            .session();
        chatsvc::Calendar::new(&session)
            .snooze_reminder(event_id, until)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn dismiss_reminder(&self, event_id: &str) -> Result<(), String> {
        let session = self
            .ready_engine()
            .await
            .ok_or_else(|| not_ready())?
            .session();
        chatsvc::Calendar::new(&session)
            .dismiss_reminder(event_id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn live_meeting(&self, thread_id: &str) -> Option<LiveMeeting> {
        let session = self.engine()?.session();
        fetch_live_meeting(&session, thread_id).await.ok().flatten()
    }
}

/// Retries until the engine starts. `None` when Microsoft refuses the account as a personal one:
/// that refusal is permanent, so retrying would only spin.
async fn start_with_retry<T, E, F, S>(
    mut start: S,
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
        let failure = match tokio::spawn(start()).await {
            Ok(Ok(started)) => return Some(started),
            Ok(Err(error)) => error.to_string(),
            Err(join_error) => format!("start task panicked: {join_error}"),
        };
        if session::is_consumer_token_refused(&failure) {
            crate::diagnostics::record("calls: engine not started: personal account");
            return None;
        }
        let delay = steps.get(failures).copied().unwrap_or(steady);
        failures += 1;
        if failure != last_failure {
            crate::diagnostics::record(format!(
                "calls: engine start failed, retrying in {}s: {failure}",
                delay.as_secs()
            ));
            last_failure = failure;
        }
        tokio::time::sleep(delay).await;
    }
}

async fn start_engine(
    transport: Arc<dyn Transport>,
    sessions: Arc<OnceCell<(Session, Session)>>,
    ringable: bool,
) -> calling::Result<(
    CallEngine,
    tokio::sync::mpsc::UnboundedReceiver<EngineEvent>,
)> {
    let (session, poll_session) = sessions
        .get_or_try_init(|| async move {
            let session =
                Session::with_transport(transport.clone(), SessionConfig::for_app()).await?;
            let poll_session = Session::with_transport(transport, SessionConfig::for_app()).await?;
            Ok::<_, calling::Error>((session, poll_session))
        })
        .await?
        .clone();
    let dump_dir = crate::support::call_dumps_dir();
    let config = EngineConfig {
        ringable,
        wait_for_background: true,
        dump_dir,
        ..EngineConfig::default()
    };
    let (engine, events) = CallEngine::start(session, poll_session, config).await?;
    let mut recovery = engine.subscribe_recovery();
    tokio::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            match recovery.recv().await {
                Ok(detail) => {
                    crate::diagnostics::record(format!("calls: trouter recovery: {detail}"))
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    });
    Ok((engine, events))
}

#[derive(Clone, Copy)]
enum OutgoingKind {
    Audio,
    Video,
    Consult,
}

async fn wait_until_ready<T: Clone>(
    mut receiver: watch::Receiver<Option<T>>,
    timeout: Duration,
) -> Option<T> {
    let ready = tokio::time::timeout(timeout, receiver.wait_for(Option::is_some))
        .await
        .ok()?
        .ok()?;
    ready.clone()
}

async fn queue_outgoing(
    ready: watch::Receiver<Option<CallEngine>>,
    timeout: Duration,
    spec: CallSpec,
    kind: OutgoingKind,
    mut control: CallControl,
) {
    let ended = |reason| CallUpdate::State(CallState::Ended { reason });
    match control.until_hangup(wait_until_ready(ready, timeout)).await {
        Err(_) => control.send(ended(EndReason::Cancelled)),
        Ok(None) => control.send(ended(EndReason::Failed(not_ready()))),
        Ok(Some(engine)) => {
            let (concurrent, start_camera) = match kind {
                OutgoingKind::Audio => (false, false),
                OutgoingKind::Video => (false, true),
                OutgoingKind::Consult => (true, false),
            };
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

        fn diagnose(&self) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
            Box::pin(async { Ok(session::Diagnosis::default()) })
        }
    }

    #[tokio::test]
    async fn the_launcher_hands_a_personal_account_refusal_on() {
        let (refused, heard) = tokio::sync::oneshot::channel();
        let launcher = CallLauncher::start(Arc::new(PersonalAccount), false, |_| {}, async move {
            let _ = refused.send(());
        });
        tokio::time::timeout(Duration::from_secs(5), heard)
            .await
            .expect("the refusal reaches the backend")
            .unwrap();
        assert!(launcher.engine().is_none());
    }

    #[tokio::test]
    async fn waiting_resolves_once_value_arrives() {
        let (sender, receiver) = watch::channel(None);
        let waiter = tokio::spawn(wait_until_ready(receiver, Duration::from_secs(5)));
        sender.send_replace(Some(7u32));
        assert_eq!(waiter.await.unwrap(), Some(7));
    }

    #[tokio::test]
    async fn waiting_returns_immediately_when_already_ready() {
        let (_sender, receiver) = watch::channel(Some(3u32));
        assert_eq!(wait_until_ready(receiver, Duration::ZERO).await, Some(3));
    }

    #[tokio::test]
    async fn waiting_gives_up_after_the_timeout() {
        let (_sender, receiver) = watch::channel(None::<u32>);
        assert_eq!(
            wait_until_ready(receiver, Duration::from_millis(20)).await,
            None
        );
    }

    #[tokio::test]
    async fn waiting_gives_up_when_the_launcher_is_gone() {
        let (sender, receiver) = watch::channel(None::<u32>);
        drop(sender);
        assert_eq!(
            wait_until_ready(receiver, Duration::from_secs(5)).await,
            None
        );
    }

    #[tokio::test]
    async fn queued_call_fails_with_notice_after_the_timeout() {
        let (_sender, receiver) = watch::channel(None);
        let (mut handle, control) = call_channel();
        queue_outgoing(
            receiver,
            Duration::from_millis(20),
            CallSpec::Echo,
            OutgoingKind::Audio,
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
            Duration::from_secs(30),
            CallSpec::Echo,
            OutgoingKind::Video,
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
}
