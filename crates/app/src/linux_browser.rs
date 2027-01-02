//! Managed sign-in browser for Linux and macOS.

use app_base::diagnostics::SessionDiagnostics;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use state::{account_context::AccountContext, account_context::TeamsContext};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use store::account::Account;

use tokio::sync::{Notify, mpsc, watch};

use crate::backend::BackendEvent;
use crate::browser_sign_in::BrowserSignInState;
use crate::connection_banner::BrowserRestart;
use crate::linux_park;

const STARTUP_WAIT: Duration = Duration::from_secs(20);
const RELAUNCH_WAIT: Duration = Duration::from_secs(5);
const POLL_STEP: Duration = Duration::from_millis(100);
const CHECK_WAIT: Duration = Duration::from_millis(250);
const HIDE_POLL: Duration = Duration::from_millis(500);
const META_EMAIL: &str = "me_email";
const META_UPN: &str = "me_upn";
const META_USER_ID: &str = "me_user_id";
const HIDE_STABLE_CHECKS: u32 = 4;
/// A refusal sooner than this after a guest window signed in means the window did not help: leave instead.
const GUEST_RENEW_GAP: Duration = Duration::from_secs(10 * 60);
// Chromium: MSAL key budget (500 ms) + CDP close (up to 3 s) + profile release (2 s) must fit.
// Firefox quits about 2 s after `browser.close`; a hung one still gets SIGTERM at about 5.5 s.
const STOP_TIMEOUT: Duration = Duration::from_secs(6);
/// Work cookie read, personal browser start, cookie write and stop. A miss falls back to sign-in.
const CARRY_TIMEOUT: Duration = Duration::from_secs(25);
/// How often the cookie copy looks again while the restarted work page is still loading.
const CARRY_POLL: Duration = Duration::from_millis(250);
const GUEST_SIGN_IN_MAX_TRIES: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum LoginLaunch {
    Idle = 0,
    Opening = 1,
    Shown = 2,
}

/// The managed sign-in browser of one session and the state of its login window. Clones share
/// the browser.
#[derive(Clone)]
pub struct BrowserHost(Arc<Host>);

struct Host {
    account: Account,
    log: SessionDiagnostics,
    context: TeamsContext,
    ui_events: mpsc::UnboundedSender<BackendEvent>,
    browser: OnceLock<browser::Browser>,
    live_retry: Mutex<Option<Arc<Notify>>>,
    login_launch: AtomicU8,
    consumer_refused: AtomicBool,
    /// Guest tenants whose login pages are stale in this run, because the window shows the home org.
    stale_guest_logins: Vec<String>,
    typed_email: Arc<TypedEmail>,
    guest_signed_in_at: Mutex<Option<std::time::Instant>>,
    /// Unix millis when the guest sign-in window opened. Tokens cached earlier do not finish it.
    guest_sign_in_since_ms: Mutex<Option<u64>>,
    /// Launches of the guest org's sign-in window per run; a window that showed uses them all up.
    guest_sign_in_tries: AtomicU8,
    /// Tenant of the guest sign-in in the visible window: it hides only once that tenant has a token.
    guest_sign_in_tenant: Mutex<Option<String>>,
    /// Guest tenant the shared tab is (or will be) on after a guest sign-in. Survives hide so a later
    /// MFA page in headless does not open the plain home sign-in window.
    guest_session_tenant: Mutex<Option<String>>,
    /// Set when AppState could not persist an automatic personal handoff, so the watcher may
    /// offer the next valid sign-in again.
    personal_follow_retry: AtomicBool,
}

fn describe_browser_error(error: &browser::BrowserError) -> String {
    use crate::i18n::{tr, tr_with};
    use browser::BrowserError;
    let number = |value: &dyn std::fmt::Display| value.to_string();
    match error {
        BrowserError::NoBrowser(endpoint) => {
            tr_with("errors.browser.no_browser", &[("endpoint", endpoint)])
        }
        BrowserError::ChromeNotFound(detail) => {
            tr_with("errors.browser.chrome_not_found", &[("error", detail)])
        }
        BrowserError::Environment(detail) => {
            tr_with("errors.browser.environment", &[("error", detail)])
        }
        BrowserError::PortBusy(port) => {
            tr_with("errors.browser.port_busy", &[("port", &number(port))])
        }
        BrowserError::PortTaken(port) => {
            tr_with("errors.browser.port_taken", &[("port", &number(port))])
        }
        BrowserError::StartTimeout { port, seconds } => tr_with(
            "errors.browser.start_timeout",
            &[("port", &number(port)), ("seconds", &number(seconds))],
        ),
        BrowserError::PipeTimeout { seconds } => tr_with(
            "errors.browser.pipe_timeout",
            &[("seconds", &number(seconds))],
        ),
        BrowserError::StopTimeout { port, seconds } => tr_with(
            "errors.browser.stop_timeout",
            &[("port", &number(port)), ("seconds", &number(seconds))],
        ),
        BrowserError::SessionTaken(port) => {
            tr_with("errors.browser.session_taken", &[("port", &number(port))])
        }
        BrowserError::NoWindow => tr("errors.browser.no_window"),
        BrowserError::Http(detail) => tr_with("errors.browser.http", &[("error", detail)]),
        BrowserError::Cdp(detail) => tr_with("errors.browser.devtools", &[("error", detail)]),
        BrowserError::Parse(detail) => tr_with("errors.browser.parse", &[("error", detail)]),
        BrowserError::Launch(error) => {
            tr_with("errors.browser.launch", &[("error", &error.to_string())])
        }
    }
}

impl BrowserHost {
    /// `stale_guest_logins`: a guest org's sign-in page left open (e.g. after leaving that org)
    /// would ask the home org to sign in, so it is closed whenever the browser comes up.
    /// `ui_events` carries the splash and banner updates into the session's event loop.
    pub fn new(
        account: Account,
        log: SessionDiagnostics,
        context: TeamsContext,
        ui_events: mpsc::UnboundedSender<BackendEvent>,
        stale_guest_logins: Vec<String>,
        in_guest_org: bool,
        primary_guest: Option<String>,
    ) -> BrowserHost {
        let typed_email = TypedEmail::new(AccountContext::path(&account), context, in_guest_org);
        BrowserHost::with_typed_email(
            account,
            log,
            context,
            ui_events,
            stale_guest_logins,
            typed_email,
            primary_guest,
        )
    }

    fn with_typed_email(
        account: Account,
        log: SessionDiagnostics,
        context: TeamsContext,
        ui_events: mpsc::UnboundedSender<BackendEvent>,
        stale_guest_logins: Vec<String>,
        typed_email: TypedEmail,
        primary_guest: Option<String>,
    ) -> BrowserHost {
        BrowserHost(Arc::new(Host {
            account,
            log,
            context,
            ui_events,
            browser: OnceLock::new(),
            live_retry: Mutex::new(None),
            login_launch: AtomicU8::new(LoginLaunch::Idle as u8),
            consumer_refused: AtomicBool::new(false),
            stale_guest_logins,
            typed_email: Arc::new(typed_email),
            guest_signed_in_at: Mutex::new(None),
            guest_sign_in_since_ms: Mutex::new(None),
            guest_sign_in_tries: AtomicU8::new(0),
            guest_sign_in_tenant: Mutex::new(None),
            guest_session_tenant: Mutex::new(primary_guest),
            personal_follow_retry: AtomicBool::new(false),
        }))
    }

    fn browser(&self) -> Option<browser::Browser> {
        self.0.browser.get().cloned()
    }

    fn close_stale_guest_logins(&self, browser: &browser::Browser) {
        if self.0.stale_guest_logins.is_empty() {
            return;
        }
        let (host, browser) = (self.clone(), browser.clone());
        app_base::runtime::handle().spawn(async move {
            let closed = browser
                .close_tenant_login_tabs(&host.0.stale_guest_logins)
                .await;
            if closed > 0 {
                log::info!("closed {closed} stale guest org sign-in page(s)");
            }
        });
    }

    fn publish_sign_in(&self, state: BrowserSignInState) {
        let _ = self.0.ui_events.send(BackendEvent::BrowserSignIn(state));
    }

    /// Tells the banner which host the sign-in window shows, when that changed.
    fn publish_sign_in_host(&self, shown: &mut Option<String>, host: Option<String>) {
        if *shown == host {
            return;
        }
        shown.clone_from(&host);
        let _ = self.0.ui_events.send(BackendEvent::SignInHost(host));
    }

    /// Tells the banner when a browser that does not answer is restarted.
    async fn publish_browser_restarts(self, browser: browser::Browser) {
        let name = browser.config().executable().map_or_else(
            |_| crate::i18n::tr("settings.general.sign_in_browser"),
            |path| crate::external_browser::program_label(&browser::browser_display_name(&path)),
        );
        let mut due = browser.restart_due();
        drop(browser);
        while due.changed().await.is_ok() {
            let restart = due.borrow_and_update().map(|at| BrowserRestart {
                browser: name.clone(),
                at: at.into_std(),
            });
            let _ = self.0.ui_events.send(BackendEvent::BrowserRestart(restart));
        }
    }

    fn set_login_launch(&self, launch: LoginLaunch) {
        self.0.login_launch.store(launch as u8, Ordering::SeqCst);
    }

    fn login_launch(&self) -> LoginLaunch {
        match self.0.login_launch.load(Ordering::SeqCst) {
            value if value == LoginLaunch::Opening as u8 => LoginLaunch::Opening,
            value if value == LoginLaunch::Shown as u8 => LoginLaunch::Shown,
            _ => LoginLaunch::Idle,
        }
    }

    pub fn note_backend_event(&self, event: &BackendEvent) {
        if let BackendEvent::LiveRetry(retry) = event
            && let Ok(mut slot) = self.0.live_retry.lock()
        {
            *slot = Some(retry.clone());
        }
        match event {
            BackendEvent::Connection(crate::backend::ConnectionState::Online) => {
                // Also a sign-in that needed no window.
                self.0.typed_email.forget();
                self.set_login_launch(LoginLaunch::Idle);
                self.publish_sign_in(BrowserSignInState::Idle);
            }
            BackendEvent::Connection(crate::backend::ConnectionState::UnsupportedAccount) => {
                self.0.consumer_refused.store(true, Ordering::SeqCst);
                // Clear stale AwaitingSignIn / Opening so splash and banner show the stop.
                self.set_login_launch(LoginLaunch::Idle);
                self.publish_sign_in(BrowserSignInState::Idle);
                if let Some(browser) = self.browser() {
                    app_base::runtime::handle().spawn(async move {
                        let _ = browser.headless().await;
                    });
                }
            }
            BackendEvent::Connection(crate::backend::ConnectionState::LoginRequired) => {
                if self.0.consumer_refused.load(Ordering::SeqCst) {
                    return;
                }
                self.request_login_window(false);
            }
            _ => {}
        }
    }

    /// Opens the managed browser for Microsoft sign-in when it is hidden.
    /// `force` is the banner action: it may open the window again after the user closed it,
    /// and brings a window that is already open to the front.
    /// An automatic request opens it once and does not reopen a closed window.
    pub fn request_login_window(&self, force: bool) {
        let Some(browser) = self.browser() else {
            return;
        };
        let visible = browser.is_visible_managed();
        if force && visible {
            bring_login_window_forward(browser, self.0.log.clone());
            return;
        }
        let busy = browser.is_busy();
        let current = self.login_launch();
        let Some(next) = login_launch_decision(current, visible, busy, force) else {
            return;
        };
        if self
            .0
            .login_launch
            .compare_exchange(
                current as u8,
                next as u8,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_err()
        {
            return;
        }
        self.publish_sign_in(BrowserSignInState::Opening);
        let host = self.clone();
        app_base::runtime::handle().spawn(async move {
            if host.0.context == TeamsContext::Work {
                let _ = browser.close_app_tabs(browser::App::Personal).await;
            }
            match open_login_window(&browser, &host.0.log).await {
                Ok(()) => {
                    host.set_login_launch(LoginLaunch::Shown);
                    host.publish_sign_in(BrowserSignInState::AwaitingSignIn);
                }
                Err(error) => {
                    log::warn!("browser login window failed: {error}");
                    // Counts as shown: each LoginRequired would otherwise stop the hidden browser
                    // that was just brought back and fail again. The banner's sign-in action still
                    // retries.
                    host.set_login_launch(LoginLaunch::Shown);
                    host.publish_sign_in(BrowserSignInState::Failed(describe_browser_error(
                        &error,
                    )));
                }
            }
        });
    }

    /// Opens the sign-in window on the guest org's Teams, where its tenant can ask for MFA: one window per
    /// sign-in, with a second launch only when the first failed. A window that signed in allows another one
    /// after GUEST_RENEW_GAP, since Teams web may renew the guest tokens only while it shows that tenant.
    /// `false` when that was used up or cannot be shown, so the caller leaves the guest org instead.
    /// A window that is showing or opening is another sign-in in progress: wait for it, the refusal comes again.
    pub fn request_guest_sign_in(&self, tenant_id: &str) -> bool {
        let (Some(browser), Some(url)) = (self.browser(), browser::tenant_start_url(tenant_id))
        else {
            return false;
        };
        if browser.is_visible_managed()
            || browser.is_busy()
            || self.login_launch() == LoginLaunch::Opening
        {
            return true;
        }
        // Taken, not read: one sign-in buys one more window, so a refused renewal cannot reopen it forever.
        let renew = self
            .0
            .guest_signed_in_at
            .lock()
            .ok()
            .is_some_and(|mut slot| {
                slot.take_if(|signed_in| signed_in.elapsed() >= GUEST_RENEW_GAP)
                    .is_some()
            });
        let tries = &self.0.guest_sign_in_tries;
        if renew {
            tries.store(0, Ordering::SeqCst);
        }
        let tried = tries.load(Ordering::SeqCst);
        if tried >= GUEST_SIGN_IN_MAX_TRIES {
            return false;
        }
        tries.store(tried + 1, Ordering::SeqCst);
        let tenant = tenant_id.to_owned();
        // Before launch: hide_after_login must not run the home IC3 check while the guest window opens.
        self.set_guest_sign_in_tenant(Some(tenant.clone()));
        self.set_guest_session_tenant(Some(tenant.clone()));
        self.set_guest_sign_in_since(Some(unix_millis()));
        self.set_login_launch(LoginLaunch::Opening);
        self.publish_sign_in(BrowserSignInState::Opening);
        let host = self.clone();
        app_base::runtime::handle().spawn(async move {
            match browser.login_window_at(vec![url]).await {
                Ok(()) => {
                    host.0
                        .guest_sign_in_tries
                        .store(GUEST_SIGN_IN_MAX_TRIES, Ordering::SeqCst);
                    host.set_login_launch(LoginLaunch::Shown);
                    host.publish_sign_in(BrowserSignInState::AwaitingSignIn);
                }
                Err(error) => {
                    log::warn!("guest org sign-in window failed: {error}");
                    host.set_guest_sign_in_tenant(None);
                    host.set_guest_sign_in_since(None);
                    host.set_login_launch(LoginLaunch::Idle);
                    host.publish_sign_in(BrowserSignInState::Failed(describe_browser_error(
                        &error,
                    )));
                }
            }
        });
        true
    }

    fn set_guest_sign_in_tenant(&self, tenant: Option<String>) {
        if let Ok(mut slot) = self.0.guest_sign_in_tenant.lock() {
            *slot = tenant;
        }
    }

    fn guest_sign_in_tenant(&self) -> Option<String> {
        self.0
            .guest_sign_in_tenant
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
    }

    fn set_guest_session_tenant(&self, tenant: Option<String>) {
        if let Ok(mut slot) = self.0.guest_session_tenant.lock() {
            *slot = tenant;
        }
    }

    fn guest_session_tenant(&self) -> Option<String> {
        self.0
            .guest_session_tenant
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
    }

    fn set_guest_sign_in_since(&self, since_ms: Option<u64>) {
        if let Ok(mut slot) = self.0.guest_sign_in_since_ms.lock() {
            *slot = since_ms;
        }
    }

    fn guest_sign_in_since_ms(&self) -> u64 {
        self.0
            .guest_sign_in_since_ms
            .lock()
            .ok()
            .and_then(|slot| *slot)
            .unwrap_or(0)
    }

    fn trigger_live_retry(&self) {
        if let Ok(slot) = self.0.live_retry.lock()
            && let Some(retry) = slot.as_ref()
        {
            retry.notify_one();
        }
    }

    /// Moves a managed visible Chrome window back to headless once Teams sign-in completes, matching WebView2 on Windows.
    async fn hide_after_login(
        self,
        browser: browser::Browser,
        headless_notify: Arc<Notify>,
        expected_personal_account: Option<String>,
        park: Arc<session::ParkClock>,
    ) {
        let mut tracker = HideAfterLogin::default();
        let mut follow = PersonalFollow::default();
        let mut shown_host = None;
        let mut noted_sign_in = None;
        loop {
            tokio::time::sleep(HIDE_POLL).await;
            if self.0.personal_follow_retry.swap(false, Ordering::SeqCst) {
                follow.rejected();
            }
            if browser.is_busy() {
                tracker.stable = 0;
                follow.reset();
                continue;
            }
            if !browser.is_visible_managed() {
                tracker.reset();
                follow.reset();
                self.publish_sign_in_host(&mut shown_host, None);
                self.set_guest_sign_in_tenant(None);
                self.set_guest_sign_in_since(None);
                continue;
            }
            let status = browser.status().await.ok();
            if let Some(status) = status.as_ref() {
                self.publish_sign_in_host(&mut shown_host, status.sign_in_host.clone());
            }
            let guest = self.guest_sign_in_tenant();
            let teams_loaded = status.as_ref().is_some_and(|status| {
                status.running
                    && status.mode == browser::Mode::Visible
                    && status.login_state == browser::LoginState::NotRequired
                    && has_signed_in_app_tab(&status.tabs)
            });
            // Home sign-in waits for an IC3 token. A guest sign-in counts a token of that tenant
            // only when it grants the refused Graph scope, or was cached after the window opened.
            let session_ready = if let Some(realm) = guest.as_deref() {
                teams_loaded
                    && browser
                        .teams_guest_sign_in_ready(realm, self.guest_sign_in_since_ms())
                        .await
            } else {
                teams_loaded
                    && browser.teams_sign_in_ready().await
                    && matches!(
                        personal_profile_check(&browser, expected_personal_account.as_deref())
                            .await,
                        session::PersonalAccountCheck::Match
                    )
            };
            // A work sign-in that ended on Teams Free is a personal account: follow it into the
            // personal context (ADR 0031) instead of waiting for a Teams tab forever (issue
            // #924). The stable checks keep a redirect through Teams Free from switching.
            let session_guest = self.guest_session_tenant();
            let sign_in = if follow.sent() {
                browser::PersonalSignIn::default()
            } else {
                match personal_follow_candidate(
                    self.0.context == TeamsContext::Personal,
                    guest.as_deref().or(session_guest.as_deref()),
                    status.as_ref(),
                    session_ready,
                ) {
                    Some(tab) => {
                        let sign_in = browser.personal_sign_in(tab).await;
                        let seen = (sign_in.ready, sign_in.account.is_some());
                        if noted_sign_in.replace(seen) != Some(seen) {
                            self.0.log.record(format!(
                                "browser_sign_in: Teams Free is open, token ready: {}, account named: {}",
                                seen.0, seen.1
                            ));
                        }
                        sign_in
                    }
                    None => browser::PersonalSignIn::default(),
                }
            };
            if let Some(account) = follow.step(&sign_in) {
                self.0.log.record(
                    "browser_sign_in: the work window signed in to Teams Free, following the personal account",
                );
                // As on a refused consumer token: the app owns the context write and the
                // relaunch. `SwitchToPersonal` bypasses `RefusalOnce`; `AppState` coalesces
                // duplicate switches through its relaunch guard. Keep the watcher running so a
                // failed relaunch still hides a later sign-in window.
                let refused = crate::backend::ConnectionState::UnsupportedAccount;
                let _ = self.0.ui_events.send(BackendEvent::Connection(refused));
                let _ = self.0.ui_events.send(BackendEvent::SwitchToPersonal {
                    account: Some(account),
                });
            }
            if sign_in_window_step(
                &mut tracker,
                &self.0.typed_email,
                status.as_ref(),
                session_ready,
            ) {
                if guest.is_some()
                    && let Ok(mut slot) = self.0.guest_signed_in_at.lock()
                {
                    *slot = Some(std::time::Instant::now());
                }
                log::info!("Teams sign-in finished: moving Chrome to the background");
                self.publish_sign_in(BrowserSignInState::Finishing);
                let hidden = match hide_headless(
                    guest.as_deref(),
                    self.0.context == TeamsContext::Personal,
                    browser.behind_mcas(),
                ) {
                    HideHeadless::Guest(realm) => browser.headless_on_tenant(realm).await,
                    HideHeadless::Parked => browser.headless_parked().await,
                    HideHeadless::Teams => browser.headless().await,
                };
                if let Err(error) = hidden {
                    log::error!("Failed to switch Chrome to headless: {error}");
                    self.publish_sign_in(BrowserSignInState::Failed(describe_browser_error(
                        &error,
                    )));
                } else {
                    if let Some(realm) = guest {
                        self.set_guest_session_tenant(Some(realm));
                    }
                    park.touch();
                    headless_notify.notify_waiters();
                    self.trigger_live_retry();
                }
            }
        }
    }

    /// The work or personal Teams Free browser, with account- and context-scoped profile names.
    /// Personal opens `teams.live.com`, whose idle page gets light (`park_personal`, ADR 0067).
    pub fn start(
        &self,
        store: Arc<store::Store>,
        cached_user: session::ExpectedUser,
    ) -> Arc<dyn session::Transport> {
        let (account, context) = (&self.0.account, self.0.context);
        let personal = context == TeamsContext::Personal;
        let candidates = account.port_candidates(browser::DEFAULT_PORT);
        let browser = match browser::Config::detect() {
            Ok(config) => {
                let config = account_config(config, account, context);
                let config = with_own_port(account, config, &candidates);
                if personal {
                    browser::Browser::with_apps(config, &browser::PERSONAL_APPS)
                } else {
                    browser::Browser::new(config)
                }
            }
            Err(error) => {
                log::warn!("Could not detect Chrome/Chromium on system: {error}");
                self.publish_sign_in(BrowserSignInState::Failed(describe_browser_error(&error)));
                return Arc::new(browser::PipeTransport::without_browser());
            }
        };
        let endpoint = &endpoint(browser.config().port());
        let expected_personal_account = if personal {
            AccountContext::path(&self.0.account)
                .map(|path| AccountContext::load(&path).personal_account)
                .unwrap_or_default()
        } else {
            None
        };
        let typed_email = self.0.typed_email.clone();
        let personal_context = personal
            .then(|| AccountContext::path(&self.0.account).map(|path| AccountContext::load(&path)))
            .flatten();
        browser.set_login_hint({
            let store = store.clone();
            move || match &personal_context {
                Some(context) => state::personal_sync::login_hint(&store, context),
                None => login_hint(&|key: &str| store.meta(key), &typed_email),
            }
        });
        let meta = move |key: &str| {
            store
                .meta(key)
                .ok()
                .flatten()
                .filter(|value| !value.is_empty())
        };
        let _ = self.0.browser.set(browser.clone());
        // The identity broker holds work accounts only (ADR 0028).
        #[cfg(target_os = "linux")]
        if !personal {
            app_base::runtime::handle().spawn(browser::broker_sso(browser.clone(), move || {
                meta(META_USER_ID)
            }));
        }
        #[cfg(not(target_os = "linux"))]
        let _ = meta;
        let (init_done_tx, init_done_rx) = watch::channel(false);
        let headless_notify = Arc::new(Notify::new());
        let park = session::ParkClock::new();
        let hide_park = park.clone();
        browser.set_page_held({
            let park = park.clone();
            move || park.held()
        });
        let supervisor_browser = browser.clone();
        let supervisor_notify = headless_notify.clone();
        let supervisor_expected_account = expected_personal_account.clone();
        let host = self.clone();
        self.publish_sign_in(BrowserSignInState::Opening);
        app_base::runtime::handle().spawn(async move {
            let first_run = !Path::new(&supervisor_browser.config().profile).exists();
            let outcome = if first_run {
                host.publish_sign_in(BrowserSignInState::Opening);
                supervisor_browser.login_window().await
            } else {
                supervisor_browser.ensure_running().await
            };
            match &outcome {
                Ok(()) => {
                    host.publish_sign_in(sign_in_after_browser_ready(
                        supervisor_browser.is_visible_managed(),
                    ));
                }
                Err(error) => {
                    log::warn!("browser launch failed: {error}");
                    host.publish_sign_in(BrowserSignInState::Failed(describe_browser_error(&error)));
                }
            }
            host.close_stale_guest_logins(&supervisor_browser);
            if !personal {
                match supervisor_browser
                    .close_app_tabs(browser::App::Personal)
                    .await
                {
                    Ok(closed) if closed > 0 => log::info!(
                        "closed {closed} leftover personal tab(s) in the work browser"
                    ),
                    Ok(_) => {}
                    Err(error) => {
                        log::warn!("could not close leftover personal tabs: {error}")
                    }
                }
            }
            let _ = init_done_tx.send(true);
            app_base::runtime::handle().spawn(
                host.clone()
                    .hide_after_login(
                        supervisor_browser.clone(),
                        supervisor_notify.clone(),
                        supervisor_expected_account,
                        hide_park.clone(),
                    ),
            );
            app_base::runtime::handle().spawn(
                host.clone()
                    .publish_browser_restarts(supervisor_browser.clone()),
            );
            let mut watchdog = browser::Watchdog::spawn(
                supervisor_browser.clone(),
                browser::WatchdogConfig::default(),
            );
            while let Some(event) = watchdog.events.recv().await {
                match event {
                    browser::BrowserEvent::LoginRequired => {
                        if host.0.consumer_refused.load(Ordering::SeqCst) {
                            continue;
                        }
                        if supervisor_browser.is_visible_managed() {
                            host.publish_sign_in(BrowserSignInState::AwaitingSignIn);
                            continue;
                        }
                        // After a guest sign-in the shared tab stays on that tenant. Opening the plain
                        // home window here would show the home org and hide again (the original trap).
                        if let Some(tenant) = host.guest_session_tenant() {
                            log::info!(
                                "Teams sign-in required in guest tenant {tenant}: opening that org's window"
                            );
                            if !host.request_guest_sign_in(&tenant) {
                                log::info!(
                                    "guest org sign-in already used up; not opening the home window"
                                );
                            }
                            continue;
                        }
                        log::info!("Teams sign-in required: opening browser window");
                        host.publish_sign_in(BrowserSignInState::Opening);
                        match supervisor_browser.login_window().await {
                            Ok(()) => host.publish_sign_in(BrowserSignInState::AwaitingSignIn),
                            Err(error) => {
                                log::error!("Failed to open login window: {error}");
                                host.publish_sign_in(BrowserSignInState::Failed(
                                    describe_browser_error(&error),
                                ));
                            }
                        }
                    }
                    browser::BrowserEvent::Hung => {
                        log::warn!("Chrome renderer hung, watchdog restarting");
                    }
                    browser::BrowserEvent::Died => {
                        log::info!(
                            "Chrome process closed, watchdog will restart headless if needed"
                        );
                        // the sign-in window is gone with it, else the next sign-in never
                        // opens a window again and waits for one that is not there
                        if host.login_launch() == LoginLaunch::Shown {
                            host.set_login_launch(LoginLaunch::Idle);
                        }
                    }
                    browser::BrowserEvent::Started | browser::BrowserEvent::Restarted => {
                        if supervisor_browser.port_taken().await {
                            let error =
                                browser::BrowserError::PortTaken(supervisor_browser.config().port());
                            log::warn!("{error}: not using it");
                            host.publish_sign_in(BrowserSignInState::Failed(describe_browser_error(&error)));
                            continue;
                        }
                        log::info!("Chrome browser ready on port");
                        host.close_stale_guest_logins(&supervisor_browser);
                        if supervisor_browser.is_visible_managed() {
                            host.publish_sign_in(BrowserSignInState::AwaitingSignIn);
                        }
                        supervisor_notify.notify_waiters();
                    }
                }
            }
        });
        // Parking navigates over a raw CDP transport, so Chromium browsers only.
        if browser.bidi().is_none() && personal {
            let tab = Arc::new(linux_park::PersonalTab::new(browser.clone(), endpoint));
            crate::park_personal::spawn(park.clone(), tab, self.0.log.clone());
        } else if browser.bidi().is_none() {
            let host = self.clone();
            let on_guest_tenant = move || host.guest_session_tenant().is_some();
            #[cfg(target_os = "macos")]
            crate::mac_open_browser::spawn(browser.clone(), self.0.log.clone());
            linux_park::spawn(park.clone(), browser.clone(), endpoint, on_guest_tenant);
        }
        if !personal {
            let host = self.clone();
            let on_guest_tenant = move || host.guest_session_tenant().is_some();
            linux_park::spawn_sleep(park.clone(), browser.clone(), personal, on_guest_tenant);
        }
        Arc::new(LinuxTransport::new(
            self.0.log.clone(),
            endpoint,
            browser,
            init_done_rx,
            headless_notify,
            park,
            expected_personal_account,
            (!personal).then_some(cached_user),
        ))
    }

    pub fn stop(&self) {
        let Some(browser) = self.browser() else {
            return;
        };
        let _ = app_base::runtime::handle().block_on(async move {
            let _ = tokio::time::timeout(STOP_TIMEOUT, browser.stop()).await;
        });
    }
}

impl crate::browser_control::BrowserControl for BrowserHost {
    fn stop(&self) {
        BrowserHost::stop(self);
    }

    fn restart_unresponsive(&self) {
        if let Some(browser) = self.browser() {
            browser.ask_restart();
        }
    }

    fn open_login_window(&self, force: bool) {
        self.request_login_window(force);
    }

    fn request_guest_sign_in(&self, tenant_id: &str) -> bool {
        BrowserHost::request_guest_sign_in(self, tenant_id)
    }

    fn personal_handoff_failed(&self) {
        self.0.personal_follow_retry.store(true, Ordering::SeqCst);
    }

    fn carry_personal_session(&self) -> session::BoxFuture<'_, ()> {
        let host = self.clone();
        Box::pin(async move {
            let live = Arc::new(CarryLive::default());
            let outcome =
                tokio::time::timeout(CARRY_TIMEOUT, host.carry_personal_session_now(live.clone()))
                    .await;
            if outcome.is_err() {
                host.0
                    .log
                    .record("browser_sign_in: personal session handoff timed out");
                let stopped = live.stop_personal(&host.0.log).await;
                if stopped {
                    host.restore_failed_carry(&live).await;
                } else if let Some(personal) = live.personal_browser() {
                    // The copy browser is still up, so restore on that instance instead of
                    // leaving a partial write in place.
                    let restored = host.restore_personal_cookies(&personal, &live).await;
                    let stopped = live.stop_personal(&host.0.log).await;
                    if stopped && !restored && !live.profile_existed.load(Ordering::SeqCst) {
                        live.discard_if_written(&host.0.log);
                    }
                }
            }
        })
    }
}

/// Personal browser started for one cookie copy, so a timeout can stop that same instance
/// instead of deleting the profile under a dropped writer.
#[derive(Default)]
struct CarryLive {
    personal: Mutex<Option<browser::Browser>>,
    profile: Mutex<Option<String>>,
    snapshot: Mutex<Option<serde_json::Value>>,
    wrote: AtomicBool,
    written_ok: AtomicBool,
    carried: AtomicBool,
    profile_existed: AtomicBool,
}

impl CarryLive {
    /// Stops the personal browser this copy started. The handle stays until the stop finishes, so a
    /// timeout during stop can try again instead of treating a missing handle as already stopped.
    async fn stop_personal(&self, log: &SessionDiagnostics) -> bool {
        let personal = self
            .personal
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let Some(personal) = personal else {
            return true;
        };
        let stopped = if personal.stop().await.is_ok() {
            true
        } else {
            match personal.stop_or_kill().await {
                Ok(()) => true,
                Err(error) => {
                    log.record(format!(
                        "browser_sign_in: personal profile still running after a failed session handoff: {error}"
                    ));
                    false
                }
            }
        };
        if stopped {
            self.personal
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
        }
        stopped
    }

    fn personal_browser(&self) -> Option<browser::Browser> {
        self.personal
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn discard_if_written(&self, log: &SessionDiagnostics) {
        if !self.wrote.load(Ordering::SeqCst)
            || self.written_ok.load(Ordering::SeqCst)
            || self.carried.load(Ordering::SeqCst)
        {
            return;
        }
        if let Some(profile) = self
            .profile
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        {
            discard_personal_profile(&profile, log);
        }
    }

    fn failed_write(&self) -> bool {
        self.wrote.load(Ordering::SeqCst)
            && !self.written_ok.load(Ordering::SeqCst)
            && !self.carried.load(Ordering::SeqCst)
    }
}

impl BrowserHost {
    /// Copies the Teams Free cookies from the work browser into the personal profile, so the
    /// relaunch does not ask for the same Microsoft sign-in again. The profiles themselves stay
    /// separate. A failed write restores the cookies the personal profile held before the copy.
    async fn carry_personal_session_now(&self, live: Arc<CarryLive>) {
        if self.0.context == TeamsContext::Personal {
            return;
        }
        let Some(work) = self.browser() else {
            return;
        };
        let expected = AccountContext::path(&self.0.account)
            .map(|path| AccountContext::load(&path).personal_account)
            .unwrap_or_default();
        if expected
            .as_deref()
            .map(str::trim)
            .is_none_or(|account| account.is_empty())
        {
            self.0.log.record(
                "browser_sign_in: Teams Free cookies stay put until the work profile names the handoff account",
            );
            return;
        }
        // The work browser may have just gone headless. Wait until that Teams Free page is
        // ready and still names the saved account; a different name stops the copy at once.
        loop {
            let report = work.personal_sign_in_report().await;
            if report.ready
                && session::personal_handoff::carry_session_for_account(
                    expected.as_deref(),
                    report.account.as_deref(),
                )
            {
                break;
            }
            if report.account.as_deref().is_some_and(|account| {
                !session::personal_handoff::carry_session_for_account(
                    expected.as_deref(),
                    Some(account),
                )
            }) {
                self.0.log.record(
                    "browser_sign_in: Teams Free cookies stay put until the work profile names the handoff account",
                );
                return;
            }
            tokio::time::sleep(CARRY_POLL).await;
        }
        let cookies = match work.cookies().await {
            Ok(cookies) => cookies,
            Err(error) => {
                self.0.log.record(format!(
                    "browser_sign_in: personal session cookies not read: {error}"
                ));
                return;
            }
        };
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let Some(params) = session::personal_handoff::personal_session_cookies(&cookies, now_secs)
        else {
            self.0
                .log
                .record("browser_sign_in: work browser had no Teams Free session to carry");
            return;
        };
        let count = params["cookies"].as_array().map_or(0, Vec::len);
        let Some(config) = account_browser_config(&self.0.account, TeamsContext::Personal) else {
            return;
        };
        let profile = config.profile.clone();
        live.profile_existed
            .store(Path::new(&profile).exists(), Ordering::SeqCst);
        let personal = browser::Browser::with_apps(config, &browser::PERSONAL_APPS);
        *live
            .profile
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(profile.clone());
        *live
            .personal
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(personal.clone());
        if let Err(error) = personal.ensure_running().await {
            self.0.log.record(format!(
                "browser_sign_in: personal profile not started for the session handoff: {error}"
            ));
            live.stop_personal(&self.0.log).await;
            return;
        }
        match personal.cookies().await {
            Ok(snapshot) => {
                *live
                    .snapshot
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = Some(snapshot);
            }
            Err(error) => {
                self.0.log.record(format!(
                    "browser_sign_in: personal profile cookies not read before the session handoff: {error}"
                ));
                live.stop_personal(&self.0.log).await;
                return;
            }
        }
        // Mark the write before `set_cookies`: a timeout in that call can still leave cookies.
        live.wrote.store(true, Ordering::SeqCst);
        let written = personal.set_cookies(params).await;
        if written.is_ok() {
            live.written_ok.store(true, Ordering::SeqCst);
        }
        if written.is_err() {
            let restored = self.restore_personal_cookies(&personal, &live).await;
            let stopped = live.stop_personal(&self.0.log).await;
            match written {
                Err(error) => {
                    self.0.log.record(format!(
                        "browser_sign_in: personal session handoff failed: {error}"
                    ));
                }
                Ok(()) => {}
            }
            if stopped && !restored && !live.profile_existed.load(Ordering::SeqCst) {
                live.discard_if_written(&self.0.log);
            }
            return;
        }
        let stopped = live.stop_personal(&self.0.log).await;
        match (written, stopped) {
            (Ok(()), true) => {
                live.carried.store(true, Ordering::SeqCst);
                self.0.log.record(format!(
                    "browser_sign_in: carried {count} Teams Free cookies into the personal profile"
                ));
            }
            (_, false) => {
                self.0.log.record(
                    "browser_sign_in: personal session handoff left the profile in place because the browser did not stop",
                );
            }
            (Err(_), true) => {}
        }
    }

    /// Puts the personal profile cookies back after a failed copy. A profile this copy created
    /// is dropped only when that restore cannot run.
    async fn restore_failed_carry(&self, live: &CarryLive) {
        if !live.failed_write() {
            return;
        }
        let Some(config) = account_browser_config(&self.0.account, TeamsContext::Personal) else {
            if !live.profile_existed.load(Ordering::SeqCst) {
                live.discard_if_written(&self.0.log);
            }
            return;
        };
        let personal = browser::Browser::with_apps(config, &browser::PERSONAL_APPS);
        *live
            .personal
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(personal.clone());
        if personal.ensure_running().await.is_err() {
            if !live.profile_existed.load(Ordering::SeqCst) {
                live.discard_if_written(&self.0.log);
            }
            return;
        }
        let mut restored = self.restore_personal_cookies(&personal, live).await;
        if !restored {
            restored = self.restore_personal_cookies(&personal, live).await;
        }
        let stopped = live.stop_personal(&self.0.log).await;
        if stopped && !restored && !live.profile_existed.load(Ordering::SeqCst) {
            live.discard_if_written(&self.0.log);
        }
    }

    async fn restore_personal_cookies(
        &self,
        personal: &browser::Browser,
        live: &CarryLive,
    ) -> bool {
        let Some(before) = live
            .snapshot
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        else {
            return false;
        };
        let Ok(after) = personal.cookies().await else {
            return false;
        };
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let Some(params) = session::personal_handoff::cookies_restored_after_failed_carry(
            &before, &after, now_secs,
        ) else {
            return before["cookies"].is_array();
        };
        personal.set_cookies(params).await.is_ok()
    }
}

/// Drops a personal profile that received a partial or unverified cookie copy, so the next
/// start asks to sign in instead of reusing a half-written Microsoft session.
fn discard_personal_profile(profile: &str, log: &SessionDiagnostics) {
    if let Err(error) = std::fs::remove_dir_all(profile)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log.record(format!(
            "browser_sign_in: personal profile not cleared after a failed session handoff: {error}"
        ));
    }
}

fn is_guest_upn(value: &str) -> bool {
    value.to_ascii_lowercase().contains("#ext#@")
}

/// Whose sign-in the Teams start URLs name: the account the app is signed in as. Until the first
/// sign-in it is the email typed at the cold-start prompt, so Microsoft does not ask for it again.
/// A cache that knows its user means the app has signed in, perhaps as another account, and a
/// cache that cannot be read may know one: both name nobody rather than the typed email.
fn login_hint<E>(
    meta: &impl Fn(&str) -> Result<Option<String>, E>,
    typed_email: &TypedEmail,
) -> Option<String> {
    let known = |key: &str| meta(key).map(|value| value.filter(|value| !value.is_empty()));
    let upn = known(META_UPN).ok().flatten();
    if upn.as_deref().is_some_and(|name| !is_guest_upn(name)) {
        return upn;
    }
    match known(META_EMAIL) {
        Ok(Some(email)) => return (!is_guest_upn(&email)).then_some(email),
        // A guest UPN identifies a known account, even if its mailbox is missing.
        Ok(None) if upn.is_some() => return None,
        Ok(None) => {}
        Err(_) => return None,
    }
    match known(META_USER_ID) {
        Ok(None) => typed_email.get(),
        Ok(Some(_)) | Err(_) => None,
    }
}

/// Whose sign-in a start without a browser names, by the same rules.
#[cfg(target_os = "macos")]
pub fn start_hint(
    account: &Account,
    context: TeamsContext,
    store: Arc<store::Store>,
    in_guest_org: bool,
) -> Arc<dyn Fn() -> Option<String> + Send + Sync> {
    let path = AccountContext::path(account);
    if context == TeamsContext::Personal {
        let context = path.map(|path| AccountContext::load(&path));
        return Arc::new(move || {
            let context = context.as_ref()?;
            state::personal_sync::login_hint(&store, context)
        });
    }
    let typed_email = TypedEmail::new(path, context, in_guest_org);
    Arc::new(move || login_hint(&|key: &str| store.meta(key), &typed_email))
}

/// How [`LinuxTransport::check`] treats a personal-account look after the browser answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PersonalCheckWait {
    Ready,
    Wait,
    LoginRequired,
}

fn personal_check_wait(
    check: session::PersonalAccountCheck,
    unverified_for: Option<Duration>,
) -> PersonalCheckWait {
    match check {
        session::PersonalAccountCheck::Match => PersonalCheckWait::Ready,
        session::PersonalAccountCheck::Mismatch => PersonalCheckWait::LoginRequired,
        session::PersonalAccountCheck::Unverified => {
            if unverified_for.is_some_and(|elapsed| elapsed >= STARTUP_WAIT) {
                PersonalCheckWait::LoginRequired
            } else {
                PersonalCheckWait::Wait
            }
        }
    }
}

/// The email typed at the cold-start prompt, for as long as it may name the sign-in.
struct TypedEmail {
    email: Mutex<Option<String>>,
    context_path: Option<PathBuf>,
}

impl TypedEmail {
    /// Empty outside the work path's home org: a personal start has its own rule
    /// (`personal_sync::login_hint`), and the app enters a guest org only after it has signed in.
    fn new(context_path: Option<PathBuf>, context: TeamsContext, in_guest_org: bool) -> TypedEmail {
        let context_path = context_path.filter(|_| context == TeamsContext::Work && !in_guest_org);
        let email = context_path.as_deref().and_then(|path| {
            let account_context = AccountContext::load(path);
            account_context.typed_email().map(str::to_owned)
        });
        TypedEmail {
            email: Mutex::new(email),
            context_path,
        }
    }

    fn get(&self) -> Option<String> {
        self.email.lock().ok().and_then(|email| email.clone())
    }

    /// A finished sign-in may have ended in another account. This run forgets the email even
    /// when the file cannot be written; the next start then reads it once more.
    fn forget(&self) {
        self.forget_with(AccountContext::forget_typed_email);
    }

    fn forget_with(&self, forget_in_file: impl FnOnce(&Path) -> std::io::Result<()>) {
        let held = self.email.lock().ok().and_then(|mut email| email.take());
        if held.is_some()
            && let Some(path) = self.context_path.as_deref()
            && let Err(error) = forget_in_file(path)
        {
            log::warn!("Could not forget the email typed at the first start: {error}");
        }
    }
}

/// Where the hidden browser opens after the sign-in window closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HideHeadless<'a> {
    Guest(&'a str),
    Parked,
    Teams,
}

fn hide_headless(guest: Option<&str>, personal: bool, behind_mcas: bool) -> HideHeadless<'_> {
    if let Some(realm) = guest {
        HideHeadless::Guest(realm)
    } else if personal || behind_mcas {
        HideHeadless::Teams
    } else {
        HideHeadless::Parked
    }
}

/// One look at the visible sign-in window: whether it may hide now. A ready session has signed
/// in, so the typed email goes at the first one. The window may be closed, or the app quit,
/// before the session has been ready long enough to hide the window.
fn sign_in_window_step(
    tracker: &mut HideAfterLogin,
    typed_email: &TypedEmail,
    status: Option<&browser::Status>,
    session_ready: bool,
) -> bool {
    if session_ready {
        typed_email.forget();
    }
    tracker.step(status, session_ready)
}

/// A finished launch that is not showing a login window must not leave the
/// splash on "opening the browser". A visible window still waits for sign-in.
fn sign_in_after_browser_ready(visible_login: bool) -> BrowserSignInState {
    if visible_login {
        BrowserSignInState::AwaitingSignIn
    } else {
        BrowserSignInState::Idle
    }
}

fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// Opens the visible sign-in window. A browser that did not come up gets one more start after
/// the old one is killed. When that fails too, the hidden browser starts again: without it the
/// app has no Teams tab at all and waits minutes for the next sign-in prompt, while the
/// banner's sign-in action can still open the window.
async fn open_login_window(
    browser: &browser::Browser,
    log: &SessionDiagnostics,
) -> Result<(), browser::BrowserError> {
    let Err(first) = browser.login_window().await else {
        return Ok(());
    };
    log.record(format!(
        "browser_sign_in: window did not open ({first}), trying again"
    ));
    let _ = browser.stop_or_kill().await;
    let Err(second) = browser.login_window().await else {
        return Ok(());
    };
    log.record(format!(
        "browser_sign_in: window did not open again ({second}), back to the hidden browser"
    ));
    let _ = browser.stop_or_kill().await;
    if let Err(error) = browser.headless().await {
        log.record(format!(
            "browser_sign_in: hidden browser did not start: {error}"
        ));
    }
    Err(second)
}

/// The banner's Sign in while the window is open: it may be hidden behind other windows.
fn bring_login_window_forward(browser: browser::Browser, log: SessionDiagnostics) {
    app_base::runtime::handle().spawn(async move {
        let pid = browser.show_login_window().await;
        log.record(format!(
            "browser_sign_in: bring the open window forward (pid {pid:?})"
        ));
        #[cfg(target_os = "macos")]
        raise_browser_app(pid);
    });
}

/// macOS keeps another app's window behind ours until that app is activated.
#[cfg(target_os = "macos")]
fn raise_browser_app(pid: Option<u32>) {
    let Some(pid) = pid else {
        return;
    };
    let raised = app_base::window_focus::activate_process(pid);
    if !raised {
        log::warn!("could not bring the sign-in browser to the front");
    }
}

/// `Some(Opening)` means start the visible window. `None` means leave it alone.
fn login_launch_decision(
    current: LoginLaunch,
    visible: bool,
    busy: bool,
    force: bool,
) -> Option<LoginLaunch> {
    if visible || busy {
        return None;
    }
    match current {
        LoginLaunch::Opening => None,
        LoginLaunch::Shown if !force => None,
        LoginLaunch::Idle | LoginLaunch::Shown => Some(LoginLaunch::Opening),
    }
}

/// True when the status has a non-parked tab for either Teams or Personal (ADR 0031): one
/// managed browser serves exactly one of the two, so the hide-after-login tracker works the
/// same for both without caring which.
fn has_signed_in_app_tab(tabs: &[browser::Tab]) -> bool {
    tabs.iter().any(|tab| {
        matches!(
            tab.app,
            Some(browser::App::Teams) | Some(browser::App::Personal)
        ) && !tab.parked
    })
}

/// Compares the account saved at the handoff with the personal profile the browser holds.
/// Missing page metadata stays unverified instead of being treated as the expected account.
async fn personal_profile_check(
    browser: &browser::Browser,
    expected: Option<&str>,
) -> session::PersonalAccountCheck {
    let Some(expected) = expected
        .map(str::trim)
        .filter(|expected| !expected.is_empty())
    else {
        return session::PersonalAccountCheck::Match;
    };
    let sign_in = browser.personal_sign_in_report().await;
    session::check_personal_account(Some(expected), &sign_in)
}

/// The Teams Free tab to follow when the visible work window has no ready work session and no
/// sign-in page open: the sign-in ended on a personal Microsoft account (ADR 0031). The caller
/// checks the tab's token and waits for [`HIDE_STABLE_CHECKS`] stable polls.
fn personal_follow_candidate<'a>(
    personal: bool,
    guest: Option<&str>,
    status: Option<&'a browser::Status>,
    session_ready: bool,
) -> Option<&'a browser::Tab> {
    if personal || guest.is_some() || session_ready {
        return None;
    }
    let status = status?;
    if !status.running
        || status.mode != browser::Mode::Visible
        || status.login_state != browser::LoginState::NotRequired
    {
        return None;
    }
    status.personal_only_tab()
}

#[derive(Default)]
struct PersonalFollow {
    stable: u32,
    account: Option<String>,
    sent: bool,
}

impl PersonalFollow {
    fn sent(&self) -> bool {
        self.sent
    }

    fn reset(&mut self) {
        self.stable = 0;
        self.account = None;
    }

    /// The handoff was rejected before it committed; allow a later visible sign-in to offer it
    /// again.
    fn rejected(&mut self) {
        self.sent = false;
        self.reset();
    }

    /// Counts consecutive eligible polls. Returns the account name to save once the follow
    /// fires, or `None` while it is still waiting or already sent.
    fn step(&mut self, sign_in: &browser::PersonalSignIn) -> Option<String> {
        if self.sent {
            return None;
        }
        let account = sign_in
            .account
            .as_ref()
            .filter(|account| !account.trim().is_empty());
        let Some(account) = account.filter(|_| sign_in.ready) else {
            self.reset();
            return None;
        };
        if self
            .account
            .as_deref()
            .is_some_and(|previous| !session::personal_accounts_match(previous, account))
        {
            self.stable = 0;
        }
        self.account = Some(account.clone());
        self.stable += 1;
        if self.stable >= HIDE_STABLE_CHECKS {
            self.sent = true;
            self.stable = 0;
            return Some(account.clone());
        }
        None
    }
}

#[derive(Default)]
struct HideAfterLogin {
    stable: u32,
}

impl HideAfterLogin {
    fn reset(&mut self) {
        self.stable = 0;
    }

    fn step(&mut self, status: Option<&browser::Status>, session_ready: bool) -> bool {
        let Some(status) = status else {
            self.stable = 0;
            return false;
        };
        if !status.running || status.mode != browser::Mode::Visible {
            self.reset();
            return false;
        }
        let teams_loaded = status.login_state == browser::LoginState::NotRequired
            && has_signed_in_app_tab(&status.tabs);
        if !teams_loaded || !session_ready {
            self.stable = 0;
            return false;
        }
        self.stable += 1;
        if self.stable >= HIDE_STABLE_CHECKS {
            self.reset();
            return true;
        }
        false
    }
}

fn account_config(
    config: browser::Config,
    account: &Account,
    context: TeamsContext,
) -> browser::Config {
    let name = match config.engine {
        browser::Engine::Chromium => context.chrome_profile_name(),
        browser::Engine::Firefox => context.firefox_profile_name(),
    };
    config.with_profile_name(&account.scoped(name))
}

fn with_own_port(
    account: &Account,
    config: browser::Config,
    candidates: &[u16],
) -> browser::Config {
    if !config.listens_on_port() || config.debug_port_requested() {
        // On the debugging pipe each account's browser is reached through its own pipe: no
        // port to share out, and none to probe. A port a developer asked for stays theirs.
        return config;
    }
    if let Some(port) = browser::firefox_port(&config) {
        return config.with_port(port);
    }
    let launcher = browser::SystemLauncher::new(config.clone());
    let fallbacks = account.fallback_ports(browser::DEFAULT_PORT);
    let port = browser::own_port_with_fallbacks(&launcher, candidates, &fallbacks)
        .unwrap_or(candidates[0]);
    config.with_port(port)
}

/// This account's sign-in browser for `context`: its own profile and the port it runs on.
pub(crate) fn account_browser_config(
    account: &Account,
    context: TeamsContext,
) -> Option<browser::Config> {
    let config = browser::Config::detect().ok()?;
    let candidates = account.port_candidates(browser::DEFAULT_PORT);
    Some(with_own_port(
        account,
        account_config(config, account, context),
        &candidates,
    ))
}

fn endpoint(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

struct LinuxTransport {
    log: SessionDiagnostics,
    inner: Arc<dyn session::Transport>,
    browser: browser::Browser,
    init_done: watch::Receiver<bool>,
    headless_notify: Arc<Notify>,
    park: Arc<session::ParkClock>,
    expected_personal_account: Option<String>,
    expected_user: Option<session::ExpectedUser>,
}

impl LinuxTransport {
    fn new(
        log: SessionDiagnostics,
        endpoint: &str,
        browser: browser::Browser,
        init_done: watch::Receiver<bool>,
        headless_notify: Arc<Notify>,
        park: Arc<session::ParkClock>,
        expected_personal_account: Option<String>,
        expected_user: Option<session::ExpectedUser>,
    ) -> Self {
        LinuxTransport {
            log,
            inner: browser::session_transport(&browser, endpoint),
            browser,
            init_done,
            headless_notify,
            park,
            expected_personal_account,
            expected_user,
        }
    }

    async fn personal_account_check(&self) -> session::PersonalAccountCheck {
        let check =
            personal_profile_check(&self.browser, self.expected_personal_account.as_deref()).await;
        match check {
            session::PersonalAccountCheck::Match => {}
            session::PersonalAccountCheck::Mismatch => self.log.record(
                "browser_sign_in: the Teams Free profile is signed in to a different Microsoft account",
            ),
            session::PersonalAccountCheck::Unverified => {}
        }
        check
    }

    async fn wait_if_busy(&self) {
        let deadline = tokio::time::Instant::now() + RELAUNCH_WAIT;
        while self.browser.is_busy() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(POLL_STEP).await;
        }
    }

    async fn refuse_another_browser(&self) -> session::Result<()> {
        if !self.browser.port_taken().await {
            return Ok(());
        }
        let port = self.browser.config().port();
        Err(session::Error::NoBrowser {
            endpoint: format!("127.0.0.1:{port}"),
            reason: browser::BrowserError::PortTaken(port).to_string(),
        })
    }

    async fn wake_if_asleep(&self, parked: bool) -> session::Result<()> {
        if !self.browser.is_asleep() {
            return Ok(());
        }
        self.browser
            .wake_from_sleep(parked)
            .await
            .map_err(|error| session::Error::NoBrowser {
                endpoint: format!("127.0.0.1:{}", self.browser.config().port()),
                reason: error.to_string(),
            })
    }
}

impl session::Transport for LinuxTransport {
    fn expected_user(&self) -> Option<String> {
        self.expected_user.as_ref().and_then(|user| user())
    }

    fn supports_cdp(&self) -> bool {
        self.inner.supports_cdp()
    }

    fn supports_cookie_storage(&self) -> bool {
        self.inner.supports_cookie_storage()
    }

    fn personal_account(&self) -> session::BoxFuture<'_, Option<String>> {
        Box::pin(async move { self.browser.personal_account().await })
    }

    fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
        Box::pin(async move {
            let mut init_done = self.init_done.clone();
            let _ = tokio::time::timeout(STARTUP_WAIT, init_done.wait_for(|done| *done)).await;
            if self.browser.is_asleep() {
                let profile = std::path::Path::new(&self.browser.config().profile);
                if profile.exists() {
                    return Ok(());
                }
                return Err(session::Error::NoBrowser {
                    endpoint: format!("127.0.0.1:{}", self.browser.config().port()),
                    reason: "the sleeping browser profile is missing".into(),
                });
            }
            let mut down_since: Option<tokio::time::Instant> = None;
            let mut unverified_since: Option<tokio::time::Instant> = None;
            let mut logged_unverified = false;
            loop {
                self.refuse_another_browser().await?;
                let busy = self.browser.is_busy();
                let visible_login = self.browser.is_visible_managed();
                if !busy && !visible_login && self.inner.check().await.is_ok() {
                    let check = self.personal_account_check().await;
                    let unverified_for = unverified_since.map(|started| started.elapsed());
                    match personal_check_wait(check, unverified_for) {
                        PersonalCheckWait::Ready => return Ok(()),
                        PersonalCheckWait::LoginRequired
                            if check == session::PersonalAccountCheck::Mismatch =>
                        {
                            return Err(session::Error::LoginRequired(
                                "the Teams Free profile is signed in to a different Microsoft account"
                                    .into(),
                            ));
                        }
                        PersonalCheckWait::LoginRequired => {
                            return Err(session::Error::LoginRequired(
                                "the Teams Free profile could not verify the expected Microsoft account"
                                    .into(),
                            ));
                        }
                        PersonalCheckWait::Wait => {
                            if !logged_unverified {
                                self.log.record(
                                    "browser_sign_in: the Teams Free profile could not verify the expected Microsoft account",
                                );
                                logged_unverified = true;
                            }
                            unverified_since.get_or_insert_with(tokio::time::Instant::now);
                            tokio::time::sleep(CHECK_WAIT).await;
                            continue;
                        }
                    }
                }
                unverified_since = None;
                logged_unverified = false;
                if visible_login && (busy || self.browser.is_running().await) {
                    down_since = None;
                    tokio::select! {
                        _ = self.headless_notify.notified() => {}
                        _ = tokio::time::sleep(CHECK_WAIT) => {}
                    }
                    continue;
                }
                let started = *down_since.get_or_insert_with(tokio::time::Instant::now);
                if started.elapsed() >= STARTUP_WAIT {
                    return self.inner.check().await;
                }
                tokio::time::sleep(CHECK_WAIT).await;
            }
        })
    }

    fn open(
        &self,
        app: session::App,
        with_events: bool,
    ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
        Box::pin(async move {
            self.wait_if_busy().await;
            self.refuse_another_browser().await?;
            if self.browser.is_visible_managed() {
                return Ok(None);
            }
            // Parked wake: token lookup on robots.txt. MCAS cannot use the park page.
            self.wake_if_asleep(!self.browser.behind_mcas()).await?;
            self.park.touch();
            self.inner.open(app, with_events).await
        })
    }

    fn wake(&self, app: session::App) -> session::BoxFuture<'_, session::Result<()>> {
        Box::pin(async move {
            self.wait_if_busy().await;
            self.refuse_another_browser().await?;
            if self.browser.is_visible_managed() {
                return Ok(());
            }
            self.wake_if_asleep(false).await?;
            self.park.touch();
            self.inner.wake(app).await
        })
    }

    fn diagnose(
        &self,
        apps: &'static [session::App],
    ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
        Box::pin(async move {
            self.wait_if_busy().await;
            self.refuse_another_browser().await?;
            if self.browser.is_visible_managed() {
                return Ok(session::Diagnosis {
                    login_pending: true,
                    app_tab_open: false,
                });
            }
            if self.browser.is_asleep() {
                return Ok(session::Diagnosis {
                    login_pending: false,
                    app_tab_open: true,
                });
            }
            let diagnosis = self.inner.diagnose(apps).await?;
            if diagnosis.login_pending || diagnosis.app_tab_open {
                return Ok(diagnosis);
            }
            let sign_in_pending = self
                .browser
                .status()
                .await
                .is_ok_and(|status| status.login_state == browser::LoginState::Required);
            Ok(session::Diagnosis {
                login_pending: sign_in_pending,
                ..diagnosis
            })
        })
    }

    fn lease_page(&self, app: session::App) -> session::BoxFuture<'_, Option<session::PageLease>> {
        Box::pin(async move {
            match app {
                session::App::Personal => Some(self.park.lease().await),
                session::App::Teams => None,
            }
        })
    }

    fn hold(&self, app: session::App, held: bool) {
        if !held && app == session::App::Personal {
            // What ends a call would still run in the page, so the quiet period starts first.
            self.park.touch();
        }
        self.park.hold(held);
        self.inner.hold(app, held)
    }

    fn resting(&self) -> bool {
        self.browser.is_asleep()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(app: Option<browser::App>, login: bool, parked: bool) -> browser::Tab {
        browser::Tab {
            id: "1".into(),
            app,
            host: Some("teams.cloud.microsoft".into()),
            login,
            parked,
            web: true,
            secure: true,
        }
    }

    fn status(
        mode: browser::Mode,
        login_state: browser::LoginState,
        tabs: Vec<browser::Tab>,
    ) -> browser::Status {
        browser::Status {
            running: true,
            mode,
            tabs,
            login_state,
            sign_in_host: None,
        }
    }

    fn hint(cache: &[(&str, &str)], typed_email: &TypedEmail) -> Option<String> {
        let meta = |key: &str| {
            let found = cache.iter().find(|(name, _)| *name == key);
            Ok::<_, ()>(found.map(|(_, value)| (*value).to_owned()))
        };
        login_hint(&meta, typed_email)
    }

    fn typed_context() -> AccountContext {
        AccountContext {
            context: TeamsContext::Work,
            account_key: "ada@contoso.example".to_owned(),
            personal_account: None,
        }
    }

    #[test]
    fn guest_sign_in_uses_only_the_guests_mailbox() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("account-context.json");
        typed_context().save(&path).unwrap();
        let typed = TypedEmail::new(Some(path), TeamsContext::Work, false);
        for upn in [
            "guest_other.example#EXT#@org.example",
            "guest_other.example#ext#@org.example",
        ] {
            assert_eq!(
                hint(
                    &[(META_UPN, upn), (META_EMAIL, "guest@other.example")],
                    &typed
                )
                .as_deref(),
                Some("guest@other.example")
            );
            assert_eq!(hint(&[(META_UPN, upn)], &typed), None);
            assert_eq!(hint(&[(META_UPN, upn), (META_EMAIL, upn)], &typed), None);
        }
    }

    #[test]
    fn the_typed_email_names_the_sign_in_until_the_cache_knows_its_user() {
        let folder = tempfile::tempdir().unwrap();
        let context_path = folder.path().join("account-context.json");
        typed_context().save(&context_path).unwrap();
        let typed_email = |context, in_guest_org| {
            TypedEmail::new(Some(context_path.clone()), context, in_guest_org)
        };
        let work = typed_email(TeamsContext::Work, false);

        assert_eq!(hint(&[], &work).as_deref(), Some("ada@contoso.example"));
        assert_eq!(hint(&[(META_USER_ID, "user-ada")], &work), None);
        assert_eq!(
            hint(&[(META_EMAIL, "")], &work).as_deref(),
            Some("ada@contoso.example")
        );
        assert_eq!(
            hint(&[(META_EMAIL, "grace@contoso.example")], &work).as_deref(),
            Some("grace@contoso.example")
        );
        assert_eq!(
            hint(
                &[
                    (META_EMAIL, "grace.hopper@contoso.example"),
                    (META_UPN, "ghopper@contoso.example"),
                ],
                &work
            )
            .as_deref(),
            Some("ghopper@contoso.example")
        );
        assert_eq!(
            hint(
                &[(META_EMAIL, "grace.hopper@contoso.example"), (META_UPN, ""),],
                &work
            )
            .as_deref(),
            Some("grace.hopper@contoso.example")
        );
        assert_eq!(hint(&[], &typed_email(TeamsContext::Work, true)), None);
        assert_eq!(hint(&[], &typed_email(TeamsContext::Personal, false)), None);
        assert_eq!(
            hint(&[], &TypedEmail::new(None, TeamsContext::Work, false)),
            None
        );
    }

    #[test]
    fn unverified_waits_until_startup_wait_and_mismatch_stops_at_once() {
        use session::PersonalAccountCheck::{Match, Mismatch, Unverified};
        assert_eq!(personal_check_wait(Match, None), PersonalCheckWait::Ready);
        assert_eq!(
            personal_check_wait(Mismatch, None),
            PersonalCheckWait::LoginRequired
        );
        assert_eq!(
            personal_check_wait(Unverified, None),
            PersonalCheckWait::Wait
        );
        assert_eq!(
            personal_check_wait(Unverified, Some(STARTUP_WAIT - Duration::from_millis(1))),
            PersonalCheckWait::Wait
        );
        assert_eq!(
            personal_check_wait(Unverified, Some(STARTUP_WAIT)),
            PersonalCheckWait::LoginRequired
        );
    }

    #[test]
    fn a_cache_that_cannot_be_read_names_nobody() {
        let folder = tempfile::tempdir().unwrap();
        let context_path = folder.path().join("account-context.json");
        typed_context().save(&context_path).unwrap();
        let typed_email = TypedEmail::new(Some(context_path), TeamsContext::Work, false);

        let unreadable = |_: &str| Err::<Option<String>, ()>(());
        assert_eq!(login_hint(&unreadable, &typed_email), None);
        let only_the_email_reads = |key: &str| match key {
            META_EMAIL => Ok::<Option<String>, ()>(None),
            _ => Err(()),
        };
        assert_eq!(login_hint(&only_the_email_reads, &typed_email), None);
        assert_eq!(typed_email.get().as_deref(), Some("ada@contoso.example"));
    }

    #[test]
    fn a_finished_sign_in_forgets_the_typed_email_even_when_the_file_stays() {
        let folder = tempfile::tempdir().unwrap();
        let context_path = folder.path().join("account-context.json");
        typed_context().save(&context_path).unwrap();
        let typed_email = || TypedEmail::new(Some(context_path.clone()), TeamsContext::Work, false);

        let unwritable = typed_email();
        unwritable.forget_with(|_| Err(std::io::Error::other("read-only")));
        assert_eq!(hint(&[], &unwritable), None);

        // The next start reads the email once more, until a write lands.
        let next_start = typed_email();
        assert_eq!(
            hint(&[], &next_start).as_deref(),
            Some("ada@contoso.example")
        );
        next_start.forget();
        assert_eq!(hint(&[], &next_start), None);
        assert_eq!(hint(&[], &typed_email()), None);
        assert_eq!(
            AccountContext::load(&context_path),
            AccountContext {
                context: TeamsContext::Work,
                account_key: String::new(),
                personal_account: None,
            }
        );
    }

    #[test]
    fn going_online_forgets_the_typed_email() {
        let folder = tempfile::tempdir().unwrap();
        let context_path = folder.path().join("account-context.json");
        typed_context().save(&context_path).unwrap();
        let typed_email = TypedEmail::new(Some(context_path.clone()), TeamsContext::Work, false);
        let (ui_events, _ui_events) = mpsc::unbounded_channel();
        let host = BrowserHost::with_typed_email(
            Account::default(),
            SessionDiagnostics::default(),
            TeamsContext::Work,
            ui_events,
            Vec::new(),
            typed_email,
            None,
        );
        assert_eq!(
            host.0.typed_email.get().as_deref(),
            Some("ada@contoso.example")
        );

        host.note_backend_event(&BackendEvent::Connection(
            crate::backend::ConnectionState::Online,
        ));
        assert_eq!(host.0.typed_email.get(), None);
        assert_eq!(AccountContext::load(&context_path).typed_email(), None);
    }

    #[test]
    fn the_first_ready_session_forgets_the_typed_email_before_the_window_hides() {
        let folder = tempfile::tempdir().unwrap();
        let context_path = folder.path().join("account-context.json");
        typed_context().save(&context_path).unwrap();
        let typed_email = TypedEmail::new(Some(context_path.clone()), TeamsContext::Work, false);
        let mut tracker = HideAfterLogin::default();
        let login = status(
            browser::Mode::Visible,
            browser::LoginState::Required,
            vec![tab(None, true, false)],
        );
        let teams = status(
            browser::Mode::Visible,
            browser::LoginState::NotRequired,
            vec![tab(Some(browser::App::Teams), false, false)],
        );

        // A window closed without a sign-in keeps the email for the next try.
        assert!(!sign_in_window_step(
            &mut tracker,
            &typed_email,
            Some(&login),
            false
        ));
        assert!(!sign_in_window_step(
            &mut tracker,
            &typed_email,
            None,
            false
        ));
        assert_eq!(typed_email.get().as_deref(), Some("ada@contoso.example"));

        // Signed in, and the window is gone before it was ready long enough to hide.
        assert!(!sign_in_window_step(
            &mut tracker,
            &typed_email,
            Some(&teams),
            true
        ));
        assert!(!sign_in_window_step(
            &mut tracker,
            &typed_email,
            None,
            false
        ));
        assert_eq!(typed_email.get(), None);
        assert_eq!(AccountContext::load(&context_path).typed_email(), None);
    }

    #[test]
    fn has_signed_in_app_tab_accepts_teams_or_personal_but_not_parked_or_login_tabs() {
        assert!(has_signed_in_app_tab(&[tab(
            Some(browser::App::Teams),
            false,
            false
        )]));
        assert!(has_signed_in_app_tab(&[tab(
            Some(browser::App::Personal),
            false,
            false
        )]));
        assert!(!has_signed_in_app_tab(&[tab(
            Some(browser::App::Teams),
            false,
            true
        )]));
        assert!(!has_signed_in_app_tab(&[tab(None, true, false)]));
        assert!(!has_signed_in_app_tab(&[]));
    }

    #[test]
    fn an_account_has_its_own_sign_in_profile_for_either_engine_and_context() {
        let to_local = |path: &str| path.to_owned();
        let inputs = browser::ConfigInputs {
            windows_variables: Default::default(),
            linux_data_dir: Some("/data".into()),
            home_dir: None,
            to_local: &to_local,
        };
        let chromium =
            browser::Config::resolve(browser::Platform::Linux, browser::DEFAULT_PORT, &inputs)
                .unwrap();
        let mut firefox = chromium.clone();
        firefox.engine = browser::Engine::Firefox;
        for (config, account, context, profile) in [
            (
                &chromium,
                None,
                TeamsContext::Work,
                "/data/rusty-teams-chrome",
            ),
            (
                &chromium,
                Some("work"),
                TeamsContext::Work,
                "/data/rusty-teams-chrome-work",
            ),
            (
                &firefox,
                None,
                TeamsContext::Work,
                "/data/rusty-teams-firefox",
            ),
            (
                &firefox,
                Some("work"),
                TeamsContext::Work,
                "/data/rusty-teams-firefox-work",
            ),
            (
                &chromium,
                None,
                TeamsContext::Personal,
                "/data/rusty-teams-chrome-personal",
            ),
            (
                &chromium,
                Some("work"),
                TeamsContext::Personal,
                "/data/rusty-teams-chrome-personal-work",
            ),
            (
                &firefox,
                None,
                TeamsContext::Personal,
                "/data/rusty-teams-firefox-personal",
            ),
            (
                &firefox,
                Some("work"),
                TeamsContext::Personal,
                "/data/rusty-teams-firefox-personal-work",
            ),
        ] {
            let account = match account {
                Some(name) => Account::named(name).unwrap(),
                None => Account::default(),
            };
            let config = account_config(config.clone(), &account, context);
            assert_eq!(config.profile, profile);
            assert_eq!(
                config.mode_file,
                std::path::PathBuf::from(format!("{profile}.mode"))
            );
        }
    }

    #[test]
    fn login_launch_decision_opens_once_and_the_action_can_reopen() {
        assert_eq!(
            login_launch_decision(LoginLaunch::Idle, false, false, false),
            Some(LoginLaunch::Opening)
        );
        assert_eq!(
            login_launch_decision(LoginLaunch::Opening, false, false, true),
            None
        );
        assert_eq!(
            login_launch_decision(LoginLaunch::Shown, true, false, true),
            None
        );
        assert_eq!(
            login_launch_decision(LoginLaunch::Shown, false, false, false),
            None
        );
        assert_eq!(
            login_launch_decision(LoginLaunch::Shown, false, false, true),
            Some(LoginLaunch::Opening)
        );
        assert_eq!(
            login_launch_decision(LoginLaunch::Idle, false, true, true),
            None
        );
    }

    #[test]
    fn sign_in_after_browser_ready_is_idle_when_headless() {
        assert_eq!(sign_in_after_browser_ready(false), BrowserSignInState::Idle);
        assert_eq!(
            sign_in_after_browser_ready(true),
            BrowserSignInState::AwaitingSignIn
        );
    }

    #[test]
    fn waits_for_stable_msal_cache_before_hiding() {
        let mut tracker = HideAfterLogin::default();
        let login = status(
            browser::Mode::Visible,
            browser::LoginState::Required,
            vec![tab(None, true, false)],
        );
        assert!(!tracker.step(Some(&login), false));

        // OAuth redirected back to Teams, but MSAL has not saved tokens yet.
        let pre_token = status(
            browser::Mode::Visible,
            browser::LoginState::NotRequired,
            vec![tab(Some(browser::App::Teams), false, false)],
        );
        assert!(!tracker.step(Some(&pre_token), false));
        assert!(!tracker.step(Some(&pre_token), true));

        // Transient login/poll blip resets stability counter.
        assert!(!tracker.step(None, false));

        for _ in 0..HIDE_STABLE_CHECKS - 1 {
            assert!(!tracker.step(Some(&pre_token), true));
        }
        assert!(tracker.step(Some(&pre_token), true));
    }

    #[test]
    fn never_hides_when_login_tab_still_open() {
        let mut tracker = HideAfterLogin::default();
        let stuck_login = status(
            browser::Mode::Visible,
            browser::LoginState::Required,
            vec![
                tab(Some(browser::App::Teams), false, false),
                tab(None, true, false),
            ],
        );
        for _ in 0..HIDE_STABLE_CHECKS + 2 {
            assert!(!tracker.step(Some(&stuck_login), true));
        }
    }

    #[test]
    fn follows_teams_free_only_without_a_ready_work_session_or_login_page() {
        let personal = status(
            browser::Mode::Visible,
            browser::LoginState::NotRequired,
            vec![tab(Some(browser::App::Personal), false, false)],
        );
        assert!(personal_follow_candidate(false, None, Some(&personal), false).is_some());
        // A ready work session wins over a leftover personal tab.
        assert!(personal_follow_candidate(false, None, Some(&personal), true).is_none());
        // The personal window never follows itself into another relaunch.
        assert!(personal_follow_candidate(true, None, Some(&personal), false).is_none());
        // A guest sign-in belongs to that tenant.
        assert!(personal_follow_candidate(false, Some("tenant"), Some(&personal), false).is_none());
        // A sign-in page still open means a sign-in is in flight.
        let login = status(
            browser::Mode::Visible,
            browser::LoginState::Required,
            vec![
                tab(Some(browser::App::Personal), false, false),
                tab(None, true, false),
            ],
        );
        assert!(personal_follow_candidate(false, None, Some(&login), false).is_none());
        // A work Teams tab is not a personal sign-in.
        let teams = status(
            browser::Mode::Visible,
            browser::LoginState::NotRequired,
            vec![
                tab(Some(browser::App::Teams), false, false),
                tab(Some(browser::App::Personal), false, false),
            ],
        );
        assert!(personal_follow_candidate(false, None, Some(&teams), false).is_none());
        // Only the visible window follows.
        let headless = status(
            browser::Mode::Headless,
            browser::LoginState::NotRequired,
            vec![tab(Some(browser::App::Personal), false, false)],
        );
        assert!(personal_follow_candidate(false, None, Some(&headless), false).is_none());
        assert!(personal_follow_candidate(false, None, None, false).is_none());
    }

    #[test]
    fn a_personal_follow_fires_once_and_ignores_a_different_account() {
        let personal = |account: Option<&str>| browser::PersonalSignIn {
            ready: true,
            account: account.map(str::to_owned),
        };
        let mut follow = PersonalFollow::default();
        for _ in 0..HIDE_STABLE_CHECKS {
            assert_eq!(follow.step(&personal(None)), None);
        }
        for _ in 0..HIDE_STABLE_CHECKS - 1 {
            assert_eq!(follow.step(&personal(Some("ada@example.test"))), None);
        }
        // A different account while counting resets the stable streak and starts over.
        assert_eq!(follow.step(&personal(Some("grace@example.test"))), None);
        for _ in 0..HIDE_STABLE_CHECKS - 2 {
            assert_eq!(follow.step(&personal(Some("grace@example.test"))), None);
        }
        assert_eq!(
            follow.step(&personal(Some("grace@example.test"))),
            Some("grace@example.test".to_owned())
        );
        assert!(follow.sent());
        assert_eq!(follow.step(&personal(Some("grace@example.test"))), None);
        follow.rejected();
        for _ in 0..HIDE_STABLE_CHECKS - 1 {
            assert_eq!(follow.step(&personal(Some("grace@example.test"))), None);
        }
        assert_eq!(
            follow.step(&personal(Some("grace@example.test"))),
            Some("grace@example.test".to_owned())
        );
        assert!(session::personal_accounts_match(
            "Ada@Example.Test",
            "ada@example.test"
        ));
        assert!(!session::personal_accounts_match(
            "ada@example.test",
            "grace@example.test"
        ));
    }

    #[test]
    fn key_names_without_a_usable_token_keep_the_window_open() {
        let mut tracker = HideAfterLogin::default();
        let teams = status(
            browser::Mode::Visible,
            browser::LoginState::NotRequired,
            vec![tab(Some(browser::App::Teams), false, false)],
        );
        for _ in 0..HIDE_STABLE_CHECKS + 2 {
            assert!(!tracker.step(Some(&teams), false));
        }
    }

    #[test]
    fn hide_after_login_parks_work_and_keeps_guest_and_mcas_on_teams() {
        assert_eq!(hide_headless(None, false, false), HideHeadless::Parked);
        assert_eq!(hide_headless(None, true, false), HideHeadless::Teams);
        assert_eq!(hide_headless(None, false, true), HideHeadless::Teams);
        assert_eq!(
            hide_headless(Some("guest-tenant"), false, false),
            HideHeadless::Guest("guest-tenant")
        );
    }

    #[test]
    fn stop_timeout_covers_browser_shutdown() {
        let timeouts = browser::Timeouts::default();
        let worst_case = timeouts.msal_key + timeouts.profile_release + Duration::from_secs(3);
        assert!(STOP_TIMEOUT >= worst_case);
        // Firefox: MSAL key, then SIGTERM after QUIT_GRACE (5 s), then a moment to exit.
        let firefox = timeouts.msal_key + Duration::from_secs(5) + Duration::from_millis(500);
        assert!(STOP_TIMEOUT >= firefox);
    }
}
