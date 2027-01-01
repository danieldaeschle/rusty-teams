//! When the hidden page of an app may move to its light park page, and when it must not.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::transport::PageLease;

const PARK_DELAY: Duration = Duration::from_secs(60);
/// Same idle window as Windows WebView2 (`webview::sleep::SLEEP_AFTER`).
const SLEEP_AFTER: Duration = Duration::from_secs(180);
pub const MAX_PARK_FAILURES: usize = 3;

/// When the session last opened or woke the tab, and who needs it to stay loaded.
pub struct ParkClock {
    holds: watch::Sender<usize>,
    failures: AtomicUsize,
    // goes up on every open, wake and park attempt, so a wake in between is seen
    uses: AtomicU64,
    last_use: Mutex<Instant>,
    /// Read by every script in a personal page, written by a navigation of it.
    page: Arc<tokio::sync::RwLock<()>>,
    /// Last open or wake. Park attempts do not reset this, so sleep can follow 180 s after the last call.
    last_open: Mutex<Instant>,
}

impl ParkClock {
    pub fn new() -> Arc<Self> {
        Arc::new(ParkClock {
            holds: watch::Sender::new(0),
            failures: AtomicUsize::new(0),
            uses: AtomicU64::new(0),
            last_use: Mutex::new(Instant::now()),
            page: Arc::default(),
            last_open: Mutex::new(Instant::now()),
        })
    }

    /// For a script in the page: waits while the page is being navigated.
    pub async fn lease(&self) -> PageLease {
        self.page.clone().read_owned().await
    }

    /// For a navigation: `None` while a script runs in the page.
    pub fn try_claim_page(&self) -> Option<tokio::sync::OwnedRwLockWriteGuard<()>> {
        self.page.clone().try_write_owned().ok()
    }

    pub fn held(&self) -> bool {
        *self.holds.borrow() > 0
    }

    /// The tab was just opened or woken: leave it running for the quiet period.
    pub fn touch(&self) {
        let _ = self.mark_use();
        if let Ok(mut last_open) = self.last_open.lock() {
            *last_open = Instant::now();
        }
    }

    /// Also call before a park, so the next try waits a full quiet period. Returns the new use
    /// count, taken in one step so a wake right after it is still seen.
    pub fn mark_use(&self) -> u64 {
        let uses = self.uses.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(mut last_use) = self.last_use.lock() {
            *last_use = Instant::now();
        }
        uses
    }

    /// A call holds the tab: a navigation would cut its page sockets.
    pub fn hold(&self, held: bool) {
        self.holds.send_modify(|holds| {
            *holds = match held {
                true => *holds + 1,
                false => holds.saturating_sub(1),
            }
        });
    }

    /// Ends once something holds the tab, at once when it is held already.
    pub async fn until_held(&self) {
        let _ = self.holds.subscribe().wait_for(|holds| *holds > 0).await;
    }

    /// Nothing claimed the tab since `attempt`: no wake, no open and no call holding it.
    pub fn may_navigate(&self, attempt: u64) -> bool {
        !self.used_since(attempt) && !self.held()
    }

    /// True when the session opened or woke the tab after `attempt`.
    pub fn used_since(&self, attempt: u64) -> bool {
        self.uses.load(Ordering::SeqCst) != attempt
    }

    /// Counts parks that did not land. False once parking should stop for this session.
    /// An inconclusive attempt is not passed here, so it neither adds to nor clears the count.
    pub fn keep_parking_after(&self, landed: bool) -> bool {
        if landed {
            self.failures.store(0, Ordering::SeqCst);
            return true;
        }
        self.failures.fetch_add(1, Ordering::SeqCst) + 1 < MAX_PARK_FAILURES
    }

    pub fn given_up(&self) -> bool {
        self.failures.load(Ordering::SeqCst) >= MAX_PARK_FAILURES
    }

    pub fn due(&self, now: Instant) -> bool {
        !self.held()
            && self
                .last_use
                .lock()
                .is_ok_and(|last_use| now.duration_since(*last_use) >= PARK_DELAY)
    }

    /// Idle long enough to stop the browser. Counts from the last open or wake, not from a park.
    pub fn sleep_due(&self, now: Instant) -> bool {
        !self.held()
            && self
                .last_open
                .lock()
                .is_ok_and(|last_open| now.duration_since(*last_open) >= SLEEP_AFTER)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clock_used(ago: Duration) -> Arc<ParkClock> {
        let clock = ParkClock::new();
        *clock.last_use.lock().unwrap() = Instant::now() - ago;
        *clock.last_open.lock().unwrap() = Instant::now() - ago;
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
        let _ = clock.mark_use();
        assert!(!clock.due(Instant::now()));
    }

    #[test]
    fn a_wake_or_a_call_after_the_attempt_blocks_the_navigation() {
        let clock = ParkClock::new();
        let attempt = clock.mark_use();
        assert!(clock.may_navigate(attempt));
        clock.hold(true);
        assert!(!clock.may_navigate(attempt));
        clock.hold(false);
        clock.touch();
        assert!(!clock.may_navigate(attempt));
    }

    #[test]
    fn a_wake_after_the_park_attempt_is_seen() {
        let clock = ParkClock::new();
        let attempt = clock.mark_use();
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

    #[test]
    fn a_browser_sleeps_only_after_the_sleep_window() {
        assert!(!clock_used(SLEEP_AFTER - Duration::from_secs(1)).sleep_due(Instant::now()));
        assert!(clock_used(SLEEP_AFTER).sleep_due(Instant::now()));
    }

    #[test]
    fn a_park_does_not_restart_the_sleep_clock() {
        let clock = clock_used(SLEEP_AFTER);
        let _ = clock.mark_use();
        assert!(clock.sleep_due(Instant::now()));
        clock.touch();
        assert!(!clock.sleep_due(Instant::now()));
    }
}
