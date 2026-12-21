//! A [`session::Transport`] for Firefox. It answers the small CDP subset the session layer and the
//! realtime worker send (evaluate, bindings, injected scripts, navigate, reload) over WebDriver BiDi,
//! so everything above the transport stays protocol-agnostic.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};
use session::{
    App, BoxFuture, Diagnosis, Error, OpenedTab, Result, TabChannel, TabCommand, TabEvent,
    Transport, is_login_url,
};
use tokio::sync::{broadcast, mpsc};

use crate::bidi::{Bidi, Context, Event, evaluation_value};
use crate::browser::Browser;
use crate::error::BrowserError;

const ENDPOINT_NAME: &str = "WebDriver BiDi";

static NEXT_CHANNEL: AtomicU64 = AtomicU64::new(1);

/// The transport that fits the browser: BiDi for Firefox, the debugging pipe for a Chromium
/// started on one, the CDP endpoint on its port otherwise.
pub fn session_transport(browser: &Browser, endpoint: &str) -> Arc<dyn Transport> {
    if let Some(bidi) = browser.bidi() {
        return Arc::new(BidiTransport::new(bidi.clone()));
    }
    if browser.config().uses_pipe() {
        return Arc::new(crate::pipe_transport::PipeTransport::new(browser.clone()));
    }
    Arc::new(session::CdpTransport::new(endpoint))
}

pub struct BidiTransport {
    bidi: Bidi,
}

impl BidiTransport {
    pub fn new(bidi: Bidi) -> Self {
        BidiTransport { bidi }
    }

    async fn contexts(&self) -> Result<Vec<Context>> {
        self.bidi.contexts().await.map_err(no_browser)
    }

    async fn app_context(&self, app: App) -> Result<Option<Context>> {
        Ok(self
            .contexts()
            .await?
            .into_iter()
            .find(|context| is_app_url(app, &context.url)))
    }
}

fn is_app_url(app: App, url: &str) -> bool {
    app.is_app_url(url)
}

fn no_browser(error: BrowserError) -> Error {
    Error::NoBrowser {
        endpoint: ENDPOINT_NAME.into(),
        reason: error.to_string(),
    }
}

fn protocol(error: BrowserError) -> Error {
    Error::Cdp(error.to_string())
}

impl Transport for BidiTransport {
    fn supports_cdp(&self) -> bool {
        false
    }

    fn supports_cookie_storage(&self) -> bool {
        true
    }

    fn check(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move { self.contexts().await.map(drop) })
    }

    fn open(&self, app: App, with_events: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
        Box::pin(async move {
            let Some(context) = self.app_context(app).await? else {
                return Ok(None);
            };
            let events = match with_events {
                true => Some(self.bidi.events().await.map_err(no_browser)?),
                false => None,
            };
            let channel = TabChannel::new(with_events);
            tokio::spawn(serve(
                self.bidi.clone(),
                context.id,
                channel.commands,
                events,
                channel.event_sink,
            ));
            Ok(Some((channel.control, channel.events)))
        })
    }

    fn wake(&self, app: App) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let Some(context) = self.app_context(app).await? else {
                return Ok(());
            };
            if app.is_park_url(&context.url) {
                self.bidi
                    .navigate(&context.id, app.start_url_like(&context.url))
                    .await
            } else {
                let params = json!({"context": context.id, "wait": "none"});
                self.bidi
                    .call("browsingContext.reload", params)
                    .await
                    .map(drop)
            }
            .map_err(protocol)
        })
    }

    fn diagnose(&self, apps: &'static [App]) -> BoxFuture<'_, Result<Diagnosis>> {
        Box::pin(async move {
            let contexts = self.contexts().await?;
            Ok(Diagnosis {
                login_pending: contexts.iter().any(|context| is_login_url(&context.url)),
                app_tab_open: apps
                    .iter()
                    .any(|&app| contexts.iter().any(|context| is_app_url(app, &context.url))),
            })
        })
    }
}

/// What one tab channel registered, so it can map messages back and clean up after itself:
/// unlike CDP, BiDi keeps preload scripts after the channel is gone.
#[derive(Default)]
struct ChannelState {
    /// BiDi channel id to the CDP binding name.
    bindings: HashMap<String, String>,
    scripts: HashSet<String>,
    /// The channel cleaned up; a script that registers later is removed at once.
    closed: bool,
}

type Shared = Arc<Mutex<ChannelState>>;

async fn serve(
    bidi: Bidi,
    context: String,
    mut commands: mpsc::UnboundedReceiver<TabCommand>,
    mut events: Option<broadcast::Receiver<Event>>,
    sink: Option<mpsc::UnboundedSender<TabEvent>>,
) {
    let state = Shared::default();
    let mut commands_open = true;
    loop {
        tokio::select! {
            command = commands.recv(), if commands_open => match command {
                Some(mut command) => {
                    let (bidi, context, state) = (bidi.clone(), context.clone(), state.clone());
                    tokio::spawn(async move {
                        if !command.begin_dispatch() {
                            return;
                        }
                        let outcome =
                            translate(&bidi, &context, &state, &command.method, &command.params).await;
                        command.respond(outcome);
                    });
                }
                None if sink.is_none() => break,
                None => commands_open = false,
            },
            event = next_event(&mut events) => match event {
                Ok(event) => {
                    let Some(sink) = &sink else { break };
                    let mapped = tab_event(&context, &state.lock().expect("channel state").bindings, &event);
                    if let Some(mapped) = mapped
                        && sink.send(mapped).is_err()
                    {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break,
            },
            _ = sink_closed(&sink) => break,
        }
    }
    let scripts = {
        let mut state = state.lock().expect("channel state");
        state.closed = true;
        std::mem::take(&mut state.scripts)
    };
    for script in scripts {
        let _ = bidi
            .call("script.removePreloadScript", json!({"script": script}))
            .await;
    }
}

async fn next_event(
    events: &mut Option<broadcast::Receiver<Event>>,
) -> std::result::Result<Event, broadcast::error::RecvError> {
    match events {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

async fn sink_closed(sink: &Option<mpsc::UnboundedSender<TabEvent>>) {
    match sink {
        Some(sink) => sink.closed().await,
        None => std::future::pending().await,
    }
}

/// A function that installs `name` on the page as a binding that posts to its channel argument.
fn binding_declaration(name: &str) -> String {
    let name = Value::from(name);
    format!("(send) => {{ globalThis[{name}] = (payload) => send(String(payload)); }}")
}

async fn translate(
    bidi: &Bidi,
    context: &str,
    state: &Shared,
    method: &str,
    params: &Value,
) -> Result<Value> {
    let text = |key: &str| params[key].as_str().unwrap_or_default();
    match method {
        "Runtime.enable" | "Runtime.disable" | "Page.enable" | "Page.disable" => Ok(json!({})),
        "Runtime.evaluate" => {
            let request = json!({
                "expression": text("expression"),
                "target": {"context": context},
                "awaitPromise": params["awaitPromise"].as_bool().unwrap_or(false),
                "resultOwnership": "none",
            });
            let result = bidi
                .call("script.evaluate", request)
                .await
                .map_err(protocol)?;
            Ok(match evaluation_value(&result) {
                Ok(value) => json!({"result": {"value": value}}),
                Err(text) => json!({"exceptionDetails": {"text": text}}),
            })
        }
        "Runtime.addBinding" => {
            let name = text("name");
            let channel = format!("{name}#{}", NEXT_CHANNEL.fetch_add(1, Ordering::Relaxed));
            let declaration = binding_declaration(name);
            let arguments = json!([{"type": "channel", "value": {"channel": channel}}]);
            state
                .lock()
                .expect("channel state")
                .bindings
                .insert(channel, name.to_owned());
            let preload = json!({
                "functionDeclaration": declaration,
                "arguments": arguments,
                "contexts": [context],
            });
            add_preload(bidi, state, preload).await?;
            let now = json!({
                "functionDeclaration": declaration,
                "arguments": arguments,
                "target": {"context": context},
                "awaitPromise": false,
            });
            bidi.call("script.callFunction", now)
                .await
                .map_err(protocol)?;
            Ok(json!({}))
        }
        "Page.addScriptToEvaluateOnNewDocument" => {
            let preload = json!({
                "functionDeclaration": format!("() => {{\n{}\n}}", text("source")),
                "contexts": [context],
            });
            let identifier = add_preload(bidi, state, preload).await?;
            Ok(json!({"identifier": identifier}))
        }
        "Page.removeScriptToEvaluateOnNewDocument" => {
            let script = text("identifier");
            state.lock().expect("channel state").scripts.remove(script);
            bidi.call("script.removePreloadScript", json!({"script": script}))
                .await
                .map(|_| json!({}))
                .map_err(protocol)
        }
        "Page.navigate" => bidi
            .navigate(context, text("url"))
            .await
            .map(|_| json!({}))
            .map_err(protocol),
        "Page.reload" => bidi
            .call(
                "browsingContext.reload",
                json!({"context": context, "wait": "none"}),
            )
            .await
            .map(|_| json!({}))
            .map_err(protocol),
        "Storage.getCookies" => cookies(bidi, context).await.map_err(protocol),
        "Storage.setCookies" => {
            for cookie in params["cookies"].as_array().into_iter().flatten() {
                set_cookie(bidi, cookie).await.map_err(protocol)?;
            }
            Ok(json!({}))
        }
        other => Err(Error::Cdp(format!(
            "{other} is not available over WebDriver BiDi"
        ))),
    }
}

/// Cookies from every open Firefox tab, in the CDP shape `Storage.getCookies` answers.
pub(crate) async fn all_cookies(bidi: &Bidi) -> std::result::Result<Value, BrowserError> {
    let mut collected = Vec::new();
    for context in bidi.contexts().await? {
        let page = cookies(bidi, &context.id).await?;
        if let Some(page) = page["cookies"].as_array() {
            collected.extend(page.iter().cloned());
        }
    }
    Ok(json!({"cookies": collected}))
}

/// Writes `Storage.setCookies` parameters through BiDi.
pub(crate) async fn set_cookies(
    bidi: &Bidi,
    params: &Value,
) -> std::result::Result<(), BrowserError> {
    for cookie in params["cookies"].as_array().into_iter().flatten() {
        set_cookie(bidi, cookie).await?;
    }
    Ok(())
}

/// `Storage.getCookies` for one tab, answered in the CDP shape `session::msal_key` reads.
async fn cookies(bidi: &Bidi, context: &str) -> std::result::Result<Value, BrowserError> {
    let result = bidi
        .call(
            "storage.getCookies",
            json!({"filter": {"context": context}}),
        )
        .await?;
    let cookies: Vec<Value> = result["cookies"]
        .as_array()
        .map(|cookies| cookies.iter().filter_map(cdp_cookie).collect())
        .unwrap_or_default();
    Ok(json!({"cookies": cookies}))
}

/// One `Storage.setCookies` entry through `storage.setCookie`.
async fn set_cookie(bidi: &Bidi, cookie: &Value) -> std::result::Result<(), BrowserError> {
    let cookie = bidi_cookie(cookie)?;
    bidi.call("storage.setCookie", json!({"cookie": cookie}))
        .await
        .map(drop)
}

/// Gives the MSAL key cookie an expiry before the browser stops, the BiDi counterpart of the CDP
/// call in `browser`. The visible sign-in window is killed to go headless, and without the expiry
/// its session cookie dies with it, so MSAL creates a new key and drops the token cache.
pub(crate) async fn keep_msal_cache_key(bidi: &Bidi) -> std::result::Result<(), BrowserError> {
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let Some(context) = bidi.contexts().await?.into_iter().next() else {
        return Ok(());
    };
    let cookies = cookies(bidi, &context.id).await?;
    let Some(params) = session::msal_key::persisted_key_cookies(&cookies, now_secs) else {
        return Ok(());
    };
    for cookie in params["cookies"].as_array().into_iter().flatten() {
        set_cookie(bidi, cookie).await?;
    }
    Ok(())
}

/// Asks Firefox to quit through the session. Firefox writes cookie changes to disk a moment
/// later, so SIGTERM right after [`keep_msal_cache_key`] loses the new expiry; a clean quit
/// writes it first.
pub(crate) async fn quit(bidi: &Bidi) -> std::result::Result<(), BrowserError> {
    bidi.call("browser.close", json!({})).await.map(drop)
}

/// The string inside a BiDi cookie value: Firefox sends `{"type":"string","value":...}`, and a
/// plain string is accepted too.
fn cookie_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        value => value["value"].as_str().map(str::to_owned),
    }
}

/// A BiDi cookie in the shape CDP's `Storage.getCookies` answers, which [`session::msal_key`] reads.
fn cdp_cookie(cookie: &Value) -> Option<Value> {
    let mut cdp = Map::new();
    cdp.insert("name".into(), cookie["name"].clone());
    cdp.insert(
        "value".into(),
        Value::String(cookie_value(&cookie["value"])?),
    );
    for field in ["domain", "path", "secure", "httpOnly"] {
        if let Some(value) = cookie.get(field) {
            cdp.insert(field.into(), value.clone());
        }
    }
    if let Some(expiry) = cookie.get("expiry") {
        cdp.insert("expires".into(), expiry.clone());
    }
    if let Some(same_site) = cookie["sameSite"].as_str() {
        cdp.insert(
            "sameSite".into(),
            Value::String(cdp_same_site(same_site).into()),
        );
    }
    Some(Value::Object(cdp))
}

/// CDP spells the same-site values with a capital letter, BiDi with a small one.
fn cdp_same_site(same_site: &str) -> &str {
    match same_site {
        "none" => "None",
        "lax" => "Lax",
        "strict" => "Strict",
        other => other,
    }
}

fn bidi_same_site(same_site: &str) -> &str {
    match same_site {
        "None" => "none",
        "Lax" => "lax",
        "Strict" => "strict",
        other => other,
    }
}

/// A CDP `Storage.setCookies` entry as `storage.setCookie` takes it: the value is a remote value
/// and the expiry is called `expiry`.
fn bidi_cookie(cookie: &Value) -> std::result::Result<Value, BrowserError> {
    let name = cookie["name"].as_str().unwrap_or_default();
    let domain = cookie["domain"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| url_host(cookie["url"].as_str().unwrap_or_default()))
        .ok_or_else(|| BrowserError::Cdp(format!("cookie {name} has no domain")))?;
    let mut bidi = json!({
        "name": name,
        "value": {"type": "string", "value": cookie["value"].as_str().unwrap_or_default()},
        "domain": domain,
    });
    for field in ["path", "secure", "httpOnly"] {
        if let Some(value) = cookie.get(field) {
            bidi[field] = value.clone();
        }
    }
    if let Some(same_site) = cookie["sameSite"].as_str() {
        bidi["sameSite"] = json!(bidi_same_site(same_site));
    }
    if let Some(expires) = cookie["expires"].as_u64() {
        bidi["expiry"] = json!(expires);
    }
    Ok(bidi)
}

fn url_host(url: &str) -> Option<String> {
    let host = url
        .split("://")
        .nth(1)?
        .split('/')
        .next()?
        .split(':')
        .next()?;
    (!host.is_empty()).then(|| host.to_owned())
}

async fn add_preload(bidi: &Bidi, state: &Shared, params: Value) -> Result<String> {
    let added = bidi
        .call("script.addPreloadScript", params)
        .await
        .map_err(protocol)?;
    let script = added["script"].as_str().unwrap_or_default().to_owned();
    let closed = {
        let mut state = state.lock().expect("channel state");
        if !state.closed {
            state.scripts.insert(script.clone());
        }
        state.closed
    };
    if closed {
        let _ = bidi
            .call("script.removePreloadScript", json!({"script": script}))
            .await;
        return Err(Error::Cdp("the tab channel closed".into()));
    }
    Ok(script)
}

/// The CDP event a BiDi event stands for in this tab. Binding calls match by channel, so they also
/// arrive from the tab's frames, as CDP bindings do.
fn tab_event(context: &str, bindings: &HashMap<String, String>, event: &Event) -> Option<TabEvent> {
    let params = &event["params"];
    match event["method"].as_str()? {
        "script.message" => {
            let name = bindings.get(params["channel"].as_str()?)?;
            let payload = params.pointer("/data/value")?.as_str()?;
            Some(TabEvent {
                method: "Runtime.bindingCalled".into(),
                params: json!({"name": name, "payload": payload}),
            })
        }
        "browsingContext.load" if params["context"] == context => Some(TabEvent {
            method: "Page.frameNavigated".into(),
            params: json!({"frame": {"id": context, "url": params["url"]}}),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    /// A BiDi endpoint that records every method and answers `browser.close` as `close_answers`.
    async fn fake_firefox(close_answers: bool) -> (u16, Arc<Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let methods = Arc::new(Mutex::new(Vec::new()));
        let seen = methods.clone();
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut stream = tokio_tungstenite::accept_async(socket).await.unwrap();
            while let Some(Ok(Message::Text(text))) = stream.next().await {
                let call = serde_json::from_str::<Value>(&text).unwrap();
                let method = call["method"].as_str().unwrap_or_default().to_owned();
                seen.lock().unwrap().push(method.clone());
                let result = match method.as_str() {
                    "browsingContext.getTree" => {
                        json!({"contexts": [{"context": "tab-1", "url": "https://teams.cloud.microsoft/"}]})
                    }
                    "storage.getCookies" => json!({"cookies": [{
                        "name": "msal.cache.encryption",
                        "value": {"type": "string", "value": "test-key"},
                        "domain": "teams.cloud.microsoft", "path": "/",
                        "secure": true, "httpOnly": false, "sameSite": "none",
                    }], "partitionKey": {}}),
                    _ => json!({}),
                };
                let answer = if method == "browser.close" && !close_answers {
                    json!({"id": call["id"], "type": "error", "error": "unknown error", "message": "test refusal"})
                } else {
                    json!({"id": call["id"], "type": "success", "result": result})
                };
                stream
                    .send(Message::text(answer.to_string()))
                    .await
                    .unwrap();
            }
        });
        (port, methods)
    }

    #[tokio::test]
    async fn the_key_gets_its_expiry_before_firefox_is_asked_to_quit() {
        let (port, methods) = fake_firefox(true).await;
        let bidi = Bidi::new(port);
        keep_msal_cache_key(&bidi).await.unwrap();
        quit(&bidi).await.unwrap();
        let methods = methods.lock().unwrap().clone();
        let position = |name: &str| methods.iter().position(|method| method == name);
        assert!(position("storage.setCookie").unwrap() < position("browser.close").unwrap());
    }

    #[tokio::test]
    async fn a_refused_quit_is_an_error() {
        let (port, _) = fake_firefox(false).await;
        let bidi = Bidi::new(port);
        assert!(quit(&bidi).await.is_err());
    }

    fn bindings() -> HashMap<String, String> {
        HashMap::from([("sink#1".to_owned(), "sink".to_owned())])
    }

    #[test]
    fn channel_messages_become_binding_calls() {
        let message = json!({"method": "script.message", "params": {
            "channel": "sink#1",
            "data": {"type": "string", "value": "{\"a\":1}"},
            "source": {"context": "frame"},
        }});
        let event = tab_event("tab", &bindings(), &message).unwrap();
        assert_eq!(event.binding_payload("sink"), Some("{\"a\":1}"));
        let foreign = json!({"method": "script.message", "params": {
            "channel": "other#2", "data": {"type": "string", "value": "x"},
        }});
        assert!(tab_event("tab", &bindings(), &foreign).is_none());
    }

    #[test]
    fn only_this_tabs_load_is_a_main_frame_navigation() {
        let load = |context: &str| json!({"method": "browsingContext.load", "params": {"context": context, "url": "https://teams.cloud.microsoft/"}});
        let event = tab_event("tab", &bindings(), &load("tab")).unwrap();
        assert_eq!(event.method, "Page.frameNavigated");
        assert!(event.params.pointer("/frame/parentId").is_none());
        assert!(tab_event("tab", &bindings(), &load("other")).is_none());
    }

    #[test]
    fn binding_declaration_quotes_the_name() {
        assert_eq!(
            binding_declaration("a'b"),
            r#"(send) => { globalThis["a'b"] = (payload) => send(String(payload)); }"#
        );
    }

    #[test]
    fn a_bidi_cookie_takes_the_cdp_shape_with_a_plain_value() {
        // Firefox (LibreWolf 161) sends the value as a remote value object.
        let bidi = json!({
            "domain": "teams.cloud.microsoft", "expiry": 1796824668, "httpOnly": false,
            "name": "msal.cache.encryption", "path": "/", "sameSite": "none", "secure": true,
            "size": 29, "value": {"type": "string", "value": "test-key"},
        });
        let cdp = cdp_cookie(&bidi).unwrap();
        assert_eq!(cdp["name"], "msal.cache.encryption");
        assert_eq!(cdp["value"], "test-key");
        assert_eq!(cdp["domain"], "teams.cloud.microsoft");
        assert_eq!(cdp["expires"], 1796824668);
        assert_eq!(cdp["sameSite"], "None");
        assert_eq!(cdp["secure"], true);
        assert_eq!(cdp["httpOnly"], false);
    }

    #[test]
    fn a_cdp_cookie_takes_the_bidi_shape_with_a_remote_value() {
        let cdp = json!({
            "name": "msal.cache.encryption", "value": "test-key",
            "domain": "teams.cloud.microsoft", "path": "/", "secure": true, "httpOnly": false,
            "sameSite": "None", "expires": 1796824668,
            "partitionKey": {}, "sourceScheme": "Secure", "sourcePort": 443,
        });
        let bidi = bidi_cookie(&cdp).unwrap();
        assert_eq!(
            bidi["value"],
            json!({"type": "string", "value": "test-key"})
        );
        assert_eq!(bidi["sameSite"], "none");
        assert_eq!(bidi["expiry"], 1796824668);
        assert!(bidi.get("expires").is_none());
        assert!(bidi.get("partitionKey").is_none());
    }

    #[test]
    fn a_host_only_cdp_cookie_gets_its_domain_from_the_url() {
        let cdp = json!({"name": "k", "value": "v", "url": "https://teams.cloud.microsoft/"});
        assert_eq!(
            bidi_cookie(&cdp).unwrap()["domain"],
            "teams.cloud.microsoft"
        );
        assert!(bidi_cookie(&json!({"name": "k", "value": "v"})).is_err());
    }
}
