use std::collections::{HashMap, HashSet};
#[cfg(windows)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use session::{
    App, BoxFuture, Diagnosis, Error, OpenedTab, PERSONAL_SIGN_IN_EXPRESSION, PageLease, ParkClock,
    Result, TabChannel, TabCommand, TabEvent, Transport, is_login_url, is_personal_terms_page,
    parse_personal_sign_in, ready_personal_account,
};
use tokio::runtime::Handle;
#[cfg(windows)]
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::sync::{mpsc::UnboundedSender, watch};
use tokio::time::Instant;

#[cfg(windows)]
use crate::dialog::{DialogCommand, DialogEvent, DialogHandle, DialogSpec};

#[cfg(windows)]
const ENDPOINT_NAME: &str = "WebView2";
#[cfg(target_os = "macos")]
const ENDPOINT_NAME: &str = "WebKit";
const READY_WAIT: Duration = Duration::from_secs(30);

pub(crate) enum UiRequest {
    Call {
        app: App,
        command: TabCommand,
    },
    Subscribe {
        app: App,
        sink: UnboundedSender<TabEvent>,
    },
    Wake {
        app: App,
    },
    Hold {
        app: App,
        held: bool,
    },
    Retry,
    /// Shows the sign-in window. `force` brings a visible window forward and reopens one the
    /// user closed; without it the window is shown once until the session is online again.
    ShowLogin {
        force: bool,
    },
    /// Shows the sign-in window navigated to a specific guest tenant (`?tenantId=...`).
    ShowLoginForTenant {
        tenant_id: String,
    },
    /// Hides the sign-in window (for example when guest sign-in retries are exhausted).
    HideLogin,
    /// The session is online again: the next automatic `ShowLogin` may show the window.
    LoginSettled,
    #[cfg(windows)]
    OpenDialog {
        id: u64,
        spec: DialogSpec,
        events: UnboundedSender<DialogEvent>,
    },
    #[cfg(windows)]
    Dialog {
        id: u64,
        command: DialogCommand,
    },
}

#[derive(Debug, Clone, Default)]
pub struct HostState {
    pub ready: bool,
    pub failure: Option<String>,
    pub urls: HashMap<App, String>,
    /// Apps whose current URL is a sign-in page according to `SignInGate` provenance.
    pub(crate) sign_in_pending: HashSet<App>,
    /// True while any host window is visible on screen.
    pub login_visible: bool,
    /// Counts finished view loads and wakes, so a waiter tells an outcome from a url change.
    pub settled: u64,
}

/// Follows the sign-in window: see [`WebViewTransport::sign_in_watch`].
pub struct SignInWatch(watch::Receiver<HostState>);

impl SignInWatch {
    /// Waits until the user went through a sign-in page in the visible window and Teams is open
    /// again. `false` when the host is gone.
    pub async fn signed_in(&mut self) -> bool {
        let asked = |state: &HostState| state.login_visible && !state.sign_in_pending.is_empty();
        let done = |state: &HostState| {
            state.sign_in_pending.is_empty()
                && state.urls.iter().any(|(app, url)| app.is_app_url(url))
        };
        self.0.wait_for(asked).await.is_ok() && self.0.wait_for(done).await.is_ok()
    }
}

pub struct WebViewTransport {
    requests: mpsc::Sender<UiRequest>,
    waker: Arc<dyn Fn() + Send + Sync>,
    state: watch::Receiver<HostState>,
    ready_wait: Duration,
    os_sso: bool,
    expected_user: Option<session::ExpectedUser>,
    park_clock: Option<Arc<ParkClock>>,
    runtime: Handle,
    #[cfg(windows)]
    next_dialog: AtomicU64,
    /// When the last Retry went out, and the `settled` count it was sent at.
    last_retry: Mutex<Option<(Instant, u64)>>,
}

impl WebViewTransport {
    pub(crate) fn new(
        requests: mpsc::Sender<UiRequest>,
        waker: Arc<dyn Fn() + Send + Sync>,
        state: watch::Receiver<HostState>,
        os_sso: bool,
        expected_user: Option<session::ExpectedUser>,
        park_clock: Option<Arc<ParkClock>>,
        runtime: Handle,
    ) -> Self {
        WebViewTransport {
            requests,
            waker,
            state,
            ready_wait: READY_WAIT,
            os_sso,
            expected_user,
            park_clock,
            runtime,
            #[cfg(windows)]
            next_dialog: AtomicU64::new(1),
            last_retry: Mutex::new(None),
        }
    }

    #[cfg(windows)]
    pub fn open_dialog(&self, spec: DialogSpec) -> (DialogHandle, UnboundedReceiver<DialogEvent>) {
        let id = self.next_dialog.fetch_add(1, Ordering::Relaxed);
        let (events, receiver) = unbounded_channel();
        let handle = DialogHandle {
            id,
            requests: self.requests.clone(),
            waker: self.waker.clone(),
        };
        let _ = self.send(UiRequest::OpenDialog { id, spec, events });
        (handle, receiver)
    }

    pub fn sign_in_watch(&self) -> SignInWatch {
        SignInWatch(self.state.clone())
    }

    /// Shows the sign-in window. See [`UiRequest::ShowLogin`].
    pub fn show_login(&self, force: bool) {
        let _ = self.send(UiRequest::ShowLogin { force });
    }

    /// Shows the sign-in window navigated to a guest tenant.
    pub fn show_login_for_tenant(&self, tenant_id: &str) {
        let _ = self.send(UiRequest::ShowLoginForTenant {
            tenant_id: tenant_id.to_owned(),
        });
    }

    /// Hides the sign-in window.
    pub fn hide_login(&self) {
        let _ = self.send(UiRequest::HideLogin);
    }

    /// Whether any sign-in window is currently visible.
    pub fn login_visible(&self) -> bool {
        self.state.borrow().login_visible
    }

    /// Lets the next automatic sign-in prompt show the window again.
    pub fn login_settled(&self) {
        let _ = self.send(UiRequest::LoginSettled);
    }

    /// Views that failed to come back (e.g. a failed wake after sleep) stay down until a
    /// `Retry`, and only `check` sent one. Asks for one at most every `ready_wait`, so a
    /// broken host is not restarted by every caller, and waits until that restart settles.
    async fn wait_until_ready(&self) -> bool {
        let mut state = self.state.clone();
        if state.borrow_and_update().ready {
            return true;
        }
        let before = state.borrow().settled;
        let settled = if state.borrow().failure.is_some() {
            let Some(sent_at) = self.retry_from(before) else {
                return false;
            };
            // The restart's load, or a wake already building views, settles next.
            tokio::time::timeout(
                self.ready_wait,
                state.wait_for(|state| state.settled > sent_at),
            )
            .await
        } else {
            tokio::time::timeout(
                self.ready_wait,
                state.wait_for(|state| state.ready || state.failure.is_some()),
            )
            .await
        };
        matches!(settled, Ok(Ok(state)) if state.ready)
    }

    /// The `settled` count to wait past: a Retry still on its way is joined, a new one is sent
    /// when none went out within `ready_wait`. `None` when the last Retry already failed.
    fn retry_from(&self, settled: u64) -> Option<u64> {
        let mut last = self.last_retry.lock().unwrap();
        if let Some((at, sent_at)) = *last
            && at.elapsed() < self.ready_wait
        {
            return (settled == sent_at).then_some(sent_at);
        }
        self.send(UiRequest::Retry).ok()?;
        *last = Some((Instant::now(), settled));
        Some(settled)
    }

    /// The page of `app` with the number of its load, `None` while it signs in or the views are down.
    pub fn loaded_page(&self, app: App) -> Option<(u64, String)> {
        let state = self.state.borrow();
        let url = state.urls.get(&app).filter(|url| !is_login_url(url))?;
        let loaded = state.ready && !state.sign_in_pending.contains(&app);
        loaded.then(|| (state.settled, url.clone()))
    }

    /// Opens the page without counting it as a use that keeps it loaded.
    pub async fn open_unnoticed(&self, app: App, with_events: bool) -> Result<Option<OpenedTab>> {
        if !self.wait_until_ready().await {
            return Ok(None);
        }
        let channel = TabChannel::new(with_events);
        if let Some(sink) = channel.event_sink {
            self.send(UiRequest::Subscribe { app, sink })?;
        }
        let requests = self.requests.clone();
        let waker = self.waker.clone();
        let mut commands = channel.commands;
        self.runtime.spawn(async move {
            while let Some(command) = commands.recv().await {
                if requests.send(UiRequest::Call { app, command }).is_err() {
                    break;
                }
                waker();
            }
        });
        Ok(Some((channel.control, channel.events)))
    }

    fn touch(&self) {
        if let Some(clock) = &self.park_clock {
            clock.touch();
        }
    }

    fn send(&self, request: UiRequest) -> Result<()> {
        self.requests
            .send(request)
            .map_err(|_| no_browser("the webview thread stopped".into()))?;
        (self.waker)();
        Ok(())
    }
}

fn no_browser(reason: String) -> Error {
    Error::NoBrowser {
        endpoint: ENDPOINT_NAME.into(),
        reason,
    }
}

impl Transport for WebViewTransport {
    fn shows_sign_in_itself(&self) -> bool {
        true
    }

    fn expected_user(&self) -> Option<String> {
        self.expected_user.as_ref().and_then(|user| user())
    }

    fn check(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let mut state = self.state.clone();
            let settled = state.wait_for(|state| state.ready || state.failure.is_some());
            let state = tokio::time::timeout(self.ready_wait, settled)
                .await
                .map_err(|_| no_browser(format!("{ENDPOINT_NAME} did not start in time")))?
                .map_err(|_| no_browser("the webview thread stopped".into()))?;
            match &state.failure {
                Some(reason) if !state.ready => {
                    let error = no_browser(reason.clone());
                    let _ = self.send(UiRequest::Retry);
                    Err(error)
                }
                _ => Ok(()),
            }
        })
    }

    fn open(&self, app: App, with_events: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
        Box::pin(async move {
            self.touch();
            self.open_unnoticed(app, with_events).await
        })
    }

    fn wake(&self, app: App) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            self.touch();
            self.send(UiRequest::Wake { app })
        })
    }

    fn lease_page(&self, _app: App) -> BoxFuture<'_, Option<PageLease>> {
        Box::pin(async move {
            match &self.park_clock {
                Some(clock) => Some(clock.lease().await),
                None => None,
            }
        })
    }

    fn hold(&self, app: App, held: bool) {
        if let Some(clock) = &self.park_clock {
            if !held {
                // What ends a call would still run in the page, so the quiet period starts first.
                clock.touch();
            }
            clock.hold(held);
        }
        let _ = self.send(UiRequest::Hold { app, held });
    }

    fn diagnose(&self, apps: &'static [App]) -> BoxFuture<'_, Result<Diagnosis>> {
        Box::pin(async move {
            let state = self.state.borrow();
            Ok(Diagnosis {
                login_pending: state.urls.values().any(|url| is_login_url(url))
                    || apps.iter().any(|app| state.sign_in_pending.contains(app)),
                app_tab_open: state.ready && apps.iter().any(|app| state.urls.contains_key(app)),
            })
        })
    }

    fn os_sso_took_personal_account(&self) -> bool {
        self.os_sso
            && self
                .state
                .borrow()
                .urls
                .get(&App::Teams)
                .is_some_and(|url| is_personal_terms_page(url))
    }

    /// Work startup only creates the Teams view. After a personal sign-in that view sits on
    /// Teams Free, so the default `App::Personal` lookup would miss it.
    fn personal_account(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move {
            let app = {
                let state = self.state.borrow();
                if state.urls.contains_key(&App::Personal) {
                    App::Personal
                } else {
                    App::Teams
                }
            };
            let on_personal = self
                .state
                .borrow()
                .urls
                .get(&app)
                .is_some_and(|url| App::Personal.is_app_url(url));
            if !on_personal {
                return None;
            }
            let (control, _) = self.open_unnoticed(app, false).await.ok()??;
            let value = control.evaluate(&PERSONAL_SIGN_IN_EXPRESSION).await.ok()?;
            ready_personal_account(&parse_personal_sign_in(&value))
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    struct FakeUi {
        transport: WebViewTransport,
        state: watch::Sender<HostState>,
        requests: mpsc::Receiver<UiRequest>,
    }

    fn fake_ui() -> FakeUi {
        fake_ui_with_os_sso(true)
    }

    fn fake_ui_with_os_sso(os_sso: bool) -> FakeUi {
        let (sender, requests) = mpsc::channel();
        let (state, receiver) = watch::channel(HostState::default());
        FakeUi {
            transport: WebViewTransport::new(
                sender,
                Arc::new(|| {}),
                receiver,
                os_sso,
                None,
                None,
                Handle::current(),
            ),
            state,
            requests,
        }
    }

    fn ready(urls: &[(App, &str)]) -> HostState {
        HostState {
            ready: true,
            failure: None,
            urls: urls
                .iter()
                .map(|&(app, url)| (app, url.to_owned()))
                .collect(),
            ..HostState::default()
        }
    }

    #[tokio::test]
    async fn a_sign_in_counts_once_the_visible_page_is_back_on_teams() {
        let (sender, receiver) = watch::channel(HostState::default());
        let mut watched = SignInWatch(receiver);
        let signed_in = tokio::spawn(async move { watched.signed_in().await });
        let show = |url: &str, pending: bool, visible: bool| {
            sender.send_modify(|state| {
                state.urls.insert(App::Teams, url.to_owned());
                state.login_visible = visible;
                state.sign_in_pending.clear();
                if pending {
                    state.sign_in_pending.insert(App::Teams);
                }
            });
        };
        let (teams, login) = (
            "https://teams.cloud.microsoft/v2/",
            "https://login.microsoftonline.com/",
        );
        for (url, pending, visible) in [
            (teams, false, false),
            // A silent redirect through the sign-in page is no sign-in.
            (login, true, false),
            (teams, false, false),
            (login, true, true),
        ] {
            show(url, pending, visible);
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(!signed_in.is_finished(), "{url} {pending} {visible}");
        }
        show(teams, false, true);
        assert!(signed_in.await.unwrap());
    }

    #[tokio::test]
    async fn check_waits_for_the_webviews() {
        let ui = fake_ui();
        let state = ui.state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            state.send_replace(ready(&[]));
        });
        ui.transport.check().await.unwrap();
    }

    #[tokio::test]
    async fn check_reports_a_start_failure_as_no_browser() {
        let ui = fake_ui();
        ui.state.send_replace(HostState {
            failure: Some("WebView2 runtime missing".into()),
            ..HostState::default()
        });
        let error = ui.transport.check().await.unwrap_err();
        assert!(matches!(error, Error::NoBrowser { .. }), "{error}");
        assert!(matches!(ui.requests.try_recv(), Ok(UiRequest::Retry)));
    }

    #[tokio::test(start_paused = true)]
    async fn open_after_a_failed_wake_asks_for_a_retry_and_waits_for_the_views() {
        let ui = fake_ui();
        ui.state.send_replace(HostState {
            failure: Some("wake failed".into()),
            ..HostState::default()
        });
        let state = ui.state.clone();
        tokio::spawn(async move {
            // A view navigating is no outcome; the load that follows is.
            tokio::time::sleep(Duration::from_secs(1)).await;
            state.send_modify(|state| {
                state
                    .urls
                    .insert(App::Teams, "https://teams.cloud.microsoft/".into());
            });
            tokio::time::sleep(Duration::from_secs(1)).await;
            state.send_replace(HostState {
                settled: 1,
                ..ready(&[])
            });
        });
        let opened = ui.transport.open(App::Teams, false).await.unwrap();
        assert!(opened.is_some(), "the restarted views answer");
        assert!(matches!(ui.requests.try_recv(), Ok(UiRequest::Retry)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_broken_webview_is_restarted_once_and_then_answers_at_once() {
        let ui = fake_ui();
        let broken = HostState {
            failure: Some("WebView2 runtime missing".into()),
            ..HostState::default()
        };
        ui.state.send_replace(broken.clone());
        let state = ui.state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            state.send_replace(HostState {
                settled: 1,
                ..broken
            });
        });
        let started = tokio::time::Instant::now();
        assert!(
            ui.transport
                .open(App::Teams, false)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            started.elapsed() < READY_WAIT,
            "a failed restart ends the wait"
        );
        let again = tokio::time::Instant::now();
        assert!(
            ui.transport
                .open(App::Teams, false)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(again.elapsed(), Duration::ZERO, "no second wait");
        assert!(matches!(ui.requests.try_recv(), Ok(UiRequest::Retry)));
        assert!(ui.requests.try_recv().is_err(), "only one restart asked");
        tokio::time::advance(READY_WAIT).await;
        assert!(
            ui.transport
                .open(App::Teams, false)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            matches!(ui.requests.try_recv(), Ok(UiRequest::Retry)),
            "asked again once ready_wait passed"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_second_caller_joins_the_restart_already_on_its_way() {
        let ui = fake_ui();
        ui.state.send_replace(HostState {
            failure: Some("wake failed".into()),
            ..HostState::default()
        });
        let state = ui.state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            state.send_replace(HostState {
                settled: 1,
                ..ready(&[])
            });
        });
        let (first, second) = tokio::join!(
            ui.transport.open(App::Teams, false),
            ui.transport.open(App::Teams, false)
        );
        assert!(first.unwrap().is_some() && second.unwrap().is_some());
        assert!(matches!(ui.requests.try_recv(), Ok(UiRequest::Retry)));
        assert!(ui.requests.try_recv().is_err(), "one restart for both");
    }

    #[tokio::test(start_paused = true)]
    async fn open_before_the_first_load_waits_then_has_no_tab() {
        let ui = fake_ui();
        assert!(
            ui.transport
                .open(App::Teams, false)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn show_login_asks_the_ui_thread_with_the_force_flag() {
        let ui = fake_ui();
        ui.transport.show_login(false);
        assert!(matches!(
            ui.requests.try_recv(),
            Ok(UiRequest::ShowLogin { force: false })
        ));
        ui.transport.show_login(true);
        assert!(matches!(
            ui.requests.try_recv(),
            Ok(UiRequest::ShowLogin { force: true })
        ));
        ui.transport.login_settled();
        assert!(matches!(
            ui.requests.try_recv(),
            Ok(UiRequest::LoginSettled)
        ));
        ui.transport.show_login_for_tenant("guest-tenant-1");
        assert!(matches!(
            ui.requests.try_recv(),
            Ok(UiRequest::ShowLoginForTenant { tenant_id }) if tenant_id == "guest-tenant-1"
        ));
    }

    #[tokio::test]
    async fn calls_reach_the_ui_thread_and_answers_come_back() {
        let ui = fake_ui();
        ui.state.send_replace(ready(&[]));
        let (control, events) = ui.transport.open(App::Teams, false).await.unwrap().unwrap();
        assert!(events.is_none());
        let requests = ui.requests;
        let answer = tokio::task::spawn_blocking(move || match requests.recv().unwrap() {
            UiRequest::Call { app, command } => {
                assert_eq!(app, App::Teams);
                assert_eq!(command.method, "Page.reload");
                command.respond(Ok(json!({"done": true})));
            }
            _ => panic!("expected a call"),
        });
        let result: Value = control.call("Page.reload", json!({})).await.unwrap();
        answer.await.unwrap();
        assert_eq!(result, json!({"done": true}));
    }

    #[tokio::test]
    async fn a_call_and_a_running_script_keep_a_personal_page_where_it_is() {
        let mut ui = fake_ui();
        let clock = ParkClock::new();
        ui.transport.park_clock = Some(clock.clone());
        ui.state
            .send_replace(ready(&[(App::Personal, "https://teams.live.com/v2/")]));

        let attempt = clock.mark_use();
        ui.transport
            .open_unnoticed(App::Personal, false)
            .await
            .unwrap();
        assert!(clock.may_navigate(attempt), "its own look is no use");
        ui.transport.open(App::Personal, false).await.unwrap();
        assert!(!clock.may_navigate(attempt));

        let attempt = clock.mark_use();
        ui.transport.hold(App::Personal, true);
        assert!(!clock.may_navigate(attempt));
        ui.transport.hold(App::Personal, false);
        assert!(!clock.held());

        let lease = ui.transport.lease_page(App::Personal).await;
        assert!(clock.try_claim_page().is_none());
        drop(lease);
        assert!(clock.try_claim_page().is_some());
    }

    #[tokio::test]
    async fn a_page_that_signs_in_is_not_loaded() {
        let ui = fake_ui();
        let page = |url: &str| {
            ui.state.send_replace(ready(&[(App::Personal, url)]));
            ui.transport.loaded_page(App::Personal).map(|(_, url)| url)
        };
        assert_eq!(page("https://login.live.com/oauth20_authorize.srf"), None);
        let teams = "https://teams.live.com/v2/";
        assert_eq!(page(teams).as_deref(), Some(teams));
        ui.state.send_modify(|state| state.ready = false);
        assert_eq!(ui.transport.loaded_page(App::Personal), None);
    }

    #[tokio::test]
    async fn open_with_events_subscribes_first() {
        let ui = fake_ui();
        ui.state.send_replace(ready(&[]));
        let (_control, events) = ui.transport.open(App::Teams, true).await.unwrap().unwrap();
        let mut events = events.unwrap();
        let UiRequest::Subscribe { app, sink } = ui.requests.recv().unwrap() else {
            panic!("expected a subscription");
        };
        assert_eq!(app, App::Teams);
        let event = TabEvent {
            method: "Runtime.bindingCalled".into(),
            params: json!({"name": "sink", "payload": "{}"}),
        };
        sink.send(event.clone()).unwrap();
        assert_eq!(events.recv().await, Some(event));
    }

    #[tokio::test]
    async fn diagnose_sees_a_login_page() {
        let ui = fake_ui();
        ui.state.send_replace(ready(&[(
            App::Teams,
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
        )]));
        let diagnosis = ui.transport.diagnose(&App::ALL).await.unwrap();
        assert!(diagnosis.login_pending);
        assert!(diagnosis.app_tab_open);
    }

    #[tokio::test]
    async fn diagnose_sees_a_federated_idp_only_with_provenance() {
        let ui = fake_ui();
        ui.state
            .send_replace(ready(&[(App::Teams, "https://idp.example.org/adfs/ls/")]));
        let without_provenance = ui.transport.diagnose(&App::ALL).await.unwrap();
        assert!(!without_provenance.login_pending);
        assert!(without_provenance.app_tab_open);

        let mut with_pending = ready(&[(App::Teams, "https://idp.example.org/adfs/ls/")]);
        with_pending.sign_in_pending.insert(App::Teams);
        ui.state.send_replace(with_pending);
        let with_provenance = ui.transport.diagnose(&App::ALL).await.unwrap();
        assert!(with_provenance.login_pending);
        assert!(with_provenance.app_tab_open);

        let personal = ui.transport.diagnose(&App::PERSONAL).await.unwrap();
        assert!(!personal.login_pending);
    }

    #[tokio::test]
    async fn diagnose_keeps_work_login_pending_for_personal_handoff() {
        let ui = fake_ui();
        ui.state.send_replace(ready(&[(
            App::Teams,
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
        )]));
        let personal = ui.transport.diagnose(&App::PERSONAL).await.unwrap();
        assert!(personal.login_pending);
        assert!(!personal.app_tab_open);
    }

    #[tokio::test]
    async fn only_os_sso_in_the_work_tab_can_take_a_personal_account() {
        let took_personal = |os_sso: bool, app: App, url: &str| {
            let ui = fake_ui_with_os_sso(os_sso);
            ui.state.send_replace(ready(&[(app, url)]));
            ui.transport.os_sso_took_personal_account()
        };
        let terms = "https://account.live.com/tou/accrue";
        assert!(took_personal(true, App::Teams, terms));
        // Without OS single sign-on the user chose the account.
        assert!(!took_personal(false, App::Teams, terms));
        assert!(!took_personal(true, App::Personal, terms));
        assert!(!took_personal(
            true,
            App::Teams,
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize"
        ));
    }
}
