use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::time::{Instant, MissedTickBehavior, interval_at};

use crate::trusted_url::{MICROSOFT_HOSTS, is_trusted_https_url};

/// How often a running attempt writes a "pending" line.
pub(crate) const PENDING_EVERY: Duration = Duration::from_secs(2);

/// Takes `(label, detail)`, e.g. a call timeline's `record`.
pub type TraceSink = Arc<dyn Fn(&str, String) + Send + Sync>;

/// Timing lines for one labelled request, so a slow or stuck exchange leaves a trace.
/// Lines name Microsoft hosts and durations only, never paths, IDs or tokens.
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
    RetryWait,
}

impl Phase {
    fn describe(self) -> &'static str {
        match self {
            Phase::Token => "getting token",
            Phase::Connecting => "connecting",
            Phase::Answer => "waiting for answer",
            Phase::Page => "in page",
            Phase::RetryWait => "waiting to retry",
        }
    }
}

#[derive(Default)]
struct Attempt {
    number: usize,
    started: Option<Instant>,
    phase: Phase,
    token: Option<String>,
    dns: Vec<(String, u128)>,
    connections: Vec<String>,
}

impl Attempt {
    fn elapsed(&self) -> u128 {
        self.started.map_or(0, millis)
    }

    /// ", token cached, new connection to … in 812 ms (dns 9 ms)" for what is known so far.
    fn notes(&self, in_page: bool) -> String {
        let mut notes = String::new();
        if in_page {
            notes.push_str(", token and request in page");
            return notes;
        }
        if let Some(token) = &self.token {
            notes.push_str(", ");
            notes.push_str(token);
        }
        for connection in &self.connections {
            notes.push_str(", ");
            notes.push_str(connection);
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
        change(&mut self.attempt.lock().expect("trace lock"))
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

    fn resolved(&self, host: &str, took: u128) {
        self.with(|attempt| attempt.dns.push((host.to_owned(), took)));
    }

    fn connecting(&self) {
        self.set_phase(Phase::Connecting);
    }

    fn connected(&self, ok: bool, took: u128) {
        self.with(|attempt| {
            let dns = (!attempt.dns.is_empty()).then(|| attempt.dns.remove(0));
            let to = dns
                .as_ref()
                .map(|(host, _)| format!(" to {}", shown_host(host)))
                .unwrap_or_default();
            let lookup = dns
                .map(|(_, took)| format!(" (dns {took} ms)"))
                .unwrap_or_default();
            let line = if ok {
                format!("new connection{to} in {took} ms{lookup}")
            } else {
                format!("connect{to} failed after {took} ms{lookup}")
            };
            attempt.connections.push(line);
            attempt.phase = Phase::Answer;
        });
    }

    /// "attempt 1 HTTP 201 in 812 ms, token cached, reused connection".
    pub(crate) fn finish(&self, statuses: &[u16], in_page: bool) {
        let line = self.with(|attempt| {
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
                notes.push_str(", reused connection");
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
/// and writes a "pending" line every [`PENDING_EVERY`] while it runs.
pub(crate) async fn attempt<F: Future>(trace: Option<&RequestTrace>, work: F) -> F::Output {
    let Some(trace) = trace else {
        return work.await;
    };
    let work = CURRENT.scope(trace.clone(), work);
    tokio::pin!(work);
    let mut ticks = interval_at(Instant::now() + PENDING_EVERY, PENDING_EVERY);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            output = &mut work => return output,
            _ = ticks.tick() => trace.pending(),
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

/// Microsoft host names are fine in a report; any other host is masked.
fn shown_host(host: &str) -> &str {
    if is_trusted_https_url(&format!("https://{host}/"), &MICROSOFT_HOSTS) {
        host
    } else {
        "other host"
    }
}

/// The system resolver (getaddrinfo, as reqwest's default), timed for the current trace.
pub(crate) struct TimedResolver;

impl reqwest::dns::Resolve for TimedResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let trace = current();
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let started = Instant::now();
            let lookup = tokio::net::lookup_host((host.as_str(), 0)).await;
            if let Some(trace) = &trace {
                trace.resolved(&host, millis(started));
            }
            let addrs: reqwest::dns::Addrs = Box::new(lookup?.collect::<Vec<_>>().into_iter());
            Ok(addrs)
        })
    }
}

/// Times each new connection (DNS, TCP and TLS); an attempt that opens none reused a pooled one.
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
        let trace = current();
        if let Some(trace) = &trace {
            trace.connecting();
        }
        let started = Instant::now();
        let connecting = self.0.call(request);
        Box::pin(async move {
            let outcome = connecting.await;
            if let Some(trace) = &trace {
                trace.connected(outcome.is_ok(), millis(started));
            }
            outcome
        })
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
    fn only_microsoft_hosts_are_named() {
        assert_eq!(shown_host(FLIGHTPROXY), FLIGHTPROXY);
        assert_eq!(shown_host("evil.example.com"), "other host");
        assert_eq!(shown_host("localhost"), "other host");
    }

    #[tokio::test(start_paused = true)]
    async fn a_native_attempt_names_its_token_and_its_new_connection() {
        let (trace, lines) = collecting("POST epconv");
        trace.begin(1);
        trace.token("token cached".into());
        trace.connecting();
        trace.resolved(FLIGHTPROXY, 12);
        tokio::time::advance(Duration::from_millis(6950)).await;
        trace.connected(true, 6950);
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
    async fn an_attempt_without_a_connect_reused_one_and_a_failed_one_says_so() {
        let (trace, lines) = collecting("POST epconv");
        trace.begin(1);
        trace.token("token from page in 85 ms".into());
        trace.finish(&[0], false);
        trace.begin(2);
        trace.token("token cached".into());
        trace.connecting();
        trace.resolved("other.example.com", 3);
        trace.connected(false, 40);
        trace.finish(&[0], false);
        assert_eq!(
            *lines.lock().unwrap(),
            vec![
                "POST epconv attempt 1 no answer in 0 ms, token from page in 85 ms, reused connection",
                "POST epconv attempt 2 no answer in 0 ms, token cached, connect to other host failed after 40 ms (dns 3 ms)",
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
            current().expect("trace visible").connecting();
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
