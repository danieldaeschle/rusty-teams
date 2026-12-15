//! macOS session host: hidden WKWebViews behind the same Transport the
//! WebView2 host implements on Windows (ADR 0039).
//!
//! WKWebView objects may only be used on the main thread, which GPUI
//! owns, so a host thread dispatches work to the main queue and takes
//! results back over a channel. Web views, windows, and delegates live
//! in a thread-local registry that only main-thread blocks touch.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBackingStoreType, NSScreen, NSView, NSWindow, NSWindowStyleMask,
    NSWindowWillCloseNotification,
};
use objc2_foundation::{
    NSArray, NSDate, NSHTTPCookie, NSMutableDictionary, NSNotification, NSNotificationCenter,
    NSNumber, NSObjectProtocol, NSPoint, NSRect, NSRunLoop, NSSize, NSString, NSURL, NSURLRequest,
};
use objc2_web_kit::{
    WKNavigation, WKNavigationDelegate, WKScriptMessage, WKScriptMessageHandler,
    WKUserContentController, WKUserScript, WKUserScriptInjectionTime, WKWebView,
    WKWebViewConfiguration, WKWebsiteDataStore,
};
use serde_json::{Map, Value, json};
use session::{App, Error, TabCommand, TabEvent, is_login_url};
use tokio::sync::{mpsc::UnboundedSender, watch};

use crate::dialog::{DialogCommand, DialogEvent, DialogMode, DialogSpec};
use crate::embed_macos::background_color;
use crate::transport::{HostState, UiRequest, WebViewTransport};

/// Script message handler that carries evaluateJavaScript answers back.
const EVAL_HANDLER: &str = "rustyEval";
pub(crate) const SAFARI_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";
const PARK_AFTER: Duration = Duration::from_secs(60);
const LOGIN_PROMPT_INTERVAL: Duration = Duration::from_secs(600);
const CALL_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct HostConfig {
    /// Title of the sign-in window when it is shown. The macOS data store
    /// is the shared default store, matching the managed Chrome profile,
    /// so there is no per-host user data folder and no OS SSO switch.
    pub window_title: String,
    pub log: fn(&str),
    /// Work or personal surface(s) this host opens and parks (ADR 0031).
    pub apps: &'static [App],
}

/// Everything a main-thread block reports to the host thread.
enum MainEvent {
    Created,
    Navigated {
        app: App,
        url: String,
    },
    EvalReply {
        id: u64,
        outcome: Result<Value, String>,
    },
    Binding {
        app: App,
        name: String,
        payload: String,
    },
    Done {
        id: u64,
    },
    ScriptAdded {
        id: u64,
        identifier: String,
    },
    Cookies {
        id: u64,
        cookies: Vec<Value>,
    },
    Failed {
        id: u64,
        error: String,
    },
    DialogMessage {
        id: u64,
        payload: String,
    },
    DialogClosed {
        id: u64,
    },
}

/// The evaluate wrapper: runs the expression, awaits it, and posts the
/// JSON-encoded value back through the rustyEval handler.
fn evaluate_script(expression: &str, id: u64) -> String {
    format!(
        "(function(){{var id={id};function post(o){{window.webkit.messageHandlers.{EVAL_HANDLER}.postMessage(JSON.stringify(o));}}Promise.resolve().then(function(){{return ({expression});}}).then(function(v){{var s;try{{s=JSON.stringify(v===undefined?null:v);if(s===undefined)s=\"null\";}}catch(e){{post({{id:id,error:String(e)}});return;}}post({{id:id,value:s}});}},function(e){{post({{id:id,error:String((e&&e.message)||e)}});}});}})()"
    )
}

/// Parses one rustyEval message body into the call id and its outcome.
fn eval_reply(body: &str) -> Option<(u64, Result<Value, String>)> {
    let value: Value = serde_json::from_str(body).ok()?;
    let id = value.get("id")?.as_u64()?;
    if let Some(error) = value.get("error").and_then(Value::as_str) {
        return Some((id, Err(error.to_owned())));
    }
    let text = value.get("value").and_then(Value::as_str)?;
    let parsed = serde_json::from_str(text).unwrap_or(Value::Null);
    Some((id, Ok(parsed)))
}

/// The document-start script that installs one CDP-style binding global.
fn binding_script(name: &str) -> String {
    let quoted = serde_json::to_string(name).unwrap_or_else(|_| "\"\"".to_owned());
    format!(
        "window[{quoted}] = function (payload) {{ window.webkit.messageHandlers[{quoted}].postMessage(String(payload)); }};"
    )
}

fn binding_event(name: &str, payload: &str) -> TabEvent {
    TabEvent {
        method: "Runtime.bindingCalled".to_owned(),
        params: json!({"name": name, "payload": payload}),
    }
}

/// One stored cookie in the CDP shape session::msal_key reads.
fn cdp_cookie(cookie: &NSHTTPCookie) -> Value {
    let mut map = Map::new();
    let mut put = |key: &str, value: Value| {
        map.insert(key.to_owned(), value);
    };
    put("name", Value::String(cookie.name().to_string()));
    put("value", Value::String(cookie.value().to_string()));
    put("domain", Value::String(cookie.domain().to_string()));
    put("path", Value::String(cookie.path().to_string()));
    put("secure", Value::Bool(cookie.isSecure()));
    put("httpOnly", Value::Bool(cookie.isHTTPOnly()));
    if let Some(expires) = cookie.expiresDate() {
        put("expires", json!(expires.timeIntervalSince1970()));
    }
    Value::Object(map)
}

/// Builds an NSHTTPCookie from one CDP Storage.setCookies entry.
fn wk_cookie(params: &Value) -> Option<Retained<NSHTTPCookie>> {
    let name = params["name"].as_str()?;
    if name.is_empty() {
        return None;
    }
    let (domain, url_path) = match params["domain"].as_str().filter(|d| !d.is_empty()) {
        Some(domain) => (domain.to_owned(), "/".to_owned()),
        None => {
            // Host-only cookies arrive as a `url` instead of a domain (the form
            // session::msal_key emits for the MSAL cache key): the authority is
            // the host and the URL path the default path. A domain without a
            // leading dot keeps the cookie host-only in the store.
            let url = params["url"].as_str()?;
            let rest = url.split("://").nth(1)?;
            let authority = rest.split('/').next()?;
            let host = authority.rsplit('@').next()?.split(':').next()?;
            if host.is_empty() {
                return None;
            }
            let path = rest
                .split_once('/')
                .map(|(_, tail)| format!("/{tail}"))
                .unwrap_or_else(|| "/".to_owned());
            let path = path.split(['?', '#']).next().unwrap_or("/").to_owned();
            (host.to_owned(), path)
        }
    };
    let value = params["value"].as_str().unwrap_or_default();
    let path = params["path"]
        .as_str()
        .map(ToOwned::to_owned)
        .unwrap_or(url_path);
    let properties = NSMutableDictionary::<NSString, AnyObject>::new();
    let set = |key: &str, object: &AnyObject| {
        let key = NSString::from_str(key);
        unsafe {
            properties.setObject_forKey(object, ProtocolObject::from_ref(&*key));
        }
    };
    set("Name", &NSString::from_str(name));
    set("Value", &NSString::from_str(value));
    set("Domain", &NSString::from_str(&domain));
    set("Path", &NSString::from_str(&path));
    if let Some(expires) = params["expires"].as_f64().filter(|seconds| *seconds > 0.0) {
        set("Expires", &NSDate::dateWithTimeIntervalSince1970(expires));
    }
    if params["secure"].as_bool() == Some(true) {
        set("Secure", &NSNumber::new_bool(true));
    }
    if params["httpOnly"].as_bool() == Some(true) {
        set("HTTPOnly", &NSNumber::new_bool(true));
    }
    unsafe { NSHTTPCookie::cookieWithProperties(&properties) }
}
/// One page's main-thread objects. Only main-thread blocks touch these.
struct Page {
    webview: Retained<WKWebView>,
    window: Retained<NSWindow>,
    delegate: Retained<Delegate>,
    scripts: HashMap<String, Retained<WKUserScript>>,
}

thread_local! {
    static PAGES: RefCell<HashMap<App, Page>> = RefCell::new(HashMap::new());
}

fn with_page<R>(app: App, work: impl FnOnce(&mut Page) -> R) -> Option<R> {
    PAGES.with(|pages| pages.borrow_mut().get_mut(&app).map(work))
}

fn on_main<F: FnOnce() + Send + 'static>(work: F) {
    dispatch2::DispatchQueue::main().exec_async(work);
}

struct DelegateIvars {
    app: App,
    events: mpsc::Sender<MainEvent>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DelegateIvars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl WKNavigationDelegate for Delegate {
        #[unsafe(method(webView:didCommitNavigation:))]
        fn webView_did_commit_navigation(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
        ) {
            self.report_url(web_view);
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn webView_did_finish_navigation(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
        ) {
            self.report_url(web_view);
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn webView_did_fail_navigation_with_error(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
            _error: &objc2_foundation::NSError,
        ) {
            self.report_url(web_view);
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn webView_did_fail_provisional_navigation_with_error(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
            _error: &objc2_foundation::NSError,
        ) {
            self.report_url(web_view);
        }
    }

    unsafe impl WKScriptMessageHandler for Delegate {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn user_content_controller_did_receive_script_message(
            &self,
            _controller: &WKUserContentController,
            message: &WKScriptMessage,
        ) {
            let (name, body) = unsafe { (message.name().to_string(), message.body()) };
            let text = body
                .downcast::<NSString>()
                .map(|text| text.to_string())
                .unwrap_or_default();
            if name == EVAL_HANDLER {
                if let Some((id, outcome)) = eval_reply(&text) {
                    let _ = self
                        .ivars()
                        .events
                        .send(MainEvent::EvalReply { id, outcome });
                }
            } else {
                let _ = self.ivars().events.send(MainEvent::Binding {
                    app: self.ivars().app,
                    name,
                    payload: text,
                });
            }
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker, app: App, events: mpsc::Sender<MainEvent>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { app, events });
        unsafe { msg_send![super(this), init] }
    }

    fn report_url(&self, web_view: &WKWebView) {
        let url = unsafe { web_view.URL() }
            .map(|url| {
                url.absoluteString()
                    .map(|text| text.to_string())
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let _ = self.ivars().events.send(MainEvent::Navigated {
            app: self.ivars().app,
            url,
        });
    }
}

fn url_request(url: &str) -> Option<Retained<NSURLRequest>> {
    let ns_url = NSURL::URLWithString(&NSString::from_str(url))?;
    Some(NSURLRequest::requestWithURL(&ns_url))
}

fn create_pages(apps: Vec<App>, title: String, events: mpsc::Sender<MainEvent>) {
    let mtm = MainThreadMarker::new().expect("create_pages runs on the main thread");
    unsafe {
        for app in apps {
            let config = WKWebViewConfiguration::new(mtm);
            let delegate = Delegate::new(mtm, app, events.clone());
            let content = config.userContentController();
            content.addScriptMessageHandler_name(
                ProtocolObject::from_ref(&*delegate),
                &NSString::from_str(EVAL_HANDLER),
            );
            let webview = WKWebView::initWithFrame_configuration(
                mtm.alloc::<WKWebView>(),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1100.0, 800.0)),
                &config,
            );
            webview.setCustomUserAgent(Some(&NSString::from_str(SAFARI_UA)));
            webview.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc::<NSWindow>(),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1100.0, 800.0)),
                NSWindowStyleMask::Titled,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setTitle(&NSString::from_str(&title));
            window.setReleasedWhenClosed(false);
            if let Some(content_view) = window.contentView() {
                content_view.addSubview(&webview);
            }
            if let Some(request) = url_request(app.start_url(false)) {
                webview.loadRequest(&request);
            }
            PAGES.with(|pages| {
                pages.borrow_mut().insert(
                    app,
                    Page {
                        webview,
                        window,
                        delegate,
                        scripts: HashMap::new(),
                    },
                );
            });
        }
        let _ = events.send(MainEvent::Created);
    }
}

fn show_window(app: App) {
    let _ = with_page(app, |page| {
        page.window.makeKeyAndOrderFront(None);
    });
}

fn hide_window(app: App) {
    let _ = with_page(app, |page| {
        page.window.orderOut(None);
    });
}

fn navigate(app: App, url: String, events: mpsc::Sender<MainEvent>, id: u64) {
    let loaded = with_page(app, |page| match url_request(&url) {
        Some(request) => {
            unsafe {
                page.webview.loadRequest(&request);
            }
            true
        }
        None => false,
    });
    match loaded {
        Some(true) => {
            let _ = events.send(MainEvent::Done { id });
        }
        _ => {
            let _ = events.send(MainEvent::Failed {
                id,
                error: format!("no webview for {app:?} or bad URL {url}"),
            });
        }
    }
}

fn reload_page(app: App, events: mpsc::Sender<MainEvent>, id: u64) {
    match with_page(app, |page| {
        unsafe { page.webview.reload() };
    }) {
        Some(()) => {
            let _ = events.send(MainEvent::Done { id });
        }
        None => {
            let _ = events.send(MainEvent::Failed {
                id,
                error: format!("no webview for {app:?}"),
            });
        }
    }
}

fn evaluate_call(app: App, id: u64, expression: String) {
    let script = evaluate_script(&expression, id);
    let _ = with_page(app, |page| {
        let js = NSString::from_str(&script);
        unsafe {
            page.webview.evaluateJavaScript_completionHandler(&js, None);
        }
    });
}

fn evaluate_now(app: App, script: String) {
    let _ = with_page(app, |page| {
        let js = NSString::from_str(&script);
        unsafe {
            page.webview.evaluateJavaScript_completionHandler(&js, None);
        }
    });
}

fn add_binding(app: App, name: String, events: mpsc::Sender<MainEvent>, id: u64) {
    let added = with_page(app, |page| unsafe {
        let content = page.webview.configuration().userContentController();
        content.addScriptMessageHandler_name(
            ProtocolObject::from_ref(&*page.delegate),
            &NSString::from_str(&name),
        );
        let source = NSString::from_str(&binding_script(&name));
        let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
            MainThreadMarker::new()
                .expect("add_binding runs on the main thread")
                .alloc::<WKUserScript>(),
            &source,
            WKUserScriptInjectionTime::AtDocumentStart,
            false,
        );
        content.addUserScript(&script);
        true
    });
    if added == Some(true) {
        evaluate_now(app, binding_script(&name));
        let _ = events.send(MainEvent::Done { id });
    } else {
        let _ = events.send(MainEvent::Failed {
            id,
            error: format!("no webview for {app:?}"),
        });
    }
}

fn add_script(
    app: App,
    identifier: String,
    source: String,
    events: mpsc::Sender<MainEvent>,
    id: u64,
) {
    let added = with_page(app, |page| unsafe {
        let content = page.webview.configuration().userContentController();
        let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
            MainThreadMarker::new()
                .expect("add_script runs on the main thread")
                .alloc::<WKUserScript>(),
            &NSString::from_str(&source),
            WKUserScriptInjectionTime::AtDocumentStart,
            false,
        );
        content.addUserScript(&script);
        page.scripts.insert(identifier.clone(), script);
        true
    });
    match added {
        Some(true) => {
            let _ = events.send(MainEvent::ScriptAdded { id, identifier });
        }
        _ => {
            let _ = events.send(MainEvent::Failed {
                id,
                error: format!("no webview for {app:?}"),
            });
        }
    }
}

fn remove_script(app: App, identifier: String, events: mpsc::Sender<MainEvent>, id: u64) {
    let _ = with_page(app, |page| unsafe {
        if let Some(script) = page.scripts.remove(&identifier) {
            let content = page.webview.configuration().userContentController();
            let _: () = msg_send![&*content, removeUserScript: &*script];
        }
    });
    let _ = events.send(MainEvent::Done { id });
}

fn get_cookies(app: App, events: mpsc::Sender<MainEvent>, id: u64) {
    let failure_events = events.clone();
    let fetched = with_page(app, |page| unsafe {
        let store = page
            .webview
            .configuration()
            .websiteDataStore()
            .httpCookieStore();
        let handler = RcBlock::new(move |cookies: std::ptr::NonNull<NSArray<NSHTTPCookie>>| {
            let list = &*cookies.as_ptr();
            let converted: Vec<Value> = list.iter().map(|cookie| cdp_cookie(&cookie)).collect();
            let _ = events.send(MainEvent::Cookies {
                id,
                cookies: converted,
            });
        });
        store.getAllCookies(&handler);
        true
    });
    if fetched != Some(true) {
        let _ = failure_events.send(MainEvent::Failed {
            id,
            error: format!("no webview for {app:?}"),
        });
    }
}

fn set_cookies(app: App, params: Vec<Value>, events: mpsc::Sender<MainEvent>, id: u64) {
    let failure_events = events.clone();
    let cookies: Vec<Retained<NSHTTPCookie>> = params
        .iter()
        .filter_map(|cookie| wk_cookie(cookie))
        .collect();
    if cookies.is_empty() {
        // Reporting success here would let the MSAL key persistence loop believe
        // the key landed when nothing was stored at all.
        if params.is_empty() {
            let _ = events.send(MainEvent::Done { id });
        } else {
            let _ = events.send(MainEvent::Failed {
                id,
                error: "no cookie could be built from the parameters".to_owned(),
            });
        }
        return;
    }
    let stored = with_page(app, |page| unsafe {
        let store = page
            .webview
            .configuration()
            .websiteDataStore()
            .httpCookieStore();
        let remaining = std::rc::Rc::new(std::cell::Cell::new(cookies.len()));
        for cookie in &cookies {
            let remaining = remaining.clone();
            let events = events.clone();
            let handler = RcBlock::new(move || {
                let left = remaining.get() - 1;
                remaining.set(left);
                if left == 0 {
                    let _ = events.send(MainEvent::Done { id });
                }
            });
            store.setCookie_completionHandler(cookie, Some(&handler));
        }
        true
    });
    if stored != Some(true) {
        let _ = failure_events.send(MainEvent::Failed {
            id,
            error: format!("no webview for {app:?}"),
        });
    }
}

struct Pending {
    command: TabCommand,
    identifier: Option<String>,
    started: Instant,
}

struct Host {
    apps: Vec<App>,
    events: mpsc::Sender<MainEvent>,
    state: watch::Sender<HostState>,
    pending: HashMap<u64, Pending>,
    next_id: u64,
    subscribers: HashMap<App, Vec<UnboundedSender<TabEvent>>>,
    held: HashSet<App>,
    dialog_sinks: HashMap<u64, UnboundedSender<DialogEvent>>,
    last_activity: HashMap<App, Instant>,
    finished: HashSet<App>,
    created: bool,
    shown: HashSet<App>,
    last_login_prompt: Option<Instant>,
    log: fn(&str),
}

impl Host {
    fn next_call_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn track(&mut self, command: TabCommand, identifier: Option<String>) -> u64 {
        let id = self.next_call_id();
        self.pending.insert(
            id,
            Pending {
                command,
                identifier,
                started: Instant::now(),
            },
        );
        id
    }

    fn resolve(&mut self, id: u64, outcome: Result<Value, Error>) {
        if let Some(pending) = self.pending.remove(&id) {
            pending.command.respond(outcome);
        }
    }

    fn touch(&mut self, app: App) {
        self.last_activity.insert(app, Instant::now());
    }

    fn call(&mut self, app: App, command: TabCommand) {
        self.touch(app);
        let method = command.method.clone();
        let params = command.params.clone();
        let text = |key: &str| params[key].as_str().unwrap_or_default().to_owned();
        match method.as_str() {
            "Runtime.enable" | "Runtime.disable" | "Page.enable" | "Page.disable" => {
                command.respond(Ok(json!({})));
            }
            "Runtime.evaluate" => {
                let expression = text("expression");
                let id = self.track(command, None);
                let events = self.events.clone();
                on_main(move || evaluate_call(app, id, expression));
                let _ = events;
            }
            "Runtime.addBinding" => {
                let name = text("name");
                let id = self.track(command, None);
                let events = self.events.clone();
                on_main(move || add_binding(app, name, events, id));
            }
            "Page.addScriptToEvaluateOnNewDocument" => {
                let source = text("source");
                let identifier = format!("wk-{}", self.next_id + 1);
                let id = self.track(command, Some(identifier.clone()));
                let events = self.events.clone();
                on_main(move || add_script(app, identifier, source, events, id));
            }
            "Page.removeScriptToEvaluateOnNewDocument" => {
                let identifier = text("identifier");
                let id = self.track(command, None);
                let events = self.events.clone();
                on_main(move || remove_script(app, identifier, events, id));
            }
            "Page.navigate" => {
                let url = text("url");
                let id = self.track(command, None);
                let events = self.events.clone();
                on_main(move || navigate(app, url, events, id));
            }
            "Page.reload" => {
                let id = self.track(command, None);
                let events = self.events.clone();
                on_main(move || reload_page(app, events, id));
            }
            "Storage.getCookies" => {
                let id = self.track(command, None);
                let events = self.events.clone();
                on_main(move || get_cookies(app, events, id));
            }
            "Storage.setCookies" => {
                let cookies: Vec<Value> = params["cookies"].as_array().cloned().unwrap_or_default();
                let id = self.track(command, None);
                let events = self.events.clone();
                on_main(move || set_cookies(app, cookies, events, id));
            }
            other => {
                command.respond(Err(Error::Cdp(format!(
                    "{other} is not available in the WKWebView host"
                ))));
            }
        }
    }

    fn wake(&mut self, app: App) {
        let url = self
            .state
            .borrow()
            .urls
            .get(&app)
            .cloned()
            .unwrap_or_default();
        if is_login_url(&url) {
            self.prompt_login(app);
            return;
        }
        let target = if app.is_park_url(&url) {
            app.start_url_like(&url).to_owned()
        } else if app.is_app_url(&url) {
            String::new()
        } else {
            app.start_url(false).to_owned()
        };
        let events = self.events.clone();
        if target.is_empty() {
            on_main(move || reload_page(app, events, u64::MAX));
        } else {
            on_main(move || navigate(app, target, events, u64::MAX));
        }
    }

    fn prompt_login(&mut self, app: App) {
        let recently = self
            .last_login_prompt
            .is_some_and(|shown| shown.elapsed() < LOGIN_PROMPT_INTERVAL);
        if !recently && !self.shown.contains(&app) {
            self.last_login_prompt = Some(Instant::now());
            self.shown.insert(app);
            on_main(move || show_window(app));
        }
    }

    fn on_navigated(&mut self, app: App, url: String) {
        self.finished.insert(app);
        self.touch(app);
        self.state.send_modify(|state| {
            state.urls.insert(app, url.clone());
        });
        if self.created && self.apps.iter().all(|app| self.finished.contains(app)) {
            self.state.send_modify(|state| state.ready = true);
        }
        if is_login_url(&url) {
            self.prompt_login(app);
        } else if app.is_app_url(&url) && self.shown.remove(&app) {
            on_main(move || hide_window(app));
        }
    }

    fn on_event(&mut self, event: MainEvent) {
        match event {
            MainEvent::Created => self.created = true,
            MainEvent::Navigated { app, url } => self.on_navigated(app, url),
            MainEvent::EvalReply { id, outcome } => {
                let shaped = match outcome {
                    Ok(value) => json!({"result": {"value": value}}),
                    Err(text) => json!({"exceptionDetails": {"text": text}}),
                };
                self.resolve(id, Ok(shaped));
            }
            MainEvent::Binding { app, name, payload } => {
                let event = binding_event(&name, &payload);
                if let Some(sinks) = self.subscribers.get_mut(&app) {
                    sinks.retain(|sink| sink.send(event.clone()).is_ok());
                }
            }
            MainEvent::Done { id } => {
                let identifier = self
                    .pending
                    .get(&id)
                    .and_then(|pending| pending.identifier.clone());
                let reply = match identifier {
                    Some(identifier) => json!({"identifier": identifier}),
                    None => json!({}),
                };
                self.resolve(id, Ok(reply));
            }
            MainEvent::ScriptAdded { id, identifier } => {
                self.resolve(id, Ok(json!({"identifier": identifier})));
            }
            MainEvent::Cookies { id, cookies } => {
                self.resolve(id, Ok(json!({"cookies": cookies})));
            }
            MainEvent::Failed { id, error } => {
                self.resolve(id, Err(Error::Cdp(error)));
            }
            MainEvent::DialogMessage { id, payload } => {
                if let Some(sink) = self.dialog_sinks.get(&id)
                    && sink.send(DialogEvent::Message(payload)).is_err()
                {
                    self.dialog_sinks.remove(&id);
                }
            }
            MainEvent::DialogClosed { id } => {
                if let Some(sink) = self.dialog_sinks.remove(&id) {
                    let _ = sink.send(DialogEvent::Closed);
                }
            }
        }
    }

    fn request(&mut self, request: UiRequest) {
        match request {
            UiRequest::Call { app, command } => self.call(app, command),
            UiRequest::Subscribe { app, sink } => {
                self.subscribers.entry(app).or_default().push(sink);
            }
            UiRequest::Wake { app } => self.wake(app),
            UiRequest::Hold { app, held } => {
                if held {
                    self.held.insert(app);
                } else {
                    self.held.remove(&app);
                }
            }
            UiRequest::Retry => {
                if !self.state.borrow().ready {
                    for (_, pending) in self.pending.drain() {
                        pending
                            .command
                            .respond(Err(Error::Cdp("webview is restarting".into())));
                    }
                    self.finished.clear();
                    self.created = false;
                    let apps = self.apps.clone();
                    let title = String::new();
                    let events = self.events.clone();
                    on_main(move || create_pages(apps, title, events));
                }
            }
            UiRequest::OpenDialog { id, spec, events } => {
                self.dialog_sinks.insert(id, events);
                let sender = self.events.clone();
                on_main(move || open_dialog(id, spec, sender));
            }
            UiRequest::Dialog { id, command } => {
                let sender = self.events.clone();
                on_main(move || dialog_command(id, command, sender));
            }
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        let expired: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, pending)| now.duration_since(pending.started) > CALL_TIMEOUT)
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            self.resolve(id, Err(Error::Cdp("WKWebView call timed out".into())));
        }
        for app in self.apps.clone() {
            if self.held.contains(&app) {
                continue;
            }
            let idle = self
                .last_activity
                .get(&app)
                .is_some_and(|last| now.duration_since(*last) >= PARK_AFTER);
            if !idle {
                continue;
            }
            let url = self
                .state
                .borrow()
                .urls
                .get(&app)
                .cloned()
                .unwrap_or_default();
            if app.is_app_url(&url) && !is_login_url(&url) {
                self.touch(app);
                let park = app.park_url(false).to_owned();
                let events = self.events.clone();
                on_main(move || navigate(app, park, events, u64::MAX));
            }
        }
    }
}

/// Script message handler name the dialog page shim posts through.
const DIALOG_HANDLER: &str = "rustyDialog";
const CALL_SHADOW_SCRIPT: &str = include_str!("call_shadow.js");
const DIALOG_MEDIA_ORIGINS: [&str; 3] = [
    "https://teams.microsoft.com/",
    "https://teams.cloud.microsoft/",
    "https://teams.live.com/",
];
/// The chrome.webview bridge the hosted task page expects, forwarded to
/// the script message handler above (the WebView2 host provides it
/// natively). Host-to-page messages are dispatched back into the page by
/// evaluating `__rustyDialogDispatch` with the JSON directive.
const DIALOG_SHIM_SCRIPT: &str = "window.__rustyDialogListeners=window.__rustyDialogListeners||[];\
window.__rustyDialogDispatch=function(data){window.__rustyDialogListeners.slice().forEach(function(cb){try{cb({data:data});}catch(e){}});};\
if(!window.chrome)window.chrome={};\
if(!window.chrome.webview){window.chrome.webview={postMessage:function(m){window.webkit.messageHandlers.rustyDialog.postMessage(String(m));},addEventListener:function(t,cb){if(t==='message'&&cb)window.__rustyDialogListeners.push(cb);},removeEventListener:function(t,cb){var i=window.__rustyDialogListeners.indexOf(cb);if(i>=0)window.__rustyDialogListeners.splice(i,1);}};}\
";

struct DialogDelegateIvars {
    id: u64,
    mode: DialogMode,
    events: mpsc::Sender<MainEvent>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DialogDelegateIvars]
    struct DialogDelegate;

    unsafe impl NSObjectProtocol for DialogDelegate {}

    unsafe impl WKScriptMessageHandler for DialogDelegate {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn user_content_controller_did_receive_script_message(
            &self,
            _controller: &WKUserContentController,
            message: &WKScriptMessage,
        ) {
            let ivars = self.ivars();
            let frame = unsafe { message.frameInfo() };
            let accepted = match ivars.mode {
                // The hosted page relays its iframe's messages; only the
                // top frame may speak, like the WebView2 source filter.
                DialogMode::Hosted => unsafe { frame.isMainFrame() },
                DialogMode::Call => {
                    let request = unsafe { frame.request() };
                    let url = request
                        .URL()
                        .map(|url| {
                            url.absoluteString()
                                .map(|text| text.to_string())
                                .unwrap_or_default()
                        })
                        .unwrap_or_default();
                    DIALOG_MEDIA_ORIGINS
                        .iter()
                        .any(|origin| url.starts_with(origin))
                }
            };
            if !accepted {
                return;
            }
            let (body,) = unsafe { (message.body(),) };
            let text = body
                .downcast::<NSString>()
                .map(|text| text.to_string())
                .unwrap_or_default();
            let _ = ivars.events.send(MainEvent::DialogMessage {
                id: ivars.id,
                payload: text,
            });
        }
    }
);

impl DialogDelegate {
    fn new(
        mtm: MainThreadMarker,
        id: u64,
        mode: DialogMode,
        events: mpsc::Sender<MainEvent>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DialogDelegateIvars { id, mode, events });
        unsafe { msg_send![super(this), init] }
    }
}

/// One task dialog's main-thread objects. Only main-thread blocks touch
/// these, like the session pages.
struct DialogPage {
    window: Retained<NSWindow>,
    webview: Retained<WKWebView>,
    #[allow(dead_code)]
    delegate: Retained<DialogDelegate>,
    /// Keeps the will-close observation registered while the dialog lives.
    #[allow(dead_code)]
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

thread_local! {
    static DIALOGS: RefCell<HashMap<u64, DialogPage>> = RefCell::new(HashMap::new());
}

fn with_dialog<R>(id: u64, work: impl FnOnce(&mut DialogPage) -> R) -> Option<R> {
    DIALOGS.with(|dialogs| dialogs.borrow_mut().get_mut(&id).map(work))
}

fn centered_origin(anchor: NSRect, visible: NSRect, width: f64, height: f64) -> NSPoint {
    let center_x = anchor.origin.x + anchor.size.width / 2.0;
    let center_y = anchor.origin.y + anchor.size.height / 2.0;
    let max_x = (visible.origin.x + visible.size.width - width).max(visible.origin.x);
    let max_y = (visible.origin.y + visible.size.height - height).max(visible.origin.y);
    NSPoint::new(
        (center_x - width / 2.0).clamp(visible.origin.x, max_x),
        (center_y - height / 2.0).clamp(visible.origin.y, max_y),
    )
}

fn open_dialog(id: u64, spec: DialogSpec, events: mpsc::Sender<MainEvent>) {
    let mtm = MainThreadMarker::new().expect("open_dialog runs on the main thread");
    unsafe {
        let config = WKWebViewConfiguration::new(mtm);
        let delegate = DialogDelegate::new(mtm, id, spec.mode, events.clone());
        let content = config.userContentController();
        content.addScriptMessageHandler_name(
            ProtocolObject::from_ref(&*delegate),
            &NSString::from_str(DIALOG_HANDLER),
        );
        let shim = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
            mtm.alloc::<WKUserScript>(),
            &NSString::from_str(DIALOG_SHIM_SCRIPT),
            WKUserScriptInjectionTime::AtDocumentStart,
            false,
        );
        content.addUserScript(&shim);
        if spec.mode == DialogMode::Call {
            let shadow = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                mtm.alloc::<WKUserScript>(),
                &NSString::from_str(CALL_SHADOW_SCRIPT),
                WKUserScriptInjectionTime::AtDocumentStart,
                false,
            );
            content.addUserScript(&shadow);
        }
        let webview = WKWebView::initWithFrame_configuration(
            mtm.alloc::<WKWebView>(),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
            &config,
        );
        webview.setCustomUserAgent(Some(&NSString::from_str(SAFARI_UA)));
        webview.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        let background = background_color(spec.background);
        webview.setUnderPageBackgroundColor(Some(&background));

        let width = spec.width.max(200) as f64;
        let height = spec.height.max(120) as f64;
        let visible = NSScreen::mainScreen(mtm)
            .map(|screen| screen.visibleFrame())
            .unwrap_or_else(|| NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width, height)));
        let anchor = spec
            .owner
            .filter(|owner| *owner != 0)
            .and_then(|owner| {
                // SAFETY: the owner is the GPUI window's live native view
                // when set, and open_dialog runs on the main thread.
                let view = &*(owner as *const NSView);
                view.window().map(|window| window.frame())
            })
            .unwrap_or(visible);
        let style = match spec.mode {
            DialogMode::Hosted => NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
            DialogMode::Call => {
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Resizable
            }
        };
        let window = NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc::<NSWindow>(),
            NSRect::new(
                centered_origin(anchor, visible, width, height),
                NSSize::new(width, height),
            ),
            style,
            NSBackingStoreType::Buffered,
            false,
        );
        window.setTitle(&NSString::from_str(&spec.title));
        window.setReleasedWhenClosed(false);
        window.setBackgroundColor(Some(&background));
        if let Some(content_view) = window.contentView() {
            content_view.addSubview(&webview);
        }

        let center = NSNotificationCenter::defaultCenter();
        let close_events = events.clone();
        let handler = RcBlock::new(move |_notification: std::ptr::NonNull<NSNotification>| {
            DIALOGS.with(|dialogs| {
                dialogs.borrow_mut().remove(&id);
            });
            let _ = close_events.send(MainEvent::DialogClosed { id });
        });
        let observer = center.addObserverForName_object_queue_usingBlock(
            Some(NSWindowWillCloseNotification),
            Some(&*window),
            None,
            &handler,
        );

        match spec.mode {
            DialogMode::Hosted => {
                let base = NSURL::URLWithString(&NSString::from_str(&spec.page_url));
                webview
                    .loadHTMLString_baseURL(&NSString::from_str(&spec.page_html), base.as_deref());
            }
            DialogMode::Call => {
                if let Some(request) = url_request(&spec.page_url) {
                    webview.loadRequest(&request);
                }
            }
        }

        DIALOGS.with(|dialogs| {
            dialogs.borrow_mut().insert(
                id,
                DialogPage {
                    window,
                    webview,
                    delegate,
                    observer,
                },
            );
        });
        let _ = with_dialog(id, |page| page.window.makeKeyAndOrderFront(None));
    }
}

fn dialog_command(id: u64, command: DialogCommand, events: mpsc::Sender<MainEvent>) {
    match command {
        DialogCommand::Post(json) => {
            let script =
                format!("window.__rustyDialogDispatch&&window.__rustyDialogDispatch({json});");
            // Take the handle out first: AppKit calls must not run while
            // DIALOGS is borrowed (close fires the will-close observer,
            // which borrows it too).
            let webview = with_dialog(id, |page| page.webview.clone());
            if let Some(webview) = webview {
                let js = NSString::from_str(&script);
                unsafe {
                    webview.evaluateJavaScript_completionHandler(&js, None);
                }
            }
        }
        DialogCommand::Resize { width, height } => {
            let window = with_dialog(id, |page| page.window.clone());
            if let Some(window) = window {
                let current = window
                    .contentView()
                    .map(|view| view.bounds().size)
                    .unwrap_or(NSSize::new(0.0, 0.0));
                let size = NSSize::new(
                    width.map(f64::from).unwrap_or(current.width).max(1.0),
                    height.map(f64::from).unwrap_or(current.height).max(1.0),
                );
                window.setContentSize(size);
            }
        }
        DialogCommand::Close => {
            // Close outside the borrow: will-close fires synchronously
            // and its observer removes the page from DIALOGS.
            let window = with_dialog(id, |page| page.window.clone());
            match window {
                Some(window) => window.close(),
                None => {
                    let _ = events.send(MainEvent::DialogClosed { id });
                }
            }
        }
    }
}
/// Removes every kind of website data from the default data store and waits
/// for the removal to finish. Runs on the calling (main) thread and spins
/// the run loop until WebKit answers, so sign-out can call it before GPUI
/// starts (ADR 0029). Returns false on timeout.
pub fn clear_default_website_data() -> bool {
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handler = {
        let done = done.clone();
        RcBlock::new(move || done.store(true, Ordering::SeqCst))
    };
    let mtm = MainThreadMarker::new().expect("clear runs on the main thread");
    let store = unsafe { WKWebsiteDataStore::defaultDataStore(mtm) };
    let types = unsafe { WKWebsiteDataStore::allWebsiteDataTypes(mtm) };
    let epoch = NSDate::dateWithTimeIntervalSince1970(0.0);
    unsafe {
        store.removeDataOfTypes_modifiedSince_completionHandler(&types, &epoch, &handler);
    }
    let run_loop = NSRunLoop::mainRunLoop();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done.load(Ordering::SeqCst) && Instant::now() < deadline {
        run_loop.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.05));
    }
    done.load(Ordering::SeqCst)
}
/// Starts the WKWebView host thread; the transport answers once every
/// configured app finished its first navigation. The work itself runs on
/// the main queue, so the caller (GPUI) must pump its run loop.
pub fn start(config: HostConfig) -> Arc<WebViewTransport> {
    let (requests_sender, requests) = mpsc::channel();
    let (state_sender, state) = watch::channel(HostState::default());
    let (events_sender, events) = mpsc::channel::<MainEvent>();
    let failure_state = state_sender.clone();
    let spawned = std::thread::Builder::new()
        .name("wkwebview".into())
        .spawn(move || run(config, requests, state_sender, events_sender, events));
    if let Err(error) = spawned {
        failure_state.send_modify(|state| {
            state.failure = Some(format!("no wkwebview thread: {error}"));
        });
    }
    Arc::new(WebViewTransport::new(
        requests_sender,
        Arc::new(|| {}),
        state,
    ))
}

fn run(
    config: HostConfig,
    requests: mpsc::Receiver<UiRequest>,
    state: watch::Sender<HostState>,
    events_in: mpsc::Sender<MainEvent>,
    events: mpsc::Receiver<MainEvent>,
) {
    let mut host = Host {
        apps: config.apps.to_vec(),
        events: events_in.clone(),
        state,
        pending: HashMap::new(),
        next_id: 0,
        subscribers: HashMap::new(),
        held: HashSet::new(),
        dialog_sinks: HashMap::new(),
        last_activity: HashMap::new(),
        finished: HashSet::new(),
        created: false,
        shown: HashSet::new(),
        last_login_prompt: None,
        log: config.log,
    };
    let apps = config.apps.to_vec();
    let title = config.window_title.clone();
    on_main(move || create_pages(apps, title, events_in));
    loop {
        match events.recv_timeout(Duration::from_millis(10)) {
            Ok(event) => host.on_event(event),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        loop {
            match requests.try_recv() {
                Ok(request) => host.request(request),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        if requests.try_recv().is_err() && events.try_recv().is_err() {
            // Both ends quiet: keep looping while either side is alive;
            // recv_timeout above ends the thread when events disconnect.
        }
        host.tick();
    }
    (host.log)("WKWebView host stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluate_script_wraps_the_expression_with_its_id() {
        let script = evaluate_script("1 + 1", 7);
        assert!(script.contains("return (1 + 1)"), "{script}");
        assert!(script.contains("id=7"), "{script}");
        assert!(script.contains(EVAL_HANDLER), "{script}");
    }

    #[test]
    fn eval_reply_reads_values_and_errors() {
        let ok = eval_reply(r#"{"id":3,"value":"{\"a\":1}"}"#).unwrap();
        assert_eq!(ok, (3, Ok(json!({"a": 1}))));
        let err = eval_reply(r#"{"id":4,"error":"boom"}"#).unwrap();
        assert_eq!(err, (4, Err("boom".to_owned())));
        assert!(eval_reply("not json").is_none());
        assert!(eval_reply(r#"{"id":5}"#).is_none());
    }

    #[test]
    fn binding_script_quotes_the_name() {
        let script = binding_script("a\"b");
        assert!(script.contains(r#"window["a\"b"]"#), "{script}");
    }

    #[test]
    fn binding_events_match_the_session_shape() {
        let event = binding_event("sink", "{}");
        assert_eq!(event.binding_payload("sink"), Some("{}"));
        assert_eq!(event.binding_payload("other"), None);
    }

    #[test]
    fn cookies_round_trip_through_wk_cookie() {
        let params = json!({"name": "msal.cache", "value": "x", "domain": ".login.microsoftonline.com", "path": "/", "secure": true, "expires": 2000000000.0});
        let cookie = wk_cookie(&params).expect("cookie builds");
        let cdp = cdp_cookie(&cookie);
        assert_eq!(cdp["name"], "msal.cache");
        assert_eq!(cdp["value"], "x");
        assert_eq!(cdp["domain"], ".login.microsoftonline.com");
        assert_eq!(cdp["secure"], true);
        let expires = cdp["expires"].as_f64().unwrap();
        // WebKit caps cookie lifetime at about two years from now.
        assert!(
            expires > 1_800_000_000.0 && expires <= 2_000_000_000.0,
            "{expires}"
        );
    }

    #[test]
    fn cookieless_params_do_not_build() {
        assert!(wk_cookie(&json!({"value": "x"})).is_none());
        assert!(wk_cookie(&json!({"name": "", "domain": "a.b"})).is_none());
    }

    #[test]
    fn dialogs_center_on_the_anchor_clamped_to_the_screen() {
        let visible = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1000.0, 800.0));
        let owner = NSRect::new(NSPoint::new(200.0, 100.0), NSSize::new(600.0, 400.0));
        assert_eq!(
            centered_origin(owner, visible, 200.0, 100.0),
            NSPoint::new(400.0, 250.0)
        );
        // An anchor in the corner clamps the dialog on screen.
        let corner = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(40.0, 40.0));
        assert_eq!(
            centered_origin(corner, visible, 200.0, 100.0),
            NSPoint::new(0.0, 0.0)
        );
        // A dialog larger than the screen pins to its top-left.
        assert_eq!(
            centered_origin(owner, visible, 1200.0, 900.0),
            NSPoint::new(0.0, 0.0)
        );
    }

    #[test]
    fn url_form_cookies_build_as_host_only() {
        // The shape session::msal_key emits for the MSAL cache key cookie.
        let params = json!({"name": "msal.cache.encryption", "value": "k", "url": "https://teams.cloud.microsoft/", "path": "/", "secure": true, "expires": 2000000000.0});
        let cookie = wk_cookie(&params).expect("url cookie builds");
        let cdp = cdp_cookie(&cookie);
        assert_eq!(cdp["name"], "msal.cache.encryption");
        assert_eq!(cdp["domain"], "teams.cloud.microsoft");
        assert_eq!(cdp["path"], "/");
        assert!(wk_cookie(&json!({"name": "x", "url": "https://"})).is_none());
    }
}
