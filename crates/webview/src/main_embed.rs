use std::cell::{OnceCell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::{Once, OnceLock};

use session::trusted_url::{MICROSOFT_HOSTS, is_trusted_https_url};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    AcceleratorKeyPressedEventHandler, ContainsFullScreenElementChangedEventHandler,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    NavigationCompletedEventHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, SourceChangedEventHandler, WebMessageReceivedEventHandler,
    take_pwstr,
};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CombineRgn, CreateRectRgn, DeleteObject, GetMonitorInfoW, HGDIOBJ,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, RGN_DIFF, SetWindowRgn,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HRESULT, HSTRING, Interface, PCWSTR, PWSTR, w};

use crate::embed::{EmbedEvent, EmbedSpec};
use crate::geometry::{EmbedBounds, local_cutouts};
use crate::host::environment_options;
use crate::host_dialog::{VIRTUAL_KEY_ESCAPE, block_app_launch, serve_page};

const CONTAINER_CLASS: PCWSTR = w!("RustyTeamsEmbedContainer");
const OWNER_SUBCLASS_ID: usize = 0x5254_4542;
static REGISTER_CONTAINER_CLASS: Once = Once::new();

static SHARED_FOLDER: OnceLock<PathBuf> = OnceLock::new();
static SHARED_OS_SSO: OnceLock<bool> = OnceLock::new();

thread_local! {
    static OPEN_EMBEDS: RefCell<Vec<Weak<RefCell<EmbedState>>>> = const { RefCell::new(Vec::new()) };
    static SHARED_HOST: OnceCell<EmbedHost> = const { OnceCell::new() };
}

/// The profile the main window's embeds use: the Teams sign-in host's folder and options.
pub fn configure_shared_host(user_data_folder: PathBuf, os_sso: bool) {
    let _ = SHARED_FOLDER.set(user_data_folder);
    let _ = SHARED_OS_SSO.set(os_sso);
}

/// One host per UI thread for every embed in the main window (inline video, app dialogs).
pub fn shared_host() -> Option<EmbedHost> {
    let folder = SHARED_FOLDER.get()?;
    // Same options as the sign-in host: WebView2 refuses a second environment with other
    // options on the same user data folder.
    let os_sso = SHARED_OS_SSO.get().copied().unwrap_or(true);
    Some(SHARED_HOST.with(|host| {
        host.get_or_init(|| EmbedHost::new(folder.clone(), os_sso))
            .clone()
    }))
}

enum Environment {
    Idle,
    Creating(Vec<SharedEmbed>),
    Ready(ICoreWebView2Environment),
}

struct HostInner {
    user_data_folder: PathBuf,
    /// Must equal the sign-in host's option: WebView2 allows one environment per folder.
    os_sso: bool,
    environment: RefCell<Environment>,
}

struct EmbedView {
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
}

struct EmbedState {
    spec: EmbedSpec,
    container: HWND,
    view: Option<EmbedView>,
    bounds: Option<EmbedBounds>,
    visible: bool,
    cutouts: Vec<EmbedBounds>,
    /// The page asked for full screen, as the button of a video player does.
    full_screen: bool,
    closed: bool,
    events: UnboundedSender<EmbedEvent>,
}

type SharedEmbed = Rc<RefCell<EmbedState>>;

/// Creates embedded WebView2 views on the calling thread, which must pump Win32 messages.
#[derive(Clone)]
pub struct EmbedHost {
    inner: Rc<HostInner>,
}

#[derive(Clone)]
pub struct MainEmbed {
    state: SharedEmbed,
}

impl EmbedHost {
    pub fn new(user_data_folder: PathBuf, os_sso: bool) -> Self {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        EmbedHost {
            inner: Rc::new(HostInner {
                user_data_folder,
                os_sso,
                environment: RefCell::new(Environment::Idle),
            }),
        }
    }

    pub fn open(&self, spec: EmbedSpec) -> Option<(MainEmbed, UnboundedReceiver<EmbedEvent>)> {
        let owner = HWND(spec.parent as *mut _);
        let container = create_container(owner).ok()?;
        follow_owner(owner);
        let (events, receiver) = unbounded_channel();
        let state = Rc::new(RefCell::new(EmbedState {
            spec,
            container,
            view: None,
            bounds: None,
            visible: false,
            cutouts: Vec::new(),
            full_screen: false,
            closed: false,
            events,
        }));
        OPEN_EMBEDS.with(|embeds| {
            let mut embeds = embeds.borrow_mut();
            embeds.retain(|embed| embed.strong_count() > 0);
            embeds.push(Rc::downgrade(&state));
        });
        self.request_controller(&state);
        Some((MainEmbed { state }, receiver))
    }

    fn request_controller(&self, embed: &SharedEmbed) {
        let ready = match &mut *self.inner.environment.borrow_mut() {
            Environment::Ready(environment) => Some(environment.clone()),
            Environment::Creating(waiting) => {
                waiting.push(embed.clone());
                return;
            }
            environment @ Environment::Idle => {
                *environment = Environment::Creating(vec![embed.clone()]);
                None
            }
        };
        match ready {
            Some(environment) => create_controller(&environment, embed),
            None => start_environment(&self.inner),
        }
    }
}

impl MainEmbed {
    pub fn place(&self, bounds: EmbedBounds, visible: bool) {
        {
            let mut state = self.state.borrow_mut();
            state.bounds = Some(bounds);
            state.visible = visible;
        }
        layout(&self.state);
    }

    pub fn set_cutouts(&self, cutouts: Vec<EmbedBounds>) {
        self.state.borrow_mut().cutouts = cutouts;
        layout(&self.state);
    }

    pub fn navigate(&self, url: String) {
        let webview = {
            let mut state = self.state.borrow_mut();
            match &state.view {
                Some(view) => Some((view.webview.clone(), url)),
                None => {
                    state.spec.url = url;
                    None
                }
            }
        };
        if let Some((webview, url)) = webview {
            unsafe {
                let _ = webview.Navigate(&HSTRING::from(url));
            }
        }
    }

    /// Posts `json` to the served page (`page_html`); a no-op before the page exists.
    pub fn post(&self, json: String) {
        let webview = self
            .state
            .borrow()
            .view
            .as_ref()
            .map(|view| view.webview.clone());
        if let Some(webview) = webview {
            unsafe {
                let _ = webview.PostWebMessageAsJson(&HSTRING::from(json));
            }
        }
    }

    /// Gives the page the keyboard, as a dialog has it when it opens.
    pub fn focus(&self) {
        let controller = self
            .state
            .borrow()
            .view
            .as_ref()
            .map(|view| view.controller.clone());
        if let Some(controller) = controller {
            unsafe {
                let _ = controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            }
        }
    }

    /// Removes the page; the events end with `Closed`.
    pub fn close(&self) {
        fail(&self.state);
    }
}

fn start_environment(host: &Rc<HostInner>) {
    let completed = host.clone();
    let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
        move |code, environment| {
            environment_ready(&completed, code.ok().and(environment));
            Ok(())
        },
    ));
    let folder = HSTRING::from(host.user_data_folder.as_os_str());
    let options = environment_options(host.os_sso);
    let started = unsafe {
        CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &folder, &options, &handler)
    };
    if started.is_err() {
        environment_ready(host, None);
    }
}

fn environment_ready(host: &Rc<HostInner>, environment: Option<ICoreWebView2Environment>) {
    let next = match &environment {
        Some(environment) => Environment::Ready(environment.clone()),
        None => Environment::Idle,
    };
    let Environment::Creating(waiting) = host.environment.replace(next) else {
        return;
    };
    for embed in waiting {
        match &environment {
            Some(environment) => create_controller(environment, &embed),
            None => fail(&embed),
        }
    }
}

fn create_controller(environment: &ICoreWebView2Environment, embed: &SharedEmbed) {
    let container = embed.borrow().container;
    let target = embed.clone();
    let creator = environment.clone();
    let handler =
        CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |code, controller| {
            let attached = code
                .and_then(|()| controller.ok_or_else(|| windows::core::Error::from(HRESULT(-1))))
                .and_then(|controller| {
                    attach(&target, &creator, controller.clone()).inspect_err(|_| unsafe {
                        let _ = controller.Close();
                    })
                });
            if attached.is_err() {
                fail(&target);
            }
            Ok(())
        }));
    if unsafe { environment.CreateCoreWebView2Controller(container, &handler) }.is_err() {
        fail(embed);
    }
}

fn attach(
    embed: &SharedEmbed,
    environment: &ICoreWebView2Environment,
    controller: ICoreWebView2Controller,
) -> windows::core::Result<()> {
    let (spec, events, closed) = {
        let state = embed.borrow();
        (state.spec.clone(), state.events.clone(), state.closed)
    };
    if closed {
        unsafe { controller.Close() }?;
        return Ok(());
    }
    let webview = unsafe { controller.CoreWebView2() }?;
    unsafe {
        controller
            .cast::<ICoreWebView2Controller2>()?
            .SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                A: 255,
                R: (spec.background >> 16) as u8,
                G: (spec.background >> 8) as u8,
                B: spec.background as u8,
            })?;
        webview.Settings()?.SetIsStatusBarEnabled(false)?;
    }
    keep_on_microsoft_hosts(&webview)?;
    block_app_launch(&webview)?;
    if let Some(html) = &spec.page_html {
        serve_page(&webview, environment, &spec.url, html)?;
        forward_page_messages(&webview, spec.url.clone(), events.clone())?;
        report_escape(&controller, events.clone())?;
    }
    watch_source(&webview, events.clone())?;
    watch_loaded(&webview, events.clone())?;
    forward_new_windows(&webview, events)?;
    follow_full_screen(&webview, embed)?;
    embed.borrow_mut().view = Some(EmbedView {
        controller,
        webview: webview.clone(),
    });
    layout(embed);
    unsafe { webview.Navigate(&HSTRING::from(spec.url.as_str())) }
}

fn fail(embed: &SharedEmbed) {
    let events = embed.borrow().events.clone();
    if teardown(embed) {
        let _ = events.send(EmbedEvent::Closed);
    }
}

fn teardown(embed: &SharedEmbed) -> bool {
    let (controller, container) = {
        let mut state = embed.borrow_mut();
        if state.closed {
            return false;
        }
        state.closed = true;
        (
            state.view.take().map(|view| view.controller),
            state.container,
        )
    };
    unsafe {
        if let Some(controller) = controller {
            let _ = controller.Close();
        }
        let _ = DestroyWindow(container);
    }
    true
}

fn layout(embed: &SharedEmbed) {
    let (owner, container, bounds, visible, cutouts, full_screen, controller) = {
        let state = embed.borrow();
        if state.closed {
            return;
        }
        (
            HWND(state.spec.parent as *mut _),
            state.container,
            state.bounds,
            state.visible,
            state.cutouts.clone(),
            state.full_screen,
            state.view.as_ref().map(|view| view.controller.clone()),
        )
    };
    let Some(bounds) = bounds else {
        return;
    };
    let shown = visible && bounds.has_area();
    let mut origin = POINT {
        x: bounds.x,
        y: bounds.y,
    };
    unsafe {
        let _ = ClientToScreen(owner, &mut origin);
        let (bounds, cutouts) = match monitor_of(owner).filter(|_| full_screen && shown) {
            Some(monitor) => {
                origin = POINT {
                    x: monitor.left,
                    y: monitor.top,
                };
                let whole = EmbedBounds {
                    x: 0,
                    y: 0,
                    width: monitor.right - monitor.left,
                    height: monitor.bottom - monitor.top,
                };
                (whole, Vec::new())
            }
            None => (bounds, cutouts),
        };
        let _ = SetWindowPos(
            container,
            None,
            origin.x,
            origin.y,
            bounds.width,
            bounds.height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        apply_region(container, bounds, &cutouts);
        let _ = ShowWindow(container, if shown { SW_SHOWNA } else { SW_HIDE });
        if let Some(controller) = controller {
            let _ = controller.SetBounds(RECT {
                left: 0,
                top: 0,
                right: bounds.width,
                bottom: bounds.height,
            });
            let _ = controller.SetIsVisible(shown);
        }
    }
}

fn monitor_of(window: HWND) -> Option<RECT> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        GetMonitorInfoW(monitor, &mut info)
            .as_bool()
            .then_some(info.rcMonitor)
    }
}

unsafe fn apply_region(container: HWND, content: EmbedBounds, cutouts: &[EmbedBounds]) {
    let local = local_cutouts(content, cutouts);
    if local.is_empty() {
        unsafe { SetWindowRgn(container, None, true) };
        return;
    }
    unsafe {
        let region = CreateRectRgn(0, 0, content.width, content.height);
        for cutout in local {
            let hole = CreateRectRgn(
                cutout.x,
                cutout.y,
                cutout.x + cutout.width,
                cutout.y + cutout.height,
            );
            CombineRgn(Some(region), Some(region), Some(hole), RGN_DIFF);
            let _ = DeleteObject(HGDIOBJ(hole.0));
        }
        SetWindowRgn(container, Some(region), true);
    }
}

fn follow_owner(owner: HWND) {
    unsafe {
        let _ = SetWindowSubclass(owner, Some(owner_procedure), OWNER_SUBCLASS_ID, 0);
    }
}

extern "system" fn owner_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _subclass: usize,
    _data: usize,
) -> LRESULT {
    if message == WM_WINDOWPOSCHANGED {
        let moved: Vec<SharedEmbed> = OPEN_EMBEDS.with(|embeds| {
            embeds
                .borrow()
                .iter()
                .filter_map(Weak::upgrade)
                .filter(|embed| {
                    embed
                        .try_borrow()
                        .is_ok_and(|state| state.spec.parent == window.0 as isize)
                })
                .collect()
        });
        for embed in &moved {
            layout(embed);
        }
    }
    unsafe { DefSubclassProc(window, message, wparam, lparam) }
}

fn create_container(owner: HWND) -> windows::core::Result<HWND> {
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }?.0);
    REGISTER_CONTAINER_CLASS.call_once(|| {
        let class = WNDCLASSW {
            lpfnWndProc: Some(container_procedure),
            hInstance: instance,
            lpszClassName: CONTAINER_CLASS,
            ..Default::default()
        };
        unsafe { RegisterClassW(&class) };
    });
    unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            CONTAINER_CLASS,
            w!(""),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            0,
            0,
            Some(owner),
            None,
            Some(instance),
            None,
        )
    }
}

extern "system" fn container_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

fn watch_source(
    webview: &ICoreWebView2,
    events: UnboundedSender<EmbedEvent>,
) -> windows::core::Result<()> {
    let handler = SourceChangedEventHandler::create(Box::new(move |sender, _| {
        if let Some(sender) = sender {
            let mut source = PWSTR::null();
            if unsafe { sender.Source(&mut source) }.is_ok() {
                let _ = events.send(EmbedEvent::Navigated(take_pwstr(source)));
            }
        }
        Ok(())
    }));
    let mut token = 0;
    unsafe { webview.add_SourceChanged(&handler, &mut token) }
}

/// The embed shares the Teams profile and its single sign-on, so it may only show Microsoft pages.
fn keep_on_microsoft_hosts(webview: &ICoreWebView2) -> windows::core::Result<()> {
    let handler = NavigationStartingEventHandler::create(Box::new(|_, arguments| {
        let Some(arguments) = arguments else {
            return Ok(());
        };
        let mut target = PWSTR::null();
        unsafe { arguments.Uri(&mut target) }?;
        if !is_trusted_https_url(&take_pwstr(target), &MICROSOFT_HOSTS) {
            unsafe { arguments.SetCancel(true) }?;
        }
        Ok(())
    }));
    let mut token = 0;
    unsafe { webview.add_NavigationStarting(&handler, &mut token) }
}

/// The page only fills its view. The view has to fill the screen, and go back on Esc, which the
/// page handles itself while it has the focus.
fn follow_full_screen(webview: &ICoreWebView2, embed: &SharedEmbed) -> windows::core::Result<()> {
    let embed = Rc::downgrade(embed);
    let handler =
        ContainsFullScreenElementChangedEventHandler::create(Box::new(move |sender, _| {
            let (Some(sender), Some(embed)) = (sender, embed.upgrade()) else {
                return Ok(());
            };
            let mut full_screen = BOOL::default();
            unsafe { sender.ContainsFullScreenElement(&mut full_screen) }?;
            let controller = {
                let mut state = embed.borrow_mut();
                state.full_screen = full_screen.as_bool();
                state.view.as_ref().map(|view| view.controller.clone())
            };
            layout(&embed);
            if full_screen.as_bool()
                && let Some(controller) = controller
            {
                unsafe { controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC) }?;
            }
            Ok(())
        }));
    let mut token = 0;
    unsafe { webview.add_ContainsFullScreenElementChanged(&handler, &mut token) }
}

fn watch_loaded(
    webview: &ICoreWebView2,
    events: UnboundedSender<EmbedEvent>,
) -> windows::core::Result<()> {
    let handler = NavigationCompletedEventHandler::create(Box::new(move |_, _| {
        let _ = events.send(EmbedEvent::Loaded);
        Ok(())
    }));
    let mut token = 0;
    unsafe { webview.add_NavigationCompleted(&handler, &mut token) }
}

fn forward_new_windows(
    webview: &ICoreWebView2,
    events: UnboundedSender<EmbedEvent>,
) -> windows::core::Result<()> {
    let handler = NewWindowRequestedEventHandler::create(Box::new(move |_, arguments| {
        let Some(arguments) = arguments else {
            return Ok(());
        };
        let mut target = PWSTR::null();
        let mut user_initiated = BOOL::default();
        unsafe {
            arguments.Uri(&mut target)?;
            arguments.IsUserInitiated(&mut user_initiated)?;
            arguments.SetHandled(true)?;
        }
        let target = take_pwstr(target);
        if user_initiated.as_bool() {
            let _ = events.send(EmbedEvent::NewWindow(target));
        }
        Ok(())
    }));
    let mut token = 0;
    unsafe { webview.add_NewWindowRequested(&handler, &mut token) }
}

/// Messages from the served page only: a page it frames talks to it, never to the app.
fn forward_page_messages(
    webview: &ICoreWebView2,
    page_url: String,
    events: UnboundedSender<EmbedEvent>,
) -> windows::core::Result<()> {
    let handler = WebMessageReceivedEventHandler::create(Box::new(move |_, arguments| {
        let Some(arguments) = arguments else {
            return Ok(());
        };
        let mut source = PWSTR::null();
        unsafe { arguments.Source(&mut source) }?;
        if take_pwstr(source) != page_url {
            return Ok(());
        }
        let mut message = PWSTR::null();
        if unsafe { arguments.TryGetWebMessageAsString(&mut message) }.is_ok() {
            let _ = events.send(EmbedEvent::Message(take_pwstr(message)));
        }
        Ok(())
    }));
    let mut token = 0;
    unsafe { webview.add_WebMessageReceived(&handler, &mut token) }
}

fn report_escape(
    controller: &ICoreWebView2Controller,
    events: UnboundedSender<EmbedEvent>,
) -> windows::core::Result<()> {
    let handler = AcceleratorKeyPressedEventHandler::create(Box::new(move |_, arguments| {
        let Some(arguments) = arguments else {
            return Ok(());
        };
        let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
        let mut key = 0;
        unsafe {
            arguments.KeyEventKind(&mut kind)?;
            arguments.VirtualKey(&mut key)?;
        }
        if kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN && key == VIRTUAL_KEY_ESCAPE {
            unsafe { arguments.SetHandled(true) }?;
            let _ = events.send(EmbedEvent::Escape);
        }
        Ok(())
    }));
    let mut token = 0;
    unsafe { controller.add_AcceleratorKeyPressed(&handler, &mut token) }
}
