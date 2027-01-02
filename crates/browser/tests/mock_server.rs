// The Windows app does not use this crate, and these tests take 97 s there, 5 s on Linux.
#![cfg(not(windows))]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use browser::{
    App, Browser, BrowserError, BrowserEvent, Engine, LoginState, Mode, RendererState, Timeouts,
    Watchdog, WatchdogConfig,
};
use common::{harness, harness_with_profile_release};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc::Receiver;
use tokio_tungstenite::tungstenite::Message;

const TEAMS: &str = "https://teams.cloud.microsoft/";
const FOREIGN: &str = "https://example.com/";
const PARKED_TEAMS: &str = "https://teams.cloud.microsoft/robots.txt";
const FOREIGN_ICON: &str = "https://example.com/favicon.ico";
const LOGIN: &str = "https://login.microsoftonline.com/common/oauth2/authorize?client_id=x";

async fn next_event(events: &mut Receiver<BrowserEvent>) -> BrowserEvent {
    tokio::time::timeout(Duration::from_secs(30), events.recv())
        .await
        .expect("no event within 30s")
        .expect("channel closed")
}

fn fast_watchdog() -> WatchdogConfig {
    WatchdogConfig {
        poll_interval: Duration::from_millis(50),
        initial_backoff: Duration::from_millis(50),
        max_backoff: Duration::from_millis(200),
        died_wait: Duration::from_millis(30),
        probe_interval: Duration::from_millis(50),
        probe_failures: 2,
        login_grace: Duration::ZERO,
    }
}

#[tokio::test]
async fn status_of_a_down_browser() {
    let harness = harness().await;
    let status = harness.browser.status().await.unwrap();
    assert!(!status.running);
    assert!(status.tabs.is_empty());
    assert_eq!(status.login_state, LoginState::Unknown);
}

#[tokio::test]
async fn status_of_a_running_browser_reads_mode_file_and_tabs() {
    let harness = harness().await;
    harness.mock.start(&[TEAMS, FOREIGN]).await;
    std::fs::write(&harness.mode_file, "headless").unwrap();
    let status = harness.browser.status().await.unwrap();
    assert!(status.running);
    assert_eq!(status.mode, Mode::Headless);
    assert_eq!(status.tabs.len(), 2);
    assert_eq!(status.tabs[0].app, Some(App::Teams));
    assert_eq!(status.login_state, LoginState::NotRequired);
}

#[tokio::test]
async fn status_reports_login_required() {
    let harness = harness().await;
    harness.mock.start(&[TEAMS, LOGIN]).await;
    let status = harness.browser.status().await.unwrap();
    assert_eq!(status.login_state, LoginState::Required);
    assert_eq!(status.mode, Mode::Visible);
}

#[tokio::test]
async fn ensure_running_starts_headless_with_the_teams_tab_only() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    let launches = harness.launcher.requests.lock().unwrap().clone();
    assert_eq!(launches.len(), 1);
    assert!(launches[0].headless);
    assert_eq!(launches[0].start_urls, [TEAMS]);
    assert_eq!(harness.mock.urls(), [TEAMS]);
    assert_eq!(
        std::fs::read_to_string(&harness.mode_file).unwrap(),
        "headless"
    );
    assert!(
        !harness
            .mock
            .requests()
            .contains(&"PUT /json/new".to_owned())
    );
}

#[tokio::test]
async fn ensure_running_on_a_running_browser_opens_only_missing_tabs() {
    let harness = harness().await;
    harness.mock.start(&[FOREIGN]).await;
    harness.browser.ensure_running().await.unwrap();
    assert!(harness.launcher.requests.lock().unwrap().is_empty());
    assert_eq!(harness.mock.urls(), [FOREIGN, TEAMS]);
    harness.browser.ensure_tabs().await.unwrap();
    assert_eq!(harness.mock.urls().len(), 2);
}

#[tokio::test]
async fn an_identity_provider_page_reached_from_teams_is_a_sign_in_and_gets_no_extra_tab() {
    let harness = harness().await;
    harness.mock.start(&[FOREIGN]).await;
    harness.mock.set_history("P0", &[TEAMS]);
    harness.browser.ensure_running().await.unwrap();
    assert_eq!(harness.mock.urls(), [FOREIGN]);
    let status = harness.browser.status().await.unwrap();
    assert_eq!(status.login_state, LoginState::Required);
    assert_eq!(status.sign_in_host.as_deref(), Some("example.com"));
}

#[tokio::test]
async fn a_stray_page_without_teams_is_no_sign_in() {
    let harness = harness().await;
    harness.mock.start(&[FOREIGN]).await;
    let status = harness.browser.status().await.unwrap();
    assert_eq!(status.login_state, LoginState::NotRequired);
    assert_eq!(status.sign_in_host, None);
}

#[tokio::test]
async fn a_link_that_went_through_microsoft_sign_in_is_no_sign_in() {
    let harness = harness().await;
    harness.mock.start(&[FOREIGN]).await;
    harness.mock.set_history("P0", &[FOREIGN_ICON, LOGIN]);
    harness.browser.ensure_running().await.unwrap();
    assert_eq!(harness.mock.urls(), [FOREIGN, TEAMS]);
}

#[tokio::test]
async fn a_browser_that_shows_its_own_page_gets_the_start_urls_as_tabs() {
    let harness = harness().await;
    *harness.launcher.foreign.lock().unwrap() = Some(vec!["chrome://brave-origin-startup/"]);
    harness.browser.ensure_running().await.unwrap();
    assert_eq!(
        harness.mock.urls(),
        ["chrome://brave-origin-startup/", TEAMS]
    );
}

#[tokio::test]
async fn a_start_tab_still_on_about_blank_gets_no_extra_tab() {
    let harness = harness().await;
    *harness.launcher.foreign.lock().unwrap() = Some(vec!["about:blank"]);
    harness.browser.ensure_running().await.unwrap();
    assert!(
        !harness
            .mock
            .requests()
            .contains(&"PUT /json/new".to_owned())
    );
}

#[tokio::test]
async fn ensure_tabs_does_not_open_tabs_while_a_login_page_is_open() {
    let harness = harness().await;
    harness.mock.start(&[LOGIN]).await;
    harness.browser.ensure_tabs().await.unwrap();
    assert_eq!(harness.mock.urls(), [LOGIN]);
}

#[tokio::test]
async fn launch_failure_is_reported() {
    let harness = harness().await;
    *harness.launcher.fail.lock().unwrap() = true;
    assert!(harness.browser.ensure_running().await.is_err());
}

#[tokio::test]
async fn login_window_restarts_visible_and_headless_goes_back() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    harness.browser.login_window().await.unwrap();
    assert_eq!(harness.mock.urls(), [TEAMS]);
    let status = harness.browser.status().await.unwrap();
    assert_eq!(status.mode, Mode::Visible);
    assert!(
        !harness
            .launcher
            .requests
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .headless
    );

    // Calling login_window() again while already visible must not restart Chrome.
    harness.browser.login_window().await.unwrap();
    assert_eq!(harness.launcher.requests.lock().unwrap().len(), 2);

    harness.browser.headless().await.unwrap();
    assert_eq!(harness.browser.status().await.unwrap().mode, Mode::Headless);
    assert_eq!(harness.launcher.requests.lock().unwrap().len(), 3);

    harness.browser.headless().await.unwrap();
    assert_eq!(harness.launcher.requests.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn sign_in_brings_the_open_window_forward_without_a_restart() {
    let harness = harness().await;
    assert_eq!(harness.browser.show_login_window().await, None);

    harness.browser.login_window().await.unwrap();
    let launches = harness.launcher.requests.lock().unwrap().len();
    let pid = harness.mock.starts.load(Ordering::SeqCst);
    assert_eq!(harness.browser.show_login_window().await, Some(pid));
    assert_eq!(harness.launcher.requests.lock().unwrap().len(), launches);
    let brought_forward = |harness: &common::Harness| {
        let requests = std::mem::take(&mut harness.mock.state.lock().unwrap().requests);
        requests
            .iter()
            .any(|request| request == "CDP Page.bringToFront")
    };
    assert!(brought_forward(&harness));

    // The Microsoft sign-in page replaced the Teams tab.
    harness.mock.set_urls(&[LOGIN]);
    assert_eq!(harness.browser.show_login_window().await, Some(pid));
    assert!(brought_forward(&harness));

    // The organization's own sign-in page, reached from Teams.
    harness.mock.set_urls(&[FOREIGN]);
    harness.mock.set_history("P0", &[TEAMS]);
    assert_eq!(harness.browser.show_login_window().await, Some(pid));
    assert!(brought_forward(&harness));

    harness.browser.headless().await.unwrap();
    assert_eq!(harness.browser.show_login_window().await, None);
}

#[tokio::test]
async fn login_window_without_teams_tab_opens_only_teams() {
    let harness = harness().await;
    harness.browser.login_window().await.unwrap();
    assert_eq!(harness.mock.urls(), [TEAMS]);

    // Also when restarting from a headless browser stuck on the login page.
    harness.mock.set_urls(&[LOGIN]);
    std::fs::write(&harness.mode_file, "headless").unwrap();
    harness.browser.login_window().await.unwrap();
    assert_eq!(harness.mock.urls(), [TEAMS]);
}

#[tokio::test]
async fn watchdog_ignores_brief_login_redirect_within_grace() {
    let harness = harness().await;
    harness.mock.start(&[TEAMS, FOREIGN]).await;
    let config = WatchdogConfig {
        login_grace: Duration::from_millis(250),
        ..fast_watchdog()
    };
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), config);
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Started
    );

    // Brief silent SSO redirect clears before login_grace elapses.
    harness.mock.set_urls(&[TEAMS, LOGIN]);
    tokio::time::sleep(Duration::from_millis(120)).await;
    harness.mock.set_urls(&[TEAMS, FOREIGN]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(watchdog.events.try_recv().is_err());

    // Sustained login page past login_grace fires LoginRequired.
    harness.mock.set_urls(&[LOGIN]);
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::LoginRequired
    );
}

#[tokio::test]
async fn stop_closes_the_browser_over_cdp() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    harness.browser.stop().await.unwrap();
    assert!(!harness.browser.is_running().await);
    harness.browser.stop().await.unwrap();
}

#[tokio::test]
async fn headless_parked_starts_on_the_park_page() {
    let harness = harness().await;
    harness.browser.headless_parked().await.unwrap();
    let launches = harness.launcher.requests.lock().unwrap().clone();
    assert_eq!(launches[0].start_urls, [PARKED_TEAMS]);
}

#[tokio::test]
async fn watchdog_leaves_a_sleeping_browser_down_until_it_is_woken() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), fast_watchdog());
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Started
    );
    harness.browser.fall_asleep().await.unwrap();
    assert!(harness.browser.is_asleep());
    assert!(!harness.browser.is_running().await);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!harness.browser.is_running().await);
    harness.browser.wake_from_sleep(true).await.unwrap();
    assert!(!harness.browser.is_asleep());
    assert!(harness.browser.is_running().await);
    let launches = harness.launcher.requests.lock().unwrap().clone();
    assert_eq!(launches.last().unwrap().start_urls, [PARKED_TEAMS]);
    harness.browser.fall_asleep().await.unwrap();
    harness.browser.wake_from_sleep(false).await.unwrap();
    let launches = harness.launcher.requests.lock().unwrap().clone();
    assert_eq!(launches.last().unwrap().start_urls, [TEAMS]);
}

#[tokio::test]
async fn ensure_running_brings_a_sleeping_browser_back_on_the_park_page() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    harness.browser.fall_asleep().await.unwrap();
    harness.browser.ensure_running().await.unwrap();
    assert!(!harness.browser.is_asleep());
    let launches = harness.launcher.requests.lock().unwrap().clone();
    assert_eq!(launches.last().unwrap().start_urls, [PARKED_TEAMS]);
}

#[tokio::test]
async fn idle_sleep_leaves_a_visible_sign_in_window_running() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    harness.browser.login_window().await.unwrap();
    harness.browser.fall_asleep_if_idle(|| true).await.unwrap();
    assert!(!harness.browser.is_asleep());
    assert!(harness.browser.is_running().await);
    assert!(harness.browser.is_visible_managed());
}

#[tokio::test]
async fn idle_sleep_waits_until_the_chromium_tab_is_parked() {
    let unparked = harness().await;
    unparked.browser.ensure_running().await.unwrap();
    unparked.browser.fall_asleep_if_idle(|| true).await.unwrap();
    assert!(!unparked.browser.is_asleep());
    assert!(unparked.browser.is_running().await);

    let parked = harness().await;
    parked.mock.start(&[PARKED_TEAMS]).await;
    parked.browser.ensure_running().await.unwrap();
    parked.browser.fall_asleep_if_idle(|| true).await.unwrap();
    assert!(parked.browser.is_asleep());
    assert!(!parked.browser.is_running().await);
}

#[tokio::test]
async fn parked_msal_cache_check_reads_the_park_page() {
    let harness = harness().await;
    harness.mock.start(&[PARKED_TEAMS]).await;
    assert!(!harness.browser.teams_has_msal_cache().await);
    assert!(
        !harness
            .mock
            .requests()
            .iter()
            .any(|request| request.contains("Runtime.evaluate"))
    );
    let _ = harness.browser.teams_has_msal_cache_on_parked_tab().await;
    assert!(
        harness
            .mock
            .requests()
            .iter()
            .any(|request| request.contains("Runtime.evaluate"))
    );
}

#[tokio::test]
async fn stop_waits_for_the_browser_process_and_no_longer() {
    let limit = Duration::from_secs(10);
    let harness = harness_with_profile_release(limit).await;
    harness.browser.ensure_running().await.unwrap();

    let held = Duration::from_millis(300);
    let started = std::time::Instant::now();
    let launcher = harness.launcher.clone();
    tokio::spawn(async move {
        tokio::time::sleep(held).await;
        launcher.exited.store(true, Ordering::SeqCst);
    });
    harness.browser.stop().await.unwrap();
    assert!(harness.launcher.exited.load(Ordering::SeqCst));
    assert!(started.elapsed() >= held);
    assert!(started.elapsed() < limit);
}

#[tokio::test]
async fn stop_waits_the_whole_time_when_the_process_is_unknown() {
    let limit = Duration::from_millis(400);
    let harness = harness_with_profile_release(limit).await;
    harness.browser.ensure_running().await.unwrap();
    *harness.launcher.own_profile.lock().unwrap() = None;
    harness.launcher.exited.store(true, Ordering::SeqCst);
    let started = std::time::Instant::now();
    harness.browser.stop().await.unwrap();
    assert!(started.elapsed() >= limit);
}

#[tokio::test]
async fn watchdog_reports_start_death_and_restart() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), fast_watchdog());
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Started
    );

    harness.mock.kill().await;
    assert_eq!(next_event(&mut watchdog.events).await, BrowserEvent::Died);
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Restarted
    );
    assert!(harness.browser.is_running().await);
    assert!(
        harness
            .launcher
            .requests
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .headless
    );
}

#[tokio::test]
async fn watchdog_retries_with_backoff_until_launch_works() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), fast_watchdog());
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Started
    );

    *harness.launcher.fail.lock().unwrap() = true;
    harness.mock.kill().await;
    assert_eq!(next_event(&mut watchdog.events).await, BrowserEvent::Died);
    // Retries must repeat, but how many fit in a stretch of wall clock depends on
    // the runner (dead-port probes can eat their full timeout on a slow CI box),
    // so wait for the count instead of racing a fixed sleep.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let requests = harness.launcher.requests.lock().unwrap().len();
        if requests >= 3 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "only {requests} launch requests within 60s (is_running: {})",
            harness.browser.is_running().await,
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    *harness.launcher.fail.lock().unwrap() = false;
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Restarted
    );
}

#[tokio::test]
async fn watchdog_announces_login_once_per_occurrence() {
    let harness = harness().await;
    harness.mock.start(&[TEAMS, FOREIGN]).await;
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), fast_watchdog());
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Started
    );

    harness.mock.set_urls(&[LOGIN, FOREIGN]);
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::LoginRequired
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(watchdog.events.try_recv().is_err());

    harness.mock.set_urls(&[TEAMS, FOREIGN]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    harness.mock.set_urls(&[LOGIN]);
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::LoginRequired
    );
}

#[tokio::test]
async fn watchdog_does_not_restart_after_an_explicit_stop() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), fast_watchdog());
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Started
    );

    harness.browser.stop().await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(watchdog.events.try_recv().is_err());
    assert_eq!(harness.launcher.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn watchdog_ignores_the_gap_during_a_login_window_restart() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), fast_watchdog());
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Started
    );

    harness.browser.login_window().await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    while let Ok(event) = watchdog.events.try_recv() {
        assert_ne!(event, BrowserEvent::Died);
    }
    assert!(
        !harness
            .launcher
            .requests
            .lock()
            .unwrap()
            .iter()
            .skip(1)
            .any(|request| request.headless)
    );
}

#[tokio::test]
async fn parked_tabs_are_the_app_tab_not_missing_and_not_login() {
    let harness = harness().await;
    harness.mock.start(&[PARKED_TEAMS]).await;
    let status = harness.browser.status().await.unwrap();
    assert!(
        status
            .tabs
            .iter()
            .all(|tab| tab.parked && tab.app.is_some())
    );
    assert_eq!(status.login_state, LoginState::NotRequired);
    harness.browser.ensure_running().await.unwrap();
    assert_eq!(harness.mock.urls(), [PARKED_TEAMS]);
}

#[tokio::test]
async fn wake_navigates_the_parked_app_tab_to_its_start_url() {
    let harness = harness().await;
    harness.mock.start(&[PARKED_TEAMS, FOREIGN_ICON]).await;
    harness.browser.wake(App::Teams).await.unwrap();
    assert_eq!(harness.mock.urls(), [TEAMS, FOREIGN_ICON]);
    assert!(
        harness
            .mock
            .requests()
            .contains(&"CDP Page.navigate".to_owned())
    );
    let status = harness.browser.status().await.unwrap();
    assert!(
        status
            .tabs
            .iter()
            .all(|tab| tab.app.is_none() || !tab.parked)
    );
}

#[tokio::test]
async fn wake_opens_the_tab_when_the_app_has_none() {
    let harness = harness().await;
    harness.mock.start(&[FOREIGN]).await;
    harness.browser.wake(App::Teams).await.unwrap();
    assert_eq!(harness.mock.urls(), [FOREIGN, TEAMS]);
}

#[tokio::test]
async fn jittered_recheck_adopts_a_chrome_another_launcher_started() {
    let harness = harness().await;
    let mock = harness.mock.clone();
    let browser = harness.browser.clone();
    let ensure = tokio::spawn(async move { browser.ensure_running().await });
    tokio::time::sleep(Duration::from_millis(2)).await;
    mock.start(&[TEAMS]).await;
    ensure.await.unwrap().unwrap();
    assert!(harness.launcher.requests.lock().unwrap().is_empty());
    assert_eq!(harness.mock.urls(), [TEAMS]);
}

#[tokio::test]
async fn a_foreign_chrome_taking_the_port_during_launch_is_adopted_and_deduped() {
    let harness = harness().await;
    harness.mock.set_attached(&["P0"]);
    *harness.launcher.foreign.lock().unwrap() = Some(vec![TEAMS, TEAMS, FOREIGN]);
    harness.browser.ensure_running().await.unwrap();
    assert_eq!(harness.mock.tab_ids(), ["P0", "P2"]);
    assert_eq!(harness.mock.urls(), [TEAMS, FOREIGN]);
}

#[tokio::test]
async fn dedupe_closes_unattached_duplicates_after_a_launch() {
    let harness = harness().await;
    *harness.launcher.foreign.lock().unwrap() = Some(vec![TEAMS, TEAMS, PARKED_TEAMS]);
    harness.mock.set_attached(&["P1"]);
    harness.browser.ensure_running().await.unwrap();
    assert_eq!(harness.mock.tab_ids(), ["P1"]);
}

#[tokio::test]
async fn dedupe_never_closes_login_or_foreign_tabs() {
    let harness = harness().await;
    *harness.launcher.foreign.lock().unwrap() = Some(vec![TEAMS, LOGIN, "about:blank"]);
    harness.browser.ensure_running().await.unwrap();
    assert_eq!(harness.mock.urls(), [TEAMS, LOGIN, "about:blank"]);
}

#[tokio::test]
async fn watchdog_waits_after_died_and_adopts_a_chrome_that_came_up_meanwhile() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    let config = WatchdogConfig {
        died_wait: Duration::from_millis(400),
        ..fast_watchdog()
    };
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), config);
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Started
    );

    harness.mock.kill().await;
    assert_eq!(next_event(&mut watchdog.events).await, BrowserEvent::Died);
    harness.mock.start(&[TEAMS, FOREIGN]).await;
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Restarted
    );
    assert_eq!(harness.launcher.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn probe_reports_ok_hung_and_no_tab() {
    let harness = harness().await;
    harness.mock.start(&[FOREIGN]).await;
    assert_eq!(harness.browser.probe_renderer().await, RendererState::NoTab);
    harness.mock.set_urls(&[TEAMS, FOREIGN]);
    assert_eq!(harness.browser.probe_renderer().await, RendererState::Ok);
    harness.mock.stop_answering(false);
    assert_eq!(harness.browser.probe_renderer().await, RendererState::Hung);
    harness.mock.answer_again();
    assert_eq!(harness.browser.probe_renderer().await, RendererState::Ok);
}

/// What the probe says about a Firefox that answers `session.new` with `error`.
async fn probe_of_a_firefox_refusing_with(error: &'static str) -> RendererState {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                // The check that something listens connects without a handshake.
                let Ok(mut stream) = tokio_tungstenite::accept_async(socket).await else {
                    return;
                };
                while let Some(Ok(Message::Text(text))) = stream.next().await {
                    let call: Value = serde_json::from_str(&text).unwrap();
                    let answer =
                        json!({"id": call["id"], "type": "error", "error": error, "message": ""});
                    stream
                        .send(Message::text(answer.to_string()))
                        .await
                        .unwrap();
                }
            });
        }
    });
    let harness = harness().await;
    let mut config = harness.browser.config().clone().with_debug_port(port);
    config.engine = Engine::Firefox;
    Browser::with_launcher(config, harness.launcher.clone(), Timeouts::default())
        .probe_renderer()
        .await
}

#[tokio::test]
async fn a_firefox_whose_session_is_taken_counts_as_hung() {
    assert_eq!(
        probe_of_a_firefox_refusing_with("session not created").await,
        RendererState::Hung
    );
    assert_eq!(
        probe_of_a_firefox_refusing_with("unknown error").await,
        RendererState::NoTab
    );
}

#[tokio::test]
async fn watchdog_leaves_a_responsive_renderer_alone() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), fast_watchdog());
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Started
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(watchdog.events.try_recv().is_err());
    assert_eq!(harness.launcher.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn watchdog_restarts_a_hung_renderer_with_a_graceful_close() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), fast_watchdog());
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Started
    );

    harness.mock.stop_answering(false);
    assert_eq!(next_event(&mut watchdog.events).await, BrowserEvent::Hung);
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Restarted
    );
    assert_eq!(harness.launcher.requests.lock().unwrap().len(), 2);
    assert_eq!(*harness.launcher.kills.lock().unwrap(), 0);
    assert_eq!(harness.browser.probe_renderer().await, RendererState::Ok);
}

#[tokio::test]
async fn a_restart_after_a_hang_leaves_one_teams_tab() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), fast_watchdog());
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Started
    );

    *harness.launcher.foreign.lock().unwrap() = Some(vec![TEAMS, TEAMS, TEAMS, FOREIGN]);
    harness.mock.stop_answering(false);
    assert_eq!(next_event(&mut watchdog.events).await, BrowserEvent::Hung);
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Restarted
    );
    assert_eq!(harness.mock.urls(), [TEAMS, FOREIGN]);
}

#[tokio::test]
async fn hung_stop_falls_back_to_kill_when_close_is_ignored() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), fast_watchdog());
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Started
    );

    harness.mock.stop_answering(true);
    assert_eq!(next_event(&mut watchdog.events).await, BrowserEvent::Hung);
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Restarted
    );
    assert_eq!(*harness.launcher.kills.lock().unwrap(), 1);
    assert_eq!(harness.launcher.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn watchdog_backs_off_repeated_hung_restarts() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    let config = WatchdogConfig {
        probe_interval: Duration::from_millis(600),
        ..fast_watchdog()
    };
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), config);
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Started
    );

    // Keep the mock hung across the relaunch so no slow-wakeup race can produce an Ok probe
    // before the test re-arms the hang.
    harness.mock.set_stay_hung(true);
    assert_eq!(next_event(&mut watchdog.events).await, BrowserEvent::Hung);
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Restarted
    );

    let first_restart_seen = tokio::time::Instant::now();
    assert_eq!(next_event(&mut watchdog.events).await, BrowserEvent::Hung);
    let second_gap = first_restart_seen.elapsed();
    // With 600 ms probe_interval and 200 ms probe timeout, two unbacked-off probes take ~1.6 s;
    // the 4x cooldown waits at least 2.4 s from restart completion (2.1 s leaves scheduling slack).
    assert!(
        second_gap >= Duration::from_millis(2100),
        "second hung restart happened too quickly: {second_gap:?}"
    );
    harness.mock.answer_again();
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Restarted
    );
    assert_eq!(harness.launcher.requests.lock().unwrap().len(), 3);
    assert_eq!(harness.browser.probe_renderer().await, RendererState::Ok);
}

#[tokio::test]
async fn watchdog_restarts_a_hung_browser_only_after_the_call_on_its_page() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    let in_call = Arc::new(AtomicBool::new(true));
    harness.browser.set_page_held({
        let in_call = in_call.clone();
        move || in_call.load(Ordering::SeqCst)
    });
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), fast_watchdog());
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Started
    );
    harness.mock.stop_answering(false);
    let hung = tokio::time::timeout(Duration::from_secs(3), watchdog.events.recv());
    assert!(hung.await.is_err());

    in_call.store(false, Ordering::SeqCst);
    assert_eq!(next_event(&mut watchdog.events).await, BrowserEvent::Hung);
}

#[tokio::test]
async fn watchdog_pauses_after_a_restart_that_did_not_come_up() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    let config = WatchdogConfig {
        probe_interval: Duration::from_millis(500),
        ..fast_watchdog()
    };
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), config);
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Started
    );
    *harness.launcher.fail.lock().unwrap() = true;
    harness.mock.stop_answering(false);
    assert_eq!(next_event(&mut watchdog.events).await, BrowserEvent::Hung);
    assert_eq!(next_event(&mut watchdog.events).await, BrowserEvent::Died);
    let died = tokio::time::Instant::now();
    assert!(harness.browser.restart_due().borrow().is_some());
    *harness.launcher.fail.lock().unwrap() = false;
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Restarted
    );
    assert!(died.elapsed() > Duration::from_secs(1));
}

#[tokio::test]
async fn a_retry_during_a_slow_start_asks_for_no_other_start() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    let config = WatchdogConfig {
        probe_interval: Duration::from_millis(500),
        ..fast_watchdog()
    };
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), config);
    *harness.launcher.fail.lock().unwrap() = true;
    harness.mock.stop_answering(false);
    while next_event(&mut watchdog.events).await != BrowserEvent::Died {}

    harness.launcher.silent.store(true, Ordering::SeqCst);
    *harness.launcher.fail.lock().unwrap() = false;
    let starts = || harness.launcher.requests.lock().unwrap().len();
    let before = starts();
    harness.browser.ask_restart();
    while starts() == before {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut due = harness.browser.restart_due();
    let now = tokio::time::Instant::now();
    assert!(due.borrow().unwrap() <= now, "the try runs already");

    harness.browser.ask_restart();
    let paused = due.wait_for(|due| due.is_some_and(|due| due > tokio::time::Instant::now()));
    let paused = tokio::time::timeout(Duration::from_secs(30), paused).await;
    assert!(paused.unwrap().is_ok());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(starts(), before + 1);
}

#[tokio::test]
async fn a_restart_that_is_not_due_yet_is_announced_and_can_be_asked_for() {
    let harness = harness().await;
    harness.browser.ensure_running().await.unwrap();
    let mut due = harness.browser.restart_due();
    let config = WatchdogConfig {
        probe_interval: Duration::from_millis(300),
        probe_failures: 1000,
        ..fast_watchdog()
    };
    let mut watchdog = Watchdog::spawn(harness.browser.clone(), config);
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Started
    );
    // Nothing to restart: the request must not wait for a later hang.
    harness.browser.ask_restart();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(*due.borrow_and_update(), None);

    harness.mock.stop_answering(false);
    let announced = tokio::time::timeout(Duration::from_secs(10), due.changed());
    announced.await.unwrap().unwrap();
    let at = due.borrow_and_update().unwrap();
    assert!(at > tokio::time::Instant::now() + Duration::from_secs(60));
    assert!(watchdog.events.try_recv().is_err());

    harness.browser.ask_restart();
    assert_eq!(next_event(&mut watchdog.events).await, BrowserEvent::Hung);
    assert_eq!(
        next_event(&mut watchdog.events).await,
        BrowserEvent::Restarted
    );
    assert_eq!(*due.borrow_and_update(), None);
    assert_eq!(harness.launcher.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn the_mcas_proxy_is_remembered_per_profile_not_per_process() {
    let proxied = harness().await;
    let plain = harness().await;
    proxied
        .mock
        .start(&["https://teams.cloud.microsoft.mcas.ms/v2/"])
        .await;
    plain.mock.start(&[TEAMS]).await;
    proxied.browser.tabs().await.unwrap();
    plain.browser.tabs().await.unwrap();
    assert!(proxied.browser.behind_mcas());
    assert!(proxied.mode_file.with_extension("mcas").exists());
    // a second profile in the same process does not pick it up
    assert!(!plain.browser.behind_mcas());
    assert!(!plain.mode_file.with_extension("mcas").exists());
}

#[tokio::test]
async fn a_browser_of_another_profile_on_the_port_is_never_driven_or_stopped() {
    let harness = harness().await;
    harness.mock.start(&[TEAMS]).await;
    *harness.launcher.own_profile.lock().unwrap() = Some(false);
    assert!(matches!(
        harness.browser.ensure_running().await,
        Err(BrowserError::PortTaken(_))
    ));
    assert!(matches!(
        harness.browser.login_window().await,
        Err(BrowserError::PortTaken(_))
    ));
    assert!(matches!(
        harness.browser.tabs().await,
        Err(BrowserError::PortTaken(_))
    ));
    assert!(!harness.browser.teams_has_msal_cache().await);
    assert_eq!(
        harness
            .browser
            .close_tenant_login_tabs(&["tenant".into()])
            .await,
        0
    );
    harness.browser.stop().await.unwrap();
    assert!(harness.launcher.requests.lock().unwrap().is_empty());
    assert_eq!(*harness.launcher.kills.lock().unwrap(), 0);
    assert!(harness.browser.is_running().await);
    assert_eq!(harness.mock.urls(), [TEAMS]);
}

#[tokio::test]
async fn a_listener_whose_owner_cannot_be_told_is_adopted() {
    // `ss` missing in the Flatpak, or the browser in another network namespace.
    let harness = harness().await;
    harness.mock.start(&[TEAMS]).await;
    *harness.launcher.own_profile.lock().unwrap() = None;
    harness.browser.ensure_running().await.unwrap();
    assert!(harness.launcher.requests.lock().unwrap().is_empty());
    assert!(harness.browser.tabs().await.is_ok());
}

#[tokio::test]
async fn this_profiles_browser_is_not_looked_up_again_while_its_process_runs() {
    let harness = harness().await;
    harness.mock.start(&[TEAMS]).await;
    for _ in 0..3 {
        assert!(!harness.browser.port_taken().await);
    }
    assert_eq!(*harness.launcher.owner_checks.lock().unwrap(), 1);
    harness.mock.kill().await;
    harness.mock.start(&[TEAMS]).await;
    assert!(!harness.browser.port_taken().await);
    assert_eq!(*harness.launcher.owner_checks.lock().unwrap(), 2);
}

#[tokio::test]
async fn a_down_browser_with_unknown_ownership_does_not_take_the_port() {
    let harness = harness().await;
    *harness.launcher.own_profile.lock().unwrap() = None;
    assert!(!harness.browser.port_taken().await);
    harness.mock.start(&[FOREIGN]).await;
    *harness.launcher.own_profile.lock().unwrap() = Some(false);
    assert!(harness.browser.port_taken().await);
    harness.mock.kill().await;
    *harness.launcher.own_profile.lock().unwrap() = None;
    assert!(!harness.browser.port_taken().await);
}

#[tokio::test]
async fn stopping_forgets_cached_ownership_before_another_listener_takes_the_port() {
    let harness = harness().await;
    harness.mock.start(&[TEAMS]).await;
    assert!(!harness.browser.port_taken().await);
    harness.browser.stop().await.unwrap();
    *harness.launcher.own_profile.lock().unwrap() = Some(false);
    harness.mock.start(&[FOREIGN]).await;
    assert!(harness.browser.port_taken().await);
    assert!(matches!(
        harness.browser.tabs().await,
        Err(BrowserError::PortTaken(_))
    ));
    harness.browser.stop_or_kill().await.unwrap();
    assert_eq!(*harness.launcher.kills.lock().unwrap(), 0);
    assert_eq!(harness.mock.urls(), [FOREIGN]);
}

#[tokio::test]
async fn the_browser_of_this_profile_on_the_port_is_adopted() {
    let harness = harness().await;
    harness.mock.start(&[TEAMS]).await;
    *harness.launcher.own_profile.lock().unwrap() = Some(true);
    harness.browser.ensure_running().await.unwrap();
    assert!(harness.launcher.requests.lock().unwrap().is_empty());
    assert!(harness.browser.tabs().await.is_ok());
}

#[tokio::test]
async fn a_left_over_visible_mode_does_not_pass_another_browser_for_the_sign_in_window() {
    let harness = harness().await;
    harness.mock.start(&[TEAMS]).await;
    std::fs::write(&harness.mode_file, "visible").unwrap();
    *harness.launcher.own_profile.lock().unwrap() = Some(false);
    assert!(matches!(
        harness.browser.login_window().await,
        Err(BrowserError::PortTaken(_))
    ));
    std::fs::write(&harness.mode_file, "headless").unwrap();
    assert!(matches!(
        harness.browser.headless().await,
        Err(BrowserError::PortTaken(_))
    ));
    assert!(harness.launcher.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn rejected_ownership_is_forgotten_once_the_port_stops_answering() {
    let harness = harness().await;
    harness.mock.start(&[TEAMS]).await;
    *harness.launcher.own_profile.lock().unwrap() = Some(false);
    assert!(harness.browser.port_taken().await);
    *harness.launcher.own_profile.lock().unwrap() = Some(true);
    assert!(harness.browser.port_taken().await);
    harness.mock.kill().await;
    assert!(!harness.browser.port_taken().await);
    harness.mock.start(&[TEAMS]).await;
    assert!(!harness.browser.port_taken().await);
}

#[tokio::test]
async fn a_rebound_listener_is_rejected_without_observing_a_quiet_gap() {
    let harness = harness().await;
    harness.mock.start(&[TEAMS]).await;
    assert!(!harness.browser.port_taken().await);
    harness.mock.kill().await;
    *harness.launcher.own_profile.lock().unwrap() = Some(false);
    harness.mock.start(&[FOREIGN]).await;
    // No browser probe ran between the first listener closing and the second binding.
    assert!(harness.browser.is_running().await);
    assert!(matches!(
        harness.browser.tabs().await,
        Err(BrowserError::PortTaken(_))
    ));
    assert!(
        !harness
            .mock
            .requests()
            .contains(&"GET /json/list".to_owned())
    );
    harness.browser.stop_or_kill().await.unwrap();
    assert_eq!(*harness.launcher.kills.lock().unwrap(), 0);
}

#[tokio::test]
async fn a_foreign_listener_during_start_returns_port_taken_instead_of_timeout() {
    let harness = harness().await;
    *harness.launcher.own_profile.lock().unwrap() = Some(false);
    let browser = browser::Browser::with_launcher(
        harness.browser.config().clone(),
        harness.launcher.clone(),
        // Returning early is the point; the budget only has to outlast a slow CI runner.
        browser::Timeouts {
            start: Duration::from_secs(10),
            poll: Duration::from_millis(10),
            ..Default::default()
        },
    );
    let started = browser.ensure_running().await;
    assert!(
        matches!(started, Err(BrowserError::PortTaken(_))),
        "{started:?}"
    );
}

#[tokio::test]
async fn mocks_never_share_a_port() {
    let mut ports = std::collections::HashSet::new();
    for _ in 0..200 {
        assert!(ports.insert(common::MockChrome::new().await.port));
    }
}
