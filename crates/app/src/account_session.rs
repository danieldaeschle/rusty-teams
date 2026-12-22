//! One Teams account's session: its context, orgs, cache, sign-in browser and backend, and how
//! it is handed to the window's `AppState`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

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
const PRESENCE_UNREGISTER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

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
    presence: presence_link::Unregister,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    browser: Option<crate::linux_browser::BrowserHost>,
    #[cfg(windows)]
    task_dialog_host: Option<Arc<webview::WebViewTransport>>,
    inline_video: Option<WebViewProfile>,
    diagnostics: SessionDiagnostics,
    events: Option<mpsc::UnboundedReceiver<BackendEvent>>,
    stop: SessionStop,
}

/// Stops what a session started when its account closes while the app runs. At once its
/// transport refuses reloads and new connections, which could bring a sign-in page up again.
/// Then, off the UI thread, its presence endpoints are unregistered, still through the
/// transport, after which the transport refuses everything, its backend (sync, live updates,
/// presence, calls) and events stop, and the steps given to [`Self::after`] run.
#[derive(Clone, Default)]
pub struct SessionStop(Arc<StopState>);

type StopStep = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct StopState {
    stopped: AtomicBool,
    unregistered: AtomicBool,
    presence: presence_link::Unregister,
    tasks: Mutex<Vec<tokio::task::AbortHandle>>,
    after: Mutex<Vec<StopStep>>,
}

impl SessionStop {
    fn new(presence: presence_link::Unregister) -> SessionStop {
        SessionStop(Arc::new(StopState {
            presence,
            ..StopState::default()
        }))
    }

    pub fn stop(&self) {
        if self.0.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        let state = self.0.clone();
        let spawned = std::thread::Builder::new()
            .name("session-stop".into())
            .spawn(move || {
                app_base::runtime::handle().block_on(
                    state
                        .presence
                        .on_account_closed(PRESENCE_UNREGISTER_TIMEOUT),
                );
                state.unregistered.store(true, Ordering::SeqCst);
                for task in take(&state.tasks) {
                    task.abort();
                }
                for step in take(&state.after) {
                    step();
                }
            });
        if let Err(error) = spawned {
            self.0.unregistered.store(true, Ordering::SeqCst);
            app_base::diagnostics::record(format!("account close: no stop thread: {error}"));
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.0.stopped.load(Ordering::SeqCst)
    }

    fn is_unregistered(&self) -> bool {
        self.0.unregistered.load(Ordering::SeqCst)
    }

    fn keep(&self, task: tokio::task::AbortHandle) {
        if self.is_stopped() {
            task.abort();
        } else if let Ok(mut tasks) = self.0.tasks.lock() {
            tasks.push(task);
        }
    }

    /// Runs `step` once the backend stopped. Given after [`Self::stop`], it runs right away.
    pub fn after(&self, step: impl FnOnce() + Send + 'static) {
        if self.is_stopped() {
            std::thread::spawn(step);
        } else if let Ok(mut steps) = self.0.after.lock() {
            steps.push(Box::new(step));
        }
    }

    /// Where the account's presence links unregister.
    #[cfg(test)]
    pub(crate) fn presence(&self) -> &presence_link::Unregister {
        &self.0.presence
    }
}

fn take<T>(list: &Mutex<Vec<T>>) -> Vec<T> {
    list.lock()
        .map(|mut list| std::mem::take(&mut *list))
        .unwrap_or_default()
}

/// The session's transport until its [`SessionStop`] stops it.
struct StoppableTransport {
    inner: Arc<dyn session::Transport>,
    stop: SessionStop,
}

impl StoppableTransport {
    fn refused<T: Send + 'static>() -> session::BoxFuture<'static, session::Result<T>> {
        Box::pin(async {
            Err(session::Error::NoBrowser {
                endpoint: String::new(),
                reason: "the account was closed".to_owned(),
            })
        })
    }
}

impl session::Transport for StoppableTransport {
    /// A failed check restarts the sign-in host.
    fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
        if self.stop.is_stopped() {
            return Self::refused();
        }
        self.inner.check()
    }

    /// The presence unregister reads its tokens through the open tabs.
    fn open(
        &self,
        app: session::App,
        with_events: bool,
    ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
        if self.stop.is_unregistered() {
            return Self::refused();
        }
        self.inner.open(app, with_events)
    }

    fn wake(&self, app: session::App) -> session::BoxFuture<'_, session::Result<()>> {
        if self.stop.is_stopped() {
            return Self::refused();
        }
        self.inner.wake(app)
    }

    fn diagnose(
        &self,
        apps: &'static [session::App],
    ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
        if self.stop.is_unregistered() {
            return Self::refused();
        }
        self.inner.diagnose(apps)
    }

    fn os_sso_took_personal_account(&self) -> bool {
        self.inner.os_sso_took_personal_account()
    }

    fn supports_cdp(&self) -> bool {
        self.inner.supports_cdp()
    }

    fn supports_cookie_storage(&self) -> bool {
        self.inner.supports_cookie_storage()
    }

    fn hold(&self, app: session::App, held: bool) {
        self.inner.hold(app, held);
    }
}

/// The session's backend events on their way into the window's `AppState`.
pub struct SessionEvents {
    receiver: mpsc::UnboundedReceiver<BackendEvent>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    browser: Option<crate::linux_browser::BrowserHost>,
    #[cfg(windows)]
    browser: Option<Arc<dyn crate::browser_control::BrowserControl>>,
    /// A guest org's events: the sign-in browser follows the home org, and only opens the
    /// guest org's own sign-in when Microsoft refuses it.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    guest: bool,
}

impl AccountSession {
    /// Reads the account's context and orgs and opens its cache. Nothing connects yet.
    /// `presence` unregisters the presence endpoints of every loaded account when the app quits.
    pub fn open(
        account: Account,
        arguments: &Arguments,
        presence: presence_link::Unregister,
    ) -> AccountSession {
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
        } else if arguments.endpoint.is_some() {
            // `--endpoint` drives a browser the app does not manage, so there is no profile of
            // ours to migrate from: assume work rather than ask for an email an upgrade cannot
            // answer (ADR 0031).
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
        // keeps both: there the personal account is the point.
        #[cfg(windows)]
        let os_sso = arguments.demo
            || context == TeamsContext::Personal
            || !state::account_context::os_sso_refused(&account);
        let diagnostics = match (arguments.demo, arguments.database.as_deref()) {
            (true, _) => SessionDiagnostics::default(),
            (false, Some(database)) => database
                .parent()
                .filter(|folder| !folder.as_os_str().is_empty())
                .map(|folder| SessionDiagnostics::in_folder(folder.to_owned()))
                .unwrap_or_default(),
            (false, None) => account
                .data_local_dir()
                .map(SessionDiagnostics::in_folder)
                .unwrap_or_default(),
        };
        #[cfg(windows)]
        if !arguments.demo
            && arguments.database.is_none()
            && arguments.endpoint.is_none()
            && !os_sso
            && context == TeamsContext::Work
            && !state::account_context::os_sso_profile_dropped(&account)
        {
            drop_work_profile(&account, &diagnostics);
        }
        let mode = Mode {
            demo: arguments.demo,
            read_only: arguments.read_only,
            demo_sync: arguments.demo_sync,
            context,
            needs_email_prompt,
            // Tests never touch the network.
            demo_downloads: !cfg!(test),
        };
        #[cfg(windows)]
        let inline_video = arguments.demo.then(|| WebViewProfile {
            user_data_folder: std::env::temp_dir().join(&*account.scoped(DEMO_WEBVIEW_FOLDER)),
            os_sso: true,
        });
        #[cfg(not(windows))]
        let inline_video = None;
        let mut orgs = if arguments.demo || context == TeamsContext::Personal {
            Orgs::default()
        } else {
            Orgs::path(&account)
                .map(|path| Orgs::load(&path))
                .unwrap_or_default()
        };
        let start_org = orgs.active_guest().cloned();
        orgs.active = None;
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
                    TeamsContext::Work => app_base::orgs::HOME_DATABASE.to_owned(),
                };
                data_path(&account, &file)
            });
            open_store(&path, &account)
        };
        let presence = presence.for_account();
        AccountSession {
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
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser: None,
            #[cfg(windows)]
            task_dialog_host: None,
            inline_video,
            diagnostics,
            events: None,
            stop: SessionStop::new(presence.clone()),
            presence,
        }
    }

    /// Starts the sign-in browser and the backend. Not while the demo runs or the cold-start
    /// email prompt is up: nothing is known yet about which path (work/personal) to even try
    /// (ADR 0031).
    pub fn start(&mut self, arguments: &Arguments, user_input: &Arc<user_activity::UserInput>) {
        if self.mode.demo || self.mode.needs_email_prompt {
            return;
        }
        let (ui_events, receiver) = mpsc::unbounded_channel();
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if arguments.endpoint.is_none() {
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
                self.context,
                ui_events.clone(),
                stale_guest_logins,
                self.orgs.active_guest().is_some(),
                self.diagnostics.clone(),
            ));
        }
        let transport: Arc<dyn session::Transport> = Arc::new(StoppableTransport {
            inner: self.transport(arguments),
            stop: self.stop.clone(),
        });
        let (mut backend_events, backend) = backend::start_with_context(
            self.account.clone(),
            self.store.clone(),
            transport,
            !arguments.read_only && self.mode.capabilities().work_presence,
            user_activity::track(user_input.clone()),
            self.context,
            self.personal_account.clone(),
            self.presence.clone(),
            self.diagnostics.clone(),
        );
        self.stop.keep(backend);
        let bridge = app_base::runtime::handle().spawn(async move {
            while let Some(event) = backend_events.recv().await {
                if ui_events.send(event).is_err() {
                    break;
                }
            }
        });
        self.stop.keep(bridge.abort_handle());
        self.events = Some(receiver);
    }

    #[cfg(windows)]
    fn transport(&mut self, arguments: &Arguments) -> Arc<dyn session::Transport> {
        let Some(endpoint) = arguments.endpoint.as_deref() else {
            let webview_folder = match self.context {
                TeamsContext::Work => WEBVIEW_FOLDER,
                TeamsContext::Personal => PERSONAL_WEBVIEW_FOLDER,
            };
            let user_data_folder = match arguments.database.as_deref().and_then(Path::parent) {
                Some(directory) => directory.join(webview_folder),
                None => data_path(&self.account, webview_folder),
            };
            self.inline_video = Some(WebViewProfile {
                user_data_folder: user_data_folder.clone(),
                os_sso: self.os_sso,
            });
            let transport = webview::start(webview::HostConfig {
                user_data_folder,
                os_sso: self.os_sso,
                window_title: format!(
                    "{} - {}",
                    app_base::app_name(),
                    app_base::ui_locale::tr("auth.sign_in")
                ),
                log: host_log(self.diagnostics.clone()),
                apps: match self.context {
                    TeamsContext::Work => &session::App::ALL,
                    TeamsContext::Personal => &session::App::PERSONAL,
                },
                runtime: app_base::runtime::handle(),
            });
            self.task_dialog_host = Some(transport.clone());
            let host = transport.clone();
            self.stop.after(move || host.shutdown());
            return transport;
        };
        Arc::new(session::CdpTransport::new(endpoint))
    }

    #[cfg(not(windows))]
    fn transport(&self, arguments: &Arguments) -> Arc<dyn session::Transport> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(browser) = &self.browser {
            return browser.start(self.store.clone());
        }
        Arc::new(session::CdpTransport::new(
            arguments
                .endpoint
                .as_deref()
                .unwrap_or(session::DEFAULT_ENDPOINT),
        ))
    }

    /// Stops this session's backend when its account closes, see [`SessionStop`].
    pub fn stopper(&self) -> SessionStop {
        self.stop.clone()
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn browser(&self) -> Option<crate::linux_browser::BrowserHost> {
        self.browser.clone()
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
            #[cfg(windows)]
            task_dialog_host: self.task_dialog_host.clone(),
            inline_video: self.inline_video.clone(),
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
        #[cfg(windows)]
        {
            state.browser = self
                .task_dialog_host
                .clone()
                .map(crate::webview_sign_in::WebViewSignIn::control);
            state.task_dialog_host = self.task_dialog_host;
        }
        state.inline_video = self.inline_video;
        if let Some(reports) = self.diagnostics.call_reports_dir() {
            state.call_report_dir = reports;
        }
        state.diagnostics = self.diagnostics;
        Some(SessionEvents {
            receiver: self.events?,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser: self.browser,
            #[cfg(windows)]
            browser: state.browser.clone(),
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
        #[cfg(windows)] browser: Option<Arc<dyn crate::browser_control::BrowserControl>>,
    ) -> Option<SessionEvents> {
        Some(SessionEvents {
            receiver: receiver?,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser,
            #[cfg(windows)]
            browser,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            guest: true,
        })
    }

    /// Hands the events to `state` until the returned task drops or `state` is released.
    pub fn forward(self, state: WeakEntity<AppState>, cx: &mut App) -> Task<()> {
        let SessionEvents {
            mut receiver,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            browser,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            guest,
        } = self;
        cx.spawn(async move |cx| {
            while let Some(event) = receiver.recv().await {
                let kind = event.kind();
                let started = std::time::Instant::now();
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                if let Some(browser) = &browser
                    && !guest
                {
                    browser.note_backend_event(&event);
                }
                #[cfg(windows)]
                if let Some(browser) = &browser
                    && !guest
                {
                    match &event {
                        BackendEvent::Connection(
                            crate::backend::ConnectionState::LoginRequired,
                        ) => {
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
                        BackendEvent::Connection(crate::backend::ConnectionState::Online) => {
                            browser.login_settled();
                        }
                        _ => {}
                    }
                }
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                if let BackendEvent::GuestOrgRefused(tenant_id) = &event
                    && let Some(browser) = &browser
                    && !state
                        .read_with(cx, |state, _| state.in_call())
                        .unwrap_or(false)
                    && browser.request_guest_sign_in(tenant_id)
                {
                    continue;
                }
                let Ok(diagnostics) = state.update(cx, |state, cx| {
                    state.apply(event, cx);
                    state.diagnostics.clone()
                }) else {
                    return;
                };
                diagnostics.record_if_slow(&kind, started.elapsed());
            }
        })
    }
}

/// The sign-in host's log lines go to the account's own log.
#[cfg(any(windows, test))]
fn host_log(diagnostics: SessionDiagnostics) -> Arc<dyn Fn(&str) + Send + Sync> {
    Arc::new(move |line: &str| diagnostics.record(line))
}

pub(crate) fn data_path(account: &Account, name: &str) -> PathBuf {
    account
        .data_local_dir()
        .map(|folder| folder.join(name))
        .unwrap_or_else(|| PathBuf::from(name))
}

/// Readies an account's folder before its session opens: a named account's folders move from
/// the old product name, and a pending sign-out finishes. Returns the notice that sign-out leaves.
pub fn prepare_folder(account: &Account, arguments: &Arguments) -> Option<&'static str> {
    if arguments.demo || arguments.database.is_some() {
        return None;
    }
    if account.name().is_some()
        && !crate::single_instance::is_running(&account.scoped(crate::SINGLE_INSTANCE_NAME))
        && let Err(error) = account.move_legacy_folders()
    {
        app_base::diagnostics::record(format!("data folder: {error}"));
    }
    crate::sign_out::finish_pending(account)
}

pub(crate) fn open_store(path: &Path, account: &Account) -> Store {
    for _ in 1..STORE_OPEN_ATTEMPTS {
        match Store::open_in_account(path, account) {
            Ok(store) => return store,
            Err(_) => std::thread::sleep(STORE_OPEN_INTERVAL),
        }
    }
    Store::open_in_account(path, account).expect("cache database")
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

#[cfg(test)]
mod tests {
    use super::{Account, AccountSession, AppState, Arguments, TeamsContext, user_activity};

    #[test]
    fn a_demo_session_stays_out_of_the_account_folder_and_starts_no_backend() {
        let arguments = Arguments {
            demo: true,
            ..Arguments::default()
        };
        let account = Account::named("session-test-demo").unwrap();
        let mut session = AccountSession::open(account.clone(), &arguments, Default::default());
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
    fn a_read_only_process_opens_every_account_read_only() {
        let first = Arguments {
            demo: true,
            read_only: true,
            ..Arguments::default()
        };
        // The flags of the accounts after the first, also those added or forwarded later.
        let another = first.for_another_account();
        let account = Account::named("session-test-read-only").unwrap();
        let session = AccountSession::open(account, &another, Default::default());
        assert!(session.mode.read_only);
        // Its guest orgs take the session's mode.
        assert!(session.guests().mode.read_only);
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
        let session = AccountSession::open(account.clone(), &arguments, Default::default());
        assert_eq!(session.mode.context, TeamsContext::Work);
        assert!(!session.mode.needs_email_prompt);
        assert!(database.is_file());
        assert!(!account.data_local_dir().unwrap().exists());

        let mut state = AppState::new(session.store.clone(), session.mode);
        session.connect(&mut state);
        assert_eq!(state.database, Some(database));
    }

    #[test]
    fn a_stopped_session_aborts_its_tasks_and_its_transport_refuses() {
        use session::Transport as _;
        let stop = super::SessionStop::default();
        let runtime = app_base::runtime::handle();
        let task = runtime.spawn(std::future::pending::<()>());
        stop.keep(task.abort_handle());
        let transport = super::StoppableTransport {
            inner: std::sync::Arc::new(session::CdpTransport::new("http://127.0.0.1:1")),
            stop: stop.clone(),
        };
        stop.stop();
        assert!(stop.is_stopped());
        assert!(runtime.block_on(task).unwrap_err().is_cancelled());
        assert!(matches!(
            runtime.block_on(transport.check()),
            Err(session::Error::NoBrowser { .. })
        ));
        assert!(
            runtime
                .block_on(transport.diagnose(&[session::App::Teams]))
                .is_err()
        );
        // A task kept after the stop does not run on.
        let late = runtime.spawn(std::future::pending::<()>());
        stop.keep(late.abort_handle());
        assert!(runtime.block_on(late).unwrap_err().is_cancelled());
    }

    fn closed<T>(result: session::Result<T>) -> bool {
        matches!(result, Err(session::Error::NoBrowser { reason, .. }) if reason == "the account was closed")
    }

    #[test]
    fn a_closing_session_unregisters_through_its_transport_before_it_refuses_it() {
        use session::Transport as _;
        let presence = state::presence_link::Unregister::default();
        let mut unregisters = presence.add_link();
        let stop = super::SessionStop::new(presence);
        let transport = super::StoppableTransport {
            inner: std::sync::Arc::new(session::CdpTransport::new("http://127.0.0.1:1")),
            stop: stop.clone(),
        };
        let runtime = app_base::runtime::handle();
        stop.stop();
        let done = runtime.block_on(unregisters.recv()).unwrap();
        // No reload or new connection could bring a sign-in page up; tabs still give tokens.
        assert!(closed(
            runtime.block_on(transport.wake(session::App::Teams))
        ));
        assert!(closed(runtime.block_on(transport.check())));
        assert!(!closed(
            runtime.block_on(transport.diagnose(&[session::App::Teams]))
        ));
        assert!(!closed(
            runtime.block_on(transport.open(session::App::Teams, false))
        ));
        done.send(()).unwrap();
        let started = std::time::Instant::now();
        while !closed(runtime.block_on(transport.diagnose(&[session::App::Teams]))) {
            assert!(started.elapsed() < std::time::Duration::from_secs(5));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(closed(
            runtime.block_on(transport.open(session::App::Teams, false))
        ));
    }

    #[test]
    fn a_stopped_session_runs_its_later_steps_once_its_tasks_ended() {
        let stop = super::SessionStop::default();
        let runtime = app_base::runtime::handle();
        let task = runtime.spawn(std::future::pending::<()>());
        stop.keep(task.abort_handle());
        let (sender, receiver) = std::sync::mpsc::channel();
        let after_stop = sender.clone();
        stop.after(move || {
            let cancelled = runtime.block_on(task).unwrap_err().is_cancelled();
            let _ = sender.send(cancelled);
        });
        stop.stop();
        stop.stop();
        let timeout = std::time::Duration::from_secs(5);
        assert_eq!(receiver.recv_timeout(timeout), Ok(true));
        stop.after(move || {
            let _ = after_stop.send(true);
        });
        assert_eq!(receiver.recv_timeout(timeout), Ok(true));
        assert!(
            receiver
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err()
        );
    }

    #[test]
    fn the_sign_in_host_logs_to_its_account() {
        let folder = tempfile::tempdir().unwrap();
        let diagnostics =
            app_base::diagnostics::SessionDiagnostics::in_folder(folder.path().to_owned());
        super::host_log(diagnostics.clone())("webview: asleep");
        let log = std::fs::read_to_string(diagnostics.log_path().unwrap()).unwrap();
        assert!(log.contains("webview: asleep"));
    }

    #[gpui_kit::test]
    fn forwarding_ends_with_its_task_and_holds_no_state(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let events = super::SessionEvents::new(
            Some(receiver),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            None,
        )
        .unwrap();
        let state = cx.new(|_| {
            AppState::new(
                std::sync::Arc::new(store::Store::open_in_memory().unwrap()),
                super::Mode::default(),
            )
        });
        let weak = state.downgrade();
        let task = cx.update(|cx| events.forward(weak.clone(), cx));
        drop(state);
        cx.run_until_parked();
        assert!(
            weak.upgrade().is_none(),
            "the forwarding keeps no state alive"
        );
        drop(task);
        cx.run_until_parked();
        assert!(sender.is_closed());
    }
}
