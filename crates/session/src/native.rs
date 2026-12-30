use std::collections::HashMap;
use std::future::Future;
use std::io::Read as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use futures_util::stream::{self, StreamExt as _};
use serde_json::{Value, json};

use crate::app::{App, is_on_origin};
use crate::error::NATIVE_TIMEOUT_PREFIX;
use crate::request::{ApiResponse, Method, Request};
use crate::scope::Scope;
use crate::session::Session;
use crate::trace::{Phase, TimedConnectLayer, TimedResolver, current};
use crate::trusted_url;

pub(crate) const TOKEN_BODY: &str = "return token;";
const CONCURRENCY: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TokenKey {
    resource: String,
    name: String,
    nested_client: Option<&'static str>,
}

impl TokenKey {
    fn of(scope: &Scope) -> Self {
        TokenKey {
            resource: scope.resource.to_string(),
            name: scope.name.to_string(),
            nested_client: scope.nested_app.map(|app| app.client_id),
        }
    }
}

struct HeldToken {
    app: App,
    token: String,
    usable_until: Instant,
    fetched_at: Instant,
    /// Came from a refresh-token grant, not from the app's own token cache.
    forced: bool,
}

#[derive(Clone)]
struct FailedLookup {
    at: Instant,
    forced: bool,
    detail: Option<SharedFailure>,
}

#[derive(Clone)]
enum SharedFailure {
    LoginRequired(String),
    NoFreshTokenDetail(String),
}

impl SharedFailure {
    fn from_error(error: &crate::error::Error) -> Option<Self> {
        match error {
            crate::error::Error::LoginRequired(message) => {
                Some(SharedFailure::LoginRequired(message.clone()))
            }
            crate::error::Error::NoFreshToken { detail, .. } => {
                Some(SharedFailure::NoFreshTokenDetail(detail.clone()))
            }
            _ => None,
        }
    }

    fn is_refusal(&self) -> bool {
        match self {
            SharedFailure::LoginRequired(_) => true,
            SharedFailure::NoFreshTokenDetail(detail) => crate::error::is_refusal(detail),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RefreshPolicy {
    Normal,
    Forced,
    AccessOverviewInitial,
    AccessOverview,
}

impl RefreshPolicy {
    fn from_force(force: bool) -> Self {
        if force { Self::Forced } else { Self::Normal }
    }

    fn forced(self) -> bool {
        matches!(self, Self::Forced | Self::AccessOverview)
    }

    fn isolated_access(self) -> bool {
        matches!(self, Self::AccessOverviewInitial | Self::AccessOverview)
    }
}

/// Sends requests from Rust; the app tab is asked only for an access token, which stays in memory until shortly before it expires.
pub(crate) struct NativeHttp {
    client: reqwest::Client,
    tokens: Mutex<HashMap<TokenKey, HeldToken>>,
    // Only the explicit access overview schedules a deferred, scoped refresh.
    access_refresh: Mutex<HashMap<TokenKey, Arc<Instant>>>,
    /// One lookup per scope at a time: callers that miss together share its answer.
    lookups: Mutex<HashMap<TokenKey, Arc<tokio::sync::Mutex<()>>>>,
    /// When a scope's last lookup failed, whether it was forced, and its auth failure detail:
    /// callers that queued behind it share the failure instead of each running a full lookup in turn.
    failed: Mutex<HashMap<TokenKey, FailedLookup>>,
    max_bytes: u64,
    timeout: Duration,
    /// Hosts a direct request did not reach: the page sends to them until then.
    down_until: Mutex<HashMap<String, Instant>>,
}

/// How long the page path sends alone after a direct request could not connect.
const DIRECT_DOWN_FOR: Duration = Duration::from_secs(180);
/// A TLS handshake that stalls must not hold a request for the whole timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const GZIP: &str = "gzip";
const BAD_BASE64: &str = "request body is no valid base64";
/// Start of the reason when there was no connection at all, so nothing was sent.
const NOT_CONNECTED: &str = "not connected";

/// True when the page may send this request again: the direct one never reached the server,
/// or it is a GET that is safe to repeat. A write that timed out or lost its connection may
/// have arrived, sending it again could post a message twice.
pub(crate) fn page_may_retry(request: &Request, answer: &ApiResponse) -> bool {
    if answer.status != 0 {
        return false;
    }
    let Some(reason) = answer.body.as_str() else {
        return false;
    };
    if reason == BAD_BASE64 {
        return false;
    }
    matches!(request.method, Method::Get) || reason.starts_with(NOT_CONNECTED)
}

fn host_of(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_default()
}

impl NativeHttp {
    pub(crate) fn new(timeout: Duration, max_bytes: u64) -> Option<Self> {
        ensure_crypto_provider();
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(CONNECT_TIMEOUT.min(timeout))
            .dns_resolver(std::sync::Arc::new(TimedResolver))
            .connector_layer(TimedConnectLayer)
            // Redirects are followed in `exchange`, which keeps the method and body of a
            // redirected POST. Reqwest's default turns a redirected POST into a GET.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .ok()?;
        Some(NativeHttp {
            client,
            tokens: Mutex::new(HashMap::new()),
            access_refresh: Mutex::new(HashMap::new()),
            lookups: Mutex::new(HashMap::new()),
            failed: Mutex::new(HashMap::new()),
            max_bytes,
            timeout,
            down_until: Mutex::new(HashMap::new()),
        })
    }

    /// The direct route to this host failed to connect short ago, so the page sends for now.
    pub(crate) fn is_down(&self, url: &str) -> bool {
        let host = host_of(url);
        let mut down = self.down_until.lock().unwrap_or_else(|p| p.into_inner());
        match down.get(&host) {
            Some(until) if Instant::now() < *until => true,
            Some(_) => {
                down.remove(&host);
                log::info!("session: trying direct requests to {host} again");
                false
            }
            None => false,
        }
    }

    fn mark_down(&self, url: &str) {
        let host = host_of(url);
        let mut down = self.down_until.lock().unwrap_or_else(|p| p.into_inner());
        if !down.contains_key(&host) {
            log::warn!(
                "session: direct requests do not reach {host}, the page sends for {} s",
                DIRECT_DOWN_FOR.as_secs()
            );
        }
        down.insert(host, Instant::now() + DIRECT_DOWN_FOR);
    }

    pub(crate) fn forget(&self, scope: &Scope) {
        self.tokens
            .lock()
            .expect("token lock")
            .remove(&TokenKey::of(scope));
    }

    /// Do not evict a token already replaced by a concurrent lookup. A
    /// rejected access-overview token schedules refresh on the next explicit
    /// overview only; the current request is never retried.
    pub(crate) fn reject_access_overview_token(&self, scope: &Scope, rejected: &str) {
        let key = TokenKey::of(scope);
        let mut tokens = self.tokens.lock().expect("token lock");
        if tokens.get(&key).is_some_and(|held| held.token != rejected) {
            return;
        }
        tokens.remove(&key);
        self.access_refresh
            .lock()
            .expect("access refresh lock")
            .insert(key, Arc::new(Instant::now()));
    }

    pub(crate) async fn access_overview_token(
        &self,
        session: &Session,
        scope: &Scope,
    ) -> Option<(App, String)> {
        let key = TokenKey::of(scope);
        let marker = self
            .access_refresh
            .lock()
            .expect("access refresh lock")
            .get(&key)
            .cloned();
        let credential = if let Some(marker) = &marker {
            if let Some(held) = self.held(scope, Some(**marker)) {
                held
            } else {
                self.token_with_policy(session, scope, RefreshPolicy::AccessOverview)
                    .await?
            }
        } else {
            self.token_with_policy(session, scope, RefreshPolicy::AccessOverviewInitial)
                .await?
        };
        // Failure or cancellation leaves the request for refresh pending.
        // A later rejection must not be cleared by a prior lookup.
        if let Some(marker) = marker {
            let mut pending = self.access_refresh.lock().expect("access refresh lock");
            if pending
                .get(&key)
                .is_some_and(|current| Arc::ptr_eq(current, &marker))
            {
                pending.remove(&key);
            }
        }
        Some(credential)
    }

    /// The held token, if still usable. With `fresh_since`, only one a forced lookup got after
    /// that moment: a 401 asks for a new token, and the app cache may still hold the old one.
    fn held(&self, scope: &Scope, fresh_since: Option<Instant>) -> Option<(App, String)> {
        let tokens = self.tokens.lock().expect("token lock");
        let held = tokens.get(&TokenKey::of(scope))?;
        let fresh = fresh_since.is_none_or(|since| held.forced && held.fetched_at >= since);
        (fresh && Instant::now() < held.usable_until).then(|| (held.app, held.token.clone()))
    }

    fn keep(&self, scope: &Scope, app: App, token: &str, margin: Duration, forced: bool) {
        let Some(usable_until) = usable_until(token, margin) else {
            return;
        };
        self.tokens.lock().expect("token lock").insert(
            TokenKey::of(scope),
            HeldToken {
                app,
                token: token.to_owned(),
                usable_until,
                fetched_at: Instant::now(),
                forced,
            },
        );
    }

    /// The held token, or one `lookup` for all callers of the same scope that miss together.
    /// Callers that queued behind a failed lookup get `shared_failure` instead of running another.
    async fn single_flight<E, F, Fut>(
        &self,
        scope: &Scope,
        force_refresh: bool,
        margin: Duration,
        lookup: F,
        describe_error: impl FnOnce(&E) -> Option<SharedFailure>,
        shared_failure: impl FnOnce(Option<SharedFailure>) -> E,
    ) -> Result<(App, String), E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<(App, String), E>>,
    {
        self.single_flight_for_policy(
            scope,
            RefreshPolicy::from_force(force_refresh),
            margin,
            lookup,
            describe_error,
            shared_failure,
        )
        .await
    }

    async fn single_flight_for_policy<E, F, Fut>(
        &self,
        scope: &Scope,
        policy: RefreshPolicy,
        margin: Duration,
        lookup: F,
        describe_error: impl FnOnce(&E) -> Option<SharedFailure>,
        shared_failure: impl FnOnce(Option<SharedFailure>) -> E,
    ) -> Result<(App, String), E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<(App, String), E>>,
    {
        let force_refresh = policy.forced();
        let asked = Instant::now();
        if !force_refresh && let Some(held) = self.held(scope, None) {
            trace_token("token cached");
            return Ok(held);
        }
        let gate = self
            .lookups
            .lock()
            .expect("lookup lock")
            .entry(TokenKey::of(scope))
            .or_default()
            .clone();
        let _turn = gate.lock().await;
        // The caller ahead of us may have fetched it while we waited.
        if let Some(held) = self.held(scope, force_refresh.then_some(asked)) {
            trace_token("token cached");
            return Ok(held);
        }
        let prior_failure = self
            .failed
            .lock()
            .expect("failure lock")
            .get(&TokenKey::of(scope))
            .filter(|failed| failed.at >= asked && (failed.forced || !force_refresh))
            .cloned();
        if let Some(failed) = prior_failure {
            trace_token("token lookup ahead failed");
            return Err(shared_failure(failed.detail));
        }
        match lookup().await {
            Ok((app, token)) => {
                self.failed
                    .lock()
                    .expect("failure lock")
                    .remove(&TokenKey::of(scope));
                self.keep(scope, app, &token, margin, force_refresh);
                Ok((app, token))
            }
            Err(error) => {
                // An overview lookup (initial or deferred refresh) is not a failure
                // of a concurrent file transfer. Preserve any replacement and let
                // ordinary waiters try their own lookup. The shared per-scope gate
                // still serializes token acquisition, including its bounded wait.
                if policy.isolated_access() {
                    return Err(error);
                }
                // A forced lookup means the held token was refused. Without a fresh one, the next
                // caller looks in the app cache again: Teams may have renewed the token itself.
                if force_refresh {
                    self.forget(scope);
                }
                let detail = describe_error(&error);
                self.failed.lock().expect("failure lock").insert(
                    TokenKey::of(scope),
                    FailedLookup {
                        at: Instant::now(),
                        forced: force_refresh,
                        detail,
                    },
                );
                Err(error)
            }
        }
    }

    /// An access token for `scope` from `app`'s tab, held like the ones for native requests.
    pub(crate) async fn token_in(
        &self,
        session: &Session,
        app: App,
        scope: &Scope,
        force_refresh: bool,
    ) -> crate::error::Result<String> {
        let margin = session.config.refresh_margin;
        let lookup = move || async move {
            let value = session
                .run_with_token(app, scope, TOKEN_BODY, &json!({}), force_refresh, false)
                .await?;
            match value {
                Value::String(token) => Ok((app, token)),
                _ => Err(crate::error::Error::Cdp("token lookup gave no text".into())),
            }
        };
        let shared_failure = |detail: Option<SharedFailure>| match detail {
            Some(SharedFailure::LoginRequired(message)) => {
                crate::error::Error::LoginRequired(message)
            }
            Some(SharedFailure::NoFreshTokenDetail(detail)) => crate::error::Error::NoFreshToken {
                scope: scope.to_string(),
                detail,
            },
            None => crate::error::Error::NoFreshToken {
                scope: scope.to_string(),
                detail: " (the lookup just before failed)".into(),
            },
        };
        let (_, token) = self
            .single_flight(
                scope,
                force_refresh,
                margin,
                lookup,
                SharedFailure::from_error,
                shared_failure,
            )
            .await?;
        Ok(token)
    }

    /// `None` hands the batch to the page path, which waits for sign-in, reloads and explains failures.
    pub(crate) async fn run(
        &self,
        session: &Session,
        requests: &[&Request],
        scope: &Scope,
        force_refresh: bool,
    ) -> Option<Vec<ApiResponse>> {
        if !requests.iter().all(|request| eligible(request)) {
            return None;
        }
        let credential = if requests.iter().all(|request| request.anonymous) {
            None
        } else {
            Some(self.token(session, scope, force_refresh).await?)
        };
        // Withdrawn while it waited for the token: the page path says so.
        if session.is_revoked() {
            return None;
        }
        if let Some(trace) = current() {
            trace.set_phase(Phase::Answer);
        }
        let answers = self.execute_all(requests, credential.as_ref()).await;
        if requests
            .iter()
            .zip(&answers)
            .any(|(request, answer)| !request.anonymous && answer.status == 401)
        {
            self.forget(scope);
        }
        Some(answers)
    }

    /// Sends `requests` and gives the answers in their order. The next request starts as soon as one
    /// of the [`CONCURRENCY`] under way is answered.
    async fn execute_all(
        &self,
        requests: &[&Request],
        credential: Option<&(App, String)>,
    ) -> Vec<ApiResponse> {
        let mut pending = Vec::with_capacity(requests.len());
        for (index, request) in requests.iter().enumerate() {
            let answer = self.execute(request, credential);
            pending.push(async move { (index, answer.await) });
        }
        // Not `buffered`: there an answer that waits for a slow one before it still takes a place.
        let mut answers: Vec<_> = stream::iter(pending)
            .buffer_unordered(CONCURRENCY)
            .collect()
            .await;
        answers.sort_unstable_by_key(|(index, _)| *index);
        answers.into_iter().map(|(_, answer)| answer).collect()
    }

    pub(crate) async fn token(
        &self,
        session: &Session,
        scope: &Scope,
        force_refresh: bool,
    ) -> Option<(App, String)> {
        self.token_with_policy(session, scope, RefreshPolicy::from_force(force_refresh))
            .await
    }

    async fn token_with_policy(
        &self,
        session: &Session,
        scope: &Scope,
        policy: RefreshPolicy,
    ) -> Option<(App, String)> {
        let force_refresh = policy.forced();
        let margin = session.config.refresh_margin;
        let lookup = move || async move {
            let started = tokio::time::Instant::now();
            let mut failure: Option<SharedFailure> = None;
            for app in session.config.apps.iter().copied() {
                match session
                    .run_with_token_with_reason(
                        app,
                        scope,
                        TOKEN_BODY,
                        &json!({}),
                        force_refresh,
                        Duration::ZERO,
                        false,
                        crate::events::CallReason::BackgroundTokenLookup,
                    )
                    .await
                {
                    Ok(Value::String(token)) => {
                        let how = if force_refresh {
                            "token refreshed (forced) in"
                        } else {
                            "token from page in"
                        };
                        trace_token(&format!("{how} {} ms", started.elapsed().as_millis()));
                        return Ok((app, token));
                    }
                    Ok(_) => continue,
                    Err(error) => {
                        if let Some(reason) = SharedFailure::from_error(&error)
                            && (failure.is_none()
                                || (!failure.as_ref().is_some_and(SharedFailure::is_refusal)
                                    && reason.is_refusal()))
                        {
                            failure = Some(reason);
                        }
                        continue;
                    }
                }
            }
            trace_token(&format!(
                "no native token after {} ms",
                started.elapsed().as_millis()
            ));
            Err(failure)
        };
        // A token without a readable expiry is a lookup that worked, so it is not shared as a
        // failure, but it is not held either, and the page path sends the requests instead.
        self.single_flight_for_policy(scope, policy, margin, lookup, Clone::clone, |_| None)
            .await
            .ok()
            .filter(|(_, token)| usable_until(token, margin).is_some())
    }

    async fn execute(&self, request: &Request, credential: Option<&(App, String)>) -> ApiResponse {
        // a body that is no base64 went out empty before, and a 200 then looked like success
        if let Some(encoded) = &request.body_base64
            && STANDARD.decode(encoded).is_err()
        {
            return ApiResponse {
                status: 0,
                body: Value::String(BAD_BASE64.into()),
                retry_after: None,
            };
        }
        // each hop has its own timeout, this caps the whole chain of redirects
        let total = self.timeout * 2 + upload_timeout(request);
        let mut answered = false;
        let exchange = self.exchange(request, credential, &mut answered);
        let Ok(exchanged) = tokio::time::timeout(total, exchange).await else {
            return ApiResponse {
                status: 0,
                body: Value::String(format!("no answer within {} s", total.as_secs())),
                retry_after: None,
            };
        };
        match exchanged {
            Ok(response) => response,
            Err(error) => {
                // only no connection says the direct route is down, a slow host or a
                // big upload that times out does not
                let never_sent = error.is_connect() && !answered;
                if never_sent {
                    self.mark_down(&request.url);
                }
                // the source chain says what failed (reset, timeout, tls), the top line only "error sending request"
                let timed_out = error.is_timeout() && !never_sent;
                let error = error.without_url();
                let mut reason = if never_sent {
                    format!("{NOT_CONNECTED}: {error}")
                } else if timed_out {
                    format!("{NATIVE_TIMEOUT_PREFIX}{error}")
                } else {
                    error.to_string()
                };
                let mut source = std::error::Error::source(&error);
                while let Some(inner) = source {
                    reason.push_str(": ");
                    reason.push_str(&inner.to_string());
                    source = inner.source();
                }
                let host = host_of(&request.url);
                log::warn!("session: direct request to {host} failed: {reason}");
                ApiResponse {
                    status: 0,
                    body: Value::String(reason),
                    retry_after: None,
                }
            }
        }
    }

    async fn exchange(
        &self,
        request: &Request,
        credential: Option<&(App, String)>,
        answered: &mut bool,
    ) -> reqwest::Result<ApiResponse> {
        let timeout = self.timeout + upload_timeout(request);
        let mut url = request.url.clone();
        let mut verb = request.method;
        let mut body = request.body.clone();
        let mut body_base64 = request.body_base64.clone();
        let mut credential = credential;
        let mut redirects = 0;
        let mut strip_credentials = false;
        let mut strip_body_headers = false;
        let mut response = loop {
            let response = self
                .send_once(
                    request,
                    SendOnce {
                        url: &url,
                        verb,
                        body: body.as_ref(),
                        body_base64: body_base64.as_deref(),
                        credential,
                        strip_credentials,
                        strip_body_headers,
                        timeout,
                    },
                )
                .await?;
            *answered = true;
            let status = response.status().as_u16();
            if is_redirect(status)
                && redirects < MAX_REDIRECTS
                && let Some(next) = redirect_url(&url, &response)
            {
                let trusted = redirect_keeps_credentials(request, &url, &next);
                // Keep payload-bearing methods on the same origin or in the chatsvc host family.
                let safe = verb == Method::Get || status == 303;
                if !trusted && !safe {
                    break response;
                }
                redirects += 1;
                if status == 303 {
                    verb = Method::Get;
                    body = None;
                    body_base64 = None;
                    strip_body_headers = true;
                }
                // The bearer credential and request credential headers follow one rule:
                // keep both on the same origin or in the chatsvc host family, drop both elsewhere.
                if !trusted {
                    strip_credentials = true;
                    credential = None;
                }
                url = next;
                continue;
            }
            break response;
        };
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("Retry-After")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        if request.binary && response.status().is_success() {
            let content_type = response
                .headers()
                .get("Content-Type")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let bytes = match read_bounded(&mut response, self.max_bytes).await? {
                Ok(bytes) => bytes,
                Err(size) => {
                    return Ok(too_large(size, self.max_bytes));
                }
            };
            let body = json!({"base64": STANDARD.encode(&bytes), "contentType": content_type});
            return Ok(ApiResponse {
                status,
                body,
                retry_after,
            });
        }
        let location = response
            .headers()
            .get("Location")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let gzip = is_gzip(&response);
        let mut bytes = match read_bounded(&mut response, self.max_bytes).await? {
            Ok(bytes) => bytes,
            Err(size) => {
                return Ok(too_large(size, self.max_bytes));
            }
        };
        // An empty body carries no gzip header to read, whatever the answer says.
        if gzip && !bytes.is_empty() {
            bytes = match unpack(&bytes, self.max_bytes) {
                Ok(unpacked) if unpacked.len() as u64 > self.max_bytes => {
                    return Ok(too_large(unpacked.len() as u64, self.max_bytes));
                }
                Ok(unpacked) => unpacked,
                Err(error) => {
                    let host = host_of(&request.url);
                    log::warn!("session: compressed answer of {host} cannot be read: {error}");
                    // Only a read that worked may count as failed. A write arrived, sending it again
                    // could post twice, and a refusal stays one for the token or the wait.
                    if verb == Method::Get && (200..300).contains(&status) {
                        return Ok(ApiResponse {
                            status: 0,
                            body: Value::String(format!(
                                "compressed answer cannot be read: {error}"
                            )),
                            retry_after: None,
                        });
                    }
                    Vec::new()
                }
            };
        }
        let text = String::from_utf8(bytes)
            .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
        let mut body = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        };
        if let Some(location) = location.filter(|_| !is_redirect(status)) {
            match &mut body {
                Value::Null => body = json!({ "location": location }),
                Value::Object(map) if !map.contains_key("location") => {
                    map.insert("location".into(), Value::String(location));
                }
                _ => {}
            }
        }
        Ok(ApiResponse {
            status,
            body,
            retry_after,
        })
    }

    async fn send_once(
        &self,
        request: &Request,
        send: SendOnce<'_>,
    ) -> reqwest::Result<reqwest::Response> {
        let mut builder = self
            .client
            .request(reqwest_method(send.verb), send.url)
            .timeout(send.timeout);
        let mut has_content_type = false;
        // A browser asks for it by itself. Files are mostly compressed already, and a part of one
        // (`Range`) cannot be unpacked alone.
        if !request.binary {
            builder = builder.header(reqwest::header::ACCEPT_ENCODING, GZIP);
        }
        for (name, value) in &request.headers {
            let lower = name.to_ascii_lowercase();
            if send.strip_credentials && is_credential_header(&lower) {
                continue;
            }
            if send.strip_body_headers
                && (lower.starts_with("content-") || lower == "transfer-encoding")
            {
                continue;
            }
            has_content_type |= lower == "content-type";
            builder = builder.header(name, value);
        }
        if let Some((app, token)) = send.credential.filter(|_| !request.anonymous) {
            let origin = app
                .origins()
                .iter()
                .copied()
                .find(|origin| is_on_origin(send.url, origin))
                .unwrap_or(app.origins()[0]);
            builder = builder.bearer_auth(token).header("Origin", origin);
        }
        if let Some(encoded) = send.body_base64 {
            // checked in execute, so the decode does not fail here
            let body = STANDARD.decode(encoded).unwrap_or_default();
            builder = builder.body(body);
        } else if let Some(body) = send.body {
            if !has_content_type {
                builder = builder.header("Content-Type", "application/json");
            }
            builder = builder.body(body.to_string());
        } else if send.verb != Method::Get {
            // Some Teams fronts answer a bodyless DELETE or POST with 411 Length Required.
            builder = builder.header(reqwest::header::CONTENT_LENGTH, 0);
        }
        builder.send().await
    }
}

struct SendOnce<'a> {
    url: &'a str,
    verb: Method,
    body: Option<&'a Value>,
    body_base64: Option<&'a str>,
    credential: Option<&'a (App, String)>,
    strip_credentials: bool,
    strip_body_headers: bool,
    timeout: Duration,
}

pub(crate) fn is_credential_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization" | "proxy-authorization" | "cookie" | "x-skypetoken" | "authentication"
    )
}

/// Extra allowance for large binary uploads (such as AMS images) on a slow uplink.
const SLOW_UPLINK_BYTES_PER_SECOND: u64 = 128 * 1024;

fn upload_timeout(request: &Request) -> Duration {
    let Some(encoded) = &request.body_base64 else {
        return Duration::ZERO;
    };
    let decoded_estimate = (encoded.len() as u64 / 4) * 3;
    Duration::from_secs(decoded_estimate / SLOW_UPLINK_BYTES_PER_SECOND)
}

const MAX_REDIRECTS: usize = 10;

fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// The next URL for a redirect, refusing schemes other than HTTP(S), HTTPS downgrades and user info.
fn redirect_url(current: &str, response: &reqwest::Response) -> Option<String> {
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)?
        .to_str()
        .ok()?;
    if location.trim().is_empty() {
        return None;
    }
    let base = url::Url::parse(current).ok()?;
    let next = base.join(location).ok()?;
    if !matches!(next.scheme(), "http" | "https") {
        return None;
    }
    if base.scheme() == "https" && next.scheme() != "https" {
        return None;
    }
    if !next.username().is_empty() || next.password().is_some() {
        return None;
    }
    Some(next.to_string())
}

/// Credentials the caller attached itself (a Skype token, an authz bearer) stay on their origin,
/// as the browser's fetch does it; only the session's own bearer may go to the chatsvc family.
fn redirect_keeps_credentials(request: &Request, current: &str, next: &str) -> bool {
    let attached = request.anonymous
        && request
            .headers
            .iter()
            .any(|(name, _)| is_credential_header(name));
    if attached {
        same_origin(current, next)
    } else {
        redirect_carries_credentials(current, next)
    }
}

fn redirect_carries_credentials(current: &str, next: &str) -> bool {
    same_origin(current, next) || trusted_url::redirect_may_carry_credentials(next)
}

fn same_origin(left: &str, right: &str) -> bool {
    let origin = |raw: &str| {
        url::Url::parse(raw).ok().map(|url| {
            (
                url.scheme().to_owned(),
                url.host_str().map(str::to_ascii_lowercase),
                url.port_or_known_default(),
            )
        })
    };
    match (origin(left), origin(right)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

/// Reads the body incrementally, aborting before buffering unbounded memory if `Content-Length`
/// or the accumulated chunk bytes exceed `max_bytes`.
async fn read_bounded(
    response: &mut reqwest::Response,
    max_bytes: u64,
) -> reqwest::Result<std::result::Result<Vec<u8>, u64>> {
    if let Some(len) = response.content_length()
        && len > max_bytes
    {
        return Ok(Err(len));
    }
    let initial_cap = response
        .content_length()
        .map(|len| (len as usize).min(1024 * 1024))
        .unwrap_or(0);
    let mut bytes = Vec::with_capacity(initial_cap);
    while let Some(chunk) = response.chunk().await? {
        let total = bytes.len() as u64 + chunk.len() as u64;
        if total > max_bytes {
            return Ok(Err(total));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Ok(bytes))
}

fn is_gzip(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get(reqwest::header::CONTENT_ENCODING)
        .is_some_and(|encoding| encoding.as_bytes().eq_ignore_ascii_case(GZIP.as_bytes()))
}

/// Stops one byte after `max_bytes`: a small answer can unpack to any size. Ignores what follows the
/// compressed data, as browsers do.
fn unpack(bytes: &[u8], max_bytes: u64) -> std::io::Result<Vec<u8>> {
    let mut unpacked = Vec::new();
    flate2::read::GzDecoder::new(bytes)
        .take(max_bytes + 1)
        .read_to_end(&mut unpacked)?;
    Ok(unpacked)
}

fn too_large(size: u64, max_bytes: u64) -> ApiResponse {
    ApiResponse {
        status: 413,
        body: Value::String(format!(
            "download is {size} bytes, over the {max_bytes} limit"
        )),
        retry_after: None,
    }
}

fn trace_token(line: &str) {
    if let Some(trace) = current() {
        trace.token(line.to_owned());
    }
}

const TEAMS_BEARER_PATHS: [&str; 2] = ["/api/", "/registrar/"];

/// Both rustls providers end up compiled in through dependencies, and then rustls refuses to pick one on its own.
pub fn ensure_crypto_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

/// Page-only: websocket exchanges, tokens spliced into bodies, and app-origin calls that may rely on its cookies.
fn eligible(request: &Request) -> bool {
    request.signalr.is_none()
        && request.augloop.is_none()
        && request.body_tokens.is_empty()
        && request.url.starts_with("https://")
        && !needs_page_cookies(&request.url)
}

fn needs_page_cookies(url: &str) -> bool {
    App::ALL.iter().any(|&app| {
        app.origins().iter().any(|origin| {
            is_on_origin(url, origin)
                && !(app == App::Teams
                    && TEAMS_BEARER_PATHS
                        .iter()
                        .any(|path| url[origin.len()..].starts_with(path)))
        })
    })
}

fn reqwest_method(method: Method) -> reqwest::Method {
    match method {
        Method::Get => reqwest::Method::GET,
        Method::Post => reqwest::Method::POST,
        Method::Put => reqwest::Method::PUT,
        Method::Patch => reqwest::Method::PATCH,
        Method::Delete => reqwest::Method::DELETE,
    }
}

fn expires_at(token: &str) -> Option<u64> {
    let payload = token.split('.').nth(1)?;
    let claims: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?)
            .ok()?;
    claims.get("exp")?.as_u64()
}

fn usable_until(token: &str, margin: Duration) -> Option<Instant> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    let left = expires_at(token)?
        .checked_sub(now)?
        .checked_sub(margin.as_secs())?;
    Some(Instant::now() + Duration::from_secs(left))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a POST answers when the server is at `address`, and if the page may send it again.
    async fn post_to(address: std::net::SocketAddr) -> (ApiResponse, bool) {
        // Windows takes about 2 s to refuse a connection to a closed port.
        let http = NativeHttp::new(Duration::from_secs(10), 1024).unwrap();
        let mut request = Request::get(format!("http://{address}/"));
        request.method = Method::Post;
        let answer = http.execute(&request, None).await;
        let again = page_may_retry(&request, &answer);
        (answer, again)
    }

    #[tokio::test]
    async fn a_write_is_only_sent_again_when_it_never_left() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        // the server takes the request and closes without an answer: it can have arrived
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = [0u8; 1024];
            let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut bytes).await;
        });
        let (answer, again) = post_to(address).await;
        server.await.unwrap();
        assert_eq!(answer.status, 0);
        assert!(!again, "{:?}", answer.body);
        // nobody listens there, so nothing was sent
        let (_unused, address) = unused_port();
        let (answer, again) = post_to(address).await;
        assert_eq!(answer.status, 0);
        assert!(again, "{:?}", answer.body);
    }

    #[tokio::test]
    async fn native_request_timeout_is_classified_without_replaying_a_write() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = [0u8; 1024];
            let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut bytes).await;
            // Keep the accepted request open past the per-hop timeout.
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let http = NativeHttp::new(Duration::from_secs(1), 1024).unwrap();
        let mut request = Request::get(format!("http://{address}/"));
        request.method = Method::Post;
        let answer = http.execute(&request, None).await;
        server.abort();
        assert_eq!(answer.status, 0);
        assert!(
            answer
                .body
                .as_str()
                .is_some_and(|reason| reason.starts_with(NATIVE_TIMEOUT_PREFIX)),
            "{:?}",
            answer.body
        );
        assert!(!page_may_retry(&request, &answer));
        let error = crate::Error::api(answer.status, &request.url, answer.body);
        assert!(error.is_native_request_timeout());
    }

    #[tokio::test]
    async fn a_write_that_was_answered_with_a_redirect_is_not_sent_again() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (_unused, gone) = unused_port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = [0u8; 1024];
            let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut bytes).await;
            let answer = format!(
                "HTTP/1.1 303 See Other\r\nLocation: http://{gone}/\r\nContent-Length: 0\r\n\r\n"
            );
            tokio::io::AsyncWriteExt::write_all(&mut socket, answer.as_bytes())
                .await
                .unwrap();
        });
        let (answer, again) = post_to(address).await;
        server.await.unwrap();
        assert_eq!(answer.status, 0);
        assert!(!again, "{:?}", answer.body);
    }

    #[test]
    fn a_redirect_to_the_presence_region_is_followed_with_the_token() {
        let from = "https://presence.teams.microsoft.com/v1/presence/getpresence/";
        assert!(redirect_carries_credentials(
            from,
            "https://noam.presence.teams.microsoft.com/v1/presence/getpresence/?redirect=1"
        ));
        // a other host never gets the token
        assert!(!redirect_carries_credentials(
            from,
            "https://evil.example/x"
        ));
    }

    #[tokio::test]
    async fn a_token_without_a_readable_expiry_is_not_held_or_shared_as_a_failure() {
        use crate::session::SessionConfig;
        use crate::test_tab::ScriptedTab;
        let tab = ScriptedTab::answering(vec![json!("not-a-jwt"), json!("not-a-jwt")]);
        let config = SessionConfig {
            native_http: true,
            ..SessionConfig::default()
        };
        let session = Session::with_transport(tab.clone(), config).await.unwrap();
        let native = NativeHttp::new(Duration::from_secs(5), 1).unwrap();
        let scope = Scope::graph("User.Read");
        assert_eq!(
            native.token(&session, &scope, false).await,
            None,
            "the page path sends it"
        );
        assert!(native.held(&scope, None).is_none());
        assert!(
            native.failed.lock().unwrap().is_empty(),
            "not a failure to share"
        );
        assert_eq!(native.token(&session, &scope, false).await, None);
        assert_eq!(tab.expressions().len(), 2, "each caller looks it up");
    }

    /// Answers `/<name>/<milliseconds>` with the name after that time and counts how many requests
    /// were open at once.
    async fn answer_after_a_while(
        listener: tokio::net::TcpListener,
        most: Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let open = Arc::new(AtomicUsize::new(0));
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let (open, most) = (open.clone(), most.clone());
            tokio::spawn(async move {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(socket.read_u8().await.unwrap());
                }
                most.fetch_max(open.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                let head = String::from_utf8(head).unwrap();
                let path = head.split(' ').nth(1).unwrap();
                let (name, wait) = path[1..].split_once('/').unwrap();
                tokio::time::sleep(Duration::from_millis(wait.parse().unwrap())).await;
                open.fetch_sub(1, Ordering::SeqCst);
                let answer = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{name}",
                    name.len()
                );
                socket.write_all(answer.as_bytes()).await.unwrap();
            });
        }
    }

    #[tokio::test]
    async fn a_slow_answer_does_not_hold_back_the_rest_of_a_batch() {
        const SLOW: Duration = Duration::from_millis(1000);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let most = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let server = tokio::spawn(answer_after_a_while(listener, most.clone()));
        // One slow request in each of the three groups of six.
        let requests: Vec<Request> = (0..18)
            .map(|index| {
                let wait = if index % CONCURRENCY == 0 {
                    SLOW.as_millis()
                } else {
                    20
                };
                Request::get(format!("http://{address}/n{index}/{wait}"))
            })
            .collect();
        let http = NativeHttp::new(Duration::from_secs(10), 1024).unwrap();
        let started = Instant::now();
        let answers = http
            .execute_all(&requests.iter().collect::<Vec<_>>(), None)
            .await;
        let took = started.elapsed();
        server.abort();
        let names: Vec<_> = answers.iter().map(|answer| answer.body.clone()).collect();
        let expected: Vec<_> = (0..18).map(|index| json!(format!("n{index}"))).collect();
        assert_eq!(names, expected);
        assert!(most.load(std::sync::atomic::Ordering::SeqCst) <= CONCURRENCY);
        assert!(took < SLOW * 2, "{took:?}");
    }

    fn gzip(body: &[u8]) -> Vec<u8> {
        use std::io::Write as _;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(body).unwrap();
        encoder.finish().unwrap()
    }

    /// Sends `request` (its path is `/`) to a server that answers with `status` and `body` as gzip.
    /// Gives the answer and the head the server got.
    async fn answered_with_gzip(
        http: &NativeHttp,
        request: impl FnOnce(String) -> Request,
        status: &'static str,
        body: Vec<u8>,
    ) -> (ApiResponse, String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let request = request(format!("http://{}/", listener.local_addr().unwrap()));
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(socket.read_u8().await.unwrap());
            }
            let answer = format!(
                "HTTP/1.1 {status}\r\nContent-Encoding: gzip\r\nRetry-After: 7\r\nLocation: /messages/5\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            socket.write_all(answer.as_bytes()).await.unwrap();
            socket.write_all(&body).await.unwrap();
            String::from_utf8(head).unwrap().to_lowercase()
        });
        let answer = http.execute(&request, None).await;
        (answer, server.await.unwrap())
    }

    #[tokio::test]
    async fn an_answer_is_asked_for_and_read_compressed() {
        let http = NativeHttp::new(Duration::from_secs(5), 1 << 20).unwrap();
        let body = json!({"value": vec!["Grüezi"; 500]});
        let packed = gzip(body.to_string().as_bytes());
        let (answer, head) = answered_with_gzip(&http, Request::get, "200 OK", packed).await;
        assert!(head.contains("accept-encoding: gzip\r\n"), "{head}");
        assert_eq!(answer.status, 200);
        assert!(answer.body["value"] == body["value"]);
    }

    #[tokio::test]
    async fn an_empty_answer_that_calls_itself_gzip_is_read() {
        let http = NativeHttp::new(Duration::from_secs(5), 1 << 20).unwrap();
        let post = |url| Request {
            method: Method::Post,
            ..Request::get(url)
        };
        let (answer, _) = answered_with_gzip(&http, post, "201 Created", Vec::new()).await;
        assert_eq!(answer.status, 201);
        assert_eq!(answer.body, json!({"location": "/messages/5"}));
    }

    #[tokio::test]
    async fn a_file_is_not_asked_for_compressed() {
        let http = NativeHttp::new(Duration::from_secs(5), 1 << 20).unwrap();
        let (_, head) =
            answered_with_gzip(&http, Request::binary_get, "200 OK", gzip(b"file")).await;
        assert!(!head.contains("accept-encoding"), "{head}");
    }

    #[tokio::test]
    async fn a_compressed_answer_keeps_the_size_limit_and_a_broken_one_is_an_error() {
        let http = NativeHttp::new(Duration::from_secs(5), 10_000).unwrap();
        let packed = gzip(&vec![b'a'; 1_000_000]);
        assert!(packed.len() < 10_000);
        let (answer, _) = answered_with_gzip(&http, Request::get, "200 OK", packed).await;
        assert_eq!(answer.status, 413);

        let mut cut = gzip(&[b'a'; 5_000]);
        cut.truncate(cut.len() / 2);
        let (answer, _) = answered_with_gzip(&http, Request::get, "200 OK", cut.clone()).await;
        assert_eq!(answer.status, 0);
        let post = |url| Request {
            method: Method::Post,
            ..Request::get(url)
        };
        let (answer, _) = answered_with_gzip(&http, post, "201 Created", cut.clone()).await;
        assert_eq!(answer.status, 201);
        assert_eq!(answer.body, json!({"location": "/messages/5"}));
        let (answer, _) = answered_with_gzip(&http, Request::get, "429 Slow Down", cut).await;
        assert_eq!(answer.status, 429);
        assert_eq!(answer.retry_after.as_deref(), Some("7"));
    }

    fn token_expiring_at(exp: u64) -> String {
        format!(
            "e30.{}.sig",
            URL_SAFE_NO_PAD.encode(format!("{{\"exp\":{exp}}}"))
        )
    }

    #[tokio::test]
    async fn a_failed_forced_lookup_drops_the_refused_token() {
        let native = NativeHttp::new(Duration::from_secs(5), 1).unwrap();
        let scope = Scope::graph("User.Read");
        let in_an_hour = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600;
        let refused = token_expiring_at(in_an_hour);
        native.keep(&scope, App::Teams, &refused, Duration::ZERO, false);
        let lookup = || async { Err("no refresh token") };
        let answer = native
            .single_flight(&scope, true, Duration::ZERO, lookup, |_| None, |_| "shared")
            .await;
        assert_eq!(answer, Err("no refresh token"));
        assert!(native.held(&scope, None).is_none());
    }

    #[test]
    fn access_overview_401_marks_only_rejected_scope_and_token() {
        let native = NativeHttp::new(Duration::from_secs(5), 1).unwrap();
        let different_tenant = NativeHttp::new(Duration::from_secs(5), 1).unwrap();
        let scope = Scope::graph("Files.ReadWrite");
        let other_scope = Scope::graph("User.Read");
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let rejected = token_expiring_at(now + 3600);
        let fresh = token_expiring_at(now + 7200);
        native.keep(&scope, App::Teams, &rejected, Duration::ZERO, false);
        native.keep(&other_scope, App::Teams, &rejected, Duration::ZERO, false);
        different_tenant.keep(&scope, App::Teams, &rejected, Duration::ZERO, false);
        native.reject_access_overview_token(&scope, &rejected);
        assert!(native.held(&scope, None).is_none());
        let mark = native
            .access_refresh
            .lock()
            .unwrap()
            .get(&TokenKey::of(&scope))
            .cloned()
            .unwrap();
        assert!(native.held(&other_scope, None).is_some());
        assert!(different_tenant.held(&scope, None).is_some());
        assert!(different_tenant.access_refresh.lock().unwrap().is_empty());
        native.keep(&scope, App::Teams, &fresh, Duration::ZERO, true);
        native.reject_access_overview_token(&scope, &rejected);
        assert_eq!(native.held(&scope, Some(*mark)).unwrap().1, fresh);
        assert!(Arc::ptr_eq(
            native
                .access_refresh
                .lock()
                .unwrap()
                .get(&TokenKey::of(&scope))
                .unwrap(),
            &mark
        ));
        native.reject_access_overview_token(&scope, &fresh);
        assert!(native.held(&scope, None).is_none());
        assert!(!Arc::ptr_eq(
            native
                .access_refresh
                .lock()
                .unwrap()
                .get(&TokenKey::of(&scope))
                .unwrap(),
            &mark
        ));
    }

    #[tokio::test]
    async fn access_overview_401_refreshes_only_on_the_next_explicit_lookup() {
        use crate::session::SessionConfig;
        use crate::test_tab::ScriptedTab;
        let native = NativeHttp::new(Duration::from_secs(5), 1).unwrap();
        let scope = Scope::graph("Files.ReadWrite");
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let rejected = token_expiring_at(now + 3600);
        let fresh = token_expiring_at(now + 7200);
        let tab = ScriptedTab::answering(vec![json!(fresh)]);
        let session = Session::with_transport(
            tab.clone(),
            SessionConfig {
                native_http: true,
                ..SessionConfig::default()
            },
        )
        .await
        .unwrap();
        native.keep(&scope, App::Teams, &rejected, Duration::ZERO, false);
        assert_eq!(
            native
                .access_overview_token(&session, &scope)
                .await
                .unwrap()
                .1,
            rejected
        );
        native.reject_access_overview_token(&scope, &rejected);
        assert!(tab.expressions().is_empty());
        assert_eq!(
            native
                .access_overview_token(&session, &scope)
                .await
                .unwrap()
                .1,
            fresh
        );
        let calls = tab.expressions();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].contains("\"forceRefresh\":true"));
        assert!(native.access_refresh.lock().unwrap().is_empty());
        assert_eq!(
            native
                .access_overview_token(&session, &scope)
                .await
                .unwrap()
                .1,
            fresh
        );
        assert_eq!(tab.expressions().len(), 1);
    }

    #[tokio::test]
    async fn access_overview_failed_refresh_preserves_ordinary_replacement() {
        let native = NativeHttp::new(Duration::from_secs(5), 1).unwrap();
        let scope = Scope::graph("Files.ReadWrite");
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let rejected = token_expiring_at(now + 3600);
        let replacement = token_expiring_at(now + 7200);
        native.keep(&scope, App::Teams, &rejected, Duration::ZERO, false);
        native.reject_access_overview_token(&scope, &rejected);
        native.keep(&scope, App::Teams, &replacement, Duration::ZERO, false);
        let answer = native
            .single_flight_for_policy(
                &scope,
                RefreshPolicy::AccessOverview,
                Duration::ZERO,
                || async { Err("overview refresh failed") },
                |_| None,
                |_| "shared",
            )
            .await;
        assert_eq!(answer, Err("overview refresh failed"));
        assert_eq!(native.held(&scope, None).unwrap().1, replacement);
        assert!(
            native
                .access_refresh
                .lock()
                .unwrap()
                .contains_key(&TokenKey::of(&scope))
        );
        assert!(native.failed.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn access_overview_failure_does_not_fail_an_ordinary_waiter() {
        assert_access_overview_failure_is_isolated(RefreshPolicy::AccessOverview).await;
    }

    #[tokio::test]
    async fn access_overview_cold_failure_does_not_fail_an_ordinary_waiter() {
        assert_access_overview_failure_is_isolated(RefreshPolicy::AccessOverviewInitial).await;
    }

    async fn assert_access_overview_failure_is_isolated(policy: RefreshPolicy) {
        let native = NativeHttp::new(Duration::from_secs(5), 1).unwrap();
        let scope = Scope::graph("Files.ReadWrite");
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let token = token_expiring_at(now + 3600);
        let (release, wait) = tokio::sync::oneshot::channel();
        let mut overview = Box::pin(native.single_flight_for_policy(
            &scope,
            policy,
            Duration::ZERO,
            || async {
                wait.await.unwrap();
                Err("overview refresh failed")
            },
            |_| None,
            |_| "shared",
        ));
        assert!(futures_util::poll!(overview.as_mut()).is_pending());
        let mut ordinary = Box::pin(native.single_flight(
            &scope,
            false,
            Duration::ZERO,
            || async { Ok((App::Teams, token.clone())) },
            |_| None,
            |_| "shared",
        ));
        assert!(futures_util::poll!(ordinary.as_mut()).is_pending());
        release.send(()).unwrap();
        assert_eq!(overview.await, Err("overview refresh failed"));
        assert_eq!(ordinary.await, Ok((App::Teams, token)));
    }

    #[tokio::test]
    async fn access_overview_cold_lookup_uses_ordinary_token_without_force() {
        use crate::session::SessionConfig;
        use crate::test_tab::ScriptedTab;
        let native = NativeHttp::new(Duration::from_secs(5), 1).unwrap();
        let scope = Scope::graph("Files.ReadWrite");
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let fresh = token_expiring_at(now + 7200);
        let tab = ScriptedTab::answering(vec![json!(fresh)]);
        let session = Session::with_transport(
            tab.clone(),
            SessionConfig {
                native_http: true,
                ..SessionConfig::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            native
                .access_overview_token(&session, &scope)
                .await
                .unwrap()
                .1,
            fresh,
        );
        let calls = tab.expressions();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].contains("\"forceRefresh\":false"));
        assert_eq!(native.held(&scope, None).unwrap().1, fresh);
        assert!(native.access_refresh.lock().unwrap().is_empty());
        assert_eq!(
            native
                .access_overview_token(&session, &scope)
                .await
                .unwrap()
                .1,
            fresh,
        );
        assert_eq!(tab.expressions().len(), 1);
    }

    #[test]
    fn a_token_is_used_until_the_margin_before_it_expires() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let until = usable_until(&token_expiring_at(now + 3600), Duration::from_secs(120)).unwrap();
        let left = until.saturating_duration_since(Instant::now()).as_secs();
        assert!((3470..=3480).contains(&left), "{left}");
        assert!(usable_until(&token_expiring_at(now + 60), Duration::from_secs(120)).is_none());
        assert!(usable_until("not-a-jwt", Duration::from_secs(120)).is_none());
    }

    #[tokio::test]
    async fn a_bodyless_delete_says_its_length_is_zero() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/messages/1?behavior=softDelete",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = vec![0; 4096];
            let read = socket.read(&mut head).await.unwrap();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            String::from_utf8_lossy(&head[..read]).to_lowercase()
        });
        let http = NativeHttp::new(Duration::from_secs(5), 1024).unwrap();
        let answer = http
            .exchange(&Request::delete(&url), None, &mut false)
            .await
            .unwrap();
        assert_eq!(answer.status, 200);
        assert!(server.await.unwrap().contains("content-length: 0"));
    }

    /// A port that refuses connections while the socket lives. A port that was only given back can
    /// go to the listener of a test that runs at the same time.
    fn unused_port() -> (tokio::net::TcpSocket, std::net::SocketAddr) {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = socket.local_addr().unwrap();
        (socket, address)
    }

    async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut data = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let read = socket.read(&mut buffer).await.unwrap();
            if read == 0 {
                break;
            }
            data.extend_from_slice(&buffer[..read]);
            let Some(head_end) = data.windows(4).position(|window| window == b"\r\n\r\n") else {
                continue;
            };
            let head = String::from_utf8_lossy(&data[..head_end]).to_ascii_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if data.len() >= head_end + 4 + length {
                break;
            }
        }
        String::from_utf8_lossy(&data).into_owned()
    }

    #[tokio::test]
    async fn a_redirected_post_keeps_its_method_body_and_token() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let url = format!("{base}/api/chatsvc/emea/v1/users/ME/conversations/19%3Aa/messages");
        let server = tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            let first_request = read_request(&mut first).await;
            let redirect = format!(
                "HTTP/1.1 302 Found\r\nLocation: {base}/api/chatsvc/amer/v1/users/ME/conversations/19%3Aa/messages\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            first.write_all(redirect.as_bytes()).await.unwrap();
            let (mut second, _) = listener.accept().await.unwrap();
            let second_request = read_request(&mut second).await;
            let body = r#"{"OriginalArrivalTime":1727203440000}"#;
            let reply = format!(
                "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            second.write_all(reply.as_bytes()).await.unwrap();
            (first_request, second_request)
        });
        let http = NativeHttp::new(Duration::from_secs(5), 1024).unwrap();
        let request = Request::with_body(Method::Post, &url, json!({"content": "<p>hi</p>"}));
        let credential = (App::Teams, "secret-token".to_owned());
        let answer = http
            .exchange(&request, Some(&credential), &mut false)
            .await
            .unwrap();
        assert_eq!(answer.status, 201);
        assert_eq!(answer.body["OriginalArrivalTime"], json!(1727203440000u64));
        let (first_request, second_request) = server.await.unwrap();
        assert!(
            first_request
                .to_ascii_lowercase()
                .starts_with("post /api/chatsvc/emea/")
        );
        let second_lower = second_request.to_ascii_lowercase();
        assert!(
            second_lower.starts_with("post /api/chatsvc/amer/"),
            "{second_request}"
        );
        assert!(
            second_lower.contains("authorization: bearer secret-token"),
            "{second_request}"
        );
        assert!(second_request.contains(r#"{"content":"<p>hi</p>"}"#));
    }

    #[tokio::test]
    async fn a_write_that_got_a_redirect_is_not_sent_again_when_the_next_hop_fails() {
        use tokio::io::AsyncWriteExt;
        let (_unused, nowhere) = unused_port();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/api/chatsvc/emea/v1/messages",
            listener.local_addr().unwrap()
        );
        tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut first).await;
            let answer = format!(
                "HTTP/1.1 303 See Other\r\nLocation: http://{nowhere}/result\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            first.write_all(answer.as_bytes()).await.unwrap();
        });
        let http = NativeHttp::new(Duration::from_secs(5), 1024).unwrap();
        let request = Request::with_body(Method::Post, &url, json!({"content": "hi"}));
        let answer = http
            .execute(&request, Some(&(App::Teams, "token".to_owned())))
            .await;
        assert_eq!(answer.status, 0);
        assert!(!page_may_retry(&request, &answer), "{:?}", answer.body);
        assert!(!http.is_down(&url), "the first host did answer");
    }

    #[tokio::test]
    async fn a_host_that_can_not_be_reached_leaves_the_other_hosts_direct() {
        let (_unused, address) = unused_port();
        let blocked = format!("http://{address}/presence");
        let http = NativeHttp::new(Duration::from_secs(5), 1024).unwrap();
        let request = Request::get(&blocked);
        let answer = http
            .execute(&request, Some(&(App::Teams, "token".to_owned())))
            .await;
        assert!(page_may_retry(&request, &answer), "{:?}", answer.body);
        assert!(http.is_down(&blocked));
        assert!(!http.is_down("https://teams.cloud.microsoft/api/chatsvc/emea/v1/messages"));
    }

    #[tokio::test]
    async fn a_see_other_redirect_turns_into_a_get_without_a_body() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/api/chatsvc/emea/v1/messages",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut first).await;
            first
                .write_all(
                    b"HTTP/1.1 303 See Other\r\nLocation: /result\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            let (mut second, _) = listener.accept().await.unwrap();
            let second_request = read_request(&mut second).await;
            second
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await
                .unwrap();
            second_request
        });
        let http = NativeHttp::new(Duration::from_secs(5), 1024).unwrap();
        let mut request = Request::with_body(Method::Post, &url, json!({"content": "secret"}));
        request
            .headers
            .push(("Content-Range".into(), "bytes 0-1/2".into()));
        let answer = http
            .exchange(
                &request,
                Some(&(App::Teams, "token".to_owned())),
                &mut false,
            )
            .await
            .unwrap();
        assert_eq!(answer.status, 200);
        let second_request = server.await.unwrap();
        let second_lower = second_request.to_ascii_lowercase();
        assert!(second_lower.starts_with("get /result "), "{second_request}");
        assert!(!second_request.contains("secret"));
        assert!(!second_lower.contains("content-type"), "{second_request}");
        assert!(!second_lower.contains("content-range"), "{second_request}");
    }

    #[tokio::test]
    async fn an_untrusted_origin_redirect_continues_without_credentials() {
        use tokio::io::AsyncWriteExt;
        let first = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let second = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first_base = format!("http://{}", first.local_addr().unwrap());
        let second_base = format!("http://{}", second.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut first_socket, _) = first.accept().await.unwrap();
            let first_request = read_request(&mut first_socket).await;
            let redirect = format!(
                "HTTP/1.1 302 Found\r\nLocation: {second_base}/cdn\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            first_socket.write_all(redirect.as_bytes()).await.unwrap();
            let (mut second_socket, _) = second.accept().await.unwrap();
            let second_request = read_request(&mut second_socket).await;
            second_socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await
                .unwrap();
            (first_request, second_request)
        });
        let http = NativeHttp::new(Duration::from_secs(5), 1024).unwrap();
        let mut request = Request::get(format!("{first_base}/api/file"));
        request
            .headers
            .push(("Cookie".into(), "session=secret".into()));
        request
            .headers
            .push(("Authorization".into(), "Bearer header-token".into()));
        let answer = http
            .exchange(
                &request,
                Some(&(App::Teams, "secret-token".to_owned())),
                &mut false,
            )
            .await
            .unwrap();
        assert_eq!(answer.status, 200);
        let (first_request, second_request) = server.await.unwrap();
        let first_lower = first_request.to_ascii_lowercase();
        assert!(first_lower.contains("authorization: bearer secret-token"));
        assert!(first_lower.contains("cookie: session=secret"));
        let second_lower = second_request.to_ascii_lowercase();
        assert!(second_lower.starts_with("get /cdn "));
        assert!(!second_lower.contains("authorization"), "{second_request}");
        assert!(!second_lower.contains("cookie"), "{second_request}");
    }

    #[tokio::test]
    async fn a_payload_redirect_to_an_untrusted_origin_is_not_followed() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/upload", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut socket).await;
            socket
                .write_all(
                    b"HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:9/elsewhere\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
        });
        let http = NativeHttp::new(Duration::from_secs(5), 1024).unwrap();
        let request = Request::with_body(Method::Post, &url, json!({"content": "secret"}));
        let answer = http
            .exchange(
                &request,
                Some(&(App::Teams, "token".to_owned())),
                &mut false,
            )
            .await
            .unwrap();
        assert_eq!(answer.status, 307);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn cross_origin_redirect_drops_skype_token_header() {
        let first = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let second = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first_url = format!("http://{}/start", first.local_addr().unwrap());
        let second_url = format!("http://{}/target", second.local_addr().unwrap());
        let target_header = second_url.clone();
        let s1 = tokio::spawn(async move {
            let (mut stream, _) = first.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = tokio::io::AsyncReadExt::read(&mut stream, &mut buf).await;
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: {target_header}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            tokio::io::AsyncWriteExt::write_all(&mut stream, resp.as_bytes())
                .await
                .unwrap();
        });
        let s2 = tokio::spawn(async move {
            let (mut stream, _) = second.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let n = tokio::io::AsyncReadExt::read(&mut stream, &mut buf)
                .await
                .unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
            assert!(!req.contains("x-skypetoken"), "leaked header: {req}");
            assert!(!req.contains("authorization"), "leaked header: {req}");
            tokio::io::AsyncWriteExt::write_all(
                &mut stream,
                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
            )
            .await
            .unwrap();
        });
        let http = NativeHttp::new(Duration::from_secs(5), 1024).unwrap();
        let mut request = Request::get(&first_url);
        request
            .headers
            .push(("x-skypetoken".into(), "secret-skype".into()));
        let answer = http
            .exchange(
                &request,
                Some(&(App::Teams, "bearer-secret".into())),
                &mut false,
            )
            .await
            .unwrap();
        assert_eq!(answer.status, 200);
        s1.await.unwrap();
        s2.await.unwrap();
    }

    #[test]
    fn attached_credentials_stay_on_their_origin() {
        let current = "https://teams.cloud.microsoft/a";
        let family = "https://teams.microsoft.com/b";
        let mut request = Request::get(current);
        assert!(redirect_keeps_credentials(&request, current, family));
        request.anonymous = true;
        request
            .headers
            .push(("Authorization".into(), "skype_token secret".into()));
        assert!(!redirect_keeps_credentials(&request, current, family));
        assert!(redirect_keeps_credentials(
            &request,
            current,
            "https://teams.cloud.microsoft/b"
        ));
    }

    #[test]
    fn upload_timeout_scales_with_encoded_payload_size() {
        assert_eq!(
            upload_timeout(&Request::get("https://example.test")),
            Duration::ZERO
        );
        // 512 KiB binary -> ~699_052 base64 chars -> ~4 seconds at 128 KiB/s.
        let mut req = Request::get("https://example.test");
        req.body_base64 = Some("A".repeat(699_052));
        assert_eq!(upload_timeout(&req), Duration::from_secs(4));
    }

    #[test]
    fn only_the_same_origin_or_a_trusted_redirect_keeps_credentials() {
        assert!(same_origin(
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/x",
            "https://teams.cloud.microsoft/api/chatsvc/amer/v1/x"
        ));
        assert!(!same_origin(
            "https://teams.cloud.microsoft/api/x",
            "http://teams.cloud.microsoft/api/x"
        ));
        assert!(!same_origin(
            "https://teams.cloud.microsoft/api/x",
            "https://evil.example/api/x"
        ));
        assert!(redirect_carries_credentials(
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/x",
            "https://emea.ng.msg.teams.microsoft.com/v1/x"
        ));
        assert!(!redirect_carries_credentials(
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/x",
            "https://contoso.sharepoint.com/api/x"
        ));
        assert!(!redirect_carries_credentials(
            "https://teams.cloud.microsoft/api/x",
            "https://evil.example/api/x"
        ));
    }

    #[test]
    fn only_plain_cross_origin_requests_leave_the_page() {
        assert!(eligible(&Request::get(
            "https://graph.microsoft.com/v1.0/me"
        )));
        assert!(eligible(&Request::anonymous_binary_get(
            "https://media.giphy.com/x.gif",
            Vec::new()
        )));
        assert!(eligible(&Request::get(
            "https://teams.cloud.microsoft/api/mt/emea/beta/users"
        )));
        assert!(!eligible(&Request::get(
            "https://teams.cloud.microsoft/v2/"
        )));
        assert!(!eligible(&Request::get(
            "http://graph.microsoft.com/v1.0/me"
        )));
        let spliced = Request::with_body(Method::Post, "https://x.example/", json!({"t": "@@t@@"}))
            .with_body_token("https://r", "s", "@@t@@");
        assert!(!eligible(&spliced));
    }

    #[tokio::test]
    async fn exchange_rejects_oversized_content_length_without_reading_body() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/big.bin", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = vec![0; 4096];
            let _ = socket.read(&mut head).await;
            // Advertise 100 MB but never send the body: exchange must reject upfront on headers.
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 104857600\r\n\r\n")
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let http = NativeHttp::new(Duration::from_secs(2), 64).unwrap();
        let answer = http
            .exchange(&Request::binary_get(&url), None, &mut false)
            .await
            .unwrap();
        assert_eq!(answer.status, 413);
        server.abort();
    }

    #[tokio::test]
    async fn exchange_aborts_chunked_response_once_max_bytes_is_exceeded() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/stream.bin", listener.local_addr().unwrap());
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = vec![0; 4096];
            let _ = socket.read(&mut head).await;
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
                )
                .await
                .unwrap();
            // Send 32-byte chunks; 3 chunks (96 bytes) already exceed max_bytes=64, so the client
            // should return 413 without waiting for the terminating 0-length chunk.
            let chunk = format!("{:x}\r\n{}\r\n", 32, "a".repeat(32));
            for _ in 0..4 {
                if socket.write_all(chunk.as_bytes()).await.is_err() {
                    break;
                }
            }
            let _ = done_rx.await;
        });
        let http = NativeHttp::new(Duration::from_secs(2), 64).unwrap();
        let answer = http
            .exchange(&Request::binary_get(&url), None, &mut false)
            .await
            .unwrap();
        assert_eq!(answer.status, 413);
        let _ = done_tx.send(());
        let _ = server.await;
    }
}
