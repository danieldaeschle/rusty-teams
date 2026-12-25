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
    /// The pause after the first restart of a hung renderer; it doubles with every further one.
    pub hung_backoff: Duration,
    pub max_hung_backoff: Duration,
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
            hung_backoff: Duration::from_secs(120),
            max_hung_backoff: Duration::from_secs(1800),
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
    (current * 2).min(max)
}

/// Spaces out the restarts of a hung renderer. On a busy computer the restart is part of the load
/// that makes the next probe time out, so without a pause it would restart forever.
#[derive(Default)]
struct HungRestarts {
    pause: Option<Duration>,
    not_before: Option<tokio::time::Instant>,
}

impl HungRestarts {
    fn allowed(&self) -> bool {
        self.not_before
            .is_none_or(|not_before| tokio::time::Instant::now() >= not_before)
    }

    fn restarted(&mut self, config: &WatchdogConfig) {
        let pause = self.pause.map_or(config.hung_backoff, |pause| {
            next_backoff(pause, config.max_hung_backoff)
        });
        self.pause = Some(pause);
        self.not_before = Some(tokio::time::Instant::now() + pause);
    }

    /// Only a renderer that answered ends the row of restarts, not a browser that merely runs.
    fn answered(&mut self) {
        *self = HungRestarts::default();
    }
}

async fn run(browser: Browser, config: WatchdogConfig, sender: mpsc::Sender<BrowserEvent>) {
    let mut backoff = config.initial_backoff;
    let mut alive = false;
    let mut died = false;
    let mut login_announced = false;
    let mut login_since: Option<tokio::time::Instant> = None;
    let mut probe_failures = 0;
    let mut hung_restarts = HungRestarts::default();
    let mut last_probe = tokio::time::Instant::now();
    loop {
        if browser.is_busy() {
            tokio::time::sleep(config.poll_interval.min(Duration::from_millis(250))).await;
            continue;
        }
        if browser.is_running().await {
            backoff = config.initial_backoff;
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
            if last_probe.elapsed() >= config.probe_interval {
                match browser.probe_renderer().await {
                    RendererState::Hung => probe_failures += 1,
                    RendererState::Ok => {
                        probe_failures = 0;
                        hung_restarts.answered();
                    }
                    RendererState::NoTab => probe_failures = 0,
                }
                last_probe = tokio::time::Instant::now();
                if probe_failures >= config.probe_failures && hung_restarts.allowed() {
                    probe_failures = 0;
                    hung_restarts.restarted(&config);
                    if sender.send(BrowserEvent::Hung).await.is_err() {
                        return;
                    }
                    if browser.restart_hung().await.is_ok() {
                        alive = false;
                        died = true;
                        login_announced = false;
                    }
                    continue;
                }
            }
            tokio::time::sleep(config.poll_interval).await;
            continue;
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
            tokio::time::sleep(config.poll_interval).await;
            continue;
        }
        if browser.ensure_running().await.is_err() {
            tokio::time::sleep(backoff).await;
            backoff = next_backoff(backoff, config.max_backoff);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn restarts_of_a_hung_renderer_get_rarer_until_it_answers() {
        let config = WatchdogConfig::default();
        let mut restarts = HungRestarts::default();
        let started = tokio::time::Instant::now();
        let mut at_minute = Vec::new();
        while started.elapsed() < Duration::from_secs(3 * 3600) {
            if restarts.allowed() {
                at_minute.push(started.elapsed().as_secs() / 60);
                restarts.restarted(&config);
            }
            tokio::time::advance(Duration::from_secs(30)).await;
        }
        assert_eq!(at_minute, [0, 2, 6, 14, 30, 60, 90, 120, 150]);

        restarts.answered();
        assert!(restarts.allowed());
        restarts.restarted(&config);
        tokio::time::advance(config.hung_backoff).await;
        assert!(restarts.allowed());
    }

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
}
