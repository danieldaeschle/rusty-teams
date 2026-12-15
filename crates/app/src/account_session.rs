//! One Teams account's session: its context, orgs, cache, sign-in browser and backend, and how
//! it is handed to the window's `AppState`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use app_base::account_context::{AccountContext, TeamsContext};
use app_base::orgs::Orgs;
use app_base::presence_link;
use app_base::user_activity;
use gpui_kit::*;
use store::Store;
use store::account::Account;
use tokio::sync::mpsc;

use crate::Arguments;
use crate::app_state::{AppState, Mode};
use crate::backend::{self, BackendEvent};

#[cfg(windows)]
const WEBVIEW_FOLDER: &str = "WebView2";
#[cfg(windows)]
const PERSONAL_WEBVIEW_FOLDER: &str = "WebView2-personal";
#[cfg(windows)]
const DEMO_WEBVIEW_FOLDER: &str = "rusty-teams-demo-WebView2";
const STORE_OPEN_ATTEMPTS: u32 = 20;
const STORE_OPEN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

pub struct AccountSession {
    pub account: Account,
    pub mode: Mode,
    pub store: Arc<Store>,
    context: TeamsContext,
    orgs: Orgs,
    /// The guest org the window showed when the app last ran; the home org is always loaded first.
    start_org: Option<app_base::orgs::Org>,
    database: Option<PathBuf>,
    #[cfg(windows)]
    os_sso: bool,
    presence: presence_link::Unregister,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    browser: Option<crate::linux_browser::BrowserHost>,
    #[cfg(windows)]
    task_dialog_host: Option<Arc<webview::WebViewTransport>>,
    events: Option<mpsc::UnboundedReceiver<BackendEvent>>,
}

/// The session's backend events on their way into the window's `AppState`.
pub struct SessionEvents {
    receiver: mpsc::UnboundedReceiver<BackendEvent>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    browser: Option<crate::linux_browser::BrowserHost>,
    /// A guest org's events: the sign-in browser follows the home org, and only opens the
    /// guest org's own sign-in when Microsoft refuses it.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    guest: bool,
}

impl AccountSession {
    /// Reads the account's context and orgs and opens its cache. Nothing connects yet.
    /// `sign_out_held`: this start left a sign-out for a later one to retry
    /// ([`crate::sign_out::Finished`]).
    pub fn open(account: Account, arguments: &Arguments, sign_out_held: bool) -> AccountSession {
        // Cold start (ADR 0031): if there is neither a persisted account context nor an existing
        // Work browser profile (WebView2 folder on Windows, managed Chromium on Linux/macOS), ask
        // for an email before opening any browser/backend.
        let mut needs_email_prompt = false;
        // A sign-out left to retry would remove a sign-in made now, a new work account's drafts
        // included (ADR 0029): ask for an email until it is done or given up, whatever the
        // flags. `--demo` and `--database` finish no sign-out, so nothing holds them.
        let account_context = if arguments.demo {
            AccountContext {
                context: if arguments.demo_personal {
                    TeamsContext::Personal
                } else {
                    TeamsContext::Work
                },
                account_key: String::new(),
            }
        } else if sign_out_held {
            needs_email_prompt = true;
            AccountContext::default()
        } else if arguments.personal {
            app_base::account_context::adopt_personal(&account, "")
        } else if arguments.endpoint.is_some() {
            // `--endpoint` drives a browser the app does not manage, so there is no profile of
            // ours to migrate from: assume work rather than ask for an email an upgrade cannot
            // answer (ADR 0031).
            app_base::account_context::load_or_assume_work_for_external_endpoint(&account)
        } else {
            match app_base::account_context::load_or_detect_existing(&account) {
                Some(account_context) => account_context,
                None => {
                    needs_email_prompt = true;
                    AccountContext::default()
                }
            }
        };
        let context = account_context.context;
        // A refused consumer token on the work path left the Windows account signed in the work
        // profile. Start without OS single sign-on and drop that profile once, so Microsoft's
        // account picker shows instead of the same silent sign-in (issue #350). The personal path
        // keeps both: there the personal account is the point.
        #[cfg(windows)]
        let os_sso = arguments.demo
            || context == TeamsContext::Personal
            || !app_base::account_context::os_sso_refused(&account);
        #[cfg(windows)]
        if !arguments.demo
            && !needs_email_prompt
            && arguments.database.is_none()
            && arguments.endpoint.is_none()
            && !os_sso
            && context == TeamsContext::Work
            && !app_base::account_context::os_sso_profile_dropped(&account)
        {
            drop_work_profile(&account);
        }
        let mode = Mode {
            demo: arguments.demo,
            read_only: arguments.read_only,
            demo_sync: arguments.demo_sync,
            context,
            needs_email_prompt,
            demo_downloads: true,
        };
        #[cfg(windows)]
        if arguments.demo {
            crate::inline_video::configure(
                std::env::temp_dir().join(&*account.scoped(DEMO_WEBVIEW_FOLDER)),
                true,
            );
        }
        let mut orgs = if arguments.demo || context == TeamsContext::Personal {
            Orgs::default()
        } else {
            Orgs::path(&account)
                .map(|path| Orgs::load(&path))
                .unwrap_or_default()
        };
        // The email prompt and the notice of a sign-out left to retry show in the home org.
        let start_org = orgs.active_guest().cloned().filter(|_| !needs_email_prompt);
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
            open_store(&path)
        };
        AccountSession {
            account,
            mode,
            store: Arc::new(store),
            context,
            orgs,
            start_org,
            database: arguments.database.clone(),
            #[cfg(windows)]
            os_sso,
            presence: presence_link::Unregister::default(),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser: None,
            #[cfg(windows)]
            task_dialog_host: None,
            events: None,
        }
    }

    /// Starts the sign-in browser and the backend. Not while the demo runs or the cold-start
    /// email prompt is up: nothing is known yet about which path (work/personal) to even try
    /// (ADR 0031).
    pub fn start(
        &mut self,
        arguments: &Arguments,
        user_input: &Arc<user_activity::UserInput>,
        #[cfg(windows)] sign_in_title: String,
    ) {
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
            ));
        }
        #[cfg(windows)]
        let transport = self.transport(arguments, sign_in_title);
        #[cfg(not(windows))]
        let transport = self.transport(arguments);
        let mut backend_events = backend::start_with_context(
            self.account.clone(),
            self.store.clone(),
            transport,
            !arguments.read_only && self.mode.capabilities().work_presence,
            user_activity::track(user_input.clone()),
            self.context,
            self.presence.clone(),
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

    #[cfg(windows)]
    fn transport(
        &mut self,
        arguments: &Arguments,
        sign_in_title: String,
    ) -> Arc<dyn session::Transport> {
        let Some(endpoint) = arguments.endpoint.as_deref() else {
            let webview_folder = match self.context {
                TeamsContext::Work => WEBVIEW_FOLDER,
                TeamsContext::Personal => PERSONAL_WEBVIEW_FOLDER,
            };
            let user_data_folder = match arguments.database.as_deref().and_then(Path::parent) {
                Some(directory) => directory.join(webview_folder),
                None => data_path(&self.account, webview_folder),
            };
            crate::inline_video::configure(user_data_folder.clone(), self.os_sso);
            let transport = webview::start(webview::HostConfig {
                user_data_folder,
                os_sso: self.os_sso,
                window_title: sign_in_title,
                log: |line| app_base::diagnostics::record(line),
                apps: match self.context {
                    TeamsContext::Work => &session::App::ALL,
                    TeamsContext::Personal => &session::App::PERSONAL,
                },
            });
            self.task_dialog_host = Some(transport.clone());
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

    /// Unregisters the session's presence endpoint when the app quits.
    pub fn presence(&self) -> presence_link::Unregister {
        self.presence.clone()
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
            state.task_dialog_host = self.task_dialog_host;
        }
        Some(SessionEvents {
            receiver: self.events?,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser: self.browser,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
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
    ) -> Option<SessionEvents> {
        Some(SessionEvents {
            receiver: receiver?,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            guest: true,
        })
    }

    pub fn forward(self, state: Entity<AppState>, cx: &mut App) {
        let SessionEvents {
            mut receiver,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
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
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                if let BackendEvent::GuestOrgRefused(tenant_id) = &event
                    && let Some(browser) = &browser
                    && !state.read_with(cx, |state, _| state.call.is_some())
                    && browser.request_guest_sign_in(tenant_id)
                {
                    continue;
                }
                state.update(cx, |state, cx| state.apply(event, cx));
                app_base::diagnostics::record_if_slow(&kind, started.elapsed());
            }
        })
        .detach();
    }
}

pub(crate) fn data_path(account: &Account, name: &str) -> PathBuf {
    account
        .data_local_dir()
        .map(|folder| folder.join(name))
        .unwrap_or_else(|| PathBuf::from(name))
}

pub(crate) fn open_store(path: &Path) -> Store {
    for _ in 1..STORE_OPEN_ATTEMPTS {
        match Store::open(path) {
            Ok(store) => return store,
            Err(_) => std::thread::sleep(STORE_OPEN_INTERVAL),
        }
    }
    Store::open(path).expect("cache database")
}

/// Drops the work WebView2 profile once, so Microsoft's account picker shows after a refused
/// consumer token. The previous process may hold it a moment longer, hence the retries.
#[cfg(windows)]
fn drop_work_profile(account: &Account) {
    let folder = data_path(account, WEBVIEW_FOLDER);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while folder.exists() && std::time::Instant::now() < deadline {
        if std::fs::remove_dir_all(&folder).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    if folder.exists() {
        app_base::diagnostics::record("os sso: the work profile could not be removed");
    } else {
        // Keep OS SSO off, but do not drop a fresh sign-in on every later start.
        app_base::account_context::mark_os_sso_profile_dropped(account);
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
        let mut session = AccountSession::open(account.clone(), &arguments, false);
        #[cfg(windows)]
        session.start(&arguments, &user_activity::UserInput::new(), String::new());
        #[cfg(not(windows))]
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
    fn a_sign_out_left_to_retry_asks_for_an_email_whatever_the_flags() {
        let account = Account::named("session-test-sign-out-held").unwrap();
        let root = account.data_local_dir().unwrap();
        let flagged = [
            ("no flag", Arguments::default()),
            (
                "--personal",
                Arguments {
                    personal: true,
                    ..Arguments::default()
                },
            ),
            (
                "--endpoint",
                Arguments {
                    endpoint: Some("http://127.0.0.1:1".to_owned()),
                    ..Arguments::default()
                },
            ),
        ];
        for (flag, arguments) in &flagged {
            let session = AccountSession::open(account.clone(), arguments, true);
            let held = session.mode.needs_email_prompt;
            drop(session);
            // Held, the start saves no context either: `--personal` would adopt one.
            let context_saved = root.join("account-context.json").exists();
            let _ = std::fs::remove_dir_all(&root);
            assert!(held && !context_saved, "{flag}");
        }
        if let Some(parent) = root.parent() {
            let _ = std::fs::remove_dir(parent);
        }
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
        let session = AccountSession::open(account.clone(), &arguments, false);
        assert_eq!(session.mode.context, TeamsContext::Work);
        assert!(!session.mode.needs_email_prompt);
        assert!(database.is_file());
        assert!(!account.data_local_dir().unwrap().exists());

        let mut state = AppState::new(session.store.clone(), session.mode);
        session.connect(&mut state);
        assert_eq!(state.database, Some(database));
    }
}
