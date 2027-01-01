use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use serde_json::Value;
use session::{App, CallReason, Error, TabCommand, TabEvent, is_login_url};
use tokio::sync::watch;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, CoreWebView2EnvironmentOptions,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    DevToolsProtocolEventReceivedEventHandler, NavigationCompletedEventHandler,
    ProcessFailedEventHandler, SourceChangedEventHandler, take_pwstr,
};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface, PCWSTR, PWSTR, w};

use crate::cdp_failure::{CallContext, failure_reason, tab_state};
use crate::fanout::Subscribers;
use crate::host_dialog::{self, Dialog};
use crate::park::{ParkDecision, ParkGate};
use crate::sign_in::{SignInGate, SourceAction, WakeAction};
use crate::sleep::{
    Activity, BACKGROUND_SLEEP_AFTER, CallTally, Sleep, blocker, call_label, found_token,
};
use crate::transport::{HostState, UiRequest, WebViewTransport};
use crate::{BROWSER_ARGUMENTS, FORWARDED_EVENTS};

const WINDOW_CLASS: PCWSTR = w!("RustyTeamsWebView");
const WM_DRAIN: u32 = WM_APP;
const WM_RESTART: u32 = WM_APP + 1;
const LOGIN_TIMER: usize = 1;
const LOGIN_SHOW_DELAY_MS: u32 = 4000;
const PARK_TIMER: usize = 2;
const PARK_DELAY_MS: u32 = 60_000;
const SLEEP_TIMER: usize = 3;
const SLEEP_CHECK_MS: u32 = 60_000;
const BACKGROUND_SLEEP_TIMER: usize = 4;
const BUSY_REPORT_EVERY: u32 = 10;
const WINDOW_WIDTH: i32 = 1100;
const WINDOW_HEIGHT: i32 = 800;

pub type LoginHint = Arc<dyn Fn() -> Option<String> + Send + Sync>;

#[derive(Clone)]
pub struct HostConfig {
    pub user_data_folder: PathBuf,
    /// OS single sign-on for the sign-in webview. Off once a consumer token was refused, so the
    /// account picker shows instead of the Windows account signing in again.
    pub os_sso: bool,
    /// The account that the first page signs in, when one is known. Read at every start of the
    /// views: the sign-in may have ended in another account than the one named before.
    pub login_hint: LoginHint,
    /// Whose chats the app's cache holds. No token of another account is used for it.
    pub expected_user: Option<session::ExpectedUser>,
    pub window_title: String,
    pub log: Arc<dyn Fn(&str) + Send + Sync>,
    /// Work or personal surface(s) this host opens and parks (ADR 0031).
    pub apps: &'static [App],
    /// Set for a personal account: the app moves the page to its park page itself, by this clock.
    pub park_clock: Option<Arc<session::ParkClock>>,
    /// Runs the tasks that pass page commands to the webview thread.
    pub runtime: tokio::runtime::Handle,
}

struct View {
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
}

pub(crate) struct Shared {
    config: HostConfig,
    windows: HashMap<App, HWND>,
    views: RefCell<HashMap<App, View>>,
    pub(crate) environment: RefCell<Option<ICoreWebView2Environment>>,
    pub(crate) dialogs: RefCell<HashMap<u64, Dialog>>,
    subscribers: RefCell<Subscribers>,
    park_gate: RefCell<ParkGate>,
    state: watch::Sender<HostState>,
    requests: mpsc::Receiver<UiRequest>,
    restarting: Cell<bool>,
    sign_in: RefCell<HashMap<App, SignInGate>>,
    /// `wake_views` is building views; a Retry drained meanwhile must wait for its outcome.
    waking: Cell<bool>,
    /// An automatic `ShowLogin` already opened the window for this sign-in. Cleared on
    /// `LoginSettled`, so a closed window stays closed until the banner asks again.
    login_prompted: Cell<bool>,
    sleep: RefCell<Sleep<TabCommand>>,
    sleep_blocker: Cell<Option<&'static str>>,
    background_sleep_generation: Cell<Option<u64>>,
    calls: RefCell<CallTally>,
    busy_checks: Cell<u32>,
}

thread_local! {
    static SHARED: RefCell<Option<Rc<Shared>>> = const { RefCell::new(None) };
}

pub(crate) fn shared() -> Option<Rc<Shared>> {
    SHARED.with(|slot| slot.borrow().clone())
}

/// Starts the WebView2 UI thread; the transport answers once both apps are loaded.
pub fn start(config: HostConfig) -> Arc<WebViewTransport> {
    let (requests_sender, requests) = mpsc::channel();
    let (state_sender, state) = watch::channel(HostState::default());
    let (window_sender, window_receiver) = mpsc::channel::<isize>();
    let failure_state = state_sender.clone();
    let os_sso = config.os_sso;
    let expected_user = config.expected_user.clone();
    let park_clock = config.park_clock.clone();
    let runtime = config.runtime.clone();
    let spawned = std::thread::Builder::new()
        .name("webview2".into())
        .spawn(move || run(config, requests, state_sender, window_sender));
    if let Err(error) = spawned {
        failure_state
            .send_modify(|state| state.failure = Some(format!("no webview thread: {error}")));
    }
    let window = window_receiver.recv().ok();
    let waker = Arc::new(move || {
        if let Some(raw) = window {
            unsafe {
                let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_DRAIN, WPARAM(0), LPARAM(0));
            }
        }
    });
    Arc::new(WebViewTransport::new(
        requests_sender,
        waker,
        state,
        os_sso,
        expected_user,
        park_clock,
        runtime,
    ))
}

fn run(
    config: HostConfig,
    requests: mpsc::Receiver<UiRequest>,
    state: watch::Sender<HostState>,
    window_sender: mpsc::Sender<isize>,
) {
    let fail = |reason: String| state.send_modify(|state| state.failure = Some(reason));
    if let Err(error) = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok() {
        return fail(format!("COM: {error}"));
    }
    let Some(primary) = config.apps.first().copied() else {
        return fail("window: no apps configured".to_owned());
    };
    let windows = match create_windows(&config.window_title, config.apps) {
        Ok(windows) => windows,
        Err(error) => return fail(format!("window: {error}")),
    };
    // Copy the HWND: `windows` moves into `Shared` before `SetTimer` uses it.
    let Some(primary_window) = windows.get(&primary).copied() else {
        return fail(format!("window: missing {primary:?}"));
    };
    let _ = window_sender.send(primary_window.0 as isize);
    let shared = Rc::new(Shared {
        config,
        windows,
        views: RefCell::new(HashMap::new()),
        environment: RefCell::new(None),
        dialogs: RefCell::new(HashMap::new()),
        subscribers: RefCell::new(Subscribers::default()),
        park_gate: RefCell::new(ParkGate::default()),
        state,
        requests,
        restarting: Cell::new(false),
        sign_in: RefCell::new(HashMap::new()),
        waking: Cell::new(false),
        login_prompted: Cell::new(false),
        sleep: RefCell::new(Sleep::default()),
        sleep_blocker: Cell::new(None),
        background_sleep_generation: Cell::new(None),
        calls: RefCell::new(CallTally::default()),
        busy_checks: Cell::new(0),
    });
    SHARED.with(|slot| *slot.borrow_mut() = Some(shared.clone()));
    load(&shared);
    unsafe { SetTimer(Some(primary_window), SLEEP_TIMER, SLEEP_CHECK_MS, None) };
    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn create_windows(title: &str, apps: &[App]) -> windows::core::Result<HashMap<App, HWND>> {
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }?.0);
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_procedure),
        hInstance: instance,
        lpszClassName: WINDOW_CLASS,
        ..Default::default()
    };
    unsafe { RegisterClassW(&class) };
    let title = HSTRING::from(title);
    let mut windows = HashMap::new();
    for app in apps {
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                WINDOW_CLASS,
                &title,
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                WINDOW_WIDTH,
                WINDOW_HEIGHT,
                None,
                None,
                Some(instance),
                None,
            )
        }?;
        windows.insert(*app, window);
    }
    Ok(windows)
}

fn load(shared: &Rc<Shared>) {
    let login_hint = (shared.config.login_hint)();
    match create_views(shared, |app| app.start_url_for(login_hint.as_deref())) {
        Ok(()) => shared.state.send_modify(|state| {
            state.ready = true;
            state.failure = None;
            state.settled += 1;
        }),
        Err(reason) => shared.state.send_modify(|state| {
            state.ready = false;
            state.failure = Some(reason);
            state.settled += 1;
        }),
    }
}

fn create_views(
    shared: &Rc<Shared>,
    first_url: impl Fn(App) -> String,
) -> std::result::Result<(), String> {
    let environment = create_environment(&shared.config.user_data_folder, shared.config.os_sso)?;
    *shared.environment.borrow_mut() = Some(environment.clone());
    for app in shared.config.apps.iter().copied() {
        let view = create_view(shared, &environment, app, &first_url(app))
            .map_err(|error| format!("{app} webview: {error}"))?;
        shared.views.borrow_mut().insert(app, view);
    }
    Ok(())
}

pub(crate) fn environment_options(os_sso: bool) -> ICoreWebView2EnvironmentOptions {
    let options = CoreWebView2EnvironmentOptions::default();
    unsafe {
        options.set_additional_browser_arguments(BROWSER_ARGUMENTS.to_owned());
        options.set_allow_single_sign_on_using_os_primary_account(os_sso);
    }
    options.into()
}

fn create_environment(
    user_data_folder: &std::path::Path,
    os_sso: bool,
) -> std::result::Result<ICoreWebView2Environment, String> {
    let options = environment_options(os_sso);
    let folder = HSTRING::from(user_data_folder.as_os_str());
    let (sender, receiver) = mpsc::channel();
    CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe {
            CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &folder, &options, &handler)
                .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |code, environment| {
            code?;
            let _ = sender.send(environment);
            Ok(())
        }),
    )
    .map_err(|error| format!("WebView2 runtime: {error}"))?;
    receiver
        .recv()
        .ok()
        .flatten()
        .ok_or_else(|| "WebView2 runtime returned no environment".to_owned())
}

fn create_view(
    shared: &Rc<Shared>,
    environment: &ICoreWebView2Environment,
    app: App,
    first_url: &str,
) -> windows::core::Result<View> {
    let window = shared.windows[&app];
    let (sender, receiver) = mpsc::channel();
    let creator = environment.clone();
    CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe {
            creator
                .CreateCoreWebView2Controller(window, &handler)
                .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |code, controller| {
            code?;
            let _ = sender.send(controller);
            Ok(())
        }),
    )
    .map_err(|error| match error {
        webview2_com::Error::WindowsError(error) => error,
        other => windows::core::Error::new(windows::core::HRESULT(-1), other.to_string()),
    })?;
    let controller =
        receiver.recv().ok().flatten().ok_or_else(|| {
            windows::core::Error::new(windows::core::HRESULT(-1), "no controller")
        })?;
    let webview = unsafe { controller.CoreWebView2() }?;
    fit(window, &controller);
    unsafe {
        controller.SetIsVisible(true)?;
        webview.Settings()?.SetIsStatusBarEnabled(false)?;
    }
    watch_source(&webview, app)?;
    watch_loads(&webview, app)?;
    watch_failures(&webview, app)?;
    forward_events(&webview, app)?;
    unsafe { webview.Navigate(&HSTRING::from(first_url)) }?;
    if !app.is_park_url(first_url) {
        shared
            .sign_in
            .borrow_mut()
            .entry(app)
            .or_default()
            .note_navigation_started(Instant::now());
    }
    Ok(View {
        controller,
        webview,
    })
}

fn watch_source(webview: &ICoreWebView2, app: App) -> windows::core::Result<()> {
    let mut token = 0;
    let handler = SourceChangedEventHandler::create(Box::new(move |sender, _| {
        if let (Some(sender), Some(shared)) = (sender, shared()) {
            on_source_changed(&shared, app, source_of(&sender));
        }
        Ok(())
    }));
    unsafe { webview.add_SourceChanged(&handler, &mut token) }
}

fn watch_loads(webview: &ICoreWebView2, app: App) -> windows::core::Result<()> {
    let mut token = 0;
    let handler = NavigationCompletedEventHandler::create(Box::new(move |sender, _| {
        let (Some(sender), Some(shared)) = (sender, shared()) else {
            return Ok(());
        };
        let url = current_url(&shared, app);
        let waiting = shared.sleep.borrow_mut().loaded(app);
        for command in waiting {
            call(&shared, app, command);
        }
        if is_running_app(app, &url) {
            unsafe { SetTimer(Some(shared.windows[&app]), PARK_TIMER, PARK_DELAY_MS, None) };
            if shared.park_gate.borrow().held(app) {
                set_memory_level(&sender, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
                release_memory(&sender);
            }
        } else if app.is_park_url(&url) {
            set_memory_level(&sender, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
            release_memory(&sender);
        }
        Ok(())
    }));
    unsafe { webview.add_NavigationCompleted(&handler, &mut token) }
}

fn is_running_app(app: App, url: &str) -> bool {
    app.is_app_url(url) && !app.is_park_url(url)
}

fn park(shared: &Shared, app: App) {
    if window_visible(shared.windows[&app]) {
        return;
    }
    let url = current_url(shared, app);
    if let Some(webview) = webview_of(shared, app)
        && is_running_app(app, &url)
    {
        set_memory_level(&webview, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
        unsafe {
            let _ = webview.Navigate(&HSTRING::from(app.park_url_like(&url)));
        }
    }
}

/// A held tab stays loaded for the whole call, so its renderer is told to shrink instead of being parked.
fn hold(shared: &Rc<Shared>, app: App, held: bool) {
    if held {
        wake_views(shared, None);
    }
    shared.park_gate.borrow_mut().hold(app, held);
    if held
        && let Some(webview) = webview_of(shared, app)
        && is_running_app(app, &current_url(shared, app))
    {
        set_memory_level(&webview, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
        release_memory(&webview);
    }
}

fn set_memory_level(webview: &ICoreWebView2, level: COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL) {
    if let Ok(webview) = webview.cast::<ICoreWebView2_19>() {
        unsafe {
            let _ = webview.SetMemoryUsageTargetLevel(level);
        }
    }
}

// The park page stays same-site, so the renderer keeps the app heap until it is told to shrink.
fn release_memory(webview: &ICoreWebView2) {
    let ignore = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
    unsafe {
        let _ = webview.CallDevToolsProtocolMethod(
            w!("Memory.simulatePressureNotification"),
            w!(r#"{"level":"critical"}"#),
            &ignore,
        );
    }
}

fn watch_failures(webview: &ICoreWebView2, app: App) -> windows::core::Result<()> {
    let mut token = 0;
    let handler = ProcessFailedEventHandler::create(Box::new(move |sender, arguments| {
        let (Some(sender), Some(arguments), Some(shared)) = (sender, arguments, shared()) else {
            return Ok(());
        };
        let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
        unsafe { arguments.ProcessFailedKind(&mut kind) }?;
        if shared.sleep.borrow().asleep() {
            return Ok(());
        }
        if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED {
            if !shared.restarting.replace(true) {
                unsafe {
                    PostMessageW(Some(shared.windows[&app]), WM_RESTART, WPARAM(0), LPARAM(0))
                }?;
            }
        } else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
            || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE
        {
            unsafe { sender.Reload() }?;
        }
        Ok(())
    }));
    unsafe { webview.add_ProcessFailed(&handler, &mut token) }
}

fn forward_events(webview: &ICoreWebView2, app: App) -> windows::core::Result<()> {
    for name in FORWARDED_EVENTS {
        let receiver = unsafe { webview.GetDevToolsProtocolEventReceiver(&HSTRING::from(name)) }?;
        let mut token = 0;
        let handler =
            DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, arguments| {
                let (Some(arguments), Some(shared)) = (arguments, shared()) else {
                    return Ok(());
                };
                let mut parameters = PWSTR::null();
                unsafe { arguments.ParameterObjectAsJson(&mut parameters) }?;
                let event = TabEvent {
                    method: name.to_owned(),
                    params: serde_json::from_str(&take_pwstr(parameters)).unwrap_or(Value::Null),
                };
                shared.subscribers.borrow_mut().publish(app, &event);
                Ok(())
            }));
        unsafe { receiver.add_DevToolsProtocolEventReceived(&handler, &mut token) }?;
    }
    Ok(())
}

fn source_of(webview: &ICoreWebView2) -> String {
    let mut source = PWSTR::null();
    match unsafe { webview.Source(&mut source) } {
        Ok(()) => take_pwstr(source),
        Err(_) => String::new(),
    }
}

fn on_source_changed(shared: &Shared, app: App, url: String) {
    let window = shared.windows[&app];
    let visible = unsafe { IsWindowVisible(window) }.as_bool();
    let (action, sign_in_pending) = {
        let mut gates = shared.sign_in.borrow_mut();
        let gate = gates.entry(app).or_default();
        let action = gate.on_source_changed(
            app,
            &url,
            visible,
            shared.login_prompted.get(),
            Instant::now(),
        );
        (action, gate.is_sign_in_page(&url))
    };
    shared.state.send_modify(|state| {
        state.urls.insert(app, url);
        if sign_in_pending {
            state.sign_in_pending.insert(app);
        } else {
            state.sign_in_pending.remove(&app);
        }
    });
    unsafe {
        match action {
            SourceAction::ArmTimer => {
                if SetTimer(Some(window), LOGIN_TIMER, LOGIN_SHOW_DELAY_MS, None) == 0 {
                    shared
                        .sign_in
                        .borrow_mut()
                        .entry(app)
                        .or_default()
                        .disarm_timer();
                }
            }
            SourceAction::DisarmTimer => {
                let _ = KillTimer(Some(window), LOGIN_TIMER);
            }
            SourceAction::Hide => {
                let _ = KillTimer(Some(window), LOGIN_TIMER);
                let _ = ShowWindow(window, SW_HIDE);
                sync_login_visible(shared);
            }
            SourceAction::Keep => {}
        }
    }
}

fn webview_of(shared: &Shared, app: App) -> Option<ICoreWebView2> {
    shared
        .views
        .borrow()
        .get(&app)
        .map(|view| view.webview.clone())
}

fn current_url(shared: &Shared, app: App) -> String {
    shared
        .state
        .borrow()
        .urls
        .get(&app)
        .cloned()
        .unwrap_or_default()
}

fn drain(shared: &Rc<Shared>) {
    while let Ok(request) = shared.requests.try_recv() {
        match request {
            UiRequest::Call { app, command } => call(shared, app, command),
            UiRequest::Subscribe { app, sink } => {
                cancel_background_sleep(shared);
                shared.subscribers.borrow_mut().add(app, sink);
            }
            UiRequest::Wake { app } => {
                cancel_background_sleep(shared);
                wake(shared, app);
            }
            UiRequest::Hold { app, held } => {
                if held {
                    cancel_background_sleep(shared);
                }
                hold(shared, app, held);
            }
            UiRequest::Retry => {
                if !shared.state.borrow().ready
                    && !shared.waking.get()
                    && !shared.restarting.replace(true)
                {
                    restart(shared);
                }
            }
            UiRequest::ShowLogin { force } => show_login(shared, force),
            UiRequest::ShowLoginForTenant { tenant_id } => {
                show_login_for_tenant(shared, &tenant_id);
            }
            UiRequest::HideLogin => hide_login(shared),
            UiRequest::LoginSettled => {
                shared.login_prompted.set(false);
                settle_login_windows(shared);
            }
            UiRequest::OpenDialog { id, spec, events } => {
                cancel_background_sleep(shared);
                wake_views(shared, None);
                host_dialog::open(shared, id, spec, events)
            }
            UiRequest::Dialog { id, command } => host_dialog::run(shared, id, command),
        }
    }
}

fn call(shared: &Rc<Shared>, app: App, command: TabCommand) {
    shared.sleep.borrow_mut().touch(Instant::now());
    shared.calls.borrow_mut().note(format!(
        "{app} {}",
        call_label(&command.method, &command.params)
    ));
    let is_bg_token = app == App::Teams && command.reason == CallReason::BackgroundTokenLookup;
    if is_bg_token {
        wake_views_for_background_token(shared);
    } else {
        cancel_background_sleep(shared);
        wake_views(shared, None);
    }
    let Some(mut command) = shared.sleep.borrow_mut().admit(app, command) else {
        return;
    };
    if is_bg_token {
        shared.sleep.borrow_mut().note_background_call_started();
    }
    let Some(webview) = webview_of(shared, app) else {
        if is_bg_token {
            shared
                .sleep
                .borrow_mut()
                .note_background_call_finished(false, Instant::now());
        }
        return command.respond(Err(Error::Cdp("webview is restarting".into())));
    };
    let parameters_json = command.params.to_string();
    let parameters_bytes = parameters_json.len();
    let method = HSTRING::from(command.method.as_str());
    let parameters = HSTRING::from(parameters_json);
    if !command.begin_dispatch() {
        return;
    }
    let pending = Rc::new(RefCell::new(Some(command)));
    let answered = pending.clone();
    shared.park_gate.borrow_mut().command_started(app);
    let handler =
        CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |code, json| {
            if let Some(command) = answered.borrow_mut().take() {
                let result = match code {
                    Ok(()) => Ok(serde_json::from_str(&json).unwrap_or(Value::Null)),
                    Err(error) => Err(Error::Cdp(describe_failure(
                        app,
                        &command.method,
                        parameters_bytes,
                        &error.to_string(),
                        &json,
                    ))),
                };
                let succeeded = result.as_ref().is_ok_and(found_token);
                if let Some(shared) = self::shared() {
                    shared.park_gate.borrow_mut().command_finished(app);
                    if is_bg_token
                        && let Some(generation) = shared
                            .sleep
                            .borrow_mut()
                            .note_background_call_finished(succeeded, Instant::now())
                    {
                        arm_background_sleep(&shared, generation, BACKGROUND_SLEEP_AFTER);
                    }
                }
                command.respond(result);
            }
            Ok(())
        }));
    if let Err(error) =
        unsafe { webview.CallDevToolsProtocolMethod(&method, &parameters, &handler) }
        && let Some(command) = pending.borrow_mut().take()
    {
        let reason = describe_failure(
            app,
            &command.method,
            parameters_bytes,
            &error.to_string(),
            "",
        );
        shared.park_gate.borrow_mut().command_finished(app);
        if is_bg_token {
            shared
                .sleep
                .borrow_mut()
                .note_background_call_finished(false, Instant::now());
        }
        command.respond(Err(Error::Cdp(reason)));
    }
}

fn describe_failure(
    app: App,
    method: &str,
    parameters_bytes: usize,
    hresult: &str,
    json: &str,
) -> String {
    let (tab, in_flight) = match shared() {
        Some(shared) => {
            let (url, sign_in_pending) = {
                let state = shared.state.borrow();
                (
                    state.urls.get(&app).cloned().unwrap_or_default(),
                    state.sign_in_pending.contains(&app),
                )
            };
            (
                tab_state(app, &url, sign_in_pending),
                shared.park_gate.borrow().in_flight(app),
            )
        }
        None => ("unknown", 0),
    };
    let context = CallContext {
        method,
        params_bytes: parameters_bytes,
        tab,
        in_flight,
    };
    failure_reason(&context, hresult, json)
}

fn wake(shared: &Rc<Shared>, app: App) {
    if shared.sleep.borrow().asleep() {
        wake_views(shared, Some(app));
        return;
    }
    let Some(webview) = webview_of(shared, app) else {
        return;
    };
    let url = current_url(shared, app);
    let action = shared
        .sign_in
        .borrow_mut()
        .entry(app)
        .or_default()
        .wake_action(&url, is_running_app(app, &url), Instant::now());
    match action {
        WakeAction::PromptLogin => prompt_login(shared, app),
        WakeAction::Reload => {
            set_memory_level(&webview, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL);
            unsafe {
                let _ = webview.Reload();
            }
        }
        WakeAction::NavigateStart => {
            set_memory_level(&webview, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL);
            if unsafe { webview.Navigate(&HSTRING::from(app.start_url_like(&url))) }.is_ok() {
                shared
                    .sign_in
                    .borrow_mut()
                    .entry(app)
                    .or_default()
                    .note_navigation_started(Instant::now());
            }
        }
        WakeAction::Wait => {}
    }
}

/// Shows the sign-in window when Teams asks to sign in again on the app URL, so the login-URL
/// timer never fires. Sleeping views wake on the app page; a parked `robots.txt` view returns
/// to Teams. An already loaded Teams page is left alone: the in-page sign-in hint lives there.
fn show_login(shared: &Rc<Shared>, force: bool) {
    let Some(&app) = shared.config.apps.first() else {
        return;
    };
    if shared.sleep.borrow().asleep() || webview_of(shared, app).is_none() {
        wake_views(shared, Some(app));
    } else {
        let url = current_url(shared, app);
        // A personal account passes a page of no site on its way to the light page.
        if (app.is_park_url(&url) || url.starts_with("data:"))
            && let Some(webview) = webview_of(shared, app)
            && unsafe { webview.Navigate(&HSTRING::from(app.start_url_like(&url))) }.is_ok()
        {
            shared
                .sign_in
                .borrow_mut()
                .entry(app)
                .or_default()
                .note_navigation_started(Instant::now());
        }
    }
    let Some(&window) = shared.windows.get(&app) else {
        return;
    };
    let visible = unsafe { IsWindowVisible(window) }.as_bool();
    if !force && shared.login_prompted.get() && !visible {
        return;
    }
    if !force && visible {
        shared.login_prompted.set(true);
        return;
    }
    show_prompt(shared, app, true);
    shared.login_prompted.set(true);
}

fn show_login_for_tenant(shared: &Rc<Shared>, tenant_id: &str) {
    let Some(&app) = shared.config.apps.first() else {
        return;
    };
    let prior_url = current_url(shared, app);
    let Some(target_url) = crate::sign_in::guest_tenant_start_url(app, &prior_url, tenant_id)
    else {
        return;
    };
    if shared.sleep.borrow().asleep() || webview_of(shared, app).is_none() {
        wake_views(shared, Some(app));
    }
    if let Some(webview) = webview_of(shared, app)
        && unsafe { webview.Navigate(&HSTRING::from(target_url)) }.is_ok()
    {
        shared
            .sign_in
            .borrow_mut()
            .entry(app)
            .or_default()
            .note_navigation_started(Instant::now());
    }
    if !shared.windows.contains_key(&app) {
        return;
    }
    show_prompt(shared, app, true);
    shared.login_prompted.set(true);
}

fn prompt_login(shared: &Shared, app: App) {
    show_prompt(shared, app, false);
}

fn show_prompt(shared: &Shared, app: App, force: bool) {
    let window = shared.windows[&app];
    let should_show = shared
        .sign_in
        .borrow_mut()
        .entry(app)
        .or_default()
        .should_show_prompt(window_visible(window), force, Instant::now());
    if should_show {
        unsafe {
            let _ = KillTimer(Some(window), LOGIN_TIMER);
        }
        show(shared, app);
    }
}

fn window_visible(window: HWND) -> bool {
    unsafe { IsWindowVisible(window) }.as_bool()
}

fn sync_login_visible(shared: &Shared) {
    let visible = shared
        .windows
        .values()
        .any(|&window| window_visible(window));
    shared.state.send_modify(|state| {
        state.login_visible = visible;
    });
}

fn hide_login(shared: &Shared) {
    shared.login_prompted.set(false);
    for (&app, &window) in &shared.windows {
        unsafe {
            let _ = KillTimer(Some(window), LOGIN_TIMER);
            let _ = ShowWindow(window, SW_HIDE);
        }
        shared
            .sign_in
            .borrow_mut()
            .entry(app)
            .or_default()
            .on_hide();
    }
    sync_login_visible(shared);
}

/// After the session is online again: drop a pending login-URL show, hide app windows, and
/// re-arm park so a tab that stayed on Teams while the user signed in can go idle.
fn settle_login_windows(shared: &Shared) {
    for (&app, &window) in &shared.windows {
        unsafe {
            let _ = KillTimer(Some(window), LOGIN_TIMER);
        }
        let url = current_url(shared, app);
        let is_sign_in = {
            let mut gates = shared.sign_in.borrow_mut();
            let gate = gates.entry(app).or_default();
            if gate.is_sign_in_page(&url) {
                gate.disarm_timer();
                true
            } else {
                gate.on_hide();
                false
            }
        };
        if !is_sign_in {
            unsafe {
                let _ = ShowWindow(window, SW_HIDE);
            }
        }
        if is_running_app(app, &url) {
            unsafe {
                SetTimer(Some(window), PARK_TIMER, PARK_DELAY_MS, None);
            }
        }
    }
    sync_login_visible(shared);
}

fn show(shared: &Shared, app: App) {
    let window = shared.windows[&app];
    unsafe {
        let command = if IsIconic(window).as_bool() {
            SW_RESTORE
        } else {
            SW_SHOW
        };
        let _ = ShowWindow(window, command);
        let _ = SetForegroundWindow(window);
    }
    if let Some(view) = shared.views.borrow().get(&app) {
        unsafe {
            let _ = view.controller.SetIsVisible(true);
        }
        fit(window, &view.controller);
    }
    sync_login_visible(shared);
}

fn restart(shared: &Rc<Shared>) {
    (shared.config.log)("webview: restarting");
    // The old failure goes, so `check` waits for this restart's outcome.
    shared.state.send_modify(|state| {
        state.ready = false;
        state.failure = None;
        state.urls.clear();
        state.sign_in_pending.clear();
        state.login_visible = false;
    });
    for &window in shared.windows.values() {
        unsafe {
            let _ = KillTimer(Some(window), LOGIN_TIMER);
            let _ = KillTimer(Some(window), PARK_TIMER);
        }
    }
    shared.sign_in.borrow_mut().clear();
    let stranded = shared.sleep.borrow_mut().reset();
    for command in stranded {
        command.respond(Err(Error::Cdp("webview is restarting".into())));
    }
    shared.subscribers.borrow_mut().clear();
    shared.park_gate.borrow_mut().forget_commands();
    host_dialog::close_all(shared);
    let views: Vec<View> = shared
        .views
        .borrow_mut()
        .drain()
        .map(|(_, view)| view)
        .collect();
    for view in views {
        unsafe {
            let _ = view.controller.Close();
        }
    }
    load(shared);
    shared.restarting.set(false);
}

fn current_activity(shared: &Shared) -> Activity {
    let apps = shared.config.apps;
    let urls: Vec<String> = apps.iter().map(|&app| current_url(shared, app)).collect();
    Activity {
        restarting: shared.restarting.get(),
        all_parked: apps
            .iter()
            .zip(&urls)
            .all(|(app, url)| app.is_park_url(url)),
        login_pending: {
            let gates = shared.sign_in.borrow();
            shared
                .windows
                .values()
                .any(|&window| window_visible(window))
                || apps.iter().zip(&urls).any(|(&app, url)| {
                    gates
                        .get(&app)
                        .map_or_else(|| is_login_url(url), |gate| gate.is_sign_in_page(url))
                })
        },
        // The sockets of a personal account live in its page.
        held: shared.config.park_clock.is_some()
            || apps.iter().any(|&app| shared.park_gate.borrow().held(app)),
        in_flight: apps
            .iter()
            .any(|&app| shared.park_gate.borrow().in_flight(app) > 0),
        dialogs_open: !shared.dialogs.borrow().is_empty(),
        subscribed: shared.subscribers.borrow_mut().has_live(),
    }
}

fn close_views_for_sleep(shared: &Rc<Shared>, activity: Activity) {
    shared.busy_checks.set(0);
    let blocked = blocker(activity);
    if blocked != shared.sleep_blocker.replace(blocked)
        && let Some(reason) = blocked
    {
        (shared.config.log)(&format!("webview: stays awake, {reason}"));
    }
    if blocked.is_some() {
        return;
    }
    shared.background_sleep_generation.set(None);
    shared.sleep.borrow_mut().fall_asleep();
    (shared.config.log)("webview: asleep");
    for &window in shared.windows.values() {
        unsafe {
            let _ = KillTimer(Some(window), LOGIN_TIMER);
            let _ = KillTimer(Some(window), PARK_TIMER);
        }
    }
    for gate in shared.sign_in.borrow_mut().values_mut() {
        gate.reset_for_sleep();
    }
    shared.state.send_modify(|state| {
        state.sign_in_pending.clear();
    });
    let views: Vec<View> = shared
        .views
        .borrow_mut()
        .drain()
        .map(|(_, view)| view)
        .collect();
    for view in views {
        unsafe {
            let _ = view.controller.Close();
        }
    }
    *shared.environment.borrow_mut() = None;
}

fn arm_background_sleep(shared: &Shared, generation: u64, wait: Duration) {
    shared.background_sleep_generation.set(Some(generation));
    if let Some(&primary) = shared.config.apps.first()
        && let Some(&window) = shared.windows.get(&primary)
    {
        unsafe {
            SetTimer(
                Some(window),
                BACKGROUND_SLEEP_TIMER,
                (wait.as_millis() as u32).max(1),
                None,
            );
        }
    }
}

fn cancel_background_sleep(shared: &Shared) {
    shared.sleep.borrow_mut().cancel_background_sleep();
    shared.background_sleep_generation.set(None);
    if let Some(&primary) = shared.config.apps.first()
        && let Some(&window) = shared.windows.get(&primary)
    {
        unsafe {
            let _ = KillTimer(Some(window), BACKGROUND_SLEEP_TIMER);
        }
    }
}

fn maybe_background_sleep(shared: &Rc<Shared>) {
    let Some(generation) = shared.background_sleep_generation.take() else {
        return;
    };
    // A timer message of an earlier wait can still be queued when a newer one is armed.
    let wait = shared
        .sleep
        .borrow()
        .background_sleep_wait(generation, Instant::now());
    if let Some(wait) = wait {
        return arm_background_sleep(shared, generation, wait);
    }
    if !shared
        .sleep
        .borrow()
        .background_sleep_ready(generation, Instant::now())
    {
        return;
    }
    let activity = current_activity(shared);
    close_views_for_sleep(shared, activity);
}

/// All apps parked and unused for a while: the web views close so the browser processes exit.
fn maybe_sleep(shared: &Rc<Shared>) {
    let activity = current_activity(shared);
    if !shared.sleep.borrow().quiet(Instant::now()) {
        let checks = shared.busy_checks.get() + 1;
        shared.busy_checks.set(checks % BUSY_REPORT_EVERY);
        if checks == BUSY_REPORT_EVERY && !shared.sleep.borrow().asleep() {
            let summary = shared.calls.borrow_mut().summary();
            (shared.config.log)(&format!(
                "webview: busy, calls in the last {BUSY_REPORT_EVERY} min: {summary}"
            ));
        }
        return;
    }
    close_views_for_sleep(shared, activity);
}

/// Brings the web views back at the park page for an isolated background token lookup.
fn wake_views_for_background_token(shared: &Rc<Shared>) {
    if !shared
        .sleep
        .borrow_mut()
        .wake_for_background_token(shared.config.apps)
    {
        return;
    }
    create_woken_views(shared, None);
}

/// Brings the web views back at the park page, or `full` at the running app when it was asked to reload.
fn wake_views(shared: &Rc<Shared>, full: Option<App>) {
    if !shared.sleep.borrow_mut().wake(shared.config.apps) {
        return;
    }
    create_woken_views(shared, full);
}

fn create_woken_views(shared: &Rc<Shared>, full: Option<App>) {
    (shared.config.log)(&match full {
        Some(app) => format!("webview: awake, {app} reloads"),
        None => "webview: awake".to_owned(),
    });
    // Creating the views pumps messages; a Retry drained meanwhile must not restart them half built.
    shared.waking.set(true);
    let outcome = create_views(shared, |app| {
        if Some(app) == full {
            app.start_url(false)
        } else {
            app.park_url(false)
        }
        .to_owned()
    });
    shared.waking.set(false);
    match outcome {
        // After a failed wake the views can fall asleep again (`maybe_sleep`); the next wake
        // that works must mark them ready, or `open` keeps answering no tab until a restart.
        Ok(()) => shared.state.send_modify(|state| {
            state.ready = true;
            state.failure = None;
            state.settled += 1;
        }),
        Err(reason) => {
            (shared.config.log)(&format!("webview: wake failed: {reason}"));
            let stranded = shared.sleep.borrow_mut().reset();
            for command in stranded {
                command.respond(Err(Error::Cdp(reason.clone())));
            }
            shared.state.send_modify(|state| {
                state.ready = false;
                state.failure = Some(reason);
                state.settled += 1;
            });
        }
    }
}

pub(crate) fn fit(window: HWND, controller: &ICoreWebView2Controller) {
    let mut bounds = RECT::default();
    unsafe {
        if GetClientRect(window, &mut bounds).is_ok() {
            let _ = controller.SetBounds(bounds);
        }
    }
}

fn app_of(shared: &Shared, window: HWND) -> Option<App> {
    shared
        .windows
        .iter()
        .find_map(|(&app, &candidate)| (candidate == window).then_some(app))
}

extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let Some(shared) = shared() else {
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    };
    match message {
        WM_DRAIN => drain(&shared),
        WM_RESTART => restart(&shared),
        WM_SIZE => {
            if let Some(app) = app_of(&shared, window)
                && let Some(view) = shared.views.borrow().get(&app)
            {
                fit(window, &view.controller);
            }
        }
        WM_TIMER if wparam.0 == LOGIN_TIMER => {
            unsafe {
                let _ = KillTimer(Some(window), LOGIN_TIMER);
            }
            if let Some(app) = app_of(&shared, window) {
                let url = current_url(&shared, app);
                let visible = unsafe { IsWindowVisible(window) }.as_bool();
                let show_now = shared
                    .sign_in
                    .borrow_mut()
                    .entry(app)
                    .or_default()
                    .on_login_timer(&url, visible, Instant::now());
                if show_now {
                    show(&shared, app);
                }
            }
        }
        WM_TIMER if wparam.0 == SLEEP_TIMER => maybe_sleep(&shared),
        WM_TIMER if wparam.0 == BACKGROUND_SLEEP_TIMER => {
            unsafe {
                let _ = KillTimer(Some(window), BACKGROUND_SLEEP_TIMER);
            }
            maybe_background_sleep(&shared);
        }
        WM_TIMER if wparam.0 == PARK_TIMER => {
            unsafe {
                let _ = KillTimer(Some(window), PARK_TIMER);
            }
            if shared.config.park_clock.is_none()
                && let Some(app) = app_of(&shared, window)
            {
                // A visible window is the re-sign-in page on the Teams URL. Parking would
                // replace it with robots.txt; wait until the session is back or the user
                // closes the window.
                if window_visible(window) {
                    unsafe {
                        SetTimer(Some(window), PARK_TIMER, PARK_DELAY_MS, None);
                    }
                } else {
                    let decision = shared.park_gate.borrow_mut().decide(app);
                    match decision {
                        ParkDecision::Park => park(&shared, app),
                        ParkDecision::Wait => unsafe {
                            SetTimer(Some(window), PARK_TIMER, PARK_DELAY_MS, None);
                        },
                    }
                }
            }
        }
        WM_CLOSE => {
            unsafe {
                let _ = ShowWindow(window, SW_HIDE);
            }
            sync_login_visible(&shared);
        }
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    LRESULT(0)
}
