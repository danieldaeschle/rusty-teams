//! Linux with a Chromium browser: parks the hidden Teams tab on a static page of its own
//! origin, like the WebView2 host does on Windows. The running Teams web app holds close to a
//! gigabyte; the parked page keeps the MSAL cache reachable for token refreshes at a fraction
//! of that. The session wakes the tab when it needs the running app again
//! (`Transport::wake`), and this parks it once more.
//!
//! The quiet period counts from the last time the session opened or woke the tab, not from
//! the last command: commands go over a connection the session keeps, which this transport
//! does not see. Windows counts commands in flight (`webview::park`); here a page-run call
//! that overlaps the navigation loses its page connection (a read retries, a write fails).
//!
//! A tab on the MCAS proxy is never parked: a session policy that blocks downloads turns the
//! park page into a blocked file download in the user's Downloads, and the tab stays on Teams.
//! Every park attempt starts a new quiet period. A park that does not land on the park page
//! within `PARK_SETTLE`, or a navigation that fails, counts as a failure, and after
//! `MAX_PARK_FAILURES` in a row parking stops for the rest of the session. A wake during the
//! wait, a tab list we cannot read, or a browser we cannot reach does not count.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use session::Transport as _;

const PARK_DELAY: Duration = Duration::from_secs(60);
const PARK_POLL: Duration = Duration::from_secs(15);
/// How long the navigation to the park page may take before it counts as not landed.
const PARK_SETTLE: Duration = Duration::from_secs(10);
const PARK_CHECK: Duration = Duration::from_secs(1);
const MAX_PARK_FAILURES: usize = 3;

/// When the session last opened or woke the tab, and who needs it to stay loaded.
pub struct ParkClock {
    holds: AtomicUsize,
    failures: AtomicUsize,
    // goes up on every open, wake and park attempt, so a wake in between is seen
    uses: AtomicU64,
    last_use: Mutex<Instant>,
}

impl ParkClock {
    pub fn new() -> Arc<Self> {
        Arc::new(ParkClock {
            holds: AtomicUsize::new(0),
            failures: AtomicUsize::new(0),
            uses: AtomicU64::new(0),
            last_use: Mutex::new(Instant::now()),
        })
    }

    /// The tab was just opened or woken: leave it running for the quiet period.
    pub fn touch(&self) {
        let _ = self.mark_use();
    }

    // returns the new use count, taken in one step so a wake right after it is still seen
    fn mark_use(&self) -> u64 {
        let uses = self.uses.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(mut last_use) = self.last_use.lock() {
            *last_use = Instant::now();
        }
        uses
    }

    /// A call holds the tab: a navigation would cut its page sockets.
    pub fn hold(&self, held: bool) {
        if held {
            self.holds.fetch_add(1, Ordering::SeqCst);
        } else {
            let _ = self
                .holds
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |holds| {
                    Some(holds.saturating_sub(1))
                });
        }
    }

    /// Call before a park: the next try waits a full quiet period, not just one poll.
    fn park_attempted(&self) -> u64 {
        self.mark_use()
    }

    /// True when the session opened or woke the tab after `attempt`.
    fn used_since(&self, attempt: u64) -> bool {
        self.uses.load(Ordering::SeqCst) != attempt
    }

    /// Counts parks that did not land. False once parking should stop for this session.
    fn keep_parking_after(&self, landed: bool) -> bool {
        if landed {
            self.failures.store(0, Ordering::SeqCst);
            return true;
        }
        self.failures.fetch_add(1, Ordering::SeqCst) + 1 < MAX_PARK_FAILURES
    }

    fn given_up(&self) -> bool {
        self.failures.load(Ordering::SeqCst) >= MAX_PARK_FAILURES
    }

    fn due(&self, now: Instant) -> bool {
        self.holds.load(Ordering::SeqCst) == 0
            && self
                .last_use
                .lock()
                .is_ok_and(|last_use| now.duration_since(*last_use) >= PARK_DELAY)
    }
}

pub fn spawn(clock: Arc<ParkClock>, browser: browser::Browser, endpoint: &str) {
    let transport = session::CdpTransport::new(endpoint);
    app_base::runtime::handle().spawn(async move {
        while !clock.given_up() {
            tokio::time::sleep(PARK_POLL).await;
            // the proxy can make the park page a blocked download, so dont park behind it
            if browser.behind_mcas() {
                continue;
            }
            if !clock.due(Instant::now()) || browser.is_busy() || browser.is_visible_managed() {
                continue;
            }
            // False for a parked tab, a login page and a Teams that has not signed in yet.
            if !browser.teams_has_msal_cache().await || !clock.due(Instant::now()) {
                continue;
            }
            let attempt = clock.park_attempted();
            let landed = match park(&browser, &transport, &clock, attempt).await {
                Attempt::Inconclusive => continue,
                Attempt::Landed => {
                    log::info!("Teams tab parked");
                    true
                }
                Attempt::Failed => false,
            };
            if !clock.keep_parking_after(landed) {
                log::warn!(
                    "the Teams tab did not park {MAX_PARK_FAILURES} times in a row, parking stops for this session"
                );
            }
        }
    });
}

/// What one park attempt says about the park page.
#[derive(Debug, PartialEq, Eq)]
enum Attempt {
    Landed,
    /// The navigation failed, or the tab did not reach the park page in time.
    Failed,
    /// Nothing to learn: no tab to park, the tab is on MCAS, the browser could not be reached,
    /// or the session woke the tab during the wait. Does not count as a failure.
    Inconclusive,
}

async fn park(
    browser: &browser::Browser,
    transport: &session::CdpTransport,
    clock: &ParkClock,
    attempt: u64,
) -> Attempt {
    // look at the tab itself, the mcas flag of the browser can be behind
    let Ok(tabs) = browser.tabs().await else {
        return Attempt::Inconclusive;
    };
    if !should_park(&tabs) {
        return Attempt::Inconclusive;
    }
    let app = session::App::Teams;
    // a browser that restarts or a broken socket says nothing about the park page
    let Ok(Some((control, _))) = transport.open(app, false).await else {
        return Attempt::Inconclusive;
    };
    // the tab is not on the proxy, so the park page is the plain origin one
    if let Err(error) = control
        .call("Page.navigate", json!({ "url": app.park_url(false) }))
        .await
    {
        log::warn!("parking the Teams tab failed: {error}");
        return Attempt::Failed;
    }
    landed(browser, clock, attempt).await
}

/// Waits up to `PARK_SETTLE` for the tab to show up on the park page.
async fn landed(browser: &browser::Browser, clock: &ParkClock, attempt: u64) -> Attempt {
    let deadline = Instant::now() + PARK_SETTLE;
    let mut seen_unparked = false;
    while Instant::now() < deadline {
        tokio::time::sleep(PARK_CHECK).await;
        if clock.used_since(attempt) {
            return Attempt::Inconclusive;
        }
        if let Ok(tabs) = browser.tabs().await {
            if teams_tab(&tabs).is_some_and(|tab| tab.parked) {
                return Attempt::Landed;
            }
            seen_unparked = true;
        }
    }
    if seen_unparked {
        Attempt::Failed
    } else {
        Attempt::Inconclusive
    }
}

fn teams_tab(tabs: &[browser::Tab]) -> Option<&browser::Tab> {
    tabs.iter().find(|tab| tab.app == Some(browser::App::Teams))
}

/// Only a Teams tab with a known host that is not the MCAS proxy gets parked.
fn should_park(tabs: &[browser::Tab]) -> bool {
    teams_tab(tabs)
        .and_then(|tab| tab.host.as_deref())
        .is_some_and(|host| !host.ends_with(session::MCAS_SUFFIX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clock_used(ago: Duration) -> Arc<ParkClock> {
        let clock = ParkClock::new();
        *clock.last_use.lock().unwrap() = Instant::now() - ago;
        clock
    }

    #[test]
    fn a_tab_parks_only_after_the_quiet_period() {
        assert!(!clock_used(Duration::from_secs(5)).due(Instant::now()));
        assert!(clock_used(PARK_DELAY).due(Instant::now()));
    }

    #[test]
    fn a_wake_restarts_the_quiet_period() {
        let clock = clock_used(PARK_DELAY);
        clock.touch();
        assert!(!clock.due(Instant::now()));
    }

    #[test]
    fn a_held_tab_never_parks_and_releases_are_counted() {
        let clock = clock_used(PARK_DELAY);
        clock.hold(true);
        clock.hold(true);
        clock.hold(false);
        assert!(!clock.due(Instant::now()));
        clock.hold(false);
        assert!(clock.due(Instant::now()));
        clock.hold(false);
        assert!(clock.due(Instant::now()));
    }

    #[test]
    fn a_park_attempt_waits_a_full_quiet_period_before_the_next() {
        let clock = clock_used(PARK_DELAY);
        let _ = clock.park_attempted();
        assert!(!clock.due(Instant::now()));
    }

    fn tab(host: Option<&str>) -> browser::Tab {
        browser::Tab {
            id: "t".into(),
            app: Some(browser::App::Teams),
            host: host.map(str::to_owned),
            login: false,
            parked: false,
        }
    }

    #[test]
    fn a_tab_on_the_mcas_proxy_is_not_parked() {
        assert!(!should_park(&[tab(Some("teams.cloud.microsoft.mcas.ms"))]));
    }

    #[test]
    fn a_tab_on_the_plain_host_is_parked() {
        assert!(should_park(&[tab(Some("teams.cloud.microsoft"))]));
    }

    #[test]
    fn no_teams_tab_or_no_host_means_no_park() {
        assert!(!should_park(&[]));
        assert!(!should_park(&[tab(None)]));
        let other = browser::Tab {
            app: None,
            ..tab(Some("teams.cloud.microsoft"))
        };
        assert!(!should_park(&[other]));
    }

    #[test]
    fn a_wake_after_the_park_attempt_is_seen() {
        let clock = ParkClock::new();
        let attempt = clock.park_attempted();
        assert!(!clock.used_since(attempt));
        clock.touch();
        assert!(clock.used_since(attempt));
    }

    #[test]
    fn parking_stops_after_repeated_failures() {
        let clock = ParkClock::new();
        for _ in 1..MAX_PARK_FAILURES {
            assert!(clock.keep_parking_after(false));
        }
        assert!(!clock.keep_parking_after(false));
        assert!(clock.given_up());
    }

    #[test]
    fn a_park_that_sticks_clears_the_failures() {
        let clock = ParkClock::new();
        for _ in 1..MAX_PARK_FAILURES {
            clock.keep_parking_after(false);
        }
        assert!(clock.keep_parking_after(true));
        assert!(clock.keep_parking_after(false));
        assert!(!clock.given_up());
    }
}
