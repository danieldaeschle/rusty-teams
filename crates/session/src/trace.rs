use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::time::{Instant, sleep_until};

use crate::trusted_url::{HostRule, is_trusted_https_url};

/// Hosts a trace line may name. Call setup goes through flightproxy under teams.microsoft.com;
/// tenant hosts such as `<tenant>-my.sharepoint.com` would reveal the organisation.
const TRACE_HOSTS: [HostRule; 1] = [HostRule::Domain("teams.microsoft.com")];

/// When a running attempt writes its first "pending" line. The gap then doubles up to
/// [`PENDING_MAX_GAP`]: lines at 2, 4, 8, 16, 32, 48 s, so a stuck page path stays readable.
pub(crate) const PENDING_EVERY: Duration = Duration::from_secs(2);
const PENDING_MAX_GAP: Duration = Duration::from_secs(16);

/// Takes `(label, detail)`, e.g. a call timeline's `record`.
pub type TraceSink = Arc<dyn Fn(&str, String) + Send + Sync>;

/// Timing lines for one labelled request, so a slow or stuck exchange leaves a trace.
/// Lines name call setup hosts and durations only, never paths, IDs, tokens or tenant hosts.
/// One trace follows one batch at a time.
#[derive(Clone)]
pub struct RequestTrace {
    label: Arc<str>,
    sink: TraceSink,
    attempt: Arc<Mutex<Attempt>>,
}

/// What the current attempt is doing, for its "pending" and "cancelled" lines.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Phase {
    #[default]
    Token,
    Connecting,
    Answer,
    Page,
    /// Queued behind another request's reload and wait for the same token.
    TokenQueue,
    /// Reloading the app pages and polling them for a token.
    TokenReload,
    RetryWait,
}

impl Phase {
    fn describe(self) -> &'static str {
        match self {
            Phase::Token => "getting token",
            Phase::Connecting => "connecting",
            Phase::Answer => "waiting for answer",
            Phase::Page => "in page",
            Phase::TokenQueue => "queued behind another token wait",
            Phase::TokenReload => "reloading pages for a token",
            Phase::RetryWait => "waiting to retry",
        }
    }
}

#[derive(Default)]
struct Attempt {
    number: usize,
    started: Option<Instant>,
    /// Set by its result line; a connect that ends later writes its own line.
    ended: bool,
    phase: Phase,
    token: Option<String>,
    connections: Vec<String>,
    /// Connects this attempt started that have not ended yet.
    connecting: usize,
}

impl Attempt {
    fn elapsed(&self) -> u128 {
        self.started.map_or(0, millis)
    }

    /// ", token cached, new connection to … in 812 ms (dns 9 ms)" for what is known so far.
    /// A native try that handed over to the page keeps its notes before the page note.
    fn notes(&self, in_page: bool) -> String {
        let mut notes = String::new();
        if let Some(token) = &self.token {
            notes.push_str(", ");
            notes.push_str(token);
        }
        for connection in &self.connections {
            notes.push_str(", ");
            notes.push_str(connection);
        }
        if in_page {
            notes.push_str(", token and request in page");
        }
        notes
    }
}

impl RequestTrace {
    pub fn new(label: impl Into<Arc<str>>, sink: TraceSink) -> Self {
        RequestTrace {
            label: label.into(),
            sink,
            attempt: Arc::default(),
        }
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn record(&self, detail: impl Into<String>) {
        (self.sink)(&self.label, detail.into());
    }

    fn with<T>(&self, change: impl FnOnce(&mut Attempt) -> T) -> T {
        // Also runs from drop guards, which must not panic on a poisoned lock.
        let mut attempt = self
            .attempt
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        change(&mut attempt)
    }

    pub(crate) fn begin(&self, number: usize) {
        self.with(|attempt| {
            *attempt = Attempt {
                number,
                started: Some(Instant::now()),
                ..Attempt::default()
            }
        });
    }

    pub(crate) fn set_phase(&self, phase: Phase) {
        self.with(|attempt| attempt.phase = phase);
    }

    pub(crate) fn token(&self, source: String) {
        self.with(|attempt| attempt.token = Some(source));
    }

    /// A connect starts in the current attempt; returns that attempt's number.
    fn connect_started(&self) -> usize {
        self.with(|attempt| {
            attempt.connecting += 1;
            attempt.phase = Phase::Connecting;
            attempt.number
        })
    }

    /// Notes the connect on the attempt that started it, or writes its own line once that attempt has ended.
    /// hyper finishes a started connect in the background when a pooled connection wins the race.
    fn connect_ended(&self, started_in: usize, end: ConnectEnd, took: u128, lookup: &SharedLookup) {
        let (to, dns) = {
            let lookup = lock(lookup);
            (lookup.to(), lookup.dns())
        };
        let own_line = self.with(|attempt| {
            if attempt.number != started_in || attempt.ended {
                return Some(match end {
                    ConnectEnd::Connected => format!(
                        "background connect{to} from attempt {started_in} done in {took} ms{dns}"
                    ),
                    ConnectEnd::Failed => format!(
                        "background connect{to} from attempt {started_in} failed after {took} ms{dns}"
                    ),
                    ConnectEnd::Abandoned => format!(
                        "connect{to} from attempt {started_in} abandoned after {took} ms{dns}"
                    ),
                });
            }
            attempt.connecting = attempt.connecting.saturating_sub(1);
            let line = match end {
                ConnectEnd::Connected => format!("new connection{to} in {took} ms{dns}"),
                ConnectEnd::Failed => format!("connect{to} failed after {took} ms{dns}"),
                ConnectEnd::Abandoned => format!("connect{to} abandoned after {took} ms{dns}"),
            };
            attempt.connections.push(line);
            if end != ConnectEnd::Abandoned {
                attempt.phase = Phase::Answer;
            }
            None
        });
        if let Some(line) = own_line {
            self.record(line);
        }
    }

    /// "attempt 1 HTTP 201 in 812 ms, token cached, reused connection".
    pub(crate) fn finish(&self, statuses: &[u16], in_page: bool) {
        let line = self.with(|attempt| {
            attempt.ended = true;
            let answered = statuses.iter().any(|&status| status != 0);
            let statuses = statuses
                .iter()
                .map(|&status| match status {
                    0 => "no answer".to_owned(),
                    status => format!("HTTP {status}"),
                })
                .collect::<Vec<_>>()
                .join(" / ");
            let mut notes = attempt.notes(in_page);
            if !in_page && attempt.connections.is_empty() {
                // Only an answer without any connect of its own proves a pooled connection.
                notes.push_str(match (answered, attempt.connecting > 0) {
                    (true, false) => ", reused connection",
                    (true, true) => ", reused connection, new connect still running",
                    (false, true) => ", still connecting",
                    (false, false) => ", no new connection",
                });
            }
            format!(
                "attempt {} {statuses} in {} ms{notes}",
                attempt.number,
                attempt.elapsed()
            )
        });
        self.record(line);
    }

    /// "attempt 1 failed after 40 ms, getting token" for an attempt that ended in an error.
    pub(crate) fn failed(&self) {
        let line = self.stopped("failed");
        self.record(line);
    }

    fn pending(&self) {
        let line = self.with(|attempt| {
            format!(
                "attempt {} pending {} ms, {}{}",
                attempt.number,
                attempt.elapsed(),
                attempt.phase.describe(),
                attempt.notes(false)
            )
        });
        self.record(line);
    }

    fn stopped(&self, how: &str) -> String {
        self.with(|attempt| {
            attempt.ended = true;
            format!(
                "attempt {} {how} after {} ms, {}{}",
                attempt.number,
                attempt.elapsed(),
                attempt.phase.describe(),
                attempt.notes(false)
            )
        })
    }

    /// Writes "attempt N cancelled after …" when dropped before [`Cancellation::done`].
    pub(crate) fn cancellation(&self) -> Cancellation {
        Cancellation {
            trace: Some(self.clone()),
        }
    }
}

/// Guards a traced batch: a caller that drops it mid-way still leaves a line.
pub(crate) struct Cancellation {
    trace: Option<RequestTrace>,
}

impl Cancellation {
    pub(crate) fn done(mut self) {
        self.trace = None;
    }
}

impl Drop for Cancellation {
    fn drop(&mut self) {
        if let Some(trace) = self.trace.take() {
            let line = trace.stopped("cancelled");
            trace.record(line);
        }
    }
}

tokio::task_local! {
    static CURRENT: RequestTrace;
}

/// Runs one attempt with `trace` visible to the token fetch, DNS resolver and connector,
/// and writes a "pending" line after [`PENDING_EVERY`] and then at doubling gaps while it runs.
pub(crate) async fn attempt<F: Future>(trace: Option<&RequestTrace>, work: F) -> F::Output {
    let Some(trace) = trace else {
        return work.await;
    };
    let work = CURRENT.scope(trace.clone(), work);
    tokio::pin!(work);
    let mut gap = PENDING_EVERY;
    let mut next = Instant::now() + gap;
    loop {
        tokio::select! {
            biased;
            output = &mut work => return output,
            _ = sleep_until(next) => {
                trace.pending();
                next += gap;
                gap = (gap * 2).min(PENDING_MAX_GAP);
            }
        }
    }
}

/// The trace of the attempt running on this task, if any.
pub(crate) fn current() -> Option<RequestTrace> {
    CURRENT.try_with(Clone::clone).ok()
}

pub(crate) fn millis(since: Instant) -> u128 {
    since.elapsed().as_millis()
}

/// "5" or "1.5": whole seconds without a fraction.
pub(crate) fn seconds(duration: Duration) -> String {
    let tenths = (duration.as_secs_f64() * 10.0).round() / 10.0;
    if tenths.fract() == 0.0 {
        format!("{tenths:.0}")
    } else {
        format!("{tenths:.1}")
    }
}

/// Call setup host names are fine in a report; any other host is masked.
fn shown_host(host: &str) -> &str {
    if is_trusted_https_url(&format!("https://{host}/"), &TRACE_HOSTS) {
        host
    } else {
        "other host"
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectEnd {
    Connected,
    Failed,
    Abandoned,
}

/// The host one connect resolves and how long that took, filled by [`TimedResolver`].
#[derive(Default)]
struct Lookup {
    host: Option<String>,
    took: Option<u128>,
}

impl Lookup {
    fn to(&self) -> String {
        self.host
            .as_deref()
            .map(|host| format!(" to {}", shown_host(host)))
            .unwrap_or_default()
    }

    fn dns(&self) -> String {
        match (&self.host, self.took) {
            (_, Some(took)) => format!(" (dns {took} ms)"),
            (Some(_), None) => " (dns still running)".to_owned(),
            (None, None) => String::new(),
        }
    }
}

type SharedLookup = Arc<Mutex<Lookup>>;

fn lock(lookup: &SharedLookup) -> std::sync::MutexGuard<'_, Lookup> {
    lookup
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

tokio::task_local! {
    /// The lookup slot of the connect being polled, so its DNS time pairs with that connect.
    static CONNECT: SharedLookup;
}

/// The system resolver (getaddrinfo, as reqwest's default), timed for the connect that asks.
pub(crate) struct TimedResolver;

impl reqwest::dns::Resolve for TimedResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        let lookup = CONNECT.try_with(Arc::clone).ok();
        if let Some(lookup) = &lookup {
            lock(lookup).host = Some(host.clone());
        }
        Box::pin(async move {
            let started = Instant::now();
            let resolved = tokio::net::lookup_host((host.as_str(), 0)).await;
            if let Some(lookup) = &lookup {
                lock(lookup).took = Some(millis(started));
            }
            let addrs: reqwest::dns::Addrs = Box::new(resolved?.collect::<Vec<_>>().into_iter());
            Ok(addrs)
        })
    }
}

/// Times each new connection (DNS, TCP and TLS); an answered attempt that opens none reused a pooled one.
#[derive(Clone)]
pub(crate) struct TimedConnectLayer;

impl<S> tower_layer::Layer<S> for TimedConnectLayer {
    type Service = TimedConnect<S>;

    fn layer(&self, inner: S) -> Self::Service {
        TimedConnect(inner)
    }
}

#[derive(Clone)]
pub(crate) struct TimedConnect<S>(S);

impl<S, R> tower_service::Service<R> for TimedConnect<S>
where
    S: tower_service::Service<R>,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, request: R) -> Self::Future {
        let lookup = SharedLookup::default();
        let connecting = CONNECT.sync_scope(lookup.clone(), || self.0.call(request));
        let watch = current().map(|trace| ConnectWatch::start(trace, lookup.clone()));
        Box::pin(CONNECT.scope(lookup, async move {
            let outcome = connecting.await;
            if let Some(watch) = watch {
                watch.done(outcome.is_ok());
            }
            outcome
        }))
    }
}

/// One connect of a traced attempt; dropped unfinished it writes "abandoned", e.g. at the request timeout.
struct ConnectWatch {
    trace: Option<RequestTrace>,
    started_in: usize,
    started: Instant,
    lookup: SharedLookup,
}

impl ConnectWatch {
    fn start(trace: RequestTrace, lookup: SharedLookup) -> Self {
        let started_in = trace.connect_started();
        ConnectWatch {
            trace: Some(trace),
            started_in,
            started: Instant::now(),
            lookup,
        }
    }

    fn done(mut self, ok: bool) {
        let end = if ok {
            ConnectEnd::Connected
        } else {
            ConnectEnd::Failed
        };
        self.end(end);
    }

    fn end(&mut self, end: ConnectEnd) {
        if let Some(trace) = self.trace.take() {
            trace.connect_ended(self.started_in, end, millis(self.started), &self.lookup);
        }
    }
}

impl Drop for ConnectWatch {
    fn drop(&mut self) {
        self.end(ConnectEnd::Abandoned);
    }
}

#[cfg(test)]
pub(crate) fn collecting(label: &str) -> (RequestTrace, Arc<Mutex<Vec<String>>>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let seen = lines.clone();
    let trace = RequestTrace::new(
        label,
        Arc::new(move |label: &str, detail: String| {
            seen.lock().unwrap().push(format!("{label} {detail}"));
        }),
    );
    (trace, lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLIGHTPROXY: &str = "api-emea.flightproxy.teams.microsoft.com";

    #[test]
    fn seconds_drop_a_zero_fraction() {
        assert_eq!(seconds(Duration::from_secs(5)), "5");
        assert_eq!(seconds(Duration::from_millis(1500)), "1.5");
        assert_eq!(seconds(Duration::from_millis(30)), "0");
    }

    #[test]
    fn only_call_setup_hosts_are_named() {
        assert_eq!(shown_host(FLIGHTPROXY), FLIGHTPROXY);
        assert_eq!(shown_host("contoso-my.sharepoint.com"), "other host");
        assert_eq!(shown_host("login.microsoftonline.com"), "other host");
        assert_eq!(shown_host("teams.microsoft.com.evil.example"), "other host");
        assert_eq!(shown_host("evil.example.com"), "other host");
        assert_eq!(shown_host("localhost"), "other host");
    }

    /// A connector that resolves `host` in `dns_ms`, then connects after `connect_ms` (never when `None`).
    #[derive(Clone)]
    struct Dialer {
        host: &'static str,
        dns_ms: u64,
        connect_ms: Option<u64>,
        ok: bool,
    }

    impl Dialer {
        fn to(host: &'static str, dns_ms: u64, connect_ms: Option<u64>) -> TimedConnect<Self> {
            TimedConnect(Dialer {
                host,
                dns_ms,
                connect_ms,
                ok: true,
            })
        }
    }

    impl tower_service::Service<()> for Dialer {
        type Response = ();
        type Error = ();
        type Future = Pin<Box<dyn Future<Output = Result<(), ()>> + Send>>;

        fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, _: ()) -> Self::Future {
            let dialer = self.clone();
            Box::pin(async move {
                let lookup = CONNECT.with(Arc::clone);
                lock(&lookup).host = Some(dialer.host.to_owned());
                tokio::time::sleep(Duration::from_millis(dialer.dns_ms)).await;
                lock(&lookup).took = Some(dialer.dns_ms.into());
                let Some(connect_ms) = dialer.connect_ms else {
                    return std::future::pending().await;
                };
                tokio::time::sleep(Duration::from_millis(connect_ms)).await;
                if dialer.ok { Ok(()) } else { Err(()) }
            })
        }
    }

    use tower_service::Service as _;

    #[tokio::test(start_paused = true)]
    async fn a_native_attempt_names_its_token_and_its_new_connection() {
        let (trace, lines) = collecting("POST epconv");
        trace.begin(1);
        trace.token("token cached".into());
        let mut connector = Dialer::to(FLIGHTPROXY, 12, Some(6938));
        CURRENT
            .scope(trace.clone(), async { connector.call(()).await })
            .await
            .unwrap();
        tokio::time::advance(Duration::from_millis(62)).await;
        trace.finish(&[201], false);
        assert_eq!(
            *lines.lock().unwrap(),
            vec![format!(
                "POST epconv attempt 1 HTTP 201 in 7012 ms, token cached, new connection to {FLIGHTPROXY} in 6950 ms (dns 12 ms)"
            )]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn only_an_answer_without_a_connect_counts_as_a_reused_connection() {
        let (trace, lines) = collecting("POST epconv");
        trace.begin(1);
        trace.token("token from page in 85 ms".into());
        trace.finish(&[201], false);
        trace.begin(2);
        trace.token("token cached".into());
        trace.finish(&[0], false);
        trace.begin(3);
        trace.token("token cached".into());
        let mut connector = TimedConnect(Dialer {
            ok: false,
            ..Dialer::to("other.example.com", 3, Some(40)).0
        });
        let refused = CURRENT
            .scope(trace.clone(), async { connector.call(()).await })
            .await;
        assert!(refused.is_err());
        trace.finish(&[0], false);
        assert_eq!(
            *lines.lock().unwrap(),
            vec![
                "POST epconv attempt 1 HTTP 201 in 0 ms, token from page in 85 ms, reused connection",
                "POST epconv attempt 2 no answer in 0 ms, token cached, no new connection",
                "POST epconv attempt 3 no answer in 43 ms, token cached, connect to other host failed after 43 ms (dns 3 ms)",
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_connect_cut_off_by_the_request_timeout_says_abandoned() {
        let (trace, lines) = collecting("POST epconv");
        trace.begin(1);
        trace.token("token cached".into());
        let mut connector = Dialer::to(FLIGHTPROXY, 12, None);
        let mut stuck_in_dns = Dialer::to(FLIGHTPROXY, 5000, None);
        let timed_out = attempt(Some(&trace), async {
            let first = tokio::time::timeout(Duration::from_millis(3000), connector.call(())).await;
            let second =
                tokio::time::timeout(Duration::from_millis(1000), stuck_in_dns.call(())).await;
            first.is_err() && second.is_err()
        })
        .await;
        assert!(timed_out);
        trace.finish(&[0], false);
        assert_eq!(
            *lines.lock().unwrap(),
            vec![
                "POST epconv attempt 1 pending 2000 ms, connecting, token cached".to_owned(),
                format!(
                    "POST epconv attempt 1 no answer in 4000 ms, token cached, connect to {FLIGHTPROXY} abandoned after 3000 ms (dns 12 ms), connect to {FLIGHTPROXY} abandoned after 1000 ms (dns still running)"
                ),
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_connect_that_finishes_after_its_attempt_writes_its_own_line() {
        let (trace, lines) = collecting("POST epconv");
        trace.begin(1);
        trace.token("token cached".into());
        let mut connector = Dialer::to(FLIGHTPROXY, 12, Some(500));
        let connect = CURRENT.sync_scope(trace.clone(), || connector.call(()));
        // hyper lets a started connect finish in the background when a pooled connection wins.
        let background = tokio::spawn(connect);
        trace.finish(&[201], false);
        trace.begin(2);
        trace.token("token cached".into());
        background.await.unwrap().unwrap();
        trace.finish(&[201], false);
        assert_eq!(
            *lines.lock().unwrap(),
            vec![
                "POST epconv attempt 1 HTTP 201 in 0 ms, token cached, reused connection, new connect still running".to_owned(),
                format!(
                    "POST epconv background connect to {FLIGHTPROXY} from attempt 1 done in 512 ms (dns 12 ms)"
                ),
                "POST epconv attempt 2 HTTP 201 in 512 ms, token cached, reused connection".to_owned(),
            ]
        );
    }

    #[tokio::test]
    async fn the_resolver_times_the_lookup_of_the_connect_that_asked() {
        use reqwest::dns::Resolve as _;
        let lookup = SharedLookup::default();
        let resolved = CONNECT
            .scope(lookup.clone(), async {
                TimedResolver.resolve("localhost".parse().unwrap()).await
            })
            .await;
        assert!(resolved.is_ok());
        let lookup = lock(&lookup);
        assert_eq!(lookup.host.as_deref(), Some("localhost"));
        assert!(lookup.took.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_native_try_keeps_its_notes_when_the_page_takes_over() {
        let (trace, lines) = collecting("POST epconv");
        trace.begin(1);
        trace.token("no native token after 40 ms".into());
        trace.finish(&[201], true);
        assert_eq!(
            *lines.lock().unwrap(),
            vec![
                "POST epconv attempt 1 HTTP 201 in 0 ms, no native token after 40 ms, token and request in page"
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_stuck_attempt_reports_pending_then_cancelled() {
        let (trace, lines) = collecting("POST epconv");
        trace.begin(1);
        trace.token("token cached".into());
        let guard = trace.cancellation();
        let stuck = attempt(Some(&trace), async {
            current().expect("trace visible").connect_started();
            std::future::pending::<()>().await;
        });
        let _ = tokio::time::timeout(Duration::from_millis(4500), stuck).await;
        drop(guard);
        assert_eq!(
            *lines.lock().unwrap(),
            vec![
                "POST epconv attempt 1 pending 2000 ms, connecting, token cached",
                "POST epconv attempt 1 pending 4000 ms, connecting, token cached",
                "POST epconv attempt 1 cancelled after 4500 ms, connecting, token cached",
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn pending_lines_space_out_while_an_attempt_hangs() {
        let (trace, lines) = collecting("POST epconv");
        trace.begin(1);
        let stuck = attempt(Some(&trace), std::future::pending::<()>());
        let _ = tokio::time::timeout(Duration::from_millis(60_500), stuck).await;
        let at: Vec<String> = lines
            .lock()
            .unwrap()
            .iter()
            .map(|line| {
                line.split(" ms")
                    .next()
                    .unwrap()
                    .rsplit(' ')
                    .next()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(at, ["2000", "4000", "8000", "16000", "32000", "48000"]);
    }

    #[tokio::test]
    async fn a_finished_batch_writes_no_cancel_line() {
        let (trace, lines) = collecting("POST epconv");
        trace.begin(1);
        let guard = trace.cancellation();
        assert_eq!(attempt(Some(&trace), async { 7 }).await, 7);
        guard.done();
        assert!(lines.lock().unwrap().is_empty());
    }
}
