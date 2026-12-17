use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use futures_util::future::join_all;
use serde_json::{Value, json};

use crate::app::{App, is_on_origin};
use crate::request::{ApiResponse, Method, Request};
use crate::scope::Scope;
use crate::session::Session;
use crate::trace::{Phase, TimedConnectLayer, TimedResolver, current};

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

/// Sends requests from Rust; the app tab is asked only for an access token, which stays in memory until shortly before it expires.
pub(crate) struct NativeHttp {
    client: reqwest::Client,
    tokens: Mutex<HashMap<TokenKey, HeldToken>>,
    /// One lookup per scope at a time: callers that miss together share its answer.
    lookups: Mutex<HashMap<TokenKey, Arc<tokio::sync::Mutex<()>>>>,
    /// When a scope's last lookup failed, and whether it was forced: callers that queued behind
    /// it share the failure instead of each running a full lookup in turn.
    failed: Mutex<HashMap<TokenKey, (Instant, bool)>>,
    max_bytes: u64,
}

impl NativeHttp {
    pub(crate) fn new(timeout: Duration, max_bytes: u64) -> Option<Self> {
        ensure_crypto_provider();
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .dns_resolver(std::sync::Arc::new(TimedResolver))
            .connector_layer(TimedConnectLayer)
            .build()
            .ok()?;
        Some(NativeHttp {
            client,
            tokens: Mutex::new(HashMap::new()),
            lookups: Mutex::new(HashMap::new()),
            failed: Mutex::new(HashMap::new()),
            max_bytes,
        })
    }

    pub(crate) fn forget(&self, scope: &Scope) {
        self.tokens
            .lock()
            .expect("token lock")
            .remove(&TokenKey::of(scope));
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
        shared_failure: impl FnOnce() -> E,
    ) -> Result<(App, String), E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<(App, String), E>>,
    {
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
        let failed_while_queued = self
            .failed
            .lock()
            .expect("failure lock")
            .get(&TokenKey::of(scope))
            .is_some_and(|&(at, forced)| at >= asked && (forced || !force_refresh));
        if failed_while_queued {
            trace_token("token lookup ahead failed");
            return Err(shared_failure());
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
                self.failed
                    .lock()
                    .expect("failure lock")
                    .insert(TokenKey::of(scope), (Instant::now(), force_refresh));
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
                .run_with_token(app, scope, TOKEN_BODY, &json!({}), force_refresh)
                .await?;
            match value {
                Value::String(token) => Ok((app, token)),
                _ => Err(crate::error::Error::Cdp("token lookup gave no text".into())),
            }
        };
        let shared_failure = || crate::error::Error::NoFreshToken {
            scope: scope.to_string(),
            detail: " (the lookup just before failed)".into(),
        };
        let (_, token) = self
            .single_flight(scope, force_refresh, margin, lookup, shared_failure)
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
        if let Some(trace) = current() {
            trace.set_phase(Phase::Answer);
        }
        let mut answers = Vec::with_capacity(requests.len());
        for chunk in requests.chunks(CONCURRENCY) {
            let mut pending = Vec::with_capacity(chunk.len());
            for request in chunk {
                pending.push(self.execute(request, credential.as_ref()));
            }
            answers.extend(join_all(pending).await);
        }
        if answers.iter().any(|answer| answer.status == 401) {
            self.forget(scope);
        }
        Some(answers)
    }

    async fn token(
        &self,
        session: &Session,
        scope: &Scope,
        force_refresh: bool,
    ) -> Option<(App, String)> {
        let margin = session.config.refresh_margin;
        let lookup = move || async move {
            let started = tokio::time::Instant::now();
            for app in session.config.apps.iter().copied() {
                let Ok(Value::String(token)) = session
                    .run_with_token(app, scope, TOKEN_BODY, &json!({}), force_refresh)
                    .await
                else {
                    continue;
                };
                let how = if force_refresh {
                    "token refreshed (forced) in"
                } else {
                    "token from page in"
                };
                trace_token(&format!("{how} {} ms", started.elapsed().as_millis()));
                return Ok((app, token));
            }
            trace_token(&format!(
                "no native token after {} ms",
                started.elapsed().as_millis()
            ));
            Err(())
        };
        // A token without a readable expiry is a lookup that worked, so it is not shared as a
        // failure, but it is not held either, and the page path sends the requests instead.
        self.single_flight(scope, force_refresh, margin, lookup, || ())
            .await
            .ok()
            .filter(|(_, token)| usable_until(token, margin).is_some())
    }

    async fn execute(&self, request: &Request, credential: Option<&(App, String)>) -> ApiResponse {
        match self.exchange(request, credential).await {
            Ok(response) => response,
            Err(error) => ApiResponse {
                status: 0,
                body: Value::String(error.without_url().to_string()),
                retry_after: None,
            },
        }
    }

    async fn exchange(
        &self,
        request: &Request,
        credential: Option<&(App, String)>,
    ) -> reqwest::Result<ApiResponse> {
        let mut builder = self.client.request(method(request.method), &request.url);
        let mut has_content_type = false;
        for (name, value) in &request.headers {
            has_content_type |= name.eq_ignore_ascii_case("content-type");
            builder = builder.header(name, value);
        }
        if let Some((app, token)) = credential.filter(|_| !request.anonymous) {
            builder = builder
                .bearer_auth(token)
                .header("Origin", app.origins()[0]);
        }
        if let Some(encoded) = &request.body_base64 {
            builder = builder.body(STANDARD.decode(encoded).unwrap_or_default());
        } else if let Some(body) = &request.body {
            if !has_content_type {
                builder = builder.header("Content-Type", "application/json");
            }
            builder = builder.body(body.to_string());
        } else if request.method != Method::Get {
            // Some Teams fronts answer a bodyless DELETE or POST with 411 Length Required.
            builder = builder.header(reqwest::header::CONTENT_LENGTH, 0);
        }
        let mut response = builder.send().await?;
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
        let bytes = match read_bounded(&mut response, self.max_bytes).await? {
            Ok(bytes) => bytes,
            Err(size) => {
                return Ok(too_large(size, self.max_bytes));
            }
        };
        let text = String::from_utf8(bytes)
            .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
        let mut body = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        };
        if let Some(location) = location {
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

fn method(method: Method) -> reqwest::Method {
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

    fn token_expiring_at(exp: u64) -> String {
        format!(
            "e30.{}.sig",
            URL_SAFE_NO_PAD.encode(format!("{{\"exp\":{exp}}}"))
        )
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
        let answer = http.exchange(&Request::delete(&url), None).await.unwrap();
        assert_eq!(answer.status, 200);
        assert!(server.await.unwrap().contains("content-length: 0"));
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
            .exchange(&Request::binary_get(&url), None)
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
            .exchange(&Request::binary_get(&url), None)
            .await
            .unwrap();
        assert_eq!(answer.status, 413);
        let _ = done_tx.send(());
        let _ = server.await;
    }
}
