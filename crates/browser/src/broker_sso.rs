//! Single sign-on through the identity broker for a Chromium sign-in browser. Requests for Entra
//! sign-in documents are paused over CDP; when the request names the account signing in and the
//! broker holds that account, its PRT SSO cookie rides along as a header, so conditional access
//! sees the registered device. Any other request continues untouched, and nothing is paused while
//! no broker answers on the bus.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use session::trusted_url::{HostRule, trusted_https_url};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use url::Url;

use crate::broker::{self, Broker, SsoCookie};
use crate::browser::Browser;
use crate::pipe::PipeConnection;

const LOGIN_HOST: HostRule = HostRule::Exact("login.microsoftonline.com");
const LOGIN_DOCUMENTS: &str = "https://login.microsoftonline.com/*";
/// The URL a cookie is asked for when Entra did not ask for one bound to an `sso_nonce`, as
/// linux-entra-sso does.
const SSO_URL: &str = "https://login.microsoftonline.com/";
const BROWSER_RETRY: Backoff = Backoff::new(Duration::from_millis(250), Duration::from_secs(5));
/// A browser that keeps refusing the interception is not asked again every few seconds.
const REFUSED_RETRY: Backoff = Backoff::new(Duration::from_secs(5), Duration::from_secs(5 * 60));
/// A broker the bus starts on demand may need a few tries before it answers.
const BROKER_RETRY: Backoff = Backoff::new(Duration::from_secs(2), Duration::from_secs(60));
/// linux-entra-sso renews its cookie every 30 minutes; a sign-in needs one only for its hops.
const COOKIE_REUSE: Duration = Duration::from_secs(5 * 60);
/// A declined or failed prompt at the broker is not asked again on every hop of that sign-in.
const FAILURE_REUSE: Duration = Duration::from_secs(30);
const DECISION_SLACK: Duration = Duration::from_secs(1);
/// MSAL gives up on a hidden-frame renewal (`prompt=none`) after about ten seconds, so holding
/// it longer for a broker that waits on its PIN dialog only delays its fallback.
const SILENT_BUDGET: Duration = Duration::from_secs(10);
const REMEMBERED_REDIRECTS: usize = 64;
/// Request headers the network stack sets itself. `Fetch.continueRequest` refuses most of them,
/// and leaving them out lets the stack add its own.
const NETWORK_HEADERS: [&str; 12] = [
    "accept-encoding",
    "available-dictionary",
    "connection",
    "content-length",
    "cookie2",
    "host",
    "keep-alive",
    "set-cookie",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// The object id of the account the app is signed in as, once it knows it.
type SignedInAccount = Box<dyn Fn() -> Option<String> + Send + Sync>;

/// Runs for the app's lifetime. Returns at once for a Firefox browser or without a session bus.
/// `signed_in` gives the object id of the app's account: a sign-in that names its account only
/// by MSAL's opaque `login_hint` is taken as that account's.
pub async fn broker_sso(
    browser: Browser,
    signed_in: impl Fn() -> Option<String> + Send + Sync + 'static,
) {
    if browser.bidi().is_some() {
        return;
    }
    let broker = match Broker::on_session_bus().await {
        Ok(broker) => broker,
        Err(error) => {
            log::debug!("no session bus for the identity broker: {error}");
            return;
        }
    };
    let launches = browser.launches();
    let channel = move || {
        let browser = browser.clone();
        async move { browser.sso_channel().await }
    };
    let sso = SingleSignOn::new(broker, Box::new(signed_in));
    supervise(channel, launches, Arc::new(sso)).await;
}

/// Where the paused sign-in requests come from: the browser-level DevTools socket of a browser
/// on a debugging port, or the debugging pipe itself.
pub(crate) enum SsoChannel {
    Socket(String),
    Pipe(PipeConnection),
}

/// `launches` wakes the supervisor when the app starts its browser, so the new browser's first
/// sign-in requests are paused too.
async fn supervise<F, Fut>(channel: F, mut launches: watch::Receiver<u64>, sso: Arc<SingleSignOn>)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Option<SsoChannel>>,
{
    let mut browser_retry = BROWSER_RETRY;
    let mut broker_retry = BROKER_RETRY;
    let mut refused_retry = REFUSED_RETRY;
    let mut announced = false;
    let mut failing = false;
    loop {
        let Some(channel) = channel().await else {
            if wait_or_launch(browser_retry.next(), &mut launches).await {
                browser_retry.reset();
            }
            continue;
        };
        if let Err(error) = sso.broker.accounts().await {
            log::debug!("{error}");
            tokio::time::sleep(broker_retry.next()).await;
            continue;
        }
        broker_retry.reset();
        if !std::mem::replace(&mut announced, true) {
            log::info!("identity broker found: sign-ins of an account it holds get its SSO cookie");
        }
        let intercepted = match &channel {
            SsoChannel::Socket(websocket_url) => intercept(websocket_url, &sso).await,
            SsoChannel::Pipe(pipe) => intercept_pipe(pipe, &sso).await,
        };
        let delay = match intercepted {
            Ok(()) => {
                failing = false;
                refused_retry.reset();
                browser_retry.reset();
                browser_retry.next()
            }
            Err(error) => {
                if std::mem::replace(&mut failing, true) {
                    log::debug!("broker single sign-on stopped: {error}");
                } else {
                    log::warn!("broker single sign-on stopped: {error}");
                }
                refused_retry.next()
            }
        };
        if wait_or_launch(delay, &mut launches).await {
            browser_retry.reset();
        }
    }
}

/// True when the app started its browser before `delay` passed.
async fn wait_or_launch(delay: Duration, launches: &mut watch::Receiver<u64>) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(delay) => false,
        Ok(()) = launches.changed() => true,
    }
}

#[derive(Clone, Copy)]
struct Backoff {
    first: Duration,
    max: Duration,
    next: Duration,
}

impl Backoff {
    const fn new(first: Duration, max: Duration) -> Backoff {
        Backoff {
            first,
            max,
            next: first,
        }
    }

    fn next(&mut self) -> Duration {
        let delay = self.next;
        self.next = (delay * 2).min(self.max);
        delay
    }

    fn reset(&mut self) {
        self.next = self.first;
    }
}

/// Pauses sign-in documents of every tab until the socket closes. A closed socket releases any
/// request still paused, so the sign-in never hangs on this connection.
async fn intercept(websocket_url: &str, sso: &Arc<SingleSignOn>) -> Result<(), String> {
    let (socket, _) = tokio_tungstenite::connect_async(websocket_url)
        .await
        .map_err(|error| error.to_string())?;
    let (mut sink, mut stream) = socket.split();
    let enable = json!({ "id": 1, "method": "Fetch.enable", "params": fetch_enable_params() });
    sink.send(Message::text(enable.to_string()))
        .await
        .map_err(|error| error.to_string())?;
    let (decisions, mut decided) = mpsc::unbounded_channel::<Value>();
    let mut redirects = RedirectMemory::default();
    let mut with_cookie: HashMap<u64, String> = HashMap::new();
    let mut next_id: u64 = 2;
    loop {
        let params = tokio::select! {
            Some(params) = decided.recv() => params,
            message = stream.next() => {
                let Some(Ok(message)) = message else { return Ok(()) };
                let Message::Text(text) = message else { continue };
                let Ok(frame) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                if frame["id"] == 1
                    && let Some(error) = frame.get("error")
                {
                    return Err(format!("Fetch.enable: {}", error["message"]));
                }
                if let Some(request_id) = frame["id"].as_u64().and_then(|id| with_cookie.remove(&id)) {
                    if frame.get("error").is_none() {
                        continue;
                    }
                    log::warn!("the browser refused the SSO cookie header: sign-in continues without it");
                    json!({ "requestId": request_id })
                } else if frame["method"] == "Fetch.requestPaused" {
                    let paused = frame["params"].clone();
                    let who = redirects.who_for(&paused);
                    tokio::spawn(decide(sso.clone(), paused, who, decisions.clone()));
                    continue;
                } else {
                    continue;
                }
            }
        };
        let id = next_id;
        next_id += 1;
        if params.get("headers").is_some()
            && let Some(request_id) = params["requestId"].as_str()
        {
            with_cookie.insert(id, request_id.to_owned());
        }
        let frame = json!({ "id": id, "method": "Fetch.continueRequest", "params": params });
        sink.send(Message::text(frame.to_string()))
            .await
            .map_err(|error| error.to_string())?;
    }
}

/// Pauses the sign-in documents of every tab: only Entra's, only the page load itself.
fn fetch_enable_params() -> Value {
    json!({ "patterns": [
        { "urlPattern": LOGIN_DOCUMENTS, "resourceType": "Document", "requestStage": "Request" }
    ]})
}

/// [`intercept`] over the debugging pipe, until it closes. Paused requests arrive on the
/// pipe's browser-level subscription, which drops none, so no sign-in waits for an answer that
/// never comes; and a closed pipe ends the browser, which ends its pauses with it.
async fn intercept_pipe(pipe: &PipeConnection, sso: &Arc<SingleSignOn>) -> Result<(), String> {
    let mut paused = pipe.subscribe_browser();
    if let Err(error) = pipe.call("Fetch.enable", fetch_enable_params(), None).await {
        pipe.forget_browser();
        return Err(format!("Fetch.enable: {error}"));
    }
    let (decisions, mut decided) = mpsc::unbounded_channel::<Value>();
    let mut redirects = RedirectMemory::default();
    loop {
        tokio::select! {
            Some(params) = decided.recv() => {
                tokio::spawn(continue_on_pipe(pipe.clone(), params));
            }
            frame = paused.recv() => {
                let Some(frame) = frame else { return Ok(()) };
                if frame["method"] != "Fetch.requestPaused" {
                    continue;
                }
                let params = frame["params"].clone();
                let who = redirects.who_for(&params);
                tokio::spawn(decide(sso.clone(), params, who, decisions.clone()));
            }
        }
    }
}

/// Lets a paused request go on. A refused cookie header still lets it go, untouched.
async fn continue_on_pipe(pipe: PipeConnection, params: Value) {
    let request_id = params["requestId"].clone();
    let with_cookie = params.get("headers").is_some();
    if pipe
        .call("Fetch.continueRequest", params, None)
        .await
        .is_err()
        && with_cookie
    {
        log::warn!("the browser refused the SSO cookie header: sign-in continues without it");
        let _ = pipe
            .call(
                "Fetch.continueRequest",
                json!({ "requestId": request_id }),
                None,
            )
            .await;
    }
}

async fn decide(
    sso: Arc<SingleSignOn>,
    paused: Value,
    who: Option<Who>,
    decisions: mpsc::UnboundedSender<Value>,
) {
    let request_id = paused["requestId"].as_str().unwrap_or_default();
    let request = &paused["request"];
    let sign_in_url = trusted_https_url(request["url"].as_str().unwrap_or_default(), &[LOGIN_HOST]);
    let cookie = match (who, sign_in_url) {
        (Some(who), Some(url)) => {
            let budget = if is_silent(&url) {
                sso.silent_budget
            } else {
                sso.decision_budget
            };
            tokio::time::timeout(budget, sso.cookie(&who, &url))
                .await
                .ok()
                .flatten()
        }
        _ => None,
    };
    let _ = decisions.send(continue_params(
        request_id,
        &request["headers"],
        cookie.as_deref(),
    ));
}

/// A renewal that must not show anything: MSAL's hidden frame. The broker is still asked, and
/// a cookie that comes too late for it is kept for the next request.
fn is_silent(url: &Url) -> bool {
    url.query_pairs()
        .any(|(name, value)| name == "prompt" && value == "none")
}

/// Cookies per account and `sso_nonce`. One broker call runs at a time, as the broker answers
/// them one by one anyway, and requests for a cookie already asked for wait for that answer.
struct SingleSignOn {
    broker: Broker,
    signed_in: SignedInAccount,
    decision_budget: Duration,
    silent_budget: Duration,
    cookies: Mutex<Cookies>,
    broker_turn: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct Cookies {
    requests: HashMap<CookieKey, watch::Receiver<Option<Settled>>>,
    failures: HashMap<Wanted, Instant>,
}

/// The broker account a sign-in asks for, lowercased: by user name, or by object id for the
/// account the app is signed in as.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Wanted {
    Username(String),
    Id(String),
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct CookieKey {
    wanted: Wanted,
    nonce: Option<String>,
}

#[derive(Clone)]
struct Settled {
    cookie: Option<Arc<SsoCookie>>,
    at: Instant,
}

impl Settled {
    fn reusable_at(&self, now: Instant) -> bool {
        let reuse = if self.cookie.is_some() {
            COOKIE_REUSE
        } else {
            FAILURE_REUSE
        };
        now.duration_since(self.at) < reuse
    }
}

impl Cookies {
    fn forget_stale(&mut self, now: Instant) {
        self.requests
            .retain(|_, settled| match settled.borrow().as_ref() {
                Some(settled) => settled.reusable_at(now),
                None => settled.has_changed().is_ok(),
            });
        self.failures
            .retain(|_, at| now.duration_since(*at) < FAILURE_REUSE);
    }
}

impl SingleSignOn {
    fn new(broker: Broker, signed_in: SignedInAccount) -> SingleSignOn {
        let timeouts = broker.timeouts();
        let decision_budget = timeouts.accounts + timeouts.cookie + DECISION_SLACK;
        SingleSignOn {
            broker,
            signed_in,
            decision_budget,
            silent_budget: SILENT_BUDGET.min(decision_budget),
            cookies: Mutex::default(),
            broker_turn: tokio::sync::Mutex::new(()),
        }
    }

    fn wanted(&self, who: &Who) -> Option<Wanted> {
        match who {
            Who::Named(username) => Some(Wanted::Username(username.to_lowercase())),
            Who::SignedIn => {
                let id = (self.signed_in)()?.trim().to_lowercase();
                (!id.is_empty()).then_some(Wanted::Id(id))
            }
        }
    }

    async fn cookie(self: &Arc<Self>, who: &Who, url: &Url) -> Option<Arc<SsoCookie>> {
        let key = CookieKey {
            wanted: self.wanted(who)?,
            nonce: url
                .query_pairs()
                .find(|(name, _)| name == "sso_nonce")
                .map(|(_, nonce)| nonce.into_owned()),
        };
        let sso_url = match key.nonce {
            Some(_) => url.as_str().to_owned(),
            None => SSO_URL.to_owned(),
        };
        let mut settled = {
            let mut cookies = self.cookies.lock().unwrap();
            cookies.forget_stale(Instant::now());
            match cookies.requests.get(&key) {
                Some(settled) => settled.clone(),
                None => {
                    let (sender, settled) = watch::channel(None);
                    cookies.requests.insert(key.clone(), settled.clone());
                    tokio::spawn(self.clone().acquire(key, sso_url, sender));
                    settled
                }
            }
        };
        let settled = settled.wait_for(Option::is_some).await.ok()?;
        settled.as_ref()?.cookie.clone()
    }

    /// Runs detached, so a sign-in request that stops waiting leaves the answer for the next one.
    async fn acquire(
        self: Arc<Self>,
        key: CookieKey,
        sso_url: String,
        sender: watch::Sender<Option<Settled>>,
    ) {
        let _turn = self.broker_turn.lock().await;
        let failed_lately = self
            .cookies
            .lock()
            .unwrap()
            .failures
            .get(&key.wanted)
            .is_some_and(|at| at.elapsed() < FAILURE_REUSE);
        let cookie = if failed_lately {
            None
        } else {
            let cookie = self.ask_broker(&key.wanted, &sso_url).await.map(Arc::new);
            if cookie.is_none() {
                self.cookies
                    .lock()
                    .unwrap()
                    .failures
                    .insert(key.wanted, Instant::now());
            }
            cookie
        };
        let _ = sender.send(Some(Settled {
            cookie,
            at: Instant::now(),
        }));
    }

    async fn ask_broker(&self, wanted: &Wanted, sso_url: &str) -> Option<SsoCookie> {
        let accounts = match self.broker.accounts().await {
            Ok(accounts) => accounts,
            Err(error) => {
                log::warn!("identity broker accounts unavailable: {error}");
                return None;
            }
        };
        let account = match wanted {
            Wanted::Username(username) => broker::account_for(&accounts, username),
            Wanted::Id(id) => broker::account_with_id(&accounts, id),
        };
        let Some(account) = account else {
            log::info!("the identity broker does not hold the account signing in: no SSO cookie");
            return None;
        };
        match self.broker.sso_cookie(account, sso_url).await {
            Ok(cookie) if is_valid_header(&cookie) => {
                log::debug!("identity broker SSO cookie ready for a sign-in request");
                Some(cookie)
            }
            Ok(_) => {
                log::warn!("identity broker gave an SSO cookie that is no valid header: not sent");
                None
            }
            Err(error) => {
                log::warn!("identity broker gave no SSO cookie: {error}");
                None
            }
        }
    }
}

/// The checks Chromium applies to `Fetch.continueRequest` headers.
fn is_valid_header(cookie: &SsoCookie) -> bool {
    let token = |byte: u8| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte);
    !cookie.name.is_empty()
        && cookie.name.bytes().all(token)
        && !is_network_header(&cookie.name)
        && !cookie
            .content
            .bytes()
            .any(|byte| matches!(byte, b'\0' | b'\r' | b'\n'))
}

fn is_network_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    NETWORK_HEADERS.contains(&name.as_str()) || name.starts_with("proxy-")
}

/// Whose sign-in a paused request is.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Who {
    Named(String),
    /// Named only by MSAL's opaque `login_hint`, which the app's own pages send for the account
    /// the app is signed in as.
    SignedIn,
}

/// The account a paused request signs in, carried across redirect hops: CDP pauses each hop
/// again and a header override does not follow the redirect.
#[derive(Default)]
struct RedirectMemory {
    signing_in: VecDeque<(String, Who)>,
}

impl RedirectMemory {
    fn who_for(&mut self, paused: &Value) -> Option<Who> {
        let request = &paused["request"];
        let inherited = paused["redirectedRequestId"]
            .as_str()
            .and_then(|id| self.take(id));
        let named = sign_in_naming(
            request["url"].as_str().unwrap_or_default(),
            post_data(request).as_deref(),
        );
        let who = match named {
            Naming::Account(username) => Who::Named(username),
            Naming::SignedIn => Who::SignedIn,
            Naming::Nobody => inherited?,
            Naming::Ambiguous => return None,
        };
        if let Some(request_id) = paused["requestId"].as_str() {
            if self.signing_in.len() == REMEMBERED_REDIRECTS {
                self.signing_in.pop_front();
            }
            self.signing_in
                .push_back((request_id.to_owned(), who.clone()));
        }
        Some(who)
    }

    fn take(&mut self, request_id: &str) -> Option<Who> {
        let index = self
            .signing_in
            .iter()
            .position(|(id, _)| id == request_id)?;
        self.signing_in.remove(index).map(|(_, who)| who)
    }
}

/// The request body: `postData`, or the base64 `postDataEntries` that CDP sends without it.
fn post_data(request: &Value) -> Option<String> {
    use base64::Engine as _;
    if let Some(text) = request["postData"].as_str() {
        return Some(text.to_owned());
    }
    let mut body = Vec::new();
    for entry in request["postDataEntries"].as_array()? {
        let bytes = entry["bytes"].as_str()?;
        body.extend(
            base64::engine::general_purpose::STANDARD
                .decode(bytes)
                .ok()?,
        );
    }
    String::from_utf8(body).ok()
}

#[derive(Debug, PartialEq, Eq)]
enum Naming {
    Nobody,
    Account(String),
    SignedIn,
    Ambiguous,
}

/// The user name an Entra sign-in request names: the authorize request's `login_hint`, or the
/// `login` / `loginfmt` field the sign-in page posts once the user typed it. Names that disagree
/// leave it unclear whose sign-in this is. A `login_hint` without `@` is MSAL's opaque hint, which
/// names the signed-in account; a user name next to it decides.
fn sign_in_naming(url: &str, post_data: Option<&str>) -> Naming {
    let Some(url) = trusted_https_url(url, &[LOGIN_HOST]) else {
        return Naming::Nobody;
    };
    let (names, opaque): (Vec<String>, Vec<String>) = url
        .query_pairs()
        .filter(|(key, _)| key == "login_hint")
        .map(|(_, value)| value.trim().to_owned())
        .filter(|hint| !hint.is_empty())
        .partition(|hint| hint.contains('@'));
    let posted = url::form_urlencoded::parse(post_data.unwrap_or_default().as_bytes())
        .filter(|(key, _)| key == "login" || key == "loginfmt")
        .map(|(_, value)| value.into_owned());
    let mut named: Option<String> = None;
    for name in names.into_iter().chain(posted) {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        match &named {
            None => named = Some(name.to_owned()),
            Some(first) if first.to_lowercase() == name.to_lowercase() => {}
            Some(_) => return Naming::Ambiguous,
        }
    }
    match named {
        Some(name) => Naming::Account(name),
        None if opaque.windows(2).any(|pair| pair[0] != pair[1]) => Naming::Ambiguous,
        None if !opaque.is_empty() => Naming::SignedIn,
        None => Naming::Nobody,
    }
}

/// `Fetch.continueRequest` parameters. Headers set there replace all of the request's headers,
/// so the cookie is added to the original ones.
fn continue_params(request_id: &str, headers: &Value, cookie: Option<&SsoCookie>) -> Value {
    let Some(cookie) = cookie else {
        return json!({ "requestId": request_id });
    };
    let mut entries: Vec<Value> = headers
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, _)| !name.eq_ignore_ascii_case(&cookie.name) && !is_network_header(name))
        .filter_map(|(name, value)| Some(json!({ "name": name, "value": value.as_str()? })))
        .collect();
    entries.push(json!({ "name": cookie.name, "value": cookie.content }));
    json!({ "requestId": request_id, "headers": entries })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::Timeouts;
    use crate::broker::fake::{Answer, Call, FakeBroker, start};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::WebSocketStream;

    const AUTHORIZE: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/authorize";
    const LOGIN: &str = "https://login.microsoftonline.com/common/login";
    const QUICK: Timeouts = Timeouts {
        accounts: Duration::from_millis(300),
        cookie: Duration::from_millis(300),
    };
    const WAIT: Duration = Duration::from_secs(5);

    fn cookie() -> SsoCookie {
        SsoCookie {
            name: "x-ms-RefreshTokenCredential".into(),
            content: "jwt".into(),
        }
    }

    fn holding_ada(cookie: Answer) -> impl Fn(&Call) -> Answer + Send + 'static {
        move |call| match call.method.as_str() {
            "getAccounts" => Answer::Json(json!({ "accounts": [
                { "username": "Ada@contoso.example", "homeAccountId": "uid.tid" }
            ]})),
            _ => cookie.clone(),
        }
    }

    fn jwt() -> Answer {
        Answer::Json(json!({ "cookieItems": [
            { "cookieName": "x-ms-RefreshTokenCredential", "cookieContent": "jwt" }
        ]}))
    }

    async fn fake_browser() -> (String, mpsc::UnboundedReceiver<WebSocketStream<TcpStream>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (connected, connections) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                if let Ok(socket) = tokio_tungstenite::accept_async(stream).await {
                    let _ = connected.send(socket);
                }
            }
        });
        (url, connections)
    }

    struct Devtools {
        socket: WebSocketStream<TcpStream>,
    }

    impl Devtools {
        async fn frame(&mut self) -> Value {
            loop {
                let message = tokio::time::timeout(WAIT, self.socket.next())
                    .await
                    .expect("a frame from the interceptor")
                    .unwrap()
                    .unwrap();
                if let Message::Text(text) = message {
                    return serde_json::from_str(text.as_str()).unwrap();
                }
            }
        }

        async fn send(&mut self, frame: Value) {
            self.socket
                .send(Message::text(frame.to_string()))
                .await
                .unwrap();
        }

        async fn pause(&mut self, params: Value) {
            self.send(json!({ "method": "Fetch.requestPaused", "params": params }))
                .await;
        }

        async fn continued(&mut self) -> Value {
            let frame = self.frame().await;
            assert_eq!(frame["method"], "Fetch.continueRequest", "{frame}");
            frame
        }

        async fn continued_all(&mut self, count: usize) -> HashMap<String, Value> {
            let mut continued = HashMap::new();
            for _ in 0..count {
                let frame = self.continued().await;
                let request_id = frame["params"]["requestId"].as_str().unwrap().to_owned();
                continued.insert(request_id, frame);
            }
            continued
        }

        async fn accept(&mut self, frame: &Value) {
            self.send(json!({ "id": frame["id"], "result": {} })).await;
        }
    }

    async fn signing_in(
        answer: impl Fn(&Call) -> Answer + Send + 'static,
    ) -> (Devtools, FakeBroker) {
        signed_in_as(None, answer).await
    }

    async fn signed_in_as(
        id: Option<&'static str>,
        answer: impl Fn(&Call) -> Answer + Send + 'static,
    ) -> (Devtools, FakeBroker) {
        let (broker, fake) = start(QUICK, answer).await;
        let signed_in = Box::new(move || id.map(str::to_owned));
        let sso = Arc::new(SingleSignOn::new(broker, signed_in));
        let (url, mut connections) = fake_browser().await;
        tokio::spawn(async move { intercept(&url, &sso).await });
        let socket = tokio::time::timeout(WAIT, connections.recv())
            .await
            .unwrap()
            .unwrap();
        let mut devtools = Devtools { socket };
        let enable = devtools.frame().await;
        assert_eq!(enable["method"], "Fetch.enable");
        devtools.accept(&enable).await;
        (devtools, fake)
    }

    fn paused(request_id: &str, url: &str) -> Value {
        json!({ "requestId": request_id, "request": {
            "url": url,
            "method": "GET",
            "headers": { "Accept": "text/html", "Accept-Encoding": "gzip, br, zstd, dcb" },
        }})
    }

    fn posted(request_id: &str, url: &str, form: &str) -> Value {
        json!({ "requestId": request_id, "request": {
            "url": url,
            "method": "POST",
            "postData": form,
            "headers": { "Accept": "text/html", "Content-Type": "application/x-www-form-urlencoded" },
        }})
    }

    fn hinted(hint: &str) -> String {
        format!("{AUTHORIZE}?client_id=c&login_hint={hint}")
    }

    fn sso_cookie_of(frame: &Value) -> Option<String> {
        frame["params"]["headers"]
            .as_array()?
            .iter()
            .find(|header| header["name"] == "x-ms-RefreshTokenCredential")
            .map(|header| header["value"].as_str().unwrap().to_owned())
    }

    fn is_untouched(frame: &Value, request_id: &str) -> bool {
        frame["params"] == json!({ "requestId": request_id })
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_naming_nobody_continues_untouched() {
        let (mut devtools, fake) = signing_in(holding_ada(jwt())).await;
        devtools
            .pause(paused("r1", &format!("{AUTHORIZE}?client_id=c")))
            .await;
        assert!(is_untouched(&devtools.continued().await, "r1"));
        assert!(fake.calls().is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_held_account_gets_the_cookie_with_its_own_headers() {
        let (mut devtools, fake) = signing_in(holding_ada(jwt())).await;
        devtools
            .pause(paused("r1", &hinted("ada%40contoso.example")))
            .await;
        let frame = devtools.continued().await;
        assert_eq!(sso_cookie_of(&frame).as_deref(), Some("jwt"));
        let headers = frame["params"]["headers"].as_array().unwrap();
        assert!(headers.contains(&json!({ "name": "Accept", "value": "text/html" })));
        assert!(
            !headers
                .iter()
                .any(|header| header["name"] == "Accept-Encoding")
        );
        let calls = fake.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].method, "acquirePrtSsoCookie");
        assert_eq!(calls[1].request["ssoUrl"], SSO_URL);
        assert_eq!(
            calls[1].request["account"]["username"],
            "Ada@contoso.example"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_account_the_broker_does_not_hold_gets_nothing() {
        let (mut devtools, fake) = signing_in(holding_ada(jwt())).await;
        devtools
            .pause(paused("r1", &hinted("bob%40fabrikam.example")))
            .await;
        assert!(is_untouched(&devtools.continued().await, "r1"));
        assert_eq!(fake.count("acquirePrtSsoCookie"), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_broker_error_or_silence_still_continues_the_request() {
        for answer in [
            Answer::Error("org.example.Broker.Failed"),
            Answer::Json(json!({ "error": { "status": 5, "subStatus": 0 } })),
            Answer::Silent,
        ] {
            let (mut devtools, _fake) = signing_in(holding_ada(answer)).await;
            devtools
                .pause(paused("r1", &hinted("ada%40contoso.example")))
                .await;
            assert!(is_untouched(&devtools.continued().await, "r1"));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refused_cookie_header_continues_the_request_bare() {
        let (mut devtools, _fake) = signing_in(holding_ada(jwt())).await;
        devtools
            .pause(paused("r1", &hinted("ada%40contoso.example")))
            .await;
        let frame = devtools.continued().await;
        assert!(sso_cookie_of(&frame).is_some());
        devtools
            .send(json!({ "id": frame["id"], "error": {
                "code": -32602, "message": "Unsafe header: Accept-Encoding"
            }}))
            .await;
        let retry = devtools.continued().await;
        assert!(is_untouched(&retry, "r1"));
        assert_ne!(retry["id"], frame["id"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_header_the_browser_would_refuse_is_not_sent() {
        let invalid = Answer::Json(json!({ "cookieItems": [
            { "cookieName": "x-ms RefreshTokenCredential", "cookieContent": "jwt" }
        ]}));
        let (mut devtools, _fake) = signing_in(holding_ada(invalid)).await;
        devtools
            .pause(paused("r1", &hinted("ada%40contoso.example")))
            .await;
        assert!(is_untouched(&devtools.continued().await, "r1"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn one_cookie_request_serves_every_hop_waiting_for_it() {
        let slow = Answer::After(
            Duration::from_millis(200),
            json!({ "cookieItems": [{ "cookieContent": "jwt" }] }),
        );
        let (mut devtools, fake) = signing_in(holding_ada(slow)).await;
        for request_id in ["r1", "r2", "r3"] {
            devtools
                .pause(paused(request_id, &hinted("ada%40contoso.example")))
                .await;
        }
        let continued = devtools.continued_all(3).await;
        for frame in continued.values() {
            assert_eq!(sso_cookie_of(frame).as_deref(), Some("jwt"));
        }
        devtools
            .pause(paused("r4", &hinted("ada%40contoso.example")))
            .await;
        assert!(sso_cookie_of(&devtools.continued().await).is_some());
        assert_eq!(fake.count("acquirePrtSsoCookie"), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_cookie_request_is_not_repeated_for_every_hop() {
        let (mut devtools, fake) =
            signing_in(holding_ada(Answer::Error("org.example.Broker.Failed"))).await;
        devtools
            .pause(paused("r1", &hinted("ada%40contoso.example")))
            .await;
        devtools
            .pause(paused(
                "r2",
                &format!("{}&sso_nonce=n1", hinted("ada%40contoso.example")),
            ))
            .await;
        let continued = devtools.continued_all(2).await;
        assert!(
            continued
                .values()
                .all(|frame| sso_cookie_of(frame).is_none())
        );
        assert_eq!(fake.count("acquirePrtSsoCookie"), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_retry_inside_the_failure_window_does_not_extend_it() {
        let (broker, fake) = start(
            QUICK,
            holding_ada(Answer::Error("org.example.Broker.Failed")),
        )
        .await;
        let sso = Arc::new(SingleSignOn::new(broker, Box::new(|| None)));
        let declined = Instant::now() - Duration::from_secs(20);
        sso.cookies
            .lock()
            .unwrap()
            .failures
            .insert(Wanted::Username("ada@contoso.example".into()), declined);
        let retry = format!("{}&sso_nonce=n2", hinted("ada%40contoso.example"));
        let retry = Url::parse(&retry).unwrap();
        assert!(
            sso.cookie(&Who::Named("Ada@contoso.example".into()), &retry)
                .await
                .is_none()
        );
        assert_eq!(
            sso.cookies
                .lock()
                .unwrap()
                .failures
                .get(&Wanted::Username("ada@contoso.example".into())),
            Some(&declined)
        );
        assert_eq!(fake.count("acquirePrtSsoCookie"), 0);
    }

    const OPAQUE_HINT: &str = "O.aW1hZ2luZS10aGlzLWlzLW1zYWwncy1vcGFxdWUtaGludA";

    #[tokio::test(flavor = "multi_thread")]
    async fn an_opaque_hint_gets_the_cookie_of_the_account_the_app_is_signed_in_as() {
        let (mut devtools, fake) = signed_in_as(Some("UID"), holding_ada(jwt())).await;
        devtools.pause(paused("r1", &hinted(OPAQUE_HINT))).await;
        assert_eq!(
            sso_cookie_of(&devtools.continued().await).as_deref(),
            Some("jwt")
        );
        assert_eq!(fake.count("acquirePrtSsoCookie"), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_opaque_hint_gets_nothing_for_an_account_the_broker_does_not_hold() {
        let (mut devtools, fake) = signed_in_as(Some("someone-else"), holding_ada(jwt())).await;
        devtools.pause(paused("r1", &hinted(OPAQUE_HINT))).await;
        assert!(is_untouched(&devtools.continued().await, "r1"));
        let (mut devtools, _) = signed_in_as(None, holding_ada(jwt())).await;
        devtools.pause(paused("r1", &hinted(OPAQUE_HINT))).await;
        assert!(is_untouched(&devtools.continued().await, "r1"));
        assert_eq!(fake.count("acquirePrtSsoCookie"), 0);
    }

    #[test]
    fn an_opaque_hint_names_the_signed_in_account_unless_a_user_name_does() {
        let opaque = hinted(OPAQUE_HINT);
        assert_eq!(sign_in_naming(&opaque, None), Naming::SignedIn);
        assert_eq!(
            sign_in_naming(&opaque, Some("login=bob%40fabrikam.example")),
            Naming::Account("bob@fabrikam.example".into())
        );
        let two = format!("{opaque}&login_hint=O.another");
        assert_eq!(sign_in_naming(&two, None), Naming::Ambiguous);
        let twice = format!("{opaque}&login_hint={OPAQUE_HINT}");
        assert_eq!(sign_in_naming(&twice, None), Naming::SignedIn);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_silent_renewal_does_not_wait_out_a_slow_broker() {
        let cookie = json!({ "cookieItems": [
            { "cookieName": "x-ms-RefreshTokenCredential", "cookieContent": "jwt" }
        ]});
        let slow = Answer::After(Duration::from_millis(250), cookie);
        let (broker, fake) = start(QUICK, holding_ada(slow)).await;
        let mut sso = SingleSignOn::new(broker, Box::new(|| None));
        sso.silent_budget = Duration::from_millis(50);
        let sso = Arc::new(sso);
        let (decisions, mut decided) = mpsc::unbounded_channel();
        let ada = || Some(Who::Named("Ada@contoso.example".to_owned()));
        let silent = format!("{}&prompt=none", hinted("ada%40contoso.example"));
        let started = Instant::now();
        decide(sso.clone(), paused("r1", &silent), ada(), decisions.clone()).await;
        assert!(started.elapsed() < Duration::from_millis(200));
        let params = decided.recv().await.unwrap();
        assert!(is_untouched(&json!({ "params": params }), "r1"));
        let interactive = hinted("ada%40contoso.example");
        decide(sso, paused("r2", &interactive), ada(), decisions).await;
        let params = decided.recv().await.unwrap();
        assert_eq!(
            sso_cookie_of(&json!({ "params": params })).as_deref(),
            Some("jwt")
        );
        assert_eq!(fake.count("acquirePrtSsoCookie"), 1);
    }

    #[test]
    fn reads_a_posted_body_from_its_entries() {
        let entries = json!({ "postDataEntries": [
            { "bytes": "bG9naW49YWRh" },
            { "bytes": "JTQwY29udG9zby5leGFtcGxl" }
        ]});
        assert_eq!(
            post_data(&entries).as_deref(),
            Some("login=ada%40contoso.example")
        );
        let both =
            json!({ "postData": "login=bob", "postDataEntries": [{ "bytes": "bG9naW49YWRh" }] });
        assert_eq!(post_data(&both).as_deref(), Some("login=bob"));
        assert_eq!(post_data(&json!({})), None);
    }

    #[tokio::test]
    async fn a_launch_cuts_the_wait_short() {
        let (launched, mut launches) = watch::channel(0);
        let waiting =
            tokio::spawn(
                async move { wait_or_launch(Duration::from_secs(60), &mut launches).await },
            );
        launched.send_modify(|launches| *launches += 1);
        let woke = tokio::time::timeout(Duration::from_secs(1), waiting).await;
        assert!(woke.unwrap().unwrap());
        let (_, mut gone) = watch::channel(0);
        assert!(!wait_or_launch(Duration::from_millis(10), &mut gone).await);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_nonce_gets_a_cookie_bound_to_its_url() {
        let (mut devtools, fake) = signing_in(holding_ada(jwt())).await;
        let url = format!("{}&sso_nonce=n1", hinted("ada%40contoso.example"));
        devtools.pause(paused("r1", &url)).await;
        assert!(sso_cookie_of(&devtools.continued().await).is_some());
        let calls = fake.calls();
        assert_eq!(calls.last().unwrap().request["ssoUrl"], url.as_str());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_cookie_goes_only_to_the_entra_sign_in_host() {
        let (mut devtools, _fake) = signing_in(holding_ada(jwt())).await;
        devtools
            .pause(posted("r1", LOGIN, "login=ada%40contoso.example"))
            .await;
        assert!(sso_cookie_of(&devtools.continued().await).is_some());
        for (index, url) in [
            "https://login.microsoftonline.com.evil.example/kmsi",
            "http://login.microsoftonline.com/kmsi",
            "https://login.microsoftonline.com:8443/kmsi",
        ]
        .into_iter()
        .enumerate()
        {
            let origin = format!("hop-{index}");
            let previous = if index == 0 {
                "r1".to_owned()
            } else {
                format!("hop-{}", index - 1)
            };
            let mut hop = paused(&origin, url);
            hop["redirectedRequestId"] = json!(previous);
            devtools.pause(hop).await;
            assert!(is_untouched(&devtools.continued().await, &origin), "{url}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_redirect_hop_keeps_the_cookie_of_its_origin() {
        let (mut devtools, _fake) = signing_in(holding_ada(jwt())).await;
        devtools
            .pause(posted("r1", LOGIN, "login=ada%40contoso.example"))
            .await;
        assert!(sso_cookie_of(&devtools.continued().await).is_some());
        let mut hop = paused("r2", "https://login.microsoftonline.com/kmsi");
        hop["redirectedRequestId"] = json!("r1");
        devtools.pause(hop).await;
        assert!(sso_cookie_of(&devtools.continued().await).is_some());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_url_and_form_naming_different_accounts_get_nothing() {
        let (mut devtools, fake) = signing_in(holding_ada(jwt())).await;
        devtools
            .pause(posted(
                "r1",
                &format!("{LOGIN}?login_hint=ada%40contoso.example"),
                "login=bob%40fabrikam.example",
            ))
            .await;
        devtools
            .pause(paused(
                "r2",
                &format!(
                    "{AUTHORIZE}?login_hint=ada%40contoso.example&login_hint=bob%40fabrikam.example"
                ),
            ))
            .await;
        let continued = devtools.continued_all(2).await;
        assert!(is_untouched(&continued["r1"], "r1"));
        assert!(is_untouched(&continued["r2"], "r2"));
        assert!(fake.calls().is_empty());
    }

    /// Chromium's side of a debugging pipe: answers every command with an empty result and
    /// passes each command on, so a test can wait for one and send events.
    fn pipe_browser() -> (
        PipeConnection,
        mpsc::UnboundedReceiver<Value>,
        mpsc::UnboundedSender<Value>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (app, browser) = tokio::io::duplex(1 << 16);
        let (app_reader, app_writer) = tokio::io::split(app);
        let (mut reader, mut writer) = tokio::io::split(browser);
        let (commands_sender, commands) = mpsc::unbounded_channel();
        let (events, mut to_send) = mpsc::unbounded_channel::<Value>();
        tokio::spawn(async move {
            let mut buffer = Vec::new();
            let mut chunk = [0_u8; 4096];
            loop {
                tokio::select! {
                    read = reader.read(&mut chunk) => {
                        let Ok(count) = read else { return };
                        if count == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..count]);
                        while let Some(end) = buffer.iter().position(|byte| *byte == 0) {
                            let frame: Value = serde_json::from_slice(&buffer[..end]).unwrap();
                            buffer.drain(..=end);
                            let mut answer = json!({"id": frame["id"], "result": {}}).to_string().into_bytes();
                            answer.push(0);
                            writer.write_all(&answer).await.unwrap();
                            let _ = commands_sender.send(frame);
                        }
                    }
                    Some(event) = to_send.recv() => {
                        let mut bytes = event.to_string().into_bytes();
                        bytes.push(0);
                        writer.write_all(&bytes).await.unwrap();
                    }
                }
            }
        });
        (
            PipeConnection::new(app_reader, app_writer),
            commands,
            events,
        )
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn over_the_pipe_a_sign_in_without_a_broker_account_continues_untouched() {
        let (broker, _fake) = start(QUICK, |_| {
            Answer::Error("org.freedesktop.DBus.Error.ServiceUnknown")
        })
        .await;
        let sso = Arc::new(SingleSignOn::new(broker, Box::new(|| None)));
        let (pipe, mut commands, events) = pipe_browser();
        let interception = tokio::spawn({
            let pipe = pipe.clone();
            async move { intercept_pipe(&pipe, &sso).await }
        });
        let enable = tokio::time::timeout(WAIT, commands.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(enable["method"], "Fetch.enable");
        assert_eq!(enable["params"], fetch_enable_params());
        assert!(enable.get("sessionId").is_none());
        events
            .send(json!({"method": "Fetch.requestPaused", "params": paused("r1", AUTHORIZE)}))
            .unwrap();
        let continued = tokio::time::timeout(WAIT, commands.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(continued["method"], "Fetch.continueRequest");
        assert!(is_untouched(&continued, "r1"), "{continued}");
        pipe.shutdown();
        assert_eq!(
            tokio::time::timeout(WAIT, interception)
                .await
                .unwrap()
                .unwrap(),
            Ok(())
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn nothing_is_paused_without_a_broker() {
        let (broker, fake) = start(QUICK, |_| {
            Answer::Error("org.freedesktop.DBus.Error.ServiceUnknown")
        })
        .await;
        let (url, mut connections) = fake_browser().await;
        let supervisor = tokio::spawn(supervise(
            move || {
                let url = url.clone();
                async move { Some(SsoChannel::Socket(url)) }
            },
            watch::channel(0).1,
            Arc::new(SingleSignOn::new(broker, Box::new(|| None))),
        ));
        let connected = tokio::time::timeout(Duration::from_millis(500), connections.recv()).await;
        supervisor.abort();
        assert!(connected.is_err());
        assert_eq!(fake.count("getAccounts"), 1);
    }

    #[test]
    fn retries_back_off_to_their_ceiling() {
        let mut retry = BROKER_RETRY;
        let delays: Vec<u64> = (0..7).map(|_| retry.next().as_secs()).collect();
        assert_eq!(delays, [2, 4, 8, 16, 32, 60, 60]);
        retry.reset();
        assert_eq!(retry.next(), Duration::from_secs(2));
    }

    #[test]
    fn reads_the_login_hint_of_an_authorize_request() {
        let url = format!("{AUTHORIZE}?client_id=c&login_hint=Ada%40contoso.example&prompt=none");
        assert_eq!(
            sign_in_naming(&url, None),
            Naming::Account("Ada@contoso.example".into())
        );
        assert_eq!(
            sign_in_naming(&format!("{AUTHORIZE}?client_id=c"), None),
            Naming::Nobody
        );
        assert_eq!(
            sign_in_naming(&format!("{AUTHORIZE}?login_hint=%20"), None),
            Naming::Nobody
        );
    }

    #[test]
    fn reads_the_user_name_the_sign_in_page_posts() {
        let form = "i13=0&login=ada%40contoso.example&loginfmt=Ada%40contoso.example&passwd=x";
        assert_eq!(
            sign_in_naming(LOGIN, Some(form)),
            Naming::Account("ada@contoso.example".into())
        );
        assert_eq!(
            sign_in_naming(LOGIN, Some("login=&loginfmt=bob%40fabrikam.example")),
            Naming::Account("bob@fabrikam.example".into())
        );
        assert_eq!(sign_in_naming(LOGIN, Some("passwd=x")), Naming::Nobody);
    }

    #[test]
    fn names_that_disagree_name_nobody_for_sure() {
        let hinted_ada = format!("{LOGIN}?login_hint=ada%40contoso.example");
        assert_eq!(
            sign_in_naming(&hinted_ada, Some("login=bob%40fabrikam.example")),
            Naming::Ambiguous
        );
        assert_eq!(
            sign_in_naming(&hinted_ada, Some("login=ADA%40contoso.example")),
            Naming::Account("ada@contoso.example".into())
        );
        assert_eq!(
            sign_in_naming(
                LOGIN,
                Some("login=ada%40contoso.example&loginfmt=bob%40fabrikam.example")
            ),
            Naming::Ambiguous
        );
        assert_eq!(
            sign_in_naming(
                &format!(
                    "{AUTHORIZE}?login_hint=ada%40contoso.example&login_hint=bob%40fabrikam.example"
                ),
                None
            ),
            Naming::Ambiguous
        );
    }

    #[test]
    fn only_the_entra_sign_in_host_counts() {
        for url in [
            "https://login.microsoftonline.com.evil.example/?login_hint=ada%40contoso.example",
            "http://login.microsoftonline.com/?login_hint=ada%40contoso.example",
            "https://login.microsoftonline.com:8443/?login_hint=ada%40contoso.example",
            "https://login.live.com/?login_hint=ada%40contoso.example",
            "not a url",
        ] {
            assert_eq!(sign_in_naming(url, None), Naming::Nobody, "{url}");
        }
    }

    #[test]
    fn redirect_hops_keep_the_account_of_their_origin() {
        let mut memory = RedirectMemory::default();
        let posted = json!({ "requestId": "job-1.0", "request": {
            "url": LOGIN,
            "postData": "login=ada%40contoso.example",
        }});
        assert_eq!(
            memory.who_for(&posted),
            Some(Who::Named("ada@contoso.example".into()))
        );
        let hop = json!({ "requestId": "job-1.1", "redirectedRequestId": "job-1.0", "request": {
            "url": "https://login.microsoftonline.com/kmsi",
        }});
        assert_eq!(
            memory.who_for(&hop),
            Some(Who::Named("ada@contoso.example".into()))
        );
        let unrelated = json!({ "requestId": "job-2.0", "request": { "url": AUTHORIZE }});
        assert_eq!(memory.who_for(&unrelated), None);
        let stale = json!({ "requestId": "job-1.2", "redirectedRequestId": "job-1.0", "request": {
            "url": AUTHORIZE,
        }});
        assert_eq!(memory.who_for(&stale), None);
    }

    #[test]
    fn a_hop_naming_another_account_wins_over_its_origin() {
        let mut memory = RedirectMemory::default();
        let first = json!({ "requestId": "a", "request": {
            "url": format!("{AUTHORIZE}?login_hint=ada%40contoso.example"),
        }});
        memory.who_for(&first);
        let hop = json!({ "requestId": "b", "redirectedRequestId": "a", "request": {
            "url": format!("{AUTHORIZE}?login_hint=bob%40fabrikam.example"),
        }});
        assert_eq!(
            memory.who_for(&hop),
            Some(Who::Named("bob@fabrikam.example".into()))
        );
        let unclear = json!({ "requestId": "c", "redirectedRequestId": "b", "request": {
            "url": format!("{AUTHORIZE}?login_hint=ada%40contoso.example&login_hint=bob%40fabrikam.example"),
        }});
        assert_eq!(memory.who_for(&unclear), None);
    }

    #[test]
    fn redirect_memory_stays_bounded() {
        let mut memory = RedirectMemory::default();
        for index in 0..REMEMBERED_REDIRECTS + 10 {
            let paused = json!({ "requestId": index.to_string(), "request": {
                "url": format!("{AUTHORIZE}?login_hint=ada%40contoso.example"),
            }});
            memory.who_for(&paused);
        }
        assert_eq!(memory.signing_in.len(), REMEMBERED_REDIRECTS);
    }

    #[test]
    fn continues_untouched_without_a_cookie() {
        let headers = json!({ "Accept": "text/html" });
        assert_eq!(
            continue_params("r1", &headers, None),
            json!({ "requestId": "r1" })
        );
    }

    #[test]
    fn adds_the_cookie_to_the_original_headers() {
        let headers = json!({
            "Accept": "text/html",
            "Accept-Encoding": "gzip, dcb",
            "Connection": "Upgrade",
            "Cookie": "esctx=1",
            "Proxy-Authorization": "x",
            "X-Ms-Refreshtokencredential": "stale",
        });
        let params = continue_params("r1", &headers, Some(&cookie()));
        assert_eq!(params["requestId"], "r1");
        let entries = params["headers"].as_array().unwrap();
        assert!(entries.contains(&json!({ "name": "Accept", "value": "text/html" })));
        assert!(entries.contains(&json!({ "name": "Cookie", "value": "esctx=1" })));
        assert!(
            entries.contains(&json!({ "name": "x-ms-RefreshTokenCredential", "value": "jwt" }))
        );
        assert_eq!(entries.len(), 3);
    }

    #[test]
    fn only_a_valid_header_is_sent() {
        assert!(is_valid_header(&cookie()));
        for (name, content) in [
            ("x-ms RefreshTokenCredential", "jwt"),
            ("", "jwt"),
            ("Host", "jwt"),
            ("x-ms-RefreshTokenCredential", "jwt\r\nX-Other: 1"),
        ] {
            let cookie = SsoCookie {
                name: name.into(),
                content: content.into(),
            };
            assert!(!is_valid_header(&cookie), "{name:?}");
        }
    }
}
