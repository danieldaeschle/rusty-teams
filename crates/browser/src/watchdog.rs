use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::browser::{Browser, RendererState};
use crate::targets::LoginState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserEvent {
    Started,
    Died,
    Restarted,
    LoginRequired,
    Hung,
}

#[derive(Debug, Clone)]
pub struct WatchdogConfig {
    pub poll_interval: Duration,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    pub died_wait: Duration,
    pub probe_interval: Duration,
    pub probe_failures: u32,
    pub login_grace: Duration,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        WatchdogConfig {
            poll_interval: Duration::from_millis(500),
            initial_backoff: Duration::from_millis(500),
            max_backoff: Duration::from_secs(10),
            died_wait: Duration::from_millis(1000),
            probe_interval: Duration::from_secs(30),
            probe_failures: 2,
            login_grace: Duration::from_secs(4),
        }
    }
}

pub struct Watchdog {
    pub events: mpsc::Receiver<BrowserEvent>,
    task: JoinHandle<()>,
}

impl Watchdog {
    pub fn spawn(browser: Browser, config: WatchdogConfig) -> Watchdog {
        let (sender, events) = mpsc::channel(32);
        browser.set_wanted(true);
        let task = tokio::spawn(run(browser, config, sender));
        Watchdog { events, task }
    }

    pub fn stop(self) {
        self.task.abort();
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) fn next_backoff(current: Duration, max: Duration) -> Duration {
    current.saturating_mul(2).min(max)
}

const HUNG_BACKOFF_INITIAL_MULTIPLIER: u32 = 4;
const HUNG_BACKOFF_MAX_MULTIPLIER: u32 = 20;

enum HungCooldown {
    Ready,
    Until(tokio::time::Instant),
    /// Reached only if `now + next` overflows `Instant`; keeps backoff active instead of panicking.
    Capped,
}

/// Exponential cooldown between consecutive `restart_hung` attempts.
///
/// The first restart runs as soon as `probe_failures` consecutive probes hang. Subsequent
/// restarts wait `4 * probe_interval`, doubling up to `20 * probe_interval` (2 min -> 4 min ->
/// 8 min -> 10 min with the default 30 s interval), until a probe returns [`RendererState::Ok`]
/// or the browser is no longer wanted.
struct HungBackoff {
    initial: Duration,
    max: Duration,
    delay: Duration,
    cooldown: HungCooldown,
}

impl HungBackoff {
    fn new(probe_interval: Duration) -> Self {
        HungBackoff {
            initial: probe_interval.saturating_mul(HUNG_BACKOFF_INITIAL_MULTIPLIER),
            max: probe_interval.saturating_mul(HUNG_BACKOFF_MAX_MULTIPLIER),
            delay: Duration::ZERO,
            cooldown: HungCooldown::Ready,
        }
    }

    fn ready(&self, now: tokio::time::Instant) -> bool {
        match self.cooldown {
            HungCooldown::Ready => true,
            HungCooldown::Until(at) => now >= at,
            HungCooldown::Capped => false,
        }
    }

    /// The first moment from `probed` on that allows a restart.
    fn next_restart(&self, probed: Option<tokio::time::Instant>) -> Option<tokio::time::Instant> {
        match self.cooldown {
            HungCooldown::Ready => probed,
            HungCooldown::Until(at) => probed.map(|probed| probed.max(at)),
            HungCooldown::Capped => None,
        }
    }

    fn record_restart(&mut self, now: tokio::time::Instant) {
        let next = if self.delay.is_zero() {
            self.initial
        } else {
            next_backoff(self.delay, self.max)
        };
        self.delay = next;
        self.cooldown = now
            .checked_add(next)
            .map_or(HungCooldown::Capped, HungCooldown::Until);
    }

    fn reset(&mut self) {
        self.delay = Duration::ZERO;
        self.cooldown = HungCooldown::Ready;
    }
}

async fn run(browser: Browser, config: WatchdogConfig, sender: mpsc::Sender<BrowserEvent>) {
    let mut backoff = config.initial_backoff;
    let mut hung_backoff = HungBackoff::new(config.probe_interval);
    let mut alive = false;
    let mut died = false;
    let mut login_announced = false;
    let mut login_since: Option<tokio::time::Instant> = None;
    let mut probe_failures = 0u32;
    let mut restart_failed = false;
    let mut last_probe = tokio::time::Instant::now();
    loop {
        if browser.is_busy() {
            tokio::time::sleep(config.poll_interval.min(Duration::from_millis(250))).await;
            continue;
        }
        if browser.is_running().await {
            backoff = config.initial_backoff;
            restart_failed = false;
            if !alive {
                alive = true;
                let event = if std::mem::take(&mut died) {
                    BrowserEvent::Restarted
                } else {
                    BrowserEvent::Started
                };
                if sender.send(event).await.is_err() {
                    return;
                }
            }
            let required = browser
                .status()
                .await
                .is_ok_and(|status| status.login_state == LoginState::Required);
            if required {
                let first_seen = *login_since.get_or_insert_with(tokio::time::Instant::now);
                if first_seen.elapsed() >= config.login_grace && !login_announced {
                    login_announced = true;
                    if sender.send(BrowserEvent::LoginRequired).await.is_err() {
                        return;
                    }
                }
            } else {
                login_since = None;
                login_announced = false;
            }
            let restart_asked = browser.take_restart_request();
            if restart_asked || last_probe.elapsed() >= config.probe_interval {
                match browser.probe_renderer().await {
                    RendererState::Hung => {
                        probe_failures = probe_failures.saturating_add(1);
                    }
                    RendererState::Ok => {
                        probe_failures = 0;
                        hung_backoff.reset();
                    }
                    RendererState::NoTab => {
                        // Keep `hung_backoff` so login pages or transient port-mode tab errors
                        // cannot reset the cooldown without a healthy probe.
                        probe_failures = 0;
                    }
                }
                let now = tokio::time::Instant::now();
                last_probe = now;
                let page_held = browser.page_held();
                let restart_due =
                    probe_failures >= config.probe_failures && hung_backoff.ready(now);
                if !page_held && (restart_due || (restart_asked && probe_failures > 0)) {
                    probe_failures = 0;
                    browser.set_restart_due(Some(now));
                    if sender.send(BrowserEvent::Hung).await.is_err() {
                        return;
                    }
                    let restarted = browser.restart_hung().await;
                    // A click on Retry during the restart does not ask for another one.
                    browser.take_restart_request();
                    // Record cooldown even on error so repeated StopTimeout/Launch failures back off,
                    // and anchor `last_probe` after restart so the new browser gets a full interval.
                    let finished = tokio::time::Instant::now();
                    hung_backoff.record_restart(finished);
                    last_probe = finished;
                    match restarted {
                        Ok(()) => {
                            alive = false;
                            died = true;
                            login_announced = false;
                            browser.set_restart_due(None);
                        }
                        Err(error) => {
                            log::warn!("failed to restart hung browser: {error}");
                            restart_failed = true;
                            browser.set_restart_due(hung_backoff.next_restart(Some(finished)));
                        }
                    }
                    continue;
                }
                let probes_left = config.probe_failures.saturating_sub(probe_failures);
                let probed = now.checked_add(config.probe_interval.saturating_mul(probes_left));
                browser.set_restart_due(if probe_failures > 0 && !page_held {
                    hung_backoff.next_restart(probed)
                } else {
                    None
                });
            }
            tokio::time::sleep(config.poll_interval).await;
            continue;
        }
        if !restart_failed {
            browser.set_restart_due(None);
        }
        if alive {
            alive = false;
            login_announced = false;
            login_since = None;
            if browser.is_wanted() {
                died = true;
                if sender.send(BrowserEvent::Died).await.is_err() {
                    return;
                }
                tokio::time::sleep(config.died_wait).await;
                continue;
            }
        }
        if !browser.is_wanted() {
            // An explicit stop or idle sleep ends the previous session's hung cooldown.
            probe_failures = 0;
            restart_failed = false;
            hung_backoff.reset();
            tokio::time::sleep(config.poll_interval).await;
            continue;
        }
        // On a busy computer the browser may still be starting: another start would end it.
        if restart_failed {
            let now = tokio::time::Instant::now();
            if !hung_backoff.ready(now) && !browser.take_restart_request() {
                browser.set_restart_due(hung_backoff.next_restart(Some(now)));
                tokio::time::sleep(config.poll_interval).await;
                continue;
            }
            browser.set_restart_due(Some(now));
        }
        let started = browser.ensure_running().await;
        // A click on Retry during the start does not ask for another one.
        browser.take_restart_request();
        if restart_failed {
            hung_backoff.record_restart(tokio::time::Instant::now());
            if started.is_ok() {
                browser.set_restart_due(None);
            }
        } else if started.is_err() {
            tokio::time::sleep(backoff).await;
            backoff = next_backoff(backoff, config.max_backoff);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_up_to_the_cap() {
        let max = Duration::from_secs(60);
        let mut value = Duration::from_secs(2);
        let mut seen = Vec::new();
        for _ in 0..7 {
            seen.push(value.as_secs());
            value = next_backoff(value, max);
        }
        assert_eq!(seen, [2, 4, 8, 16, 32, 60, 60]);
    }

    #[test]
    fn hung_backoff_waits_after_first_restart_and_doubles_up_to_cap() {
        let mut backoff = HungBackoff::new(Duration::from_secs(30));
        let start = tokio::time::Instant::now();
        assert!(backoff.ready(start));

        let mut seen = Vec::new();
        for _ in 0..5 {
            backoff.record_restart(start);
            seen.push(backoff.delay.as_secs());
            assert!(!backoff.ready(start + backoff.delay - Duration::from_secs(1)));
            assert!(backoff.ready(start + backoff.delay));
        }
        assert_eq!(seen, [120, 240, 480, 600, 600]);
    }

    #[test]
    fn hung_backoff_resets_after_healthy_probe() {
        let mut backoff = HungBackoff::new(Duration::from_secs(30));
        let start = tokio::time::Instant::now();
        backoff.record_restart(start);
        backoff.record_restart(start);
        assert_eq!(backoff.delay, Duration::from_secs(240));
        assert!(!backoff.ready(start + Duration::from_secs(10)));

        backoff.reset();
        assert!(backoff.ready(start));
        backoff.record_restart(start);
        assert_eq!(backoff.delay, Duration::from_secs(120));
    }

    #[test]
    fn hung_backoff_zero_probe_interval_stays_ready() {
        let mut backoff = HungBackoff::new(Duration::ZERO);
        let start = tokio::time::Instant::now();
        backoff.record_restart(start);
        assert_eq!(backoff.delay, Duration::ZERO);
        assert!(backoff.ready(start));
    }

    #[test]
    fn hung_backoff_handles_huge_probe_interval_without_panic() {
        let mut backoff = HungBackoff::new(Duration::MAX);
        let start = tokio::time::Instant::now();
        backoff.record_restart(start);
        assert!(!backoff.ready(start));
        backoff.reset();
        assert!(backoff.ready(start));
    }

    #[test]
    fn next_backoff_saturates_at_duration_max() {
        assert_eq!(next_backoff(Duration::MAX, Duration::MAX), Duration::MAX);
    }
}
