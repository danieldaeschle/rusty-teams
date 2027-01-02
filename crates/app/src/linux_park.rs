//! Linux and macOS with a Chromium browser: parks the hidden Teams tab on a static page of
//! its own origin, like the WebView2 host does on Windows. The running Teams web app holds
//! close to a gigabyte; the parked page keeps the MSAL cache reachable for token refreshes at
//! a fraction of that. The session wakes the tab when it needs the running app again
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
//! within `PARK_SETTLE` counts as a failure, and after `MAX_PARK_FAILURES` without a park that
//! landed in between, parking stops for the rest of the session. A wake or call during the
//! attempt, a tab list we cannot read, a tab that went away, or a lost connection to the
//! browser does not count, and does not reset the count either.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use session::{BoxFuture, MAX_PARK_FAILURES, ParkClock};

use crate::park_landing::{Attempt, PARK_WAIT, landed};
use crate::park_personal::{PageHost, PersonalPage};

const PARK_POLL: Duration = Duration::from_secs(15);

pub fn spawn(
    clock: Arc<ParkClock>,
    browser: browser::Browser,
    endpoint: &str,
    on_guest_tenant: impl Fn() -> bool + Send + 'static,
) {
    let transport = browser::session_transport(&browser, endpoint);
    app_base::runtime::handle().spawn(async move {
        while !clock.given_up() {
            tokio::time::sleep(PARK_POLL).await;
            if !session_may_park(browser.behind_mcas(), on_guest_tenant()) {
                continue;
            }
            if browser.is_asleep()
                || !clock.due(Instant::now())
                || browser.is_busy()
                || browser.is_visible_managed()
            {
                continue;
            }
            // False for a parked tab, a login page and a Teams that has not signed in yet.
            if !browser.teams_has_msal_cache().await || !clock.due(Instant::now()) {
                continue;
            }
            let attempt = clock.mark_use();
            let landed = match park(&browser, &transport, &clock, attempt).await {
                Attempt::Inconclusive => continue,
                Attempt::Landed => {
                    log::info!("Teams tab parked");
                    true
                }
                Attempt::Failed => {
                    log::debug!("the Teams tab did not reach the park page");
                    false
                }
            };
            if !clock.keep_parking_after(landed) {
                log::warn!(
                    "the Teams tab did not park {MAX_PARK_FAILURES} times, parking stops for this session"
                );
            }
        }
    });
}

/// The MCAS proxy can turn the park page into a blocked download. A guest sign-in moves the tab
/// onto that tenant, and a wake loads the plain start URL, which drops the tenantId.
fn session_may_park(behind_mcas: bool, on_guest_tenant: bool) -> bool {
    !behind_mcas && !on_guest_tenant
}

/// Why the managed browser stays up. Same idea as Windows `webview::sleep::blocker`.
pub(crate) fn sleep_blocker(
    personal: bool,
    visible: bool,
    held: bool,
    behind_mcas: bool,
    on_guest_tenant: bool,
    login_pending: bool,
    chromium_unparked: bool,
    busy: bool,
) -> Option<&'static str> {
    [
        (personal, "personal"),
        (visible, "sign-in window"),
        (held, "tab held"),
        (behind_mcas, "MCAS"),
        (on_guest_tenant, "guest tenant"),
        (login_pending, "sign-in pending"),
        (chromium_unparked, "tab is not parked"),
        (busy, "browser busy"),
    ]
    .into_iter()
    .find_map(|(blocked, reason)| blocked.then_some(reason))
}

pub fn spawn_sleep(
    clock: Arc<ParkClock>,
    browser: browser::Browser,
    personal: bool,
    on_guest_tenant: impl Fn() -> bool + Send + Sync + 'static,
) {
    app_base::runtime::handle().spawn(async move {
        loop {
            tokio::time::sleep(PARK_POLL).await;
            if browser.is_asleep() || !clock.sleep_due(Instant::now()) {
                continue;
            }
            let Ok(status) = browser.status().await else {
                continue;
            };
            if !status.running {
                continue;
            }
            let login_pending = status.login_state == browser::LoginState::Required;
            let chromium = browser.bidi().is_none();
            let parked = status
                .tabs
                .iter()
                .any(|tab| tab.app == Some(browser::App::Teams) && tab.parked);
            // Firefox never parks through the Chromium park loop, so the cache check happens here.
            // After sign-in and a token wake the tab sits on robots.txt; that page is still the
            // Teams origin, so the cache check must allow a parked tab.
            if !chromium && !browser.teams_has_msal_cache_on_parked_tab().await {
                continue;
            }
            if let Some(reason) = sleep_blocker(
                personal,
                browser.is_visible_managed(),
                clock.held(),
                browser.behind_mcas(),
                on_guest_tenant(),
                login_pending,
                chromium && !parked,
                browser.is_busy(),
            ) {
                log::debug!("managed browser stays awake, {reason}");
                continue;
            }
            if !clock.sleep_due(Instant::now()) {
                continue;
            }
            let clock_for_sleep = clock.clone();
            let guest_for_sleep = &on_guest_tenant;
            if let Err(error) = browser
                .fall_asleep_if_idle(|| {
                    clock_for_sleep.sleep_due(Instant::now())
                        && !clock_for_sleep.held()
                        && !guest_for_sleep()
                        && !personal
                })
                .await
            {
                log::warn!("managed browser did not sleep: {error}");
            }
        }
    });
}

async fn park(
    browser: &browser::Browser,
    transport: &std::sync::Arc<dyn session::Transport>,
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
    // the awaits above take time, a wake or a call in between must keep its tab
    if !clock.may_navigate(attempt) {
        return Attempt::Inconclusive;
    }
    let park_url = tabs
        .iter()
        .find(|tab| tab.app == Some(browser::App::Teams))
        .and_then(|tab| tab.host.as_deref())
        .map(|host| app.park_url_like(&format!("https://{host}/")))
        .unwrap_or_else(|| app.park_url(false));
    // the tab is not on the proxy, so the park page is the plain origin one. A blocked or
    // failed page load still answers Ok, an Err is a lost connection to the tab, which says
    // nothing about the park page.
    if let Err(error) = control
        .call("Page.navigate", json!({ "url": park_url }))
        .await
    {
        log::debug!("park navigation lost the tab: {error}");
        return Attempt::Inconclusive;
    }
    let read_page = || async {
        let tabs = browser.tabs().await.ok()?;
        Some(app_tab(&tabs, browser::App::Teams).map(|tab| tab.parked))
    };
    landed(read_page, clock, attempt, PARK_WAIT).await
}

/// The personal tab of a managed Chromium browser.
pub struct PersonalTab {
    transport: Arc<dyn session::Transport>,
    browser: browser::Browser,
}

impl PersonalTab {
    pub fn new(browser: browser::Browser, endpoint: &str) -> Self {
        PersonalTab {
            transport: browser::session_transport(&browser, endpoint),
            browser,
        }
    }
}

impl PageHost for PersonalTab {
    fn in_use(&self) -> bool {
        self.browser.is_busy() || self.browser.is_visible_managed()
    }

    /// `Browser::tabs` also refuses a port that another browser took.
    fn page(&self) -> BoxFuture<'_, Option<Option<PersonalPage>>> {
        Box::pin(async move {
            let tabs = self.browser.tabs().await.ok()?;
            let tab = app_tab(&tabs, browser::App::Personal);
            Some(tab.map(|tab| PersonalPage {
                id: tab.id.clone(),
                parked: tab.parked,
            }))
        })
    }

    fn open(&self) -> BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
        self.transport.open(session::App::Personal, false)
    }
}

fn app_tab(tabs: &[browser::Tab], app: browser::App) -> Option<&browser::Tab> {
    tabs.iter().find(|tab| tab.app == Some(app))
}

/// Parks only when every Teams tab has a known host off the MCAS proxy. The navigation picks
/// its own Teams tab, so one tab on the proxy is enough to leave them all alone.
fn should_park(tabs: &[browser::Tab]) -> bool {
    let mut teams = tabs
        .iter()
        .filter(|tab| tab.app == Some(browser::App::Teams))
        .peekable();
    teams.peek().is_some()
        && teams.all(|tab| {
            tab.host
                .as_deref()
                .is_some_and(|host| !host.ends_with(session::MCAS_SUFFIX))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(host: Option<&str>) -> browser::Tab {
        browser::Tab {
            id: "t".into(),
            app: Some(browser::App::Teams),
            host: host.map(str::to_owned),
            login: false,
            parked: false,
            web: host.is_some(),
            secure: host.is_some(),
        }
    }

    #[test]
    fn a_tab_on_a_guest_tenant_or_behind_mcas_never_parks() {
        assert!(session_may_park(false, false));
        assert!(!session_may_park(false, true));
        assert!(!session_may_park(true, false));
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
    fn one_teams_tab_on_the_proxy_keeps_all_tabs_unparked() {
        let tabs = [
            tab(Some("teams.cloud.microsoft")),
            tab(Some("teams.cloud.microsoft.mcas.ms")),
        ];
        assert!(!should_park(&tabs));
    }

    #[test]
    fn sleep_waits_for_work_park_and_an_idle_tab() {
        assert_eq!(
            sleep_blocker(false, false, false, false, false, false, false, false),
            None
        );
        assert_eq!(
            sleep_blocker(true, false, false, false, false, false, false, false),
            Some("personal")
        );
        assert_eq!(
            sleep_blocker(false, true, false, false, false, false, false, false),
            Some("sign-in window")
        );
        assert_eq!(
            sleep_blocker(false, false, true, false, false, false, false, false),
            Some("tab held")
        );
        assert_eq!(
            sleep_blocker(false, false, false, true, false, false, false, false),
            Some("MCAS")
        );
        assert_eq!(
            sleep_blocker(false, false, false, false, true, false, false, false),
            Some("guest tenant")
        );
        assert_eq!(
            sleep_blocker(false, false, false, false, false, true, false, false),
            Some("sign-in pending")
        );
        assert_eq!(
            sleep_blocker(false, false, false, false, false, false, true, false),
            Some("tab is not parked")
        );
        assert_eq!(
            sleep_blocker(false, false, false, false, false, false, false, true),
            Some("browser busy")
        );
    }
}
