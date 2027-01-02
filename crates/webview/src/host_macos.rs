//! The sign-in window and the hidden Teams page on macOS, in WebKit (ADR 0141).
//!
//! WebKit belongs to the main thread, which the app's window system runs. Requests of the
//! [`WebViewTransport`] therefore reach the host through the main queue, and everything below
//! `HOSTS` is only touched there.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use block2::{DynBlock, RcBlock};
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSBackingStoreType, NSEvent, NSEventModifierFlags,
    NSWindow, NSWindowDelegate, NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSDate, NSDictionary, NSError, NSHTTPCookie, NSMutableDictionary, NSPoint, NSRect,
    NSRunLoop, NSSize, NSString, NSURL, NSURLRequest, NSUUID,
};
use objc2_web_kit::{
    WKContentWorld, WKFrameInfo, WKInactiveSchedulingPolicy, WKMediaCaptureType, WKNavigation,
    WKNavigationAction, WKNavigationDelegate, WKPermissionDecision, WKScriptMessage,
    WKScriptMessageHandler, WKSecurityOrigin, WKUIDelegate, WKUserContentController, WKUserScript,
    WKUserScriptInjectionTime, WKWebView, WKWebViewConfiguration, WKWebsiteDataStore,
    WKWindowFeatures,
};
use serde_json::{Value, json};
use session::{App, Error, TabCommand};
use tokio::sync::watch;

use crate::cdp_failure::{CallContext, failure_reason, tab_state};
use crate::fanout::Subscribers;
use crate::park::{ParkDecision, ParkGate};
use crate::sign_in::{SignInGate, SourceAction, WakeAction, guest_tenant_start_url};
use crate::transport::{HostState, UiRequest, WebViewTransport};
use crate::wk_script::{
    Cookie, binding_event, binding_script, evaluate_answer, evaluate_body, navigated_event,
    store_uuid,
};

/// Teams turns away a browser it does not know, and WebKit names no browser by itself.
const SAFARI_NAME: &str = "Version/18.0 Safari/605.1.15";
/// Reported for a page that did not load, as Chromium does; the session asks for it.
const ERROR_PAGE: &str = "chrome-error://webkit/";
const LOGIN_SHOW_DELAY: Duration = Duration::from_secs(4);
const PARK_DELAY: Duration = Duration::from_secs(60);
const WINDOW_SIZE: NSSize = NSSize::new(1100., 800.);
const REMOVE_STORE_LIMIT: Duration = Duration::from_secs(10);

pub type LoginHint = Arc<dyn Fn() -> Option<String> + Send + Sync>;

#[derive(Clone)]
pub struct HostConfig {
    /// Where WebKit keeps the cookies and the storage of the pages, see [`remove_stores`].
    pub store: String,
    /// In place of Safari's.
    pub user_agent: Option<String>,
    /// The account that the first page signs in, when one is known. Read at every start.
    pub login_hint: LoginHint,
    /// Whose chats the app's cache holds. No token of another account is used for it.
    pub expected_user: Option<session::ExpectedUser>,
    pub window_title: String,
    pub log: Arc<dyn Fn(&str) + Send + Sync>,
    /// Work or personal surface(s) this host opens and parks (ADR 0031).
    pub apps: &'static [App],
    /// Set for a personal account: the app moves the page to its park page itself, by this clock.
    pub park_clock: Option<Arc<session::ParkClock>>,
    /// Runs the tasks that pass page commands to the main thread.
    pub runtime: tokio::runtime::Handle,
}

struct Page {
    webview: Retained<WKWebView>,
    window: Retained<SignInWindow>,
    delegate: Retained<PageDelegate>,
    bindings: BTreeSet<String>,
    /// Run in every new document, after the bindings.
    scripts: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Timer {
    Login,
    Park,
}

struct Host {
    id: u64,
    config: HostConfig,
    pages: RefCell<HashMap<App, Page>>,
    subscribers: RefCell<Subscribers>,
    park_gate: RefCell<ParkGate>,
    sign_in: RefCell<HashMap<App, SignInGate>>,
    state: watch::Sender<HostState>,
    requests: mpsc::Receiver<UiRequest>,
    /// An automatic `ShowLogin` already opened the window for this sign-in. Cleared on
    /// `LoginSettled`, so a closed window stays closed until the banner asks again.
    login_prompted: Cell<bool>,
    /// The run each timer waits for: one that was set again or stopped finds another number.
    timers: RefCell<HashMap<(App, Timer), u64>>,
    next_number: Cell<u64>,
    /// `Page.navigate` calls that wait until the new page is there or will not come.
    navigating: RefCell<HashMap<App, (Retained<WKNavigation>, TabCommand)>>,
}

thread_local! {
    static HOSTS: RefCell<HashMap<u64, Rc<Host>>> = RefCell::default();
}

fn host(id: u64) -> Option<Rc<Host>> {
    HOSTS.with_borrow(|hosts| hosts.get(&id).cloned())
}

fn on_main(work: impl FnOnce(MainThreadMarker) + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        work(MainThreadMarker::new().expect("the main queue runs on the main thread"));
    });
}

/// Starts the pages on the main queue; the transport answers once they exist.
pub fn start(config: HostConfig) -> Arc<WebViewTransport> {
    static NEXT_HOST: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_HOST.fetch_add(1, Ordering::Relaxed);
    let (requests_sender, requests) = mpsc::channel();
    let (state, state_receiver) = watch::channel(HostState::default());
    let expected_user = config.expected_user.clone();
    let park_clock = config.park_clock.clone();
    let runtime = config.runtime.clone();
    on_main(move |main_thread| {
        let host = Rc::new(Host {
            id,
            config,
            pages: RefCell::default(),
            subscribers: RefCell::default(),
            park_gate: RefCell::default(),
            sign_in: RefCell::default(),
            state,
            requests,
            login_prompted: Cell::new(false),
            timers: RefCell::default(),
            next_number: Cell::new(0),
            navigating: RefCell::default(),
        });
        HOSTS.with_borrow_mut(|hosts| hosts.insert(id, host.clone()));
        host.load(main_thread);
        host.drain(main_thread);
    });
    let waker = Arc::new(move || {
        on_main(move |main_thread| {
            if let Some(host) = host(id) {
                host.drain(main_thread);
            }
        });
    });
    Arc::new(WebViewTransport::new(
        requests_sender,
        waker,
        state_receiver,
        false,
        expected_user,
        park_clock,
        runtime,
    ))
}

impl Host {
    fn load(self: &Rc<Self>, main_thread: MainThreadMarker) {
        let login_hint = (self.config.login_hint)();
        for &app in self.config.apps {
            let page = self.create_page(app, main_thread);
            self.pages.borrow_mut().insert(app, page);
            self.navigate(app, &app.start_url_for(login_hint.as_deref()));
        }
        self.state.send_modify(|state| {
            state.ready = true;
            state.failure = None;
            state.settled += 1;
        });
    }

    fn create_page(&self, app: App, main_thread: MainThreadMarker) -> Page {
        let delegate = PageDelegate::new(self.id, app, main_thread);
        let window = SignInWindow::new(&self.config.window_title, main_thread);
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        let webview = unsafe {
            let configuration = WKWebViewConfiguration::new(main_thread);
            configuration.setWebsiteDataStore(&data_store(&self.config.store, main_thread));
            configuration.setApplicationNameForUserAgent(Some(&NSString::from_str(SAFARI_NAME)));
            // WebKit stops the timers of a page that no window shows, and with them Teams'
            // connection for new messages.
            let preferences = configuration.preferences();
            preferences.setInactiveSchedulingPolicy(WKInactiveSchedulingPolicy::None);
            // The policy leaves the timers of a hidden page on a grid of one second.
            if preferences.respondsToSelector(sel!(_setHiddenPageDOMTimerThrottlingEnabled:)) {
                let _: () =
                    msg_send![&*preferences, _setHiddenPageDOMTimerThrottlingEnabled: false];
            }
            let webview = WKWebView::initWithFrame_configuration(
                WKWebView::alloc(main_thread),
                NSRect::new(NSPoint::ZERO, WINDOW_SIZE),
                &configuration,
            );
            if let Some(user_agent) = &self.config.user_agent {
                webview.setCustomUserAgent(Some(&NSString::from_str(user_agent)));
            }
            webview.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            webview.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            webview
        };
        webview.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        window.setContentView(Some(&webview));
        Page {
            webview,
            window,
            delegate,
            bindings: BTreeSet::new(),
            scripts: Vec::new(),
        }
    }

    fn webview(&self, app: App) -> Option<Retained<WKWebView>> {
        self.pages
            .borrow()
            .get(&app)
            .map(|page| page.webview.clone())
    }

    fn window(&self, app: App) -> Option<Retained<SignInWindow>> {
        self.pages
            .borrow()
            .get(&app)
            .map(|page| page.window.clone())
    }

    fn with_gate<Answer>(&self, app: App, work: impl FnOnce(&mut SignInGate) -> Answer) -> Answer {
        work(self.sign_in.borrow_mut().entry(app).or_default())
    }

    fn current_url(&self, app: App) -> String {
        self.state
            .borrow()
            .urls
            .get(&app)
            .cloned()
            .unwrap_or_default()
    }

    fn navigate(&self, app: App, url: &str) -> Option<Retained<WKNavigation>> {
        let (webview, request) = (self.webview(app)?, url_request(url)?);
        let navigation = unsafe { webview.loadRequest(&request) };
        if !app.is_park_url(url) {
            self.with_gate(app, |gate| gate.note_navigation_started(Instant::now()));
        }
        navigation
    }

    /// Answers the `Page.navigate` that started `navigation`, if one did.
    fn navigated(&self, app: App, navigation: Option<&WKNavigation>, answer: Value) {
        let mut navigating = self.navigating.borrow_mut();
        let waits = (navigating.get(&app).zip(navigation))
            .is_some_and(|((started, _), navigation)| std::ptr::eq(&**started, navigation));
        if waits && let Some((_, command)) = navigating.remove(&app) {
            command.respond(Ok(answer));
        }
    }

    fn reload(&self, app: App, webview: &WKWebView) {
        if matches!(self.current_url(app).as_str(), "" | ERROR_PAGE) {
            // Nothing was loaded, so WebKit has nothing to load again.
            let login_hint = (self.config.login_hint)();
            self.navigate(app, &app.start_url_for(login_hint.as_deref()));
        } else {
            unsafe { webview.reload() };
        }
    }

    fn set_timer(&self, app: App, timer: Timer, delay: Duration) {
        let number = self.number();
        self.timers.borrow_mut().insert((app, timer), number);
        let id = self.id;
        let when = DispatchTime::try_from(delay).unwrap_or(DispatchTime::NOW);
        let _ = DispatchQueue::main().after(when, move || {
            let main_thread =
                MainThreadMarker::new().expect("the main queue runs on the main thread");
            let Some(host) = host(id) else { return };
            let due = host.timers.borrow().get(&(app, timer)) == Some(&number);
            if due {
                host.timers.borrow_mut().remove(&(app, timer));
                match timer {
                    Timer::Login => host.login_timer(app, main_thread),
                    Timer::Park => host.park_timer(app),
                }
            }
        });
    }

    fn stop_timer(&self, app: App, timer: Timer) {
        self.timers.borrow_mut().remove(&(app, timer));
    }

    fn number(&self) -> u64 {
        self.next_number.set(self.next_number.get() + 1);
        self.next_number.get()
    }

    fn url_changed(&self, app: App, url: String) {
        let action = self.with_gate(app, |gate| {
            let prompted = self.login_prompted.get();
            gate.on_source_changed(app, &url, self.visible(app), prompted, Instant::now())
        });
        let sign_in_pending = self.with_gate(app, |gate| gate.is_sign_in_page(&url));
        self.state.send_modify(|state| {
            state.urls.insert(app, url);
            if sign_in_pending {
                state.sign_in_pending.insert(app);
            } else {
                state.sign_in_pending.remove(&app);
            }
        });
        match action {
            SourceAction::ArmTimer => self.set_timer(app, Timer::Login, LOGIN_SHOW_DELAY),
            SourceAction::DisarmTimer => self.stop_timer(app, Timer::Login),
            SourceAction::Hide => {
                self.stop_timer(app, Timer::Login);
                self.hide(app);
                self.sync_login_visible();
            }
            SourceAction::Keep => {}
        }
    }

    fn loaded(&self, app: App) {
        if is_running_app(app, &self.current_url(app)) {
            self.set_timer(app, Timer::Park, PARK_DELAY);
        }
    }

    fn login_timer(&self, app: App, main_thread: MainThreadMarker) {
        let url = self.current_url(app);
        let visible = self.visible(app);
        if self.with_gate(app, |gate| {
            gate.on_login_timer(&url, visible, Instant::now())
        }) {
            self.show(app, main_thread);
        }
    }

    /// A visible window is the sign-in on the Teams page itself, which has to stay.
    fn park_timer(&self, app: App) {
        if self.config.park_clock.is_some() {
            return;
        }
        let decision = if self.visible(app) {
            ParkDecision::Wait
        } else {
            self.park_gate.borrow_mut().decide(app)
        };
        let url = self.current_url(app);
        match decision {
            ParkDecision::Wait => self.set_timer(app, Timer::Park, PARK_DELAY),
            ParkDecision::Park if is_running_app(app, &url) => {
                self.navigate(app, app.park_url_like(&url));
            }
            ParkDecision::Park => {}
        }
    }

    fn drain(self: &Rc<Self>, main_thread: MainThreadMarker) {
        while let Ok(request) = self.requests.try_recv() {
            match request {
                UiRequest::Call { app, command } => self.call(app, command, main_thread),
                UiRequest::Subscribe { app, sink } => self.subscribers.borrow_mut().add(app, sink),
                UiRequest::Wake { app } => self.wake(app, main_thread),
                UiRequest::Hold { app, held } => self.park_gate.borrow_mut().hold(app, held),
                UiRequest::Retry => {
                    if !self.state.borrow().ready {
                        self.restart(main_thread);
                    }
                }
                UiRequest::ShowLogin { force } => self.show_login(force, main_thread),
                UiRequest::ShowLoginForTenant { tenant_id } => {
                    self.show_login_for_tenant(&tenant_id, main_thread);
                }
                UiRequest::HideLogin => self.hide_login(),
                UiRequest::LoginSettled => {
                    self.login_prompted.set(false);
                    self.settle_login_windows();
                }
            }
        }
    }

    fn call(self: &Rc<Self>, app: App, mut command: TabCommand, main_thread: MainThreadMarker) {
        let Some(webview) = self.webview(app) else {
            return command.respond(Err(Error::Cdp("webview is restarting".into())));
        };
        if !command.begin_dispatch() {
            return;
        }
        let method = command.method.clone();
        let params = std::mem::take(&mut command.params);
        let text = |key: &str| params[key].as_str().unwrap_or_default();
        match method.as_str() {
            "Runtime.evaluate" => self.evaluate(app, &webview, text("expression"), command),
            "Runtime.addBinding" => {
                self.add_binding(app, text("name"), main_thread);
                command.respond(Ok(json!({})));
            }
            "Page.addScriptToEvaluateOnNewDocument" => {
                let identifier = self.number().to_string();
                if let Some(page) = self.pages.borrow_mut().get_mut(&app) {
                    let script = (identifier.clone(), text("source").to_owned());
                    page.scripts.push(script);
                    page.install_scripts(main_thread);
                }
                command.respond(Ok(json!({"identifier": identifier})));
            }
            "Page.removeScriptToEvaluateOnNewDocument" => {
                if let Some(page) = self.pages.borrow_mut().get_mut(&app) {
                    page.scripts.retain(|(id, _)| id != text("identifier"));
                    page.install_scripts(main_thread);
                }
                command.respond(Ok(json!({})));
            }
            "Page.navigate" => {
                let Some(navigation) = self.navigate(app, text("url")) else {
                    let reason = "Page.navigate: no such address";
                    return command.respond(Err(Error::Cdp(reason.into())));
                };
                let replaced = (self.navigating.borrow_mut()).insert(app, (navigation, command));
                if let Some((_, command)) = replaced {
                    command.respond(Ok(json!({"errorText": "another navigation came"})));
                }
            }
            "Page.stopLoading" => {
                unsafe { webview.stopLoading() };
                command.respond(Ok(json!({})));
            }
            "Page.reload" => {
                self.reload(app, &webview);
                command.respond(Ok(json!({})));
            }
            "Storage.getCookies" => read_cookies(&webview, command),
            "Storage.setCookies" => write_cookies(&webview, &params["cookies"], command),
            // Bindings and navigations are always reported.
            "Runtime.enable" | "Runtime.disable" | "Page.enable" | "Page.disable" => {
                command.respond(Ok(json!({})));
            }
            _ => command.respond(Err(Error::Cdp(format!("WebKit has no {method}")))),
        }
    }

    fn evaluate(
        self: &Rc<Self>,
        app: App,
        webview: &WKWebView,
        expression: &str,
        command: TabCommand,
    ) {
        let url = self.current_url(app);
        if expression == "document.URL" && url == ERROR_PAGE {
            return command.respond(Ok(json!({"result": {"value": ERROR_PAGE}})));
        }
        self.park_gate.borrow_mut().command_started(app);
        let pending = Cell::new(Some(command));
        let (host, bytes) = (Rc::downgrade(self), expression.len());
        let answered = RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
            let Some(command) = pending.take() else {
                return;
            };
            let host = host.upgrade();
            if let Some(host) = &host {
                host.park_gate.borrow_mut().command_finished(app);
            }
            // SAFETY: WebKit passes null or an object that lives for the whole call.
            let (value, error) = unsafe { (value.as_ref(), error.as_ref()) };
            let text = value.and_then(|value| value.downcast_ref::<NSString>());
            command.respond(match text {
                Some(text) => Ok(evaluate_answer(&text.to_string())),
                None => {
                    let reason = error.map_or_else(
                        || "no answer".to_owned(),
                        |error| error.localizedDescription().to_string(),
                    );
                    let context = CallContext {
                        method: "Runtime.evaluate",
                        params_bytes: bytes,
                        tab: tab_state(app, &url, false),
                        in_flight: host.map_or(0, |host| host.park_gate.borrow().in_flight(app)),
                    };
                    Err(Error::Cdp(failure_reason(&context, &reason, "")))
                }
            });
        });
        unsafe {
            webview.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                &NSString::from_str(&evaluate_body(expression)),
                None,
                None,
                &WKContentWorld::pageWorld(webview.mtm()),
                Some(&answered),
            );
        }
    }

    fn add_binding(&self, app: App, name: &str, main_thread: MainThreadMarker) {
        let mut pages = self.pages.borrow_mut();
        let Some(page) = pages.get_mut(&app) else {
            return;
        };
        // A second handler of the same name is an exception.
        if page.bindings.insert(name.to_owned()) {
            unsafe {
                (page.webview.configuration().userContentController())
                    .addScriptMessageHandler_name(
                        ProtocolObject::from_ref(&*page.delegate),
                        &NSString::from_str(name),
                    );
            }
            page.install_scripts(main_thread);
        }
        let script = NSString::from_str(&binding_script(name));
        unsafe {
            page.webview
                .evaluateJavaScript_completionHandler(&script, None)
        };
    }

    fn wake(&self, app: App, main_thread: MainThreadMarker) {
        let Some(webview) = self.webview(app) else {
            return;
        };
        let url = self.current_url(app);
        let running = is_running_app(app, &url);
        let action = self.with_gate(app, |gate| gate.wake_action(&url, running, Instant::now()));
        match action {
            WakeAction::PromptLogin => self.show_prompt(app, false, main_thread),
            WakeAction::Reload => self.reload(app, &webview),
            WakeAction::NavigateStart => {
                self.navigate(app, app.start_url_like(&url));
            }
            WakeAction::Wait => {}
        }
    }

    /// As on Windows: a parked page goes back to Teams, a loaded one stays, since the sign-in
    /// hint is part of it.
    fn show_login(&self, force: bool, main_thread: MainThreadMarker) {
        let Some(&app) = self.config.apps.first() else {
            return;
        };
        let url = self.current_url(app);
        if app.is_park_url(&url) {
            self.navigate(app, app.start_url_like(&url));
        }
        let visible = self.visible(app);
        if !force && self.login_prompted.get() && !visible {
            return;
        }
        if force || !visible {
            self.show_prompt(app, true, main_thread);
        }
        self.login_prompted.set(true);
    }

    fn show_login_for_tenant(&self, tenant_id: &str, main_thread: MainThreadMarker) {
        let Some(&app) = self.config.apps.first() else {
            return;
        };
        let Some(url) = guest_tenant_start_url(app, &self.current_url(app), tenant_id) else {
            return;
        };
        self.navigate(app, &url);
        self.show_prompt(app, true, main_thread);
        self.login_prompted.set(true);
    }

    fn show_prompt(&self, app: App, force: bool, main_thread: MainThreadMarker) {
        let visible = self.visible(app);
        if self.with_gate(app, |gate| {
            gate.should_show_prompt(visible, force, Instant::now())
        }) {
            self.stop_timer(app, Timer::Login);
            self.show(app, main_thread);
        }
    }

    fn show(&self, app: App, main_thread: MainThreadMarker) {
        let Some(window) = self.window(app) else {
            return;
        };
        if window.isMiniaturized() {
            window.deminiaturize(None);
        } else if !window.isVisible() {
            window.center();
        }
        window.makeKeyAndOrderFront(None);
        NSApplication::sharedApplication(main_thread).activate();
        self.sync_login_visible();
    }

    fn visible(&self, app: App) -> bool {
        self.window(app)
            .is_some_and(|window| window.isVisible() || window.isMiniaturized())
    }

    fn hide(&self, app: App) {
        if let Some(window) = self.window(app) {
            window.orderOut(None);
        }
    }

    fn hide_login(&self) {
        self.login_prompted.set(false);
        for &app in self.config.apps {
            self.stop_timer(app, Timer::Login);
            self.hide(app);
            self.with_gate(app, SignInGate::on_hide);
        }
        self.sync_login_visible();
    }

    /// The session is online again: the windows close, and a page that stayed on Teams while
    /// the user signed in can be parked.
    fn settle_login_windows(&self) {
        for &app in self.config.apps {
            self.stop_timer(app, Timer::Login);
            let url = self.current_url(app);
            let on_sign_in_page = self.with_gate(app, |gate| {
                let on_sign_in_page = gate.is_sign_in_page(&url);
                if on_sign_in_page {
                    gate.disarm_timer();
                } else {
                    gate.on_hide();
                }
                on_sign_in_page
            });
            if !on_sign_in_page {
                self.hide(app);
            }
            self.loaded(app);
        }
        self.sync_login_visible();
    }

    fn sync_login_visible(&self) {
        let visible = self.config.apps.iter().any(|&app| self.visible(app));
        self.state
            .send_modify(|state| state.login_visible = visible);
    }

    fn restart(self: &Rc<Self>, main_thread: MainThreadMarker) {
        (self.config.log)("webview: restarting");
        self.state.send_modify(|state| {
            *state = HostState {
                settled: state.settled,
                ..HostState::default()
            };
        });
        self.timers.borrow_mut().clear();
        self.navigating.borrow_mut().clear();
        self.sign_in.borrow_mut().clear();
        self.subscribers.borrow_mut().clear();
        self.park_gate.borrow_mut().forget_commands();
        let pages = std::mem::take(&mut *self.pages.borrow_mut());
        for page in pages.into_values() {
            page.window.setDelegate(None);
            page.window.close();
        }
        self.load(main_thread);
    }
}

impl Page {
    /// WebKit can only drop all scripts at once.
    fn install_scripts(&self, main_thread: MainThreadMarker) {
        let bindings = self.bindings.iter().map(|name| binding_script(name));
        let scripts = self.scripts.iter().map(|(_, source)| source.clone());
        unsafe {
            let controller = self.webview.configuration().userContentController();
            controller.removeAllUserScripts();
            for source in bindings.chain(scripts) {
                controller.addUserScript(
                    &WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                        WKUserScript::alloc(main_thread),
                        &NSString::from_str(&source),
                        WKUserScriptInjectionTime::AtDocumentStart,
                        true,
                    ),
                );
            }
        }
    }
}

fn is_running_app(app: App, url: &str) -> bool {
    app.is_app_url(url) && !app.is_park_url(url)
}

fn url_request(url: &str) -> Option<Retained<NSURLRequest>> {
    let url = NSURL::URLWithString(&NSString::from_str(url))?;
    Some(NSURLRequest::requestWithURL(&url))
}

/// Not from the bytes: a debug build of objc2 refuses that call on `NSUUID`.
fn store_id(name: &str) -> Retained<NSUUID> {
    NSUUID::from_string(&NSString::from_str(&store_uuid(name))).expect("a well formed UUID")
}

fn data_store(name: &str, main_thread: MainThreadMarker) -> Retained<WKWebsiteDataStore> {
    let uuid = store_id(name);
    let store = unsafe { WKWebsiteDataStore::dataStoreForIdentifier(&uuid, main_thread) };
    // Nobody ever clicks in the hidden page, and tracking prevention deletes what such a page
    // stored after a week. It also keeps the hidden sign-in frame of Teams from its cookies.
    // There is no public switch for it.
    if store.respondsToSelector(sel!(_setResourceLoadStatisticsEnabled:)) {
        let _: () = unsafe { msg_send![&*store, _setResourceLoadStatisticsEnabled: false] };
    }
    store
}

fn read_cookies(webview: &WKWebView, command: TabCommand) {
    let pending = Cell::new(Some(command));
    let answered = RcBlock::new(move |cookies: std::ptr::NonNull<NSArray<NSHTTPCookie>>| {
        // SAFETY: the list lives for the whole call.
        let cookies: Vec<Value> = unsafe { cookies.as_ref() }
            .iter()
            .map(|cookie| from_ns_cookie(&cookie).to_answer())
            .collect();
        if let Some(command) = pending.take() {
            command.respond(Ok(json!({"cookies": cookies})));
        }
    });
    unsafe {
        (webview.configuration().websiteDataStore().httpCookieStore()).getAllCookies(&answered);
    }
}

fn write_cookies(webview: &WKWebView, cookies: &Value, command: TabCommand) {
    let wanted = cookies.as_array().map(Vec::as_slice).unwrap_or_default();
    let cookies: Vec<_> = wanted
        .iter()
        .filter_map(Cookie::from_params)
        .filter_map(|cookie| to_ns_cookie(&cookie))
        .collect();
    if cookies.is_empty() || cookies.len() < wanted.len() {
        return command.respond(Err(Error::Cdp("Storage.setCookies: not a cookie".into())));
    }
    let store = unsafe { webview.configuration().websiteDataStore().httpCookieStore() };
    let (left, pending) = (Cell::new(cookies.len()), Cell::new(Some(command)));
    let answered = RcBlock::new(move || {
        left.set(left.get().saturating_sub(1));
        if left.get() == 0
            && let Some(command) = pending.take()
        {
            command.respond(Ok(json!({})));
        }
    });
    for cookie in &cookies {
        unsafe { store.setCookie_completionHandler(cookie, Some(&answered)) };
    }
}

fn from_ns_cookie(cookie: &NSHTTPCookie) -> Cookie {
    Cookie {
        name: cookie.name().to_string(),
        value: cookie.value().to_string(),
        domain: cookie.domain().to_string(),
        path: cookie.path().to_string(),
        expires: cookie
            .expiresDate()
            .map(|date| date.timeIntervalSince1970()),
        secure: cookie.isSecure(),
        http_only: cookie.isHTTPOnly(),
    }
}

fn to_ns_cookie(cookie: &Cookie) -> Option<Retained<NSHTTPCookie>> {
    let properties = NSMutableDictionary::<NSString, AnyObject>::new();
    let set = |key: &str, value: &AnyObject| {
        let key = NSString::from_str(key);
        // SAFETY: the keys are strings, and the values have the types Foundation names for them.
        unsafe { properties.setObject_forKey(value, ProtocolObject::from_ref(&*key)) };
    };
    set("Name", &NSString::from_str(&cookie.name));
    set("Value", &NSString::from_str(&cookie.value));
    set("Domain", &NSString::from_str(&cookie.domain));
    set("Path", &NSString::from_str(&cookie.path));
    if let Some(expires) = cookie.expires {
        set("Expires", &NSDate::dateWithTimeIntervalSince1970(expires));
    }
    if cookie.secure {
        set("Secure", &NSString::from_str("TRUE"));
    }
    if cookie.http_only {
        set("HttpOnly", &NSString::from_str("TRUE"));
    }
    let properties: &NSDictionary<NSString, AnyObject> = &properties;
    unsafe { NSHTTPCookie::cookieWithProperties(properties) }
}

/// Deletes the stores, so the next start finds no sign-in. Runs the main run loop until WebKit
/// is done, so only before the app's own loop starts. Returns the names that are still there.
pub fn remove_stores(names: &[String]) -> Vec<String> {
    let Some(main_thread) = MainThreadMarker::new() else {
        return names.to_vec();
    };
    // The two class methods below crash in a process where nothing has started WebKit yet.
    let _started = unsafe { WKWebsiteDataStore::nonPersistentDataStore(main_thread) };
    let deadline = Instant::now() + REMOVE_STORE_LIMIT;
    let known: Rc<RefCell<Option<Vec<String>>>> = Rc::default();
    let found = known.clone();
    let listed = RcBlock::new(move |uuids: std::ptr::NonNull<NSArray<NSUUID>>| {
        // SAFETY: the list lives for the whole call.
        let uuids = unsafe { uuids.as_ref() };
        *found.borrow_mut() = Some(
            (uuids.iter())
                .map(|uuid| uuid.UUIDString().to_string())
                .collect(),
        );
    });
    unsafe { WKWebsiteDataStore::fetchAllDataStoreIdentifiers(&listed, main_thread) };
    run_until(deadline, || known.borrow().is_some());
    let Some(known) = known.take() else {
        return names.to_vec();
    };
    names
        .iter()
        .filter(|name| known.contains(&store_uuid(name)) && !remove_store(name, deadline))
        .cloned()
        .collect()
}

/// The previous process may hold the store a moment longer, hence the retries.
fn remove_store(name: &str, deadline: Instant) -> bool {
    let main_thread = MainThreadMarker::new().expect("checked by the caller");
    let uuid = store_id(name);
    while Instant::now() < deadline {
        let outcome: Rc<Cell<Option<bool>>> = Rc::default();
        let answer = outcome.clone();
        let removed = RcBlock::new(move |error: *mut NSError| answer.set(Some(error.is_null())));
        unsafe {
            WKWebsiteDataStore::removeDataStoreForIdentifier_completionHandler(
                &uuid,
                &removed,
                main_thread,
            );
        }
        run_until(deadline, || outcome.get().is_some());
        if outcome.get() == Some(true) {
            return true;
        }
        let pause = Instant::now() + Duration::from_millis(250);
        run_until(pause.min(deadline), || false);
    }
    false
}

fn run_until(deadline: Instant, done: impl Fn() -> bool) {
    let run_loop = NSRunLoop::mainRunLoop();
    while !done() && Instant::now() < deadline {
        run_loop.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.02));
    }
}

define_class!(
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ()]
    struct SignInWindow;

    impl SignInWindow {
        /// The app's own menu takes these keys for its message box, so a password could not be
        /// pasted here.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> Bool {
            let application = NSApplication::sharedApplication(self.mtm());
            let edited = edit_action(event)
                .is_some_and(|action| unsafe { application.sendAction_to_from(action, None, None) });
            if edited {
                return Bool::YES;
            }
            unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }
    }
);

impl SignInWindow {
    fn new(title: &str, main_thread: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(main_thread).set_ivars(());
        let window: Retained<Self> = unsafe {
            msg_send![
                super(this),
                initWithContentRect: NSRect::new(NSPoint::ZERO, WINDOW_SIZE),
                styleMask: NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable
                    | NSWindowStyleMask::Resizable,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str(title));
        window
    }
}

fn edit_action(event: &NSEvent) -> Option<Sel> {
    let flags = event.modifierFlags()
        & NSEventModifierFlags::DeviceIndependentFlagsMask
        & !NSEventModifierFlags::CapsLock;
    let key = event
        .charactersIgnoringModifiers()?
        .to_string()
        .to_lowercase();
    let shift = flags == NSEventModifierFlags::Command | NSEventModifierFlags::Shift;
    if !shift && flags != NSEventModifierFlags::Command {
        return None;
    }
    match (key.as_str(), shift) {
        ("x", false) => Some(sel!(cut:)),
        ("c", false) => Some(sel!(copy:)),
        ("v", false) => Some(sel!(paste:)),
        ("a", false) => Some(sel!(selectAll:)),
        ("z", false) => Some(sel!(undo:)),
        ("z", true) => Some(sel!(redo:)),
        ("w", false) => Some(sel!(performClose:)),
        _ => None,
    }
}

struct PageDelegateIvars {
    host: u64,
    app: App,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PageDelegateIvars]
    struct PageDelegate;

    unsafe impl NSObjectProtocol for PageDelegate {}

    unsafe impl WKNavigationDelegate for PageDelegate {
        #[unsafe(method(webView:didCommitNavigation:))]
        fn committed(&self, webview: &WKWebView, navigation: Option<&WKNavigation>) {
            let url = shown_url(webview);
            if let Some(host) = self.host() {
                let event = navigated_event(&url);
                host.url_changed(self.ivars().app, url);
                (host.subscribers.borrow_mut()).publish(self.ivars().app, &event);
                host.navigated(self.ivars().app, navigation, json!({}));
            }
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn finished(&self, webview: &WKWebView, _navigation: Option<&WKNavigation>) {
            if let Some(host) = self.host() {
                let app = self.ivars().app;
                let url = shown_url(webview);
                if url != host.current_url(app) {
                    host.url_changed(app, url);
                }
                host.loaded(app);
            }
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn failed(&self, webview: &WKWebView, navigation: Option<&WKNavigation>, error: &NSError) {
            if let Some(host) = self.host() {
                let reason = error.localizedDescription().to_string();
                host.navigated(self.ivars().app, navigation, json!({"errorText": reason}));
            }
            // The page before it stays. Without one there is nothing to run a script in.
            let blank = matches!(shown_url(webview).as_str(), "" | "about:blank");
            if blank && let Some(host) = self.host() {
                host.url_changed(self.ivars().app, ERROR_PAGE.to_owned());
            }
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn page_ended(&self, webview: &WKWebView) {
            if let Some(host) = self.host() {
                (host.config.log)("webview: the page process ended, reloading");
                host.reload(self.ivars().app, webview);
            }
        }
    }

    unsafe impl WKUIDelegate for PageDelegate {
        /// A link of the sign-in page that wants a window of its own.
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn new_window(
            &self,
            _webview: &WKWebView,
            _configuration: &WKWebViewConfiguration,
            action: &WKNavigationAction,
            _features: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            let url = unsafe { action.request() }.URL();
            let visible = self
                .host()
                .is_some_and(|host| host.visible(self.ivars().app));
            if visible
                && let Some(url) = url
                && let Some(scheme) = url.scheme()
                && scheme.to_string() == "https"
            {
                NSWorkspace::sharedWorkspace().openURL(&url);
            }
            None
        }

        /// Calls use the app's own camera and microphone, never the page's.
        #[unsafe(method(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:))]
        fn wants_camera(
            &self,
            _webview: &WKWebView,
            _origin: &WKSecurityOrigin,
            _frame: &WKFrameInfo,
            _kind: WKMediaCaptureType,
            decide: &DynBlock<dyn Fn(WKPermissionDecision)>,
        ) {
            decide.call((WKPermissionDecision::Deny,));
        }
    }

    unsafe impl WKScriptMessageHandler for PageDelegate {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn message(&self, _controller: &WKUserContentController, message: &WKScriptMessage) {
            // Only Teams itself, not a frame in it, has something to say.
            let (body, main_frame) = unsafe { (message.body(), message.frameInfo().isMainFrame()) };
            if main_frame
                && let Some(host) = self.host()
                && let Some(payload) = body.downcast_ref::<NSString>()
            {
                let name = unsafe { message.name() }.to_string();
                let event = binding_event(&name, &payload.to_string());
                (host.subscribers.borrow_mut()).publish(self.ivars().app, &event);
            }
        }
    }

    unsafe impl NSWindowDelegate for PageDelegate {
        /// The page goes on behind the closed window.
        #[unsafe(method(windowShouldClose:))]
        fn should_close(&self, window: &NSWindow) -> bool {
            window.orderOut(None);
            if let Some(host) = self.host() {
                host.sync_login_visible();
            }
            false
        }
    }
);

impl PageDelegate {
    fn new(host: u64, app: App, main_thread: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(main_thread).set_ivars(PageDelegateIvars { host, app });
        unsafe { msg_send![super(this), init] }
    }

    fn host(&self) -> Option<Rc<Host>> {
        host(self.ivars().host)
    }
}

fn shown_url(webview: &WKWebView) -> String {
    unsafe { webview.URL() }
        .and_then(|url| url.absoluteString())
        .map(|url| url.to_string())
        .unwrap_or_default()
}
