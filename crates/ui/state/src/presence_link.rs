use std::sync::{Arc, Mutex};
use std::time::Duration;

use chatsvc::cards::CardTransport;
use chatsvc::{
    ActivityReporting, EndpointPresence, PresenceService, error_status, is_endpoint_missing,
};
use session::Session;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::time::{Instant, MissedTickBehavior, interval};

use app_base::diagnostics::SessionDiagnostics;

const FALLBACK_AFTER: Duration = Duration::from_secs(120);
const FALLBACK_INTERVAL: Duration = Duration::from_secs(120);
const CHECK_INTERVAL: Duration = Duration::from_secs(30);
const RETRY_BASE: Duration = Duration::from_secs(30);
const RETRY_MAX: Duration = Duration::from_secs(240);
const PERMANENT_FAILURE_RETRY: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkSignal {
    Endpoint(String),
    Connected,
    Disconnected,
}

pub fn report_due(
    down_for: Option<Duration>,
    since_last_report: Option<Duration>,
    activity_changed: bool,
) -> bool {
    down_for.is_some_and(|down_for| down_for >= FALLBACK_AFTER)
        && (activity_changed || since_last_report.is_none_or(|since| since >= FALLBACK_INTERVAL))
}

pub fn retry_delay(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(8);
    (RETRY_BASE * 2u32.pow(doublings)).min(RETRY_MAX)
}

pub fn is_permanent_failure(status: Option<u16>) -> bool {
    matches!(status, Some(400..=499)) && !matches!(status, Some(401 | 404 | 408 | 429))
}

pub fn start(
    session: &Session,
    activity: watch::Receiver<bool>,
    call_presence: watch::Receiver<EndpointPresence>,
    resend: Arc<Notify>,
    unregister: &Unregister,
    log: SessionDiagnostics,
) -> mpsc::UnboundedSender<LinkSignal> {
    let (signals, receiver) = mpsc::unbounded_channel();
    let unregisters = unregister.add_link();
    let link = Link::new(
        PresenceService::new(session),
        activity,
        call_presence,
        resend,
        log,
    );
    tokio::spawn(link.run(receiver, unregisters));
    signals
}

/// Unregisters the presence endpoints of a session's orgs when the app quits. Empty until an
/// org's presence link starts.
#[derive(Clone, Default)]
pub struct Unregister(Arc<Mutex<Links>>);

type UnregisterSender = mpsc::UnboundedSender<oneshot::Sender<()>>;

#[derive(Default)]
struct Links {
    senders: Vec<UnregisterSender>,
    accounts: Vec<Unregister>,
}

impl Unregister {
    /// One more link: its unregister requests arrive here, each answered once it is done.
    pub fn add_link(&self) -> mpsc::UnboundedReceiver<oneshot::Sender<()>> {
        let (sender, unregisters) = mpsc::unbounded_channel();
        if let Ok(mut links) = self.0.lock() {
            links.senders.push(sender);
        }
        unregisters
    }

    /// An account's own links: [`Self::on_account_closed`] unregisters only them, and this one
    /// still unregisters them when the app quits.
    pub fn for_account(&self) -> Unregister {
        let account = Unregister::default();
        if let Ok(mut links) = self.0.lock() {
            links.accounts.push(account.clone());
        }
        account
    }

    /// Gives up after `timeout` so quitting is never held back.
    pub fn on_exit(&self, timeout: Duration) {
        let finished = self.ask(false);
        if finished.is_empty() {
            return;
        }
        let _ = app_base::runtime::handle().block_on(async move {
            tokio::time::timeout(timeout, futures_util::future::join_all(finished)).await
        });
    }

    /// Unregisters the links once, before the account's sync stops; the app quitting later
    /// leaves them alone. Gives up after `timeout`.
    pub async fn on_account_closed(&self, timeout: Duration) {
        let finished = self.ask(true);
        if finished.is_empty() {
            return;
        }
        let _ = tokio::time::timeout(timeout, futures_util::future::join_all(finished)).await;
    }

    fn ask(&self, forget: bool) -> Vec<oneshot::Receiver<()>> {
        self.senders(forget)
            .iter()
            .filter_map(|unregister| {
                let (done, finished) = oneshot::channel();
                unregister.send(done).ok().map(|()| finished)
            })
            .collect()
    }

    fn senders(&self, forget: bool) -> Vec<UnregisterSender> {
        let (mut senders, accounts) = match self.0.lock() {
            Ok(mut links) if forget => (std::mem::take(&mut links.senders), Vec::new()),
            Ok(links) => (links.senders.clone(), links.accounts.clone()),
            Err(_) => return Vec::new(),
        };
        for account in accounts {
            senders.extend(account.senders(false));
        }
        senders
    }
}

#[derive(Default)]
struct RetryState {
    failures: u32,
    next_attempt: Option<Instant>,
    last_error: Option<String>,
    permanent: bool,
}

impl RetryState {
    fn may_attempt(&self, now: Instant) -> bool {
        self.next_attempt.is_none_or(|next| now >= next)
    }

    fn succeeded(&mut self) {
        *self = RetryState::default();
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn clear_transient(&mut self) {
        if !self.permanent {
            self.failures = 0;
            self.next_attempt = None;
        }
    }

    /// Clears backoff even after a permanent error so returning to `Available` is never blocked
    /// behind `PERMANENT_FAILURE_RETRY`, while preserving `last_error` for log deduplication.
    fn clear_backoff(&mut self) {
        self.permanent = false;
        self.failures = 0;
        self.next_attempt = None;
    }

    fn failed(&mut self, now: Instant, error: &chatsvc::Error) -> Option<String> {
        self.failures += 1;
        let permanent = is_permanent_failure(error_status(error));
        self.permanent = permanent;
        let delay = if permanent {
            PERMANENT_FAILURE_RETRY
        } else {
            retry_delay(self.failures)
        };
        self.next_attempt = Some(now + delay);
        let message = error.to_string();
        let is_new = self.last_error.as_deref() != Some(message.as_str());
        self.last_error = Some(message.clone());
        is_new.then_some(message)
    }
}

const MAX_RETIRED_ENDPOINTS: usize = 64;

struct RetiredEndpoint {
    id: String,
    retry: RetryState,
}

struct Link<T: CardTransport> {
    service: PresenceService<T>,
    activity: watch::Receiver<bool>,
    call_presence: watch::Receiver<EndpointPresence>,
    resend: Arc<Notify>,
    endpoint_id: Option<String>,
    retired_endpoints: Vec<RetiredEndpoint>,
    registered: bool,
    applied: ActivityReporting,
    applied_presence: Option<EndpointPresence>,
    down_since: Option<Instant>,
    last_report: Option<Instant>,
    retry: RetryState,
    endpoint_logged: bool,
    log: SessionDiagnostics,
}

impl<T: CardTransport> Link<T> {
    fn new(
        service: PresenceService<T>,
        activity: watch::Receiver<bool>,
        call_presence: watch::Receiver<EndpointPresence>,
        resend: Arc<Notify>,
        log: SessionDiagnostics,
    ) -> Self {
        Link {
            service,
            activity,
            call_presence,
            resend,
            endpoint_id: None,
            retired_endpoints: Vec::new(),
            registered: false,
            applied: ActivityReporting::Transport,
            applied_presence: None,
            down_since: None,
            last_report: None,
            retry: RetryState::default(),
            endpoint_logged: false,
            log,
        }
    }

    async fn run(
        mut self,
        mut signals: mpsc::UnboundedReceiver<LinkSignal>,
        mut unregisters: mpsc::UnboundedReceiver<oneshot::Sender<()>>,
    ) {
        let mut check = interval(CHECK_INTERVAL);
        check.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                signal = signals.recv() => {
                    let Some(signal) = signal else {
                        // The org stopped (a guest close, or the process is going away). Drop
                        // the registration so others do not keep seeing In a call.
                        self.unregister_now().await;
                        while let Ok(done) = unregisters.try_recv() {
                            let _ = done.send(());
                        }
                        return;
                    };
                    self.apply(signal).await;
                }
                Ok(()) = self.activity.changed() => {
                    self.activity.borrow_and_update();
                    self.reconcile(true).await;
                }
                Ok(()) = self.call_presence.changed() => {
                    self.on_call_presence_changed().await;
                }
                _ = check.tick() => self.reconcile(false).await,
                Some(done) = unregisters.recv() => {
                    self.unregister_now().await;
                    let _ = done.send(());
                }
            }
        }
    }

    async fn on_call_presence_changed(&mut self) {
        self.call_presence.borrow_and_update();
        self.retry.clear_backoff();
        self.reconcile(false).await;
    }

    fn queue_retired(&mut self, endpoint_id: String) {
        if self
            .retired_endpoints
            .iter()
            .any(|entry| entry.id == endpoint_id)
        {
            return;
        }
        if self.retired_endpoints.len() >= MAX_RETIRED_ENDPOINTS {
            self.retired_endpoints.remove(0);
            self.log
                .record("presence: retired endpoint queue full; dropped oldest");
        }
        self.retired_endpoints.push(RetiredEndpoint {
            id: endpoint_id,
            retry: RetryState::default(),
        });
    }

    /// Attempts to remove retired endpoints. When `interruptible` is true, any new
    /// call-presence change cancels an in-flight DELETE immediately and returns `true`
    /// while leaving the retired endpoint queued for retry.
    async fn retire_endpoints(&mut self, now: Instant, interruptible: bool) -> bool {
        let mut index = 0;
        while index < self.retired_endpoints.len() {
            if !self.retired_endpoints[index].retry.may_attempt(now) {
                index += 1;
                continue;
            }
            let previous = self.retired_endpoints[index].id.clone();
            let outcome = if interruptible {
                tokio::select! {
                    biased;
                    Ok(()) = self.call_presence.changed() => return true,
                    result = self.service.unregister_endpoint(&previous) => result,
                }
            } else {
                self.service.unregister_endpoint(&previous).await
            };
            match outcome {
                Ok(()) => {
                    self.retired_endpoints.remove(index);
                }
                Err(error) if is_endpoint_missing(&error) => {
                    self.retired_endpoints.remove(index);
                }
                Err(error) => {
                    let permanent = is_permanent_failure(error_status(&error));
                    if let Some(message) = self.retired_endpoints[index].retry.failed(now, &error) {
                        self.log
                            .record(format!("presence: retired endpoint not removed: {message}"));
                    }
                    if permanent {
                        // Keep retrying after PERMANENT_FAILURE_RETRY without blocking other endpoints.
                        index += 1;
                    } else {
                        break;
                    }
                }
            }
        }
        false
    }

    async fn apply(&mut self, signal: LinkSignal) {
        match signal {
            LinkSignal::Endpoint(endpoint_id) => {
                if self.endpoint_id.as_deref() == Some(endpoint_id.as_str()) {
                    return;
                }
                self.retired_endpoints.retain(|old| old.id != endpoint_id);
                if let Some(previous) = self.endpoint_id.replace(endpoint_id) {
                    self.queue_retired(previous);
                }
                self.registered = false;
                self.applied = ActivityReporting::Transport;
                self.applied_presence = None;
                self.down_since = None;
                self.last_report = None;
                self.retry.succeeded();
            }
            LinkSignal::Connected => {
                if self.down_since.take().is_some() {
                    self.last_report = None;
                    self.retry.succeeded();
                    for entry in &mut self.retired_endpoints {
                        entry.retry.succeeded();
                    }
                }
            }
            LinkSignal::Disconnected => {
                self.down_since.get_or_insert_with(Instant::now);
            }
        }
        self.reconcile(false).await;
    }

    async fn reconcile(&mut self, mut activity_changed: bool) {
        loop {
            let now = Instant::now();
            if let Some(endpoint_id) = self.endpoint_id.clone() {
                let down_for = self.down_since.map(|since| now.duration_since(since));
                let wanted = match down_for {
                    Some(down_for) if down_for >= FALLBACK_AFTER => ActivityReporting::Direct,
                    _ => ActivityReporting::Transport,
                };
                // A new call presence never waits behind a backoff, whichever event started
                // this pass: a periodic tick must not swallow the update the watch arm resets on.
                if self.call_presence.has_changed().unwrap_or(false) {
                    self.retry.clear_backoff();
                }
                let wanted_presence = *self.call_presence.borrow_and_update();
                if (!self.registered
                    || self.applied != wanted
                    || self.applied_presence != Some(wanted_presence))
                    && self.retry.may_attempt(now)
                {
                    self.register(&endpoint_id, wanted, wanted_presence, now)
                        .await;
                }
                if wanted == ActivityReporting::Direct && self.registered && self.applied == wanted
                {
                    let since_last_report = self.last_report.map(|last| now.duration_since(last));
                    if report_due(down_for, since_last_report, activity_changed) {
                        self.last_report = Some(now);
                        let active = *self.activity.borrow();
                        self.report_with_recovery(&endpoint_id, active).await;
                    }
                }
            }
            // Old endpoints go only once the current one has registered: a failed first
            // replacement PUT must not leave the link without any registration. After that,
            // a later failed PUT must not keep the predecessor around.
            let replacement_ready = self.endpoint_id.is_none() || self.registered;
            if replacement_ready && self.retire_endpoints(Instant::now(), true).await {
                self.call_presence.borrow_and_update();
                self.retry.clear_backoff();
                activity_changed = false;
                continue;
            }
            break;
        }
    }

    async fn register(
        &mut self,
        endpoint_id: &str,
        reporting: ActivityReporting,
        presence: EndpointPresence,
        now: Instant,
    ) {
        if !self.endpoint_logged {
            self.endpoint_logged = true;
            let endpoint = self.service.endpoint().await;
            self.log.record(format!(
                "presence: service {} with a token for {}",
                endpoint.base, endpoint.resource
            ));
        }
        let was_registered = self.registered;
        let previous_reporting = self.applied;
        let previous_presence = self.applied_presence;
        match self
            .service
            .register_endpoint_with_presence(endpoint_id, reporting, presence)
            .await
        {
            Ok(()) => {
                self.registered = true;
                self.applied = reporting;
                self.applied_presence = Some(presence);
                self.retry.succeeded();
                if reporting == ActivityReporting::Transport
                    && (!was_registered
                        || previous_reporting != ActivityReporting::Transport
                        || (previous_presence != Some(EndpointPresence::Available)
                            && presence == EndpointPresence::Available))
                {
                    self.resend.notify_one();
                }
            }
            Err(error) => {
                // The server may have applied the write before the response was lost,
                // so treat the remote presence as unknown until a later PUT succeeds.
                self.applied_presence = None;
                if let Some(message) = self.retry.failed(now, &error) {
                    self.log
                        .record(format!("presence: endpoint not registered: {message}"));
                }
            }
        }
    }

    async fn report_with_recovery(&mut self, endpoint_id: &str, active: bool) {
        let Err(error) = self.service.report_activity(endpoint_id, active).await else {
            return;
        };
        let presence = *self.call_presence.borrow();
        if is_endpoint_missing(&error) {
            match self
                .service
                .register_endpoint_with_presence(endpoint_id, ActivityReporting::Direct, presence)
                .await
            {
                Ok(()) => {
                    self.registered = true;
                    self.applied = ActivityReporting::Direct;
                    self.applied_presence = Some(presence);
                    self.retry.succeeded();
                    if self
                        .service
                        .report_activity(endpoint_id, active)
                        .await
                        .is_ok()
                    {
                        return;
                    }
                }
                Err(_) => {
                    self.registered = false;
                    self.applied_presence = None;
                }
            }
        }
        self.log
            .record(format!("presence: activity not reported: {error}"));
    }

    async fn unregister_now(&mut self) {
        if let Some(endpoint_id) = &self.endpoint_id {
            let _ = self.service.unregister_endpoint(endpoint_id).await;
        }
        for entry in &mut self.retired_endpoints {
            // Last chance: a permanent DELETE backoff must not leave a predecessor registered
            // after this link exits.
            entry.retry.clear_backoff();
        }
        self.retire_endpoints(Instant::now(), false).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use chatsvc::Result;
    use session::{ApiResponse, Method, Request, Scope};

    use super::*;

    const PRESENCE: &str = "https://presence.teams.microsoft.com/v1/me";

    #[test]
    fn quitting_before_the_link_started_does_not_wait() {
        let started = std::time::Instant::now();
        Unregister::default().on_exit(Duration::from_secs(5));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    fn counted_link(unregister: &Unregister) -> Arc<std::sync::atomic::AtomicUsize> {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut unregisters = unregister.add_link();
        let counted = count.clone();
        app_base::runtime::handle().spawn(async move {
            while let Some(done) = unregisters.recv().await {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = done.send(());
            }
        });
        count
    }

    #[test]
    fn a_closed_account_unregisters_once_and_quitting_unregisters_each_other_account_once() {
        use std::sync::atomic::Ordering;
        let all = Unregister::default();
        let (work, school) = (all.for_account(), all.for_account());
        let (work_home, work_guest) = (counted_link(&work), counted_link(&work));
        let school_home = counted_link(&school);

        app_base::runtime::handle().block_on(work.on_account_closed(Duration::from_secs(5)));
        assert_eq!(work_home.load(Ordering::SeqCst), 1);
        assert_eq!(work_guest.load(Ordering::SeqCst), 1);
        assert_eq!(school_home.load(Ordering::SeqCst), 0);

        all.on_exit(Duration::from_secs(5));
        assert_eq!(work_home.load(Ordering::SeqCst), 1);
        assert_eq!(work_guest.load(Ordering::SeqCst), 1);
        assert_eq!(school_home.load(Ordering::SeqCst), 1);
    }

    type Sent = Arc<Mutex<Vec<(Method, String, Option<String>, Option<String>)>>>;

    struct Scripted {
        statuses: Mutex<Vec<u16>>,
        sent: Sent,
    }

    impl CardTransport for Scripted {
        async fn send(&self, request: Request, _scope: Scope) -> Result<ApiResponse> {
            let reporting = request
                .body
                .as_ref()
                .and_then(|body| body["activityReporting"].as_str())
                .map(str::to_owned);
            let activity = request
                .body
                .as_ref()
                .and_then(|body| body["activity"].as_str())
                .map(str::to_owned);
            self.sent
                .lock()
                .unwrap()
                .push((request.method, request.url, reporting, activity));
            let mut statuses = self.statuses.lock().unwrap();
            let status = if statuses.is_empty() {
                200
            } else {
                statuses.remove(0)
            };
            Ok(ApiResponse {
                status,
                body: serde_json::Value::Null,
                retry_after: None,
            })
        }
    }

    fn link_with_presence(
        statuses: Vec<u16>,
    ) -> (
        Link<Scripted>,
        watch::Sender<EndpointPresence>,
        Sent,
        Arc<Notify>,
    ) {
        let sent: Sent = Arc::default();
        let resend = Arc::new(Notify::new());
        let (_, activity) = watch::channel(true);
        let (call_presence_tx, call_presence_rx) = watch::channel(EndpointPresence::Available);
        let service = PresenceService::with_transport(Scripted {
            statuses: Mutex::new(statuses),
            sent: sent.clone(),
        });
        (
            Link::new(
                service,
                activity,
                call_presence_rx,
                resend.clone(),
                SessionDiagnostics::default(),
            ),
            call_presence_tx,
            sent,
            resend,
        )
    }

    fn link(statuses: Vec<u16>) -> (Link<Scripted>, Sent, Arc<Notify>) {
        let (link, _tx, sent, resend) = link_with_presence(statuses);
        (link, sent, resend)
    }

    fn calls(sent: &Sent) -> Vec<String> {
        sent.lock()
            .unwrap()
            .iter()
            .map(|(method, url, reporting, _)| {
                let path = url.strip_prefix(PRESENCE).unwrap();
                format!(
                    "{} {path} {}",
                    method.as_str(),
                    reporting.as_deref().unwrap_or("-")
                )
            })
            .collect()
    }

    fn calls_with_activity(sent: &Sent) -> Vec<String> {
        sent.lock()
            .unwrap()
            .iter()
            .map(|(method, url, reporting, activity)| {
                let path = url.strip_prefix(PRESENCE).unwrap();
                format!(
                    "{} {path} {} {}",
                    method.as_str(),
                    reporting.as_deref().unwrap_or("-"),
                    activity.as_deref().unwrap_or("-")
                )
            })
            .collect()
    }

    fn seconds(count: u64) -> Duration {
        Duration::from_secs(count)
    }

    #[test]
    fn fallback_starts_after_two_minutes_down_and_repeats_every_two_minutes() {
        assert!(!report_due(None, None, true));
        assert!(!report_due(Some(seconds(119)), None, true));
        assert!(report_due(Some(seconds(120)), None, false));
        assert!(!report_due(Some(seconds(150)), Some(seconds(30)), false));
        assert!(report_due(Some(seconds(240)), Some(seconds(120)), false));
        assert!(report_due(Some(seconds(150)), Some(seconds(30)), true));
    }

    #[test]
    fn retry_delay_doubles_up_to_four_minutes() {
        let delays: Vec<u64> = (1..=6)
            .map(|failures| retry_delay(failures).as_secs())
            .collect();
        assert_eq!(delays, [30, 60, 120, 240, 240, 240]);
    }

    #[test]
    fn only_client_errors_other_than_auth_and_missing_are_permanent() {
        assert!(is_permanent_failure(Some(400)));
        assert!(is_permanent_failure(Some(403)));
        assert!(!is_permanent_failure(Some(401)));
        assert!(!is_permanent_failure(Some(404)));
        assert!(!is_permanent_failure(Some(429)));
        assert!(!is_permanent_failure(Some(500)));
        assert!(!is_permanent_failure(None));
    }

    #[tokio::test]
    async fn a_repeated_identical_failure_is_logged_once_and_backs_off() {
        let error = chatsvc::Error::UnexpectedAnswer("x".into());
        let mut retry = RetryState::default();
        let now = Instant::now();
        assert!(retry.failed(now, &error).is_some());
        assert!(retry.failed(now, &error).is_none());
        assert!(!retry.may_attempt(now + seconds(59)));
        assert!(retry.may_attempt(now + seconds(60)));
        retry.succeeded();
        assert!(retry.may_attempt(now));
    }

    #[tokio::test]
    async fn a_permanent_failure_retries_only_after_half_an_hour_or_a_new_endpoint() {
        let (mut link, sent, _) = link(vec![403]);
        link.apply(LinkSignal::Endpoint("a".into())).await;
        link.reconcile(false).await;
        assert_eq!(calls(&sent).len(), 1);
        assert!(!link.retry.may_attempt(Instant::now() + seconds(29 * 60)));
        assert!(link.retry.may_attempt(Instant::now() + seconds(31 * 60)));
        link.apply(LinkSignal::Endpoint("b".into())).await;
        assert_eq!(calls(&sent).len(), 3);
    }

    #[tokio::test]
    async fn the_same_endpoint_announced_again_is_not_registered_again() {
        let (mut link, sent, resend) = link(vec![]);
        link.apply(LinkSignal::Endpoint("a".into())).await;
        link.apply(LinkSignal::Endpoint("a".into())).await;
        link.apply(LinkSignal::Connected).await;
        assert_eq!(calls(&sent), ["PUT /endpoints/ Transport"]);
        tokio::time::timeout(Duration::from_millis(500), resend.notified())
            .await
            .expect("resend");
    }

    #[tokio::test]
    async fn a_new_endpoint_registers_before_removing_the_old_one() {
        let (mut link, sent, _) = link(vec![]);
        link.apply(LinkSignal::Endpoint("a".into())).await;
        link.apply(LinkSignal::Endpoint("b".into())).await;
        assert_eq!(
            calls(&sent),
            [
                "PUT /endpoints/ Transport",
                "PUT /endpoints/ Transport",
                "DELETE /endpoints/a -",
            ]
        );
    }

    #[tokio::test]
    async fn long_downtime_switches_to_direct_reporting_and_a_reconnect_switches_back() {
        let (mut link, sent, resend) = link(vec![]);
        link.apply(LinkSignal::Endpoint("a".into())).await;
        tokio::time::timeout(Duration::from_millis(500), resend.notified())
            .await
            .expect("resend");
        link.down_since = Some(
            Instant::now()
                .checked_sub(seconds(130))
                .unwrap_or_else(Instant::now),
        );
        link.reconcile(false).await;
        link.apply(LinkSignal::Connected).await;
        assert_eq!(
            calls(&sent),
            [
                "PUT /endpoints/ Transport",
                "PUT /endpoints/ Direct",
                "POST /reportmyactivity/ -",
                "PUT /endpoints/ Transport",
            ]
        );
        tokio::time::timeout(Duration::from_millis(500), resend.notified())
            .await
            .expect("resend");
    }

    #[tokio::test]
    async fn a_missing_endpoint_is_registered_again_before_the_report_is_repeated() {
        let (mut link, call_presence, sent, _) = link_with_presence(vec![404, 200, 200]);
        call_presence.send_replace(EndpointPresence::InACall);
        link.report_with_recovery("epid-1", true).await;
        assert!(link.registered);
        assert_eq!(link.applied_presence, Some(EndpointPresence::InACall));
        assert_eq!(
            calls_with_activity(&sent),
            [
                "POST /reportmyactivity/ - -",
                "PUT /endpoints/ Direct InACall",
                "POST /reportmyactivity/ - -",
            ]
        );
    }

    #[tokio::test]
    async fn call_presence_transitions_republish_endpoint_and_restore_available() {
        let (mut link, call_presence, sent, resend) = link_with_presence(vec![]);
        link.apply(LinkSignal::Endpoint("a".into())).await;
        tokio::time::timeout(Duration::from_millis(500), resend.notified())
            .await
            .expect("initial resend");

        call_presence.send_replace(EndpointPresence::InACall);
        link.reconcile(false).await;
        call_presence.send_replace(EndpointPresence::Presenting);
        link.reconcile(false).await;
        call_presence.send_replace(EndpointPresence::InAConferenceCall);
        link.reconcile(false).await;
        // Re-registering with a new endpoint mid-call keeps the active call presence.
        link.apply(LinkSignal::Endpoint("b".into())).await;
        tokio::time::timeout(Duration::from_millis(500), resend.notified())
            .await
            .expect("new endpoint resend");

        call_presence.send_replace(EndpointPresence::Available);
        link.reconcile(false).await;
        tokio::time::timeout(Duration::from_millis(500), resend.notified())
            .await
            .expect("resend on return to available");

        assert_eq!(
            calls_with_activity(&sent),
            [
                "PUT /endpoints/ Transport Available",
                "PUT /endpoints/ Transport InACall",
                "PUT /endpoints/ Transport Presenting",
                "PUT /endpoints/ Transport InAConferenceCall",
                "PUT /endpoints/ Transport InAConferenceCall",
                "DELETE /endpoints/a - -",
                "PUT /endpoints/ Transport Available",
            ]
        );
    }

    #[tokio::test]
    async fn a_failed_presence_put_still_reconciles_back_to_available() {
        // Initial Available succeeds; Presenting PUT fails (e.g. response lost after server
        // applied it); returning to Available must still send a corrective PUT and resend.
        let (mut link, call_presence, sent, resend) = link_with_presence(vec![200, 500, 200]);
        link.apply(LinkSignal::Endpoint("a".into())).await;
        tokio::time::timeout(Duration::from_millis(500), resend.notified())
            .await
            .expect("initial resend");

        call_presence.send_replace(EndpointPresence::Presenting);
        link.reconcile(false).await;
        assert_eq!(link.applied_presence, None);

        call_presence.send_replace(EndpointPresence::Available);
        link.retry.clear_transient();
        link.reconcile(false).await;
        assert_eq!(link.applied_presence, Some(EndpointPresence::Available));
        tokio::time::timeout(Duration::from_millis(500), resend.notified())
            .await
            .expect("resend on corrective available");

        assert_eq!(
            calls_with_activity(&sent),
            [
                "PUT /endpoints/ Transport Available",
                "PUT /endpoints/ Transport Presenting",
                "PUT /endpoints/ Transport Available",
            ]
        );
    }

    #[tokio::test]
    async fn a_failed_successor_put_keeps_the_predecessor_registered() {
        let (mut link, sent, _) = link(vec![200, 403]);
        link.apply(LinkSignal::Endpoint("a".into())).await;
        link.apply(LinkSignal::Endpoint("b".into())).await;
        assert_eq!(
            calls(&sent),
            ["PUT /endpoints/ Transport", "PUT /endpoints/ Transport"]
        );
        assert_eq!(
            link.retired_endpoints
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a"]
        );
    }

    #[tokio::test]
    async fn a_periodic_tick_does_not_swallow_a_hangup_behind_a_permanent_backoff() {
        let (mut link, call_presence, sent, _) = link_with_presence(vec![200, 200, 403, 200]);
        link.apply(LinkSignal::Endpoint("a".into())).await;
        call_presence.send_replace(EndpointPresence::InACall);
        link.on_call_presence_changed().await;
        call_presence.send_replace(EndpointPresence::Presenting);
        link.on_call_presence_changed().await;
        assert!(link.retry.permanent);

        // The tick, not the watch arm, sees the hangup first.
        call_presence.send_replace(EndpointPresence::Available);
        link.reconcile(false).await;
        assert_eq!(link.applied_presence, Some(EndpointPresence::Available));
        assert_eq!(
            calls_with_activity(&sent).last().map(String::as_str),
            Some("PUT /endpoints/ Transport Available")
        );

        // A tick with no new presence still respects a backoff.
        link.retry.failed(
            Instant::now(),
            &chatsvc::Error::Session(session::Error::api(
                403,
                "https://presence.test",
                serde_json::Value::Null,
            )),
        );
        let before = sent.lock().unwrap().len();
        link.applied_presence = None;
        link.reconcile(false).await;
        assert_eq!(sent.lock().unwrap().len(), before);
    }

    #[tokio::test]
    async fn a_failed_predecessor_delete_is_retried_after_current_endpoint_updates() {
        // Endpoint "a" registers Presenting; switching to "b" registers "b" first, then fails
        // DELETE /endpoints/a (500). Returning to Available publishes PUT Available before
        // retrying DELETE /endpoints/a so a slow or rate-limited DELETE never delays Available.
        let (mut link, call_presence, sent, _) =
            link_with_presence(vec![200, 200, 200, 500, 200, 200]);
        link.apply(LinkSignal::Endpoint("a".into())).await;
        call_presence.send_replace(EndpointPresence::Presenting);
        link.on_call_presence_changed().await;

        link.apply(LinkSignal::Endpoint("b".into())).await;
        assert_eq!(
            link.retired_endpoints
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a"]
        );

        call_presence.send_replace(EndpointPresence::Available);
        for entry in &mut link.retired_endpoints {
            entry.retry.clear_transient();
        }
        link.on_call_presence_changed().await;
        assert!(link.retired_endpoints.is_empty());

        assert_eq!(
            calls_with_activity(&sent),
            [
                "PUT /endpoints/ Transport Available",
                "PUT /endpoints/ Transport Presenting",
                "PUT /endpoints/ Transport Presenting",
                "DELETE /endpoints/a - -",
                "PUT /endpoints/ Transport Available",
                "DELETE /endpoints/a - -",
            ]
        );
    }

    #[tokio::test]
    async fn returning_to_available_or_changing_call_state_bypasses_permanent_error_backoff() {
        // InACall succeeds, Presenting fails with 403 (permanent 30 min backoff);
        // changing state to InACall (stop sharing) and then Available (hangup) must both
        // PUT immediately without waiting 30 minutes, while periodic ticks still wait.
        let (mut link, call_presence, sent, resend) =
            link_with_presence(vec![200, 200, 403, 403, 200]);
        link.apply(LinkSignal::Endpoint("a".into())).await;
        tokio::time::timeout(Duration::from_millis(500), resend.notified())
            .await
            .expect("initial resend");

        call_presence.send_replace(EndpointPresence::InACall);
        link.on_call_presence_changed().await;

        call_presence.send_replace(EndpointPresence::Presenting);
        link.on_call_presence_changed().await;
        assert!(link.retry.permanent);
        assert!(!link.retry.may_attempt(Instant::now() + seconds(29 * 60)));

        // Stopping share (Presenting -> InACall) tries immediately instead of waiting 30 min.
        call_presence.send_replace(EndpointPresence::InACall);
        link.on_call_presence_changed().await;
        assert!(link.retry.permanent);

        // Hangup back to Available also bypasses permanent backoff and succeeds.
        call_presence.send_replace(EndpointPresence::Available);
        link.on_call_presence_changed().await;
        assert_eq!(link.applied_presence, Some(EndpointPresence::Available));
        assert!(!link.retry.permanent);
        tokio::time::timeout(Duration::from_millis(500), resend.notified())
            .await
            .expect("resend on return to available");

        assert_eq!(
            calls_with_activity(&sent),
            [
                "PUT /endpoints/ Transport Available",
                "PUT /endpoints/ Transport InACall",
                "PUT /endpoints/ Transport Presenting",
                "PUT /endpoints/ Transport InACall",
                "PUT /endpoints/ Transport Available",
            ]
        );
    }

    #[tokio::test]
    async fn a_presence_change_interrupts_a_slow_retired_delete_and_keeps_it_queued() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct BlockingDelete {
            sent: Sent,
            stall_first_delete: AtomicBool,
            delete_started: Arc<Notify>,
            release_delete: Arc<Notify>,
        }

        impl CardTransport for BlockingDelete {
            async fn send(&self, request: Request, _scope: Scope) -> chatsvc::Result<ApiResponse> {
                let reporting = request
                    .body
                    .as_ref()
                    .and_then(|body| body["activityReporting"].as_str())
                    .map(str::to_owned);
                let activity = request
                    .body
                    .as_ref()
                    .and_then(|body| body["activity"].as_str())
                    .map(str::to_owned);
                let is_delete = request.method == Method::Delete;
                self.sent
                    .lock()
                    .unwrap()
                    .push((request.method, request.url, reporting, activity));
                if is_delete && self.stall_first_delete.swap(false, Ordering::SeqCst) {
                    self.delete_started.notify_one();
                    // Simulates a 429 Retry-After sleep inside session.send().
                    self.release_delete.notified().await;
                }
                Ok(ApiResponse {
                    status: 200,
                    body: serde_json::Value::Null,
                    retry_after: None,
                })
            }
        }

        let sent: Sent = Arc::default();
        let resend = Arc::new(Notify::new());
        let delete_started = Arc::new(Notify::new());
        let release_delete = Arc::new(Notify::new());
        let (_, activity) = watch::channel(true);
        let (call_presence_tx, call_presence_rx) = watch::channel(EndpointPresence::Available);
        let service = PresenceService::with_transport(BlockingDelete {
            sent: sent.clone(),
            stall_first_delete: AtomicBool::new(true),
            delete_started: delete_started.clone(),
            release_delete: release_delete.clone(),
        });
        let mut link = Link::new(
            service,
            activity,
            call_presence_rx,
            resend,
            SessionDiagnostics::default(),
        );

        link.apply(LinkSignal::Endpoint("a".into())).await;
        call_presence_tx.send_replace(EndpointPresence::InACall);
        link.on_call_presence_changed().await;

        // Rotate endpoint mid-call: PUT b (InACall) completes, then DELETE a stalls.
        // Hangup (Available) must interrupt the stalled DELETE immediately, send PUT b
        // (Available), and still retry DELETE a afterwards.
        let rotate = tokio::spawn(async move {
            link.apply(LinkSignal::Endpoint("b".into())).await;
            link
        });
        tokio::time::timeout(Duration::from_millis(500), delete_started.notified())
            .await
            .expect("first DELETE started and stalled");
        call_presence_tx.send_replace(EndpointPresence::Available);
        let link = tokio::time::timeout(Duration::from_millis(500), rotate)
            .await
            .expect("hangup interrupted stalled DELETE without waiting for release")
            .unwrap();
        assert_eq!(link.applied_presence, Some(EndpointPresence::Available));
        assert!(link.retired_endpoints.is_empty());

        assert_eq!(
            calls_with_activity(&sent),
            [
                "PUT /endpoints/ Transport Available",
                "PUT /endpoints/ Transport InACall",
                "PUT /endpoints/ Transport InACall",
                "DELETE /endpoints/a - -",
                "PUT /endpoints/ Transport Available",
                "DELETE /endpoints/a - -",
            ]
        );
    }

    #[tokio::test]
    async fn a_permanently_failed_retired_delete_stays_queued_without_blocking_others() {
        // Switching a -> b -> c: DELETE /endpoints/a gets 403 and stays queued behind its own
        // permanent backoff while DELETE /endpoints/b still succeeds right after PUT c.
        let (mut link, sent, _) = link(vec![200, 200, 403, 200, 200]);
        link.apply(LinkSignal::Endpoint("a".into())).await;
        link.apply(LinkSignal::Endpoint("b".into())).await;
        assert_eq!(link.retired_endpoints.len(), 1);
        assert_eq!(link.retired_endpoints[0].id, "a");
        assert!(link.retired_endpoints[0].retry.permanent);

        link.apply(LinkSignal::Endpoint("c".into())).await;
        assert_eq!(link.retired_endpoints.len(), 1);
        assert_eq!(link.retired_endpoints[0].id, "a");

        assert_eq!(
            calls(&sent),
            [
                "PUT /endpoints/ Transport",
                "PUT /endpoints/ Transport",
                "DELETE /endpoints/a -",
                "PUT /endpoints/ Transport",
                "DELETE /endpoints/b -",
            ]
        );
    }

    #[tokio::test]
    async fn a_later_failed_put_still_retries_the_predecessor_delete() {
        // "b" registers, DELETE /endpoints/a fails, then a hangup PUT on "b" fails. The
        // predecessor must still be removed: "b" already replaced "a".
        let (mut link, call_presence, sent, _) =
            link_with_presence(vec![200, 200, 200, 500, 403, 200]);
        link.apply(LinkSignal::Endpoint("a".into())).await;
        call_presence.send_replace(EndpointPresence::InACall);
        link.on_call_presence_changed().await;
        link.apply(LinkSignal::Endpoint("b".into())).await;
        assert_eq!(
            link.retired_endpoints
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a"]
        );

        call_presence.send_replace(EndpointPresence::Available);
        for entry in &mut link.retired_endpoints {
            entry.retry.clear_transient();
        }
        link.retry.clear_backoff();
        link.on_call_presence_changed().await;
        assert!(link.retired_endpoints.is_empty());
        assert_eq!(
            calls_with_activity(&sent).last().map(String::as_str),
            Some("DELETE /endpoints/a - -")
        );
    }

    #[tokio::test]
    async fn dropping_the_signal_sender_unregisters_the_endpoint() {
        let (link, sent, _) = link(vec![200, 200]);
        let (signals, receiver) = mpsc::unbounded_channel();
        let (_unregisters, unregister_rx) = mpsc::unbounded_channel();
        let run = tokio::spawn(link.run(receiver, unregister_rx));
        signals
            .send(LinkSignal::Endpoint("a".into()))
            .expect("link still running");
        for _ in 0..50 {
            if !sent.lock().unwrap().is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
        drop(signals);
        run.await.expect("link run");
        assert_eq!(
            calls(&sent),
            ["PUT /endpoints/ Transport", "DELETE /endpoints/a -"]
        );
    }
}
