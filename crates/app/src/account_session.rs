//! One Teams account's session: its context, orgs, cache, sign-in browser and backend, and how
//! it is handed to the window's `AppState`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use app_base::diagnostics::SessionDiagnostics;
use app_base::orgs::Orgs;
use app_base::user_activity;
use gpui_kit::*;
use state::presence_link;
use state::{account_context::AccountContext, account_context::TeamsContext};
use store::Store;
use store::account::Account;
use tokio::sync::mpsc;

use crate::Arguments;
use crate::app_state::{AppState, Mode, WebViewProfile};
use crate::backend::{self, BackendEvent};

#[cfg(windows)]
const WEBVIEW_FOLDER: &str = "WebView2";
#[cfg(windows)]
const PERSONAL_WEBVIEW_FOLDER: &str = "WebView2-personal";
#[cfg(windows)]
const DEMO_WEBVIEW_FOLDER: &str = "rusty-teams-demo-WebView2";
const STORE_OPEN_ATTEMPTS: u32 = 20;
const STORE_OPEN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

/// What every loaded account leaves behind when the app quits.
#[derive(Clone, Default)]
pub struct OnExit {
    presence: presence_link::Unregister,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    browsers: Arc<std::sync::Mutex<Vec<crate::linux_browser::BrowserHost>>>,
}

impl OnExit {
    /// Unregisters every account's presence endpoints.
    pub fn end_presence(&self, timeout: std::time::Duration) {
        self.presence.on_exit(timeout);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn stop_browsers(&self) {
        let browsers = match self.browsers.lock() {
            Ok(mut browsers) => std::mem::take(&mut *browsers),
            Err(_) => return,
        };
        for browser in browsers {
            browser.stop();
        }
    }
}

pub struct AccountSession {
    pub account: Account,
    pub mode: Mode,
    pub store: Arc<Store>,
    context: TeamsContext,
    orgs: Orgs,
    /// The guest org the window showed when the app last ran; the home org is always loaded first.
    start_org: Option<app_base::orgs::Org>,
    /// The account an automatic handoff expects the personal profile to be signed in with.
    personal_account: Option<String>,
    database: Option<PathBuf>,
    #[cfg(windows)]
    os_sso: bool,
    #[cfg(windows)]
    account_context: AccountContext,
    on_exit: OnExit,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    browser: Option<crate::linux_browser::BrowserHost>,
    /// The page inside the app. On macOS only without a browser, see `browser`.
    #[cfg(any(windows, target_os = "macos"))]
    webview: Option<Arc<webview::WebViewTransport>>,
    web_pages: Option<WebViewProfile>,
    diagnostics: SessionDiagnostics,
    events: Option<mpsc::UnboundedReceiver<BackendEvent>>,
}

/// The session's backend events on their way into the window's `AppState`.
pub struct SessionEvents {
    receiver: mpsc::UnboundedReceiver<BackendEvent>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    browser: Option<crate::linux_browser::BrowserHost>,
    #[cfg(any(windows, target_os = "macos"))]
    webview: Option<Arc<dyn crate::browser_control::BrowserControl>>,
    /// A guest org's events: the sign-in browser follows the home org, and only opens the
    /// guest org's own sign-in when Microsoft refuses it.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    guest: bool,
}

impl AccountSession {
    /// The theme, the devices and the rest of the app's settings live with the first account. What
    /// agents may do is every account's own.
    /// Before the state exists, which reads them.
    pub fn share_app_settings(&self, first: &Arc<Store>) {
        self.store.share_app_settings_with(first.clone());
    }

    /// Reads the account's context and orgs and opens its cache. Nothing connects yet.
    pub fn open(
        account: Account,
        arguments: &Arguments,
        on_exit: OnExit,
    ) -> store::Result<AccountSession> {
        // Cold start (ADR 0031): if there is neither a persisted account context nor an existing
        // Work browser profile (WebView2 folder on Windows, managed Chromium on Linux/macOS), ask
        // for an email before opening any browser/backend.
        let mut needs_email_prompt = false;
        let account_context = if arguments.demo {
            AccountContext {
                context: if arguments.demo_personal {
                    TeamsContext::Personal
                } else {
                    TeamsContext::Work
                },
                account_key: String::new(),
                personal_account: None,
            }
        } else if arguments.personal {
            state::account_context::adopt_personal(&account, "")
        } else if arguments.tenant.is_some() {
            AccountContext {
                context: TeamsContext::Work,
                account_key: String::new(),
                personal_account: None,
            }
        } else if arguments.external_browser() {
            // `--endpoint` and `--chrome-approval` drive a browser the app does not manage, so
            // there is no profile of ours to migrate from: assume work rather than ask for an
            // email an upgrade cannot answer (ADR 0031).
            state::account_context::load_or_assume_work_for_external_endpoint(&account)
        } else {
            match state::account_context::load_or_detect_existing(&account) {
                Some(account_context) => account_context,
                None => {
                    needs_email_prompt = true;
                    AccountContext::default()
                }
            }
        };
        let context = account_context.context;
        let personal_account = (context == TeamsContext::Personal)
            .then(|| account_context.personal_account.clone())
            .flatten();
        // A refused consumer token on the work path left the Windows account signed in the work
        // profile. Start without OS single sign-on and drop that profile once, so Microsoft's
        // account picker shows instead of the same silent sign-in (issue #350). The personal path
        // keeps both: there the personal account is the point, unless the email of one was typed,
        // which can be another than the Windows account.
        #[cfg(windows)]
        let refused =
            context == TeamsContext::Work && state::account_context::os_sso_refused(&account);
        #[cfg(windows)]
        let os_sso = arguments.demo
            || state::account_context::os_sso_wanted(&account)
                && match context {
                    TeamsContext::Personal => account_context.typed_email().is_none(),
                    TeamsContext::Work => !refused,
                };
        let folder = match arguments.database.as_deref() {
            Some(database) => database.parent().map(Path::to_path_buf),
            None => account.data_local_dir(),
        };
        let diagnostics = folder
            .filter(|folder| !arguments.demo && !folder.as_os_str().is_empty())
            .map(SessionDiagnostics::in_folder)
            .unwrap_or_default();
        #[cfg(windows)]
        if !arguments.demo
            && arguments.database.is_none()
            && !arguments.external_browser()
            && refused
            && !state::account_context::os_sso_profile_dropped(&account)
        {
            drop_work_profile(&account, &diagnostics);
        }
        let mode = Mode {
            demo: arguments.demo,
            read_only: arguments.read_only,
            no_window: arguments.no_window,
            demo_sync: arguments.demo_sync,
            context,
            needs_email_prompt,
            demo_downloads: true,
        };
        #[cfg(windows)]
        let web_pages = arguments.demo.then(|| WebViewProfile {
            user_data_folder: std::env::temp_dir().join(&*account.scoped(DEMO_WEBVIEW_FOLDER)),
            os_sso: true,
        });
        #[cfg(not(windows))]
        let web_pages = None;
        let mut orgs = if arguments.demo || context == TeamsContext::Personal {
            Orgs::default()
        } else {
            Orgs::path(&account)
                .map(|path| Orgs::load(&path))
                .unwrap_or_default()
        };
        // The email prompt compares the typed email with the account of the home org's cache.
        let primary_guest = arguments.tenant.clone().or_else(|| {
            orgs.list
                .iter()
                .all(|org| org.guest)
                .then(|| orgs.active_guest().map(|org| org.id.clone()))
                .flatten()
        });
        let start_org = if primary_guest.is_some() {
            None
        } else {
            orgs.active_guest().cloned().filter(|_| !needs_email_prompt)
        };
        if let Some(tenant_id) = primary_guest.as_deref() {
            if !orgs.list.iter().any(|org| org.id == tenant_id) {
                orgs.list.push(app_base::orgs::Org {
                    id: tenant_id.to_owned(),
                    name: tenant_id.to_owned(),
                    guest: true,
                    member: false,
                });
            }
            orgs.active = Some(tenant_id.to_owned());
        } else {
            orgs.active = None;
        }
        let store = if arguments.demo {
            let store = Store::open_in_memory().expect("in-memory store");
            if arguments.demo_personal {
                crate::demo::seed_personal(&store);
            } else {
                crate::demo::seed(&store);
            }
            store
        } else {
            let path = arguments.database.clone().unwrap_or_else(|| {
                let file = match context {
                    TeamsContext::Personal => account_context.database_file_name(),
                    TeamsContext::Work if primary_guest.is_some() => orgs.database_file(),
                    TeamsContext::Work => app_base::orgs::HOME_DATABASE.to_owned(),
                };
                data_path(&account, &file)
            });
            open_store_after_restart(&path, &account)?
        };
        Ok(AccountSession {
            account,
            mode,
            store: Arc::new(store),
            context,
            orgs,
            start_org,
            personal_account,
            database: arguments.database.clone(),
            #[cfg(windows)]
            os_sso,
            #[cfg(windows)]
            account_context,
            on_exit,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser: None,
            #[cfg(any(windows, target_os = "macos"))]
            webview: None,
            web_pages,
            diagnostics,
            events: None,
        })
    }

    /// Starts the sign-in browser and the backend. Not while the demo runs or the cold-start
    /// email prompt is up: nothing is known yet about which path (work/personal) to even try
    /// (ADR 0031).
    pub fn start(&mut self, arguments: &Arguments, user_input: &Arc<user_activity::UserInput>) {
        if self.mode.demo || self.mode.needs_email_prompt {
            return;
        }
        let (ui_events, receiver) = mpsc::unbounded_channel();
        let primary_guest = self
            .orgs
            .active_guest()
            .filter(|_| self.orgs.list.iter().all(|org| org.guest))
            .map(|org| org.id.clone());
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if !arguments.external_browser() && !browser::signs_in_inside_the_app() {
            let stale_guest_logins = match &self.start_org {
                Some(_) => Vec::new(),
                None => self
                    .orgs
                    .list
                    .iter()
                    .filter(|org| org.guest)
                    .map(|org| org.id.clone())
                    .collect(),
            };
            self.browser = Some(crate::linux_browser::BrowserHost::new(
                self.account.clone(),
                self.diagnostics.clone(),
                self.context,
                ui_events.clone(),
                stale_guest_logins,
                self.orgs.active_guest().is_some(),
                primary_guest.clone(),
            ));
            if let Ok(mut browsers) = self.on_exit.browsers.lock() {
                browsers.extend(self.browser.clone());
            }
        }
        let transport = self.transport(arguments);
        let mut backend_events = backend::start_with_context(
            self.account.clone(),
            self.store.clone(),
            transport,
            !arguments.read_only && !arguments.no_window && self.mode.capabilities().work_presence,
            if arguments.no_window {
                user_activity::nobody_there()
            } else {
                user_activity::track_presence(user_input.clone())
            },
            self.context,
            self.personal_account.clone(),
            arguments.tenant.clone().or(primary_guest),
            self.on_exit.presence.clone(),
            self.diagnostics.clone(),
        );
        app_base::runtime::handle().spawn(async move {
            while let Some(event) = backend_events.recv().await {
                if ui_events.send(event).is_err() {
                    break;
                }
            }
        });
        self.events = Some(receiver);
    }

    /// Names the account to the first page of a personal start (ADR 0031).
    #[cfg(windows)]
    fn login_hint(&self) -> Arc<dyn Fn() -> Option<String> + Send + Sync> {
        let (store, context) = (self.store.clone(), self.account_context.clone());
        Arc::new(move || state::personal_sync::login_hint(&store, &context))
    }

    #[cfg(windows)]
    fn transport(&mut self, arguments: &Arguments) -> Arc<dyn session::Transport> {
        if arguments.chrome_approval {
            return approval_transport(arguments, self.cached_user());
        }
        let Some(endpoint) = arguments.endpoint.as_deref() else {
            let webview_folder = match self.context {
                TeamsContext::Work => WEBVIEW_FOLDER,
                TeamsContext::Personal => PERSONAL_WEBVIEW_FOLDER,
            };
            let user_data_folder = match arguments.database.as_deref().and_then(Path::parent) {
                Some(directory) => directory.join(webview_folder),
                None => data_path(&self.account, webview_folder),
            };
            self.web_pages = Some(WebViewProfile {
                user_data_folder: user_data_folder.clone(),
                os_sso: self.os_sso,
            });
            let park_clock = self.park_clock();
            let transport = webview::start(webview::HostConfig {
                user_data_folder,
                os_sso: self.os_sso,
                login_hint: self.login_hint(),
                expected_user: (self.context == TeamsContext::Work).then(|| self.cached_user()),
                window_title: sign_in_title(),
                log: {
                    let log = self.diagnostics.clone();
                    Arc::new(move |line| log.record(line))
                },
                apps: match self.context {
                    TeamsContext::Work => &session::App::ALL,
                    TeamsContext::Personal => &session::App::PERSONAL,
                },
                park_clock: park_clock.clone(),
                runtime: app_base::runtime::handle(),
            });
            if let Some(clock) = park_clock {
                crate::park_personal::spawn(clock, transport.clone(), self.diagnostics.clone());
            }
            self.webview = Some(transport.clone());
            return transport;
        };
        Arc::new(session::CdpTransport::new(endpoint).for_user(self.cached_user()))
    }

    #[cfg(not(windows))]
    fn transport(&mut self, arguments: &Arguments) -> Arc<dyn session::Transport> {
        if arguments.chrome_approval {
            return approval_transport(arguments, self.cached_user());
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(browser) = &self.browser {
            return browser.start(self.store.clone(), self.cached_user());
        }
        #[cfg(target_os = "macos")]
        if !arguments.external_browser() {
            let config = self.webview_config(arguments);
            let park_clock = config.park_clock.clone();
            let transport = webview::start(config);
            if let Some(clock) = park_clock {
                crate::park_personal::spawn(clock, transport.clone(), self.diagnostics.clone());
            }
            self.webview = Some(transport.clone());
            return transport;
        }
        let endpoint = arguments.endpoint.as_deref();
        let transport = session::CdpTransport::new(endpoint.unwrap_or(session::DEFAULT_ENDPOINT));
        Arc::new(transport.for_user(self.cached_user()))
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn park_clock(&self) -> Option<Arc<session::ParkClock>> {
        (self.context == TeamsContext::Personal).then(session::ParkClock::new)
    }

    #[cfg(target_os = "macos")]
    fn webview_config(&self, arguments: &Arguments) -> webview::HostConfig {
        let (login_hint, log) = (self.login_hint(), self.diagnostics.clone());
        let folder = arguments.database.as_deref().and_then(Path::parent);
        if folder.is_none()
            && let Err(error) = std::fs::write(web_store_mark(&self.account, self.context), "")
        {
            self.diagnostics
                .record(format!("webview: store not noted: {error}"));
        }
        webview::HostConfig {
            store: match folder {
                Some(folder) => format!("{} {}", folder.display(), web_store(self.context)),
                None => (self.account.scoped(web_store(self.context))).into_owned(),
            },
            user_agent: browser::load_user_agent(),
            login_hint,
            expected_user: (self.context == TeamsContext::Work).then(|| self.cached_user()),
            window_title: sign_in_title(),
            log: Arc::new(move |line| log.record(line)),
            apps: match self.context {
                TeamsContext::Work => &session::App::ALL,
                TeamsContext::Personal => &session::App::PERSONAL,
            },
            park_clock: self.park_clock(),
            runtime: app_base::runtime::handle(),
        }
    }

    /// Names the account to the first page, as for a browser.
    #[cfg(target_os = "macos")]
    fn login_hint(&self) -> Arc<dyn Fn() -> Option<String> + Send + Sync> {
        let in_guest_org = self.orgs.active_guest().is_some();
        crate::linux_browser::start_hint(
            &self.account,
            self.context,
            self.store.clone(),
            in_guest_org,
        )
    }

    /// Whose chats the cache holds. The browser can be signed in as somebody else, whose chats must
    /// not end up in it, and who must not send the messages that still wait in it.
    fn cached_user(&self) -> session::ExpectedUser {
        let store = self.store.clone();
        Arc::new(move || teams_core::cached_user_id(&store))
    }

    /// What the window needs to open the account's guest orgs beside the home org.
    pub fn guests(&self) -> crate::loaded_orgs::GuestSetup {
        crate::loaded_orgs::GuestSetup {
            account: self.account.clone(),
            mode: self.mode,
            database: self.database.clone(),
            start_org: self.start_org.clone(),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser: self.browser.clone(),
            #[cfg(any(windows, target_os = "macos"))]
            webview: self.webview.clone(),
            web_pages: self.web_pages.clone(),
            diagnostics: self.diagnostics.clone(),
        }
    }

    /// Hands the session's account, orgs and sign-in browser to the window's state. The
    /// events, when the backend runs, follow with [`SessionEvents::forward`].
    pub fn connect(self, state: &mut AppState) -> Option<SessionEvents> {
        state.account = self.account;
        state.database = self.database;
        state.orgs = self.orgs;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            state.browser = self.browser.clone().map(|browser| {
                Arc::new(browser) as Arc<dyn crate::browser_control::BrowserControl>
            });
        }
        #[cfg(any(windows, target_os = "macos"))]
        let webview = (self.webview.clone()).map(crate::webview_sign_in::WebViewSignIn::control);
        #[cfg(any(windows, target_os = "macos"))]
        if webview.is_some() {
            state.browser = webview.clone();
        }
        #[cfg(windows)]
        {
            state.task_dialog_host = self.webview;
        }
        state.web_pages = self.web_pages;
        state.use_diagnostics(self.diagnostics);
        Some(SessionEvents {
            receiver: self.events?,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser: self.browser,
            #[cfg(any(windows, target_os = "macos"))]
            webview,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            guest: false,
        })
    }
}

impl SessionEvents {
    pub fn new(
        receiver: Option<mpsc::UnboundedReceiver<BackendEvent>>,
        #[cfg(any(target_os = "linux", target_os = "macos"))] browser: Option<
            crate::linux_browser::BrowserHost,
        >,
        #[cfg(any(windows, target_os = "macos"))] webview: Option<
            Arc<dyn crate::browser_control::BrowserControl>,
        >,
    ) -> Option<SessionEvents> {
        Some(SessionEvents {
            receiver: receiver?,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser,
            #[cfg(any(windows, target_os = "macos"))]
            webview,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            guest: true,
        })
    }

    pub fn forward(self, state: Entity<AppState>, cx: &mut App) {
        let no_window = state.read(cx).mode.no_window;
        let SessionEvents {
            mut receiver,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser,
            #[cfg(any(windows, target_os = "macos"))]
            webview,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            guest,
        } = self;
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        let sign_in: Option<Arc<dyn crate::browser_control::BrowserControl>> = {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            let sign_in = browser.clone().map(|browser| Arc::new(browser) as _);
            #[cfg(target_os = "macos")]
            let sign_in = sign_in.or_else(|| webview.clone());
            #[cfg(windows)]
            let sign_in = webview.clone();
            sign_in
        };
        cx.spawn(async move |cx| {
            while let Some(event) = receiver.recv().await {
                let kind = event.kind();
                let started = std::time::Instant::now();
                // The sign-in window can restart the browser. The state comes again until the
                // sign-in, so the window opens after the call; the banner shows meanwhile.
                #[cfg(any(target_os = "linux", target_os = "macos", windows))]
                let waits_for_call = matches!(
                    event,
                    BackendEvent::Connection(crate::backend::ConnectionState::LoginRequired)
                ) && cx.update(|cx| crate::loaded_accounts::any_in_call(cx));
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                if let Some(browser) = &browser
                    && !guest
                    && !waits_for_call
                    && !(no_window
                        && matches!(
                            event,
                            BackendEvent::Connection(
                                crate::backend::ConnectionState::LoginRequired
                            )
                        ))
                {
                    browser.note_backend_event(&event);
                }
                #[cfg(any(windows, target_os = "macos"))]
                if let Some(browser) = &webview
                    && let BackendEvent::LiveRetry(retry) = &event
                {
                    browser.reconnect_after_sign_in(retry.clone());
                }
                #[cfg(any(windows, target_os = "macos"))]
                if let Some(browser) = &webview
                    && matches!(
                        event,
                        BackendEvent::Connection(crate::backend::ConnectionState::Online)
                    )
                {
                    if guest {
                        if let Some(tenant_id) = state.read_with(cx, |state, _| {
                            state.org().map(|org| org.id.clone())
                        }) {
                            browser.login_settled_for(Some(&tenant_id));
                        }
                    } else {
                        browser.login_settled_for(None);
                    }
                }
                #[cfg(any(windows, target_os = "macos"))]
                if let Some(browser) = &webview
                    && !guest
                    && !waits_for_call
                    && !no_window
                    && let BackendEvent::Connection(
                        crate::backend::ConnectionState::LoginRequired,
                    ) = &event
                {
                    let refused = state.read_with(cx, |state, _| {
                        matches!(
                            state.connection,
                            crate::backend::ConnectionState::UnsupportedAccount
                        )
                    });
                    if !refused {
                        browser.open_login_window(false);
                    }
                }
                #[cfg(any(target_os = "linux", target_os = "macos", windows))]
                if let BackendEvent::GuestOrgRefused(tenant_id) = &event
                    && let Some(sign_in) = &sign_in
                    && !no_window
                    && !state.read_with(cx, |state, _| state.in_call())
                {
                    // Another org's call needs the browser. The refusal comes again after it.
                    if cx.update(|cx| crate::loaded_accounts::any_in_call(cx))
                        || sign_in.request_guest_sign_in(tenant_id)
                    {
                        continue;
                    }
                }
                let log = state.update(cx, |state, cx| {
                    state.apply(event, cx);
                    state.diagnostics.clone()
                });
                log.record_if_slow(&kind, started.elapsed());
            }
        })
        .detach();
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn sign_in_title() -> String {
    let title = app_base::ui_locale::tr("auth.sign_in");
    format!("{} - {title}", app_base::app_name())
}

/// The name of WebKit's cookies and storage, one per context as for a browser's profile.
#[cfg(target_os = "macos")]
pub(crate) fn web_store(context: TeamsContext) -> &'static str {
    match context {
        TeamsContext::Work => "work",
        TeamsContext::Personal => "personal-teams",
    }
}

/// Tells the sign-out that the account has a WebKit store to remove.
#[cfg(target_os = "macos")]
pub(crate) fn web_store_mark(account: &Account, context: TeamsContext) -> PathBuf {
    data_path(account, &format!("web-store-{}", web_store(context)))
}

pub(crate) fn data_path(account: &Account, name: &str) -> PathBuf {
    account
        .data_local_dir()
        .map(|folder| folder.join(name))
        .unwrap_or_else(|| PathBuf::from(name))
}

/// The process before a restart may still hold the cache a moment longer, hence the retries. They
/// do not help when the file itself is broken or from a newer version.
pub(crate) fn open_store_after_restart(path: &Path, account: &Account) -> store::Result<Store> {
    for _ in 1..STORE_OPEN_ATTEMPTS {
        match Store::open_in_account(path, account) {
            Err(error) if !error.is_permanent() => std::thread::sleep(STORE_OPEN_INTERVAL),
            opened => return opened,
        }
    }
    Store::open_in_account(path, account)
}

/// Drops the work WebView2 profile once, so Microsoft's account picker shows after a refused
/// consumer token. The previous process may hold it a moment longer, hence the retries.
#[cfg(windows)]
fn drop_work_profile(account: &Account, log: &SessionDiagnostics) {
    let folder = data_path(account, WEBVIEW_FOLDER);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while folder.exists() && std::time::Instant::now() < deadline {
        if std::fs::remove_dir_all(&folder).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    if folder.exists() {
        log.record("os sso: the work profile could not be removed");
    } else {
        // Keep OS SSO off, but do not drop a fresh sign-in on every later start.
        state::account_context::mark_os_sso_profile_dropped(account);
    }
}

fn approval_transport(
    arguments: &Arguments,
    user: session::ExpectedUser,
) -> Arc<dyn session::Transport> {
    let user_data = arguments.chrome_user_data.clone();
    Arc::new(session::ApprovalTransport::new(user_data).for_user(user))
}

#[cfg(test)]
mod tests {
    use super::{
        Account, AccountSession, AppState, Arguments, OnExit, TeamsContext, user_activity,
    };

    #[test]
    fn a_demo_session_stays_out_of_the_account_folder_and_starts_no_backend() {
        let arguments = Arguments {
            demo: true,
            ..Arguments::default()
        };
        let account = Account::named("session-test-demo").unwrap();
        let mut session =
            AccountSession::open(account.clone(), &arguments, OnExit::default()).unwrap();
        session.start(&arguments, &user_activity::UserInput::new());
        assert_eq!(session.account, account);
        assert!(session.mode.demo && !session.mode.needs_email_prompt);
        assert!(!account.data_local_dir().unwrap().exists());

        let mut state = AppState::new(session.store.clone(), session.mode);
        assert!(session.connect(&mut state).is_none());
        assert_eq!(state.account, account);
        assert!(state.browser.is_none());
    }

    #[test]
    fn a_session_opens_the_cache_the_database_flag_names() {
        let folder = tempfile::tempdir().unwrap();
        let database = folder.path().join("cache.sqlite3");
        let arguments = Arguments {
            endpoint: Some("http://127.0.0.1:1".to_owned()),
            database: Some(database.clone()),
            ..Arguments::default()
        };
        let account = Account::named("session-test-database").unwrap();
        let session = AccountSession::open(account.clone(), &arguments, OnExit::default()).unwrap();
        assert_eq!(session.mode.context, TeamsContext::Work);
        assert!(!session.mode.needs_email_prompt);
        assert!(database.is_file());
        assert!(!account.data_local_dir().unwrap().exists());

        let mut state = AppState::new(session.store.clone(), session.mode);
        session.connect(&mut state);
        assert_eq!(state.database, Some(database));
    }
}
