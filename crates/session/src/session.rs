use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Weak};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::time::{Instant, sleep};

use crate::app::App;
use crate::error::{Error, Result};
use crate::events::{CallReason, TabControl};
use crate::extensions::Extensions;
use crate::native::NativeHttp;
use crate::personal_account::OS_SSO_TOOK_PERSONAL_ACCOUNT;
use crate::request::{ApiResponse, Method, Outcome, Request, WireRequest, WireResult};
use crate::scope::Scope;
use crate::trace::{self, Phase, RequestTrace, seconds};
use crate::transport::{CdpTransport, Transport};
use crate::trusted_url::may_carry_credentials;

pub const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:9222";
/// Detail of the [`Error::LoginRequired`] a revoked personal session returns.
pub const PERSONAL_SESSION_WITHDRAWN: &str =
    "the personal session no longer matches the expected account";
pub const UNSEAL_SCRIPT: &str = include_str!("../assets/unseal.js");
/// Page function: `[key, entry]` of everything in localStorage, with the sealed entries opened.
pub static TOKEN_CACHE_SCRIPT: LazyLock<String> =
    LazyLock::new(|| include_str!("../assets/token_cache.js").replace("__UNSEAL__", UNSEAL_SCRIPT));
/// Page function: true when Teams web asks the active account to sign in again.
pub const ASKS_FOR_SIGN_IN_SCRIPT: &str = include_str!("../assets/asks_for_sign_in.js");
pub(crate) static FETCH_SCRIPT: LazyLock<String> = LazyLock::new(|| {
    include_str!("../assets/fetch.js")
        .replace("__UNSEAL__", UNSEAL_SCRIPT)
        .replace("__ASKS_FOR_SIGN_IN__", ASKS_FOR_SIGN_IN_SCRIPT)
});
pub(crate) const NOT_GRANTED_PREFIX: &str = "the app is not granted";
const MAX_DOWNLOAD_BYTES: u64 = 60 * 1024 * 1024;
const DEFAULT_CONCURRENCY: usize = 6;
/// How long a call waits for the app tab to finish loading. The network decides that, not the browser.
const LOADING_DOCUMENT_LIMIT: Duration = Duration::from_secs(10);
const LOADING_DOCUMENT_POLL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub refresh_margin: Duration,
    pub token_wait: Duration,
    /// After a wait for a scope's token times out, further requests for it fail without waiting for this long.
    pub token_cooldown: Duration,
    pub token_poll: Duration,
    /// How long the reloaded tab must stay on the Microsoft sign-in page before a token wait gives
    /// up early. A silent sign-in passes through that page too, e.g. WebView2 signing in with the
    /// Windows account under device-based Conditional Access.
    pub login_page_wait: Duration,
    pub evaluate_timeout: Duration,
    pub max_throttle_retries: usize,
    pub max_retry_wait: Duration,
    pub default_retry_wait: Duration,
    pub unauthorized_reload_wait: Duration,
    pub native_http: bool,
    /// Which Teams surfaces this session attaches to.
    pub apps: &'static [App],
}

impl Default for SessionConfig {
    fn default() -> Self {
        SessionConfig {
            refresh_margin: Duration::from_secs(120),
            token_wait: Duration::from_secs(60),
            token_cooldown: Duration::from_secs(180),
            token_poll: Duration::from_secs(3),
            login_page_wait: Duration::from_secs(15),
            evaluate_timeout: Duration::from_secs(60),
            max_throttle_retries: 3,
            max_retry_wait: Duration::from_secs(30),
            default_retry_wait: Duration::from_secs(2),
            unauthorized_reload_wait: Duration::from_secs(5),
            native_http: false,
            apps: &App::ALL,
        }
    }
}

impl SessionConfig {
    /// Work path: requests go out from Rust unless TEAMS_PAGE_FETCH is set.
    pub fn for_app() -> Self {
        SessionConfig {
            native_http: std::env::var_os("TEAMS_PAGE_FETCH").is_none(),
            apps: &App::ALL,
            ..SessionConfig::default()
        }
    }

    /// Personal Teams Free: page-fetch only, `teams.live.com` tab (ADR 0031).
    pub fn for_personal() -> Self {
        SessionConfig {
            native_http: false,
            apps: &App::PERSONAL,
            ..SessionConfig::default()
        }
    }
}

#[derive(Default)]
struct TokenSearch {
    refresh_error: Option<String>,
    pages: Vec<String>,
    ungranted: HashSet<App>,
}

static NEXT_CACHE_ID: AtomicU64 = AtomicU64::new(1);

fn next_cache_id() -> u64 {
    NEXT_CACHE_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Clone)]
pub struct SessionLifetime(Weak<AtomicU64>);

impl SessionLifetime {
    pub fn ended(&self) -> bool {
        self.0.strong_count() == 0
    }
}

/// Non-owning publication check for already verified local operations.
/// No transport, account or access token is retained by this guard.
#[derive(Clone)]
pub struct SessionEpochGuard {
    epoch: Weak<AtomicU64>,
    revoked: Weak<AtomicBool>,
    expected_epoch: u64,
    cache_id: u64,
}

impl SessionEpochGuard {
    pub fn expected_key(&self) -> (u64, u64) {
        (self.cache_id, self.expected_epoch)
    }
    pub fn is_current(&self) -> bool {
        self.epoch
            .upgrade()
            .is_some_and(|epoch| epoch.load(Ordering::Acquire) == self.expected_epoch)
            && self
                .revoked
                .upgrade()
                .is_some_and(|revoked| !revoked.load(Ordering::SeqCst))
    }
}

#[derive(Clone)]
pub struct Session {
    pub(crate) transport: Arc<dyn Transport>,
    pub(crate) config: SessionConfig,
    tabs: Arc<HashMap<App, Mutex<Option<TabControl>>>>,
    /// Held by a write until it left, also while it waits for the tab to load: a later one must
    /// not overtake it.
    writes: Arc<Mutex<()>>,
    /// How many batches currently retry a 401 and need a forced token refresh.
    force_refresh: Arc<AtomicUsize>,
    /// Scope -> end of the cooldown after a token wait that found nothing.
    no_token_until: Arc<std::sync::Mutex<HashMap<String, Instant>>>,
    /// Scope -> lock held by the one caller that reloads and waits for its token.
    token_waits: Arc<std::sync::Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    native: Option<Arc<NativeHttp>>,
    cache_id: u64,
    cache_epoch: Arc<AtomicU64>,
    tenant: Option<Arc<str>>,
    /// Set when a personal account mismatch withdraws this session. Clones share the flag.
    revoked: Arc<AtomicBool>,
    /// Whether Microsoft ended the login of this session's tenant.
    pub(crate) login_ended: Arc<crate::login_ended::LoginEnded>,
    /// How many calls hold the tab, over all clones.
    holds: Arc<AtomicUsize>,
    extensions: Arc<Extensions>,
}

impl Session {
    pub async fn connect(endpoint: &str) -> Result<Self> {
        Self::connect_with(endpoint, SessionConfig::default()).await
    }

    pub async fn connect_with(endpoint: &str, config: SessionConfig) -> Result<Self> {
        Self::with_transport(Arc::new(CdpTransport::new(endpoint)), config).await
    }

    pub fn transport(&self) -> Arc<dyn Transport> {
        self.transport.clone()
    }

    pub async fn with_transport(
        transport: Arc<dyn Transport>,
        config: SessionConfig,
    ) -> Result<Self> {
        transport.check().await?;
        Ok(Session {
            native: native_http(&config),
            cache_id: next_cache_id(),
            cache_epoch: Arc::new(AtomicU64::new(0)),
            tenant: None,
            transport,
            tabs: Self::page_connections(&config),
            writes: Arc::default(),
            config,
            force_refresh: Arc::new(AtomicUsize::new(0)),
            no_token_until: Arc::default(),
            token_waits: Arc::default(),
            revoked: Arc::new(AtomicBool::new(false)),
            login_ended: Arc::default(),
            holds: Arc::default(),
            extensions: Arc::default(),
        })
    }

    /// Stops further page work through this session and its clones after a personal account mismatch.
    pub fn revoke(&self) {
        self.revoked.store(true, Ordering::SeqCst);
    }

    pub fn is_revoked(&self) -> bool {
        self.revoked.load(Ordering::SeqCst)
    }

    pub(crate) fn ensure_live(&self) -> Result<()> {
        if self.is_revoked() {
            Err(Error::LoginRequired(PERSONAL_SESSION_WITHDRAWN.into()))
        } else {
            Ok(())
        }
    }

    /// The personal path runs its own app set, so the queue follows the config.
    fn page_connections(config: &SessionConfig) -> Arc<HashMap<App, Mutex<Option<TabControl>>>> {
        Arc::new(
            config
                .apps
                .iter()
                .copied()
                .map(|app| (app, Mutex::new(None)))
                .collect(),
        )
    }

    /// Opens independent command connections to the same signed-in pages, on first use.
    /// Clones of the returned session share its queue and still serialize with each other.
    pub fn with_independent_page_queue(&self) -> Session {
        Session {
            tabs: Self::page_connections(&self.config),
            writes: Arc::default(),
            ..self.clone()
        }
    }

    /// The same browser session with tokens for `tenant_id`, e.g. a tenant the account is a guest in.
    /// Tokens are held apart from the home tenant's, so both can run side by side.
    pub fn in_tenant(&self, tenant_id: &str) -> Session {
        Session {
            native: native_http(&self.config),
            cache_id: next_cache_id(),
            cache_epoch: Arc::new(AtomicU64::new(0)),
            force_refresh: Arc::new(AtomicUsize::new(0)),
            no_token_until: Arc::default(),
            token_waits: Arc::default(),
            login_ended: Arc::default(),
            tenant: Some(tenant_id.to_ascii_lowercase().into()),
            extensions: Arc::default(),
            ..self.clone()
        }
    }

    /// The tenant set with [`Session::in_tenant`]; `None` is the account's home tenant.
    pub fn tenant(&self) -> Option<&str> {
        self.tenant.as_deref()
    }

    /// Whether this session sends eligible work requests from Rust ([`SessionConfig::native_http`]).
    pub fn is_native(&self) -> bool {
        self.native.is_some()
    }

    /// Open a strict direct Graph v1.0 content response in this original
    /// session. Caller must first verify exact drive/item identity and size.
    /// No redirect/fallback or alternate audience; older tenant behavior
    /// fails closed rather than forwarding a bearer to a signed URL.
    pub async fn open_library_content_once(
        &self,
        expected_key: (u64, u64),
        drive: &str,
        item: &str,
        expected_size: u64,
        stopped: &AtomicBool,
    ) -> std::result::Result<crate::GraphContentRead, crate::GraphContentError> {
        use crate::strict_content::{self, GraphContentError};
        if !strict_content::current(self, expected_key, stopped) {
            return Err(GraphContentError::Stopped);
        }
        if !strict_content::path_id(drive)
            || !strict_content::path_id(item)
            || expected_size > strict_content::MAX_CONTENT_BYTES
        {
            return Err(GraphContentError::InvalidRequest);
        }
        let native = self.native.as_ref().ok_or(GraphContentError::Unavailable)?;
        if native.is_down(crate::scope::GRAPH) {
            return Err(GraphContentError::Unavailable);
        }
        let client = strict_content::client().ok_or(GraphContentError::Unavailable)?;
        let scope = Scope::graph("Files.ReadWrite");
        let Some((_, token)) = native.token(self, &scope, false).await else {
            return Err(GraphContentError::Unavailable);
        };
        if !strict_content::current(self, expected_key, stopped) {
            return Err(GraphContentError::Stopped);
        }
        strict_content::open(
            client,
            self,
            expected_key,
            drive,
            item,
            expected_size,
            &token,
            stopped,
        )
        .await
    }

    /// Open a direct Graph body, with the documented fresh metadata fallback
    /// only for an authenticated 302. No redirection Location is used. The
    /// immutable verified file identity is checked again for the fallback.
    pub async fn open_verified_library_content_once(
        &self,
        expected_key: (u64, u64),
        file: &crate::VerifiedLibraryFile<'_>,
        stopped: &AtomicBool,
    ) -> std::result::Result<crate::GraphContentRead, crate::GraphContentError> {
        use crate::strict_content::{self, GraphContentError};
        if !strict_content::current(self, expected_key, stopped) {
            return Err(GraphContentError::Stopped);
        }
        if !file.valid() {
            return Err(GraphContentError::InvalidRequest);
        }
        let native = self.native.as_ref().ok_or(GraphContentError::Unavailable)?;
        if native.is_down(crate::scope::GRAPH) {
            return Err(GraphContentError::Unavailable);
        }
        let client = strict_content::client().ok_or(GraphContentError::Unavailable)?;
        let scope = Scope::graph("Files.ReadWrite");
        let Some((_, token)) = native.token(self, &scope, false).await else {
            return Err(GraphContentError::Unavailable);
        };
        if !strict_content::current(self, expected_key, stopped) {
            return Err(GraphContentError::Stopped);
        }
        strict_content::open_verified(client, self, expected_key, file, &token, stopped).await
    }

    /// Read only caller-visible sharing permissions via the original native
    /// Graph session. No raw permission payload, signed URL or error body
    /// leaves the strict projector. No writes, redirect, token fallback or
    /// scope expansion. Direct ordinary file identity is checked before/after.
    pub async fn read_library_access_overview(
        &self,
        expected_key: (u64, u64),
        drive: &str,
        parent: &str,
        item: &str,
        name: &str,
        cancelled: &AtomicBool,
    ) -> std::result::Result<crate::LibraryAccessOverview, crate::AccessOverviewError> {
        use crate::{AccessOverviewError, strict_content, strict_permissions};
        if !strict_content::current(self, expected_key, cancelled) {
            return Err(AccessOverviewError::Stopped);
        }
        if ![drive, parent, item]
            .into_iter()
            .all(strict_content::path_id)
            || parent == item
            || name.trim().is_empty()
            || name.len() > 1024
            || name.chars().any(char::is_control)
        {
            return Err(AccessOverviewError::Changed);
        }
        let native = self
            .native
            .as_ref()
            .ok_or(AccessOverviewError::Unsupported)?;
        if native.is_down(crate::scope::GRAPH) {
            return Err(AccessOverviewError::Unavailable);
        }
        let client = strict_content::client().ok_or(AccessOverviewError::Unavailable)?;
        let deadline = strict_permissions::deadline();
        let scope = Scope::graph("Files.ReadWrite");
        let Some((_, token)) =
            tokio::time::timeout_at(deadline, native.access_overview_token(self, &scope))
                .await
                .map_err(|_| AccessOverviewError::Limit)?
        else {
            return Err(AccessOverviewError::Unavailable);
        };
        if !strict_content::current(self, expected_key, cancelled) {
            return Err(AccessOverviewError::Stopped);
        }
        let result = strict_permissions::read(
            client,
            self,
            expected_key,
            drive,
            parent,
            item,
            name,
            cancelled,
            &token,
            deadline,
        )
        .await;
        if matches!(result, Err(AccessOverviewError::Unauthorized))
            && strict_content::current(self, expected_key, cancelled)
        {
            native.reject_access_overview_token(&scope, &token);
        }
        result
    }

    /// Only Work native sessions may acquire explicit permission mutation evidence.
    pub(crate) fn strict_permission_work(&self) -> bool {
        self.native.is_some() && self.config.apps == crate::App::ALL.as_slice()
    }

    /// Use the existing isolated, silent access lookup. Scope is constructed
    /// solely in the strict module (fixed Graph scopes or a proven SPO origin).
    pub(crate) async fn strict_permission_token(
        &self,
        scope: &Scope,
    ) -> std::result::Result<String, crate::AccessOverviewError> {
        use crate::AccessOverviewError;
        if !self.strict_permission_work() {
            return Err(AccessOverviewError::Unsupported);
        }
        let native = self
            .native
            .as_ref()
            .ok_or(AccessOverviewError::Unsupported)?;
        if native.is_down(scope.resource.as_ref()) {
            return Err(AccessOverviewError::Unavailable);
        }
        match native.access_overview_token(self, scope).await {
            Some((crate::App::Teams, token)) => Ok(token),
            _ => Err(AccessOverviewError::Unavailable),
        }
    }

    /// Remember a rejected exact access credential for the next explicit
    /// lookup; never acquire a token or replay a request here.
    pub(crate) fn reject_strict_permission_token_if_current(
        &self,
        expected_key: (u64, u64),
        cancelled: &AtomicBool,
        scope: &Scope,
        token: &str,
    ) {
        if crate::strict_content::current(self, expected_key, cancelled)
            && self.strict_permission_work()
            && let Some(native) = &self.native
        {
            native.reject_access_overview_token(scope, token);
        }
    }

    /// One exact direct personal grant, with fresh Graph and SPO provenance,
    /// one documented Graph request and independent verification. Never replay.
    pub async fn mutate_library_permission(
        &self,
        expected_key: (u64, u64),
        drive: &str,
        parent: &str,
        item: &str,
        name: &str,
        proof: crate::PermissionMutationProof,
        change: crate::PermissionChange,
        confirm_self: bool,
        cancelled: &AtomicBool,
    ) -> crate::PermissionMutationResult {
        crate::strict_permissions::mutate_permission(
            self,
            expected_key,
            drive,
            parent,
            item,
            name,
            proof,
            change,
            confirm_self,
            cancelled,
        )
        .await
    }

    /// One strictly native Graph metadata request for a selected archive.
    /// The caller owns the original session key and overall deadline;
    /// continuation capabilities are opaque and collection/epoch-bound.
    /// No redirect/replay/fallback, content, new scope, or raw response.
    pub async fn read_archive_metadata(
        &self,
        expected_key: (u64, u64),
        request: &crate::ArchiveMetadataRequest<'_>,
        cancelled: &AtomicBool,
        operation_deadline: tokio::time::Instant,
    ) -> std::result::Result<crate::ArchiveMetadataReply, crate::ArchiveMetadataError> {
        use crate::{
            AccessOverviewError, ArchiveMetadataError, strict_archive_metadata, strict_content,
            strict_permissions,
        };
        if !strict_content::current(self, expected_key, cancelled) {
            return Err(ArchiveMetadataError::Stopped);
        }
        // Validate the fixed endpoint and cursor before credential lookup.
        request
            .url(expected_key)
            .map_err(ArchiveMetadataError::from)?;
        let deadline = operation_deadline.min(strict_permissions::deadline());
        if tokio::time::Instant::now() >= deadline {
            return Err(ArchiveMetadataError::Limit);
        }
        if !self.strict_permission_work() {
            return Err(ArchiveMetadataError::Unsupported);
        }
        let client = strict_content::client().ok_or(ArchiveMetadataError::Unavailable)?;
        let scope = Scope::graph("Files.ReadWrite");
        let token = tokio::time::timeout_at(deadline, self.strict_permission_token(&scope))
            .await
            .map_err(|_| ArchiveMetadataError::Limit)?
            .map_err(ArchiveMetadataError::from)?;
        if !strict_content::current(self, expected_key, cancelled) {
            return Err(ArchiveMetadataError::Stopped);
        }
        let result = strict_archive_metadata::read(
            client,
            self,
            expected_key,
            request,
            cancelled,
            &token,
            deadline,
        )
        .await;
        if matches!(&result, Err(AccessOverviewError::Unauthorized))
            && strict_content::current(self, expected_key, cancelled)
        {
            self.reject_strict_permission_token_if_current(expected_key, cancelled, &scope, &token);
        }
        result.map_err(ArchiveMetadataError::from)
    }

    /// Key shared by clones of the same session/tenant, distinct across [`Session::with_transport`]
    /// and [`Session::in_tenant`], and bumped on [`Session::end_token_cooldowns`] / [`Session::close`].
    pub fn cache_key(&self) -> (u64, u64) {
        (self.cache_id, self.cache_epoch.load(Ordering::Acquire))
    }

    /// Observe the exact current session epoch without retaining the session
    /// or its credentials. The caller must separately check its operation
    /// deadline and user-visible context.
    pub fn epoch_guard(&self, expected: (u64, u64)) -> Option<SessionEpochGuard> {
        if self.cache_key() != expected || self.is_revoked() {
            return None;
        }
        Some(SessionEpochGuard {
            epoch: Arc::downgrade(&self.cache_epoch),
            revoked: Arc::downgrade(&self.revoked),
            expected_epoch: expected.1,
            cache_id: expected.0,
        })
    }

    /// Ends with the last clone of this session, so a cache can drop what it holds for it.
    pub fn lifetime(&self) -> SessionLifetime {
        SessionLifetime(Arc::downgrade(&self.cache_epoch))
    }

    /// State another crate keeps for this session, one value per type: clones share it, a session
    /// in another tenant starts with its own.
    pub fn extension<T: Default + Send + Sync + 'static>(&self) -> Arc<T> {
        self.extensions.get_or_default()
    }

    pub async fn request(
        &self,
        method: Method,
        url: &str,
        scope: &Scope,
        body: Option<Value>,
    ) -> Result<ApiResponse> {
        let request = Request {
            method,
            body,
            ..Request::get(url)
        };
        self.send(request, scope).await
    }

    pub async fn send(&self, request: Request, scope: &Scope) -> Result<ApiResponse> {
        let url = request.url.clone();
        let response = self.batch(&[request], scope).await?.remove(0);
        if !response.is_success() {
            return Err(Error::api(response.status, &url, response.body));
        }
        Ok(response)
    }

    /// Requests with credentials to a host outside [`crate::trusted_url::MICROSOFT_HOSTS`] answer status 0 and are never sent.
    /// An anonymous request that carries a body token is refused the same way: the host check is
    /// skipped for anonymous requests, and the page inserts each body token whatever the host is.
    /// So is a request whose token placeholder does not occur exactly once
    /// ([`Request::token_placeholders_unambiguous`]).
    pub async fn batch(&self, requests: &[Request], scope: &Scope) -> Result<Vec<ApiResponse>> {
        self.batch_with(requests, scope, None).await
    }

    /// [`Session::batch`] that writes each attempt, token fetch, new connection and wait to `trace`.
    pub async fn batch_traced(
        &self,
        requests: &[Request],
        scope: &Scope,
        trace: &RequestTrace,
    ) -> Result<Vec<ApiResponse>> {
        self.batch_with(requests, scope, Some(trace)).await
    }

    async fn batch_with(
        &self,
        requests: &[Request],
        scope: &Scope,
        trace: Option<&RequestTrace>,
    ) -> Result<Vec<ApiResponse>> {
        self.ensure_live()?;
        let mut results: Vec<Option<ApiResponse>> = vec![None; requests.len()];
        let mut pending: Vec<usize> = Vec::with_capacity(requests.len());
        for (index, request) in requests.iter().enumerate() {
            // Anonymous skips the host check, so it may only stay anonymous while no token rides in the body or headers.
            let has_auth_header = request
                .headers
                .iter()
                .any(|(name, _)| crate::native::is_credential_header(name));
            let allowed = if request.anonymous {
                request.body_tokens.is_empty()
                    && (!has_auth_header || may_carry_credentials(&request.url))
            } else {
                may_carry_credentials(&request.url)
            };
            if !request.token_placeholders_unambiguous() {
                results[index] = Some(refused_ambiguous_placeholder());
            } else if allowed {
                pending.push(index);
            } else {
                results[index] = Some(refused_untrusted_host());
            }
        }
        // A batch dropped during the reload wait must not leave every later request refreshing its token.
        let mut forced = ForcedRefresh::new(&self.force_refresh);
        let cancellation = trace.map(RequestTrace::cancellation);
        for attempt in 0..=self.config.max_throttle_retries {
            if pending.is_empty() {
                break;
            }
            let batch: Vec<&Request> = pending.iter().map(|&index| &requests[index]).collect();
            for request in &batch {
                crate::request_count::note(&request.url);
            }
            if let Some(trace) = trace {
                trace.begin(attempt + 1);
            }
            let outcome = trace::attempt(trace, self.run_with_fresh_token(&batch, scope)).await;
            let (answers, path) = match outcome {
                Ok(done) => done,
                Err(error) => {
                    if let Some(trace) = trace {
                        trace.failed();
                    }
                    if let Some(cancellation) = cancellation {
                        cancellation.done();
                    }
                    return Err(error);
                }
            };
            if let Some(trace) = trace {
                let statuses: Vec<u16> = answers.iter().map(|answer| answer.status).collect();
                trace.finish(&statuses, path == Path::Page);
                trace.set_phase(Phase::RetryWait);
            }
            // Only non-anonymous 401s reflect a stale AAD bearer managed by Session;
            // anonymous requests (such as AMS with skype_token) handle their own 401 retry.
            let unauthorized_first_try = attempt == 0
                && pending.iter().zip(&answers).any(|(&index, answer)| {
                    !requests[index].anonymous && answer.asks_for_a_new_token()
                });
            if unauthorized_first_try {
                let reload = reload_helps(scope)
                    && pending.iter().zip(&answers).any(|(&index, answer)| {
                        !requests[index].anonymous && answer.asks_for_a_reload()
                    });
                log::info!(
                    "session: 401 from {} ({}), {}",
                    unauthorized_places(&batch, &answers),
                    if path == Path::Page { "page" } else { "native" },
                    if reload {
                        "reloading the tabs"
                    } else {
                        "new token only"
                    }
                );
                // A CAE-revoked token stays unexpired in the app cache, so only a refresh-token grant replaces it.
                forced.arm();
                if reload {
                    if let Some(trace) = trace {
                        trace.record(format!(
                            "401: reload + {} s",
                            seconds(self.config.unauthorized_reload_wait)
                        ));
                    }
                    self.reload_all().await;
                    sleep(self.config.unauthorized_reload_wait).await;
                    self.drop_all().await;
                }
            }
            let mut retry = Vec::new();
            let mut throttled_any = false;
            for (&index, answer) in pending.iter().zip(answers) {
                throttled_any |= answer.status == 429;
                let throttled = answer.status == 429
                    || (attempt == 0
                        && !requests[index].anonymous
                        && answer.asks_for_a_new_token());
                results[index] = Some(answer);
                if throttled {
                    retry.push(index);
                }
            }
            if !unauthorized_first_try {
                forced.release();
            }
            if retry.is_empty() || attempt == self.config.max_throttle_retries {
                break;
            }
            let wait = retry
                .iter()
                .filter_map(|&index| results[index].as_ref())
                .map(|answer| {
                    retry_wait(
                        answer.retry_after.as_deref(),
                        self.config.default_retry_wait,
                    )
                })
                .max()
                .unwrap_or_default()
                .min(self.config.max_retry_wait);
            if let Some(trace) = trace {
                let why = if throttled_any {
                    "429: wait"
                } else {
                    "retry wait"
                };
                trace.record(format!("{why} {} s", seconds(wait)));
            }
            sleep(wait).await;
            pending = retry;
        }
        if let Some(cancellation) = cancellation {
            cancellation.done();
        }
        Ok(results.into_iter().flatten().collect())
    }

    /// An access token for `scope` from `app`'s tab. With native requests on, it is held in Rust
    /// until shortly before it expires, and callers that miss together share one lookup.
    pub async fn access_token(
        &self,
        app: App,
        scope: &Scope,
        force_refresh: bool,
    ) -> Result<String> {
        if let Some(native) = &self.native {
            return native.token_in(self, app, scope, force_refresh).await;
        }
        match self
            .run_with_token(
                app,
                scope,
                crate::native::TOKEN_BODY,
                &json!({}),
                force_refresh,
                false,
            )
            .await?
        {
            Value::String(token) => Ok(token),
            _ => Err(Error::Cdp("token lookup gave no text".into())),
        }
    }

    /// Keeps the app tab where it is until the guard drops, e.g. for the length of a call.
    pub fn hold_tab(&self, app: App) -> TabHold {
        self.holds.fetch_add(1, Ordering::SeqCst);
        self.transport.hold(app, true);
        TabHold {
            transport: self.transport.clone(),
            app,
            holds: self.holds.clone(),
        }
    }

    pub async fn close(&self) {
        self.cache_epoch.fetch_add(1, Ordering::AcqRel);
        self.drop_all().await;
    }

    async fn run_with_fresh_token(
        &self,
        requests: &[&Request],
        scope: &Scope,
    ) -> Result<(Vec<ApiResponse>, Path)> {
        let results = self.find_token_and_run(requests, scope).await?;
        self.no_token_until
            .lock()
            .unwrap()
            .remove(&scope.to_string());
        Ok(results)
    }

    /// Lets the next request for every scope wait for a token again, e.g. right after sign-in.
    /// What Microsoft refused before then says nothing about the new login.
    pub fn end_token_cooldowns(&self) {
        self.cache_epoch.fetch_add(1, Ordering::AcqRel);
        self.no_token_until.lock().unwrap().clear();
        self.login_ended.clear();
    }

    async fn find_token_and_run(
        &self,
        requests: &[&Request],
        scope: &Scope,
    ) -> Result<(Vec<ApiResponse>, Path)> {
        self.ensure_live()?;
        if let Some(native) = &self.native
            && !requests.iter().any(|request| native.is_down(&request.url))
            && let Some(mut results) = native
                .run(
                    self,
                    requests,
                    scope,
                    self.force_refresh.load(Ordering::SeqCst) > 0,
                )
                .await
        {
            let failed: Vec<usize> = (0..results.len())
                .filter(|&i| crate::native::page_may_retry(requests[i], &results[i]))
                .collect();
            if failed.is_empty() {
                return Ok((results, Path::Native));
            }
            // direct did not get trough (a page in a other network can, behind a proxy), so the page sends it again
            let again: Vec<&Request> = failed.iter().map(|&i| requests[i]).collect();
            let mut search = TokenSearch::default();
            match self.run_in_any_tab(&again, scope, &mut search).await {
                Ok(Some(answers)) => {
                    for (index, answer) in failed.into_iter().zip(answers) {
                        results[index] = answer;
                    }
                    return Ok((results, Path::Page));
                }
                // the page may have sent the write before its tab was lost, the caller must know
                Err(error @ Error::WriteInterrupted(_)) => return Err(error),
                Ok(None) | Err(_) => return Ok((results, Path::Native)),
            }
        }
        if let Some(trace) = trace::current() {
            trace.set_phase(Phase::Page);
        }
        let mut search = TokenSearch::default();
        if let Some(results) = self.run_in_any_tab(requests, scope, &mut search).await? {
            return Ok((results, Path::Page));
        }
        if search.ungranted.len() == self.config.apps.len() {
            return Err(Error::LoginRequired(format!(
                "the Teams web app is not granted {scope}"
            )));
        }
        // A consumer account refusal is permanent. Reloading the tab would spin the sign-in page.
        // Neither does a reload sign in the account the cache belongs to.
        if let Some(reason) = &search.refresh_error
            && (crate::is_consumer_token_refused(reason) || crate::error::is_other_account(reason))
        {
            return Err(Error::NoFreshToken {
                scope: scope.to_string(),
                detail: format!(" (token refresh failed in {reason})"),
            });
        }
        self.check_os_sso_account()?;
        // A guest tenant's refusal does not heal by waiting, and a reload would reload the home org's tabs.
        let refused_guest = self.tenant().is_some()
            && search
                .refresh_error
                .as_deref()
                .is_some_and(crate::error::is_refusal);
        if !refused_guest {
            // One caller per scope reloads and waits; the rest queue here, then see its result or the cooldown.
            let turn = self
                .token_waits
                .lock()
                .unwrap()
                .entry(scope.to_string())
                .or_default()
                .clone();
            let _turn = match turn.try_lock() {
                Ok(turn) => turn,
                Err(_) => {
                    if let Some(trace) = trace::current() {
                        trace.set_phase(Phase::TokenQueue);
                    }
                    let turn = turn.lock().await;
                    if let Some(trace) = trace::current() {
                        trace.set_phase(Phase::Page);
                    }
                    // The caller ahead of us may have found the token.
                    if let Some(results) = self.run_in_any_tab(requests, scope, &mut search).await?
                    {
                        return Ok((results, Path::Page));
                    }
                    turn
                }
            };
            let cooling_down = self
                .no_token_until
                .lock()
                .unwrap()
                .get(&scope.to_string())
                .is_some_and(|until| Instant::now() < *until);
            if !cooling_down {
                if let Some(trace) = trace::current() {
                    trace.set_phase(Phase::TokenReload);
                }
                self.reload_all().await;
                let deadline = Instant::now() + self.config.token_wait;
                let mut refusals = 0;
                let mut on_login_page_since: Option<Instant> = None;
                while Instant::now() < deadline {
                    sleep(self.config.token_poll).await;
                    self.drop_all().await;
                    let mut round = TokenSearch::default();
                    let found = self.run_in_any_tab(requests, scope, &mut round).await?;
                    if let Some(results) = found {
                        return Ok((results, Path::Page));
                    }
                    self.check_os_sso_account()?;
                    if let Some(reason) = &round.refresh_error {
                        keep_refresh_error(&mut search.refresh_error, reason);
                    }
                    // Each app keeps its latest line, as when a single search runs on.
                    for line in round.pages {
                        let app = line.split_once(':').map_or(line.as_str(), |(app, _)| app);
                        let prefix = format!("{app}:");
                        search.pages.retain(|seen| !seen.starts_with(&prefix));
                        search.pages.push(line);
                    }
                    // The reloaded page already tried its silent renewal: waiting out the rest of
                    // token_wait cannot help once it refuses twice in a row, a clear answer, or
                    // stays on the sign-in page for login_page_wait. A reload can pass through
                    // the sign-in page and come back signed in by itself, so that is timed.
                    let refused = round
                        .refresh_error
                        .as_deref()
                        .is_some_and(crate::error::is_refusal);
                    refusals = if refused { refusals + 1 } else { 0 };
                    let login_pending = self
                        .transport
                        .diagnose(self.config.apps)
                        .await
                        .is_ok_and(|diagnosis| diagnosis.login_pending);
                    on_login_page_since = if login_pending {
                        Some(on_login_page_since.unwrap_or_else(Instant::now))
                    } else {
                        None
                    };
                    let stuck_on_login_page = on_login_page_since
                        .is_some_and(|since| since.elapsed() >= self.config.login_page_wait);
                    if refusals >= 2 || stuck_on_login_page {
                        break;
                    }
                }
                self.no_token_until.lock().unwrap().insert(
                    scope.to_string(),
                    Instant::now() + self.config.token_cooldown,
                );
            }
        }
        let diagnosis = self.transport.diagnose(self.config.apps).await?;
        if diagnosis.login_pending {
            return Err(Error::LoginRequired(crate::error::SIGN_IN_PENDING.into()));
        }
        if !diagnosis.app_tab_open {
            return Err(Error::NoAppTab);
        }
        let mut detail = search
            .refresh_error
            .map(|reason| format!(" (token refresh failed in {reason})"))
            .unwrap_or_default();
        if !search.pages.is_empty() {
            detail.push_str(&format!(" [{}]", search.pages.join("; ")));
        }
        Err(Error::NoFreshToken {
            scope: scope.to_string(),
            detail,
        })
    }

    /// Waiting cannot turn the personal account the OS picked into the work account.
    fn check_os_sso_account(&self) -> Result<()> {
        if self.transport.os_sso_took_personal_account() {
            return Err(Error::LoginRequired(OS_SSO_TOOK_PERSONAL_ACCOUNT.into()));
        }
        Ok(())
    }

    async fn run_in_any_tab(
        &self,
        requests: &[&Request],
        scope: &Scope,
        search: &mut TokenSearch,
    ) -> Result<Option<Vec<ApiResponse>>> {
        self.ensure_live()?;
        let payload = self.payload(requests, scope);
        let expression = format!("({})({payload})", FETCH_SCRIPT.as_str());
        let has_write = requests.iter().any(|request| request.method != Method::Get);
        for app in self.config.apps.iter().copied() {
            let outcome = match self
                .evaluate_in_allowing(app, &expression, Duration::ZERO, has_write)
                .await
            {
                Ok(Some(value)) => value,
                Ok(None) => continue,
                Err(error) => {
                    if has_write {
                        return Err(error);
                    }
                    self.ensure_live()?;
                    continue;
                }
            };
            let outcome: Outcome = serde_json::from_value(outcome).map_err(|error| {
                let detail = format!("unexpected page answer: {error}");
                if has_write {
                    Error::WriteInterrupted(detail)
                } else {
                    Error::Cdp(detail)
                }
            })?;
            if let Some(results) = outcome.results {
                self.login_ended.token_works(&scope.to_string());
                return Ok(Some(results.into_iter().map(WireResult::into).collect()));
            }
            if let Some(page) = &outcome.page {
                let line = format!("{app}: {page}");
                search
                    .pages
                    .retain(|seen| !seen.starts_with(&format!("{app}:")));
                search.pages.push(line);
            }
            if let Some(reason) = outcome.refresh_error {
                self.login_ended.token_refused(&scope.to_string(), &reason);
                if reason.starts_with(NOT_GRANTED_PREFIX) {
                    search.ungranted.insert(app);
                }
                keep_refresh_error(&mut search.refresh_error, &format!("{app}: {reason}"));
            }
        }
        Ok(None)
    }

    fn payload(&self, requests: &[&Request], scope: &Scope) -> String {
        let wire: Vec<WireRequest> = requests.iter().map(|&request| request.into()).collect();
        json!({
            "requests": wire,
            "resource": scope.resource,
            "scope": scope.name,
            "nestedApp": scope.nested_app_json(),
            "marginMs": self.config.refresh_margin.as_millis() as u64,
            "concurrency": DEFAULT_CONCURRENCY,
            "maxBytes": MAX_DOWNLOAD_BYTES,
            "forceRefresh": self.force_refresh.load(Ordering::SeqCst) > 0,
            "tenant": self.tenant(),
            "expectedUser": self.transport.expected_user(),
        })
        .to_string()
    }

    /// Runs one CDP method in the app tab, opening the tab when needed.
    pub(crate) async fn cdp_in(
        &self,
        app: App,
        method: &str,
        params: Value,
    ) -> Result<Option<Value>> {
        let Some(tab) = self.tabs.get(&app) else {
            return Ok(None);
        };
        let mut slot = tab.lock().await;
        if slot.is_none() {
            let Some((control, _)) = self.transport.open(app, false).await? else {
                return Ok(None);
            };
            *slot = Some(control);
        }
        let control = slot.as_ref().expect("connection set above");
        let mut outcome = control.call(method, params.clone()).await;
        if outcome.is_err() {
            *slot = None;
            // The tab died with a sleeping browser. Open again (which wakes it) and retry once.
            if let Some((control, _)) = self.transport.open(app, false).await? {
                outcome = control.call(method, params).await;
                if outcome.is_ok() {
                    *slot = Some(control);
                }
            }
        }
        outcome.map(Some)
    }

    pub fn shows_sign_in_itself(&self) -> bool {
        self.transport.shows_sign_in_itself()
    }

    /// Whether [`Session::persist_msal_key`] can run on this transport.
    pub fn can_persist_msal_key(&self) -> bool {
        self.transport.supports_cookie_storage()
    }

    /// Gives MSAL's session-cookie cache key an expiry so the next start can still read the token
    /// cache. Works over CDP for WebView2 and a managed Chrome session, and over BiDi for Firefox
    /// through the `storage` module.
    pub async fn persist_msal_key(&self) -> Result<bool> {
        if !self.can_persist_msal_key() || self.transport.resting() {
            return Ok(false);
        }
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        for app in self.config.apps.iter().copied() {
            let Some(cookies) = self.cdp_in(app, "Storage.getCookies", json!({})).await? else {
                continue;
            };
            let Some(params) = crate::msal_key::persisted_key_cookies(&cookies, now_secs) else {
                continue;
            };
            if self
                .cdp_in(app, "Storage.setCookies", params)
                .await?
                .is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Removes a login that Teams web says is dead and loads Teams again, so the page itself
    /// goes to the Microsoft sign-in. For a browser without a sign-in window of its own to open.
    pub async fn forget_dead_sign_in(&self) -> Result<bool> {
        // the page goes away with it, and a call still needs it
        if self.holds.load(Ordering::SeqCst) > 0 {
            return Ok(false);
        }
        let script = crate::forget_sign_in_script(crate::AfterForget::Teams);
        let answer = self
            .evaluate_in_allowing(App::Teams, &script, Duration::ZERO, true)
            .await?;
        Ok(answer == Some(Value::Bool(true)))
    }

    /// How long Microsoft has refused every new token of this login, `None` for a working one.
    pub fn login_ended_for(&self) -> Option<Duration> {
        self.login_ended.lasted()
    }

    /// Ends a login that Microsoft no longer renews, so Teams goes to the Microsoft sign-in.
    /// `false` when it could not, such as during a call.
    pub async fn sign_in_again(&self) -> Result<bool> {
        if self.holds.load(Ordering::SeqCst) > 0 {
            return Ok(false);
        }
        let script = crate::sign_in_again_script();
        let answer = self
            .evaluate_in_allowing(App::Teams, &script, Duration::ZERO, true)
            .await?;
        let left = answer == Some(Value::Bool(true));
        if left {
            self.login_ended.clear();
        }
        Ok(left)
    }

    pub(crate) async fn evaluate_in_allowing(
        &self,
        app: App,
        expression: &str,
        extra: Duration,
        has_write: bool,
    ) -> Result<Option<Value>> {
        self.evaluate_in_allowing_with_reason(app, expression, extra, has_write, CallReason::Normal)
            .await
    }

    /// A browser that just started lists the tab under its Teams URL while the tab still holds
    /// `about:blank`, which has no storage access. The script fails there before it sends
    /// anything, so a write is safe to run again too.
    pub(crate) async fn evaluate_in_allowing_with_reason(
        &self,
        app: App,
        expression: &str,
        extra: Duration,
        has_write: bool,
        reason: CallReason,
    ) -> Result<Option<Value>> {
        let deadline = Instant::now() + LOADING_DOCUMENT_LIMIT;
        let _turn = if has_write {
            Some(self.writes.lock().await)
        } else {
            None
        };
        loop {
            let outcome = self
                .evaluate_once(app, expression, extra, has_write, reason)
                .await;
            match outcome {
                Err(error) if error.is_loading_document_denial() && Instant::now() < deadline => {
                    if self.shows_error_page(app, reason).await {
                        return Err(error);
                    }
                    sleep(LOADING_DOCUMENT_POLL).await;
                }
                outcome => return outcome,
            }
        }
    }

    /// The browser's own page for a failed load refuses storage too, until something reloads the tab.
    async fn shows_error_page(&self, app: App, reason: CallReason) -> bool {
        let url = self
            .evaluate_once(app, "document.URL", Duration::ZERO, false, reason)
            .await;
        matches!(url, Ok(Some(Value::String(url))) if url.starts_with("chrome-error:"))
    }

    async fn evaluate_once(
        &self,
        app: App,
        expression: &str,
        extra: Duration,
        has_write: bool,
        reason: CallReason,
    ) -> Result<Option<Value>> {
        let Some(tab) = self.tabs.get(&app) else {
            return Ok(None);
        };
        let mut slot = tab.lock().await;
        let lease = self.transport.lease_page(app).await;
        // Recheck after the queue wait: a revoke can land while this call is blocked.
        self.ensure_live()?;
        // Sleep stops the browser but leaves this connection. Drop it so the next call opens
        // again, which wakes the browser, instead of writing into a dead tab.
        if self.transport.resting() {
            *slot = None;
        }
        if slot.is_none() {
            let Some((control, _)) = self.transport.open(app, false).await? else {
                // A revoke during open must stay LoginRequired, not look like a missing tab.
                self.ensure_live()?;
                return Ok(None);
            };
            *slot = Some(control);
        }
        self.ensure_live()?;
        let control = slot.as_ref().expect("connection set above");
        let mut outcome = control
            .evaluate_request_with_reason(
                expression,
                self.config.evaluate_timeout + extra,
                has_write,
                lease,
                reason,
            )
            .await;
        if let Err(error) = &outcome {
            let still_loading = error.is_loading_document_denial();
            *slot = None;
            // A write that already left must not run twice. A read can reopen: after sleep the
            // old tab connection is dead, and the reopen wakes the browser on the park page.
            if !has_write && !still_loading {
                // A revoke during the first read must stay LoginRequired, not retry on a new tab.
                self.ensure_live()?;
                let lease = self.transport.lease_page(app).await;
                self.ensure_live()?;
                match self.transport.open(app, false).await {
                    Ok(Some((control, _))) => {
                        self.ensure_live()?;
                        outcome = control
                            .evaluate_request_with_reason(
                                expression,
                                self.config.evaluate_timeout + extra,
                                has_write,
                                lease,
                                reason,
                            )
                            .await;
                        if outcome.is_ok() {
                            *slot = Some(control);
                        }
                    }
                    Ok(None) => {
                        self.ensure_live()?;
                    }
                    Err(error) => {
                        self.ensure_live()?;
                        return Err(error);
                    }
                }
            }
        }
        outcome.map(Some)
    }

    async fn drop_connection(&self, app: App) {
        if let Some(tab) = self.tabs.get(&app) {
            *tab.lock().await = None;
        }
    }

    async fn drop_all(&self) {
        for app in self.config.apps.iter().copied() {
            self.drop_connection(app).await;
        }
    }

    async fn reload_all(&self) {
        for app in self.config.apps.iter().copied() {
            let _ = self.transport.wake(app).await;
        }
    }
}

/// A 401 of presence says nothing about the teams page: its proxy refused even teams own
/// token there. So a new token is enough, a reload of all tabs would only disturb the rest.
fn reload_helps(scope: &Scope) -> bool {
    !crate::trusted_url::is_presence_host(&scope.resource)
}

/// Host and first two path parts of the requests that got a 401, for the log. Not the
/// rest: ids of chats and people stay out of the diagnostics.
fn unauthorized_places(batch: &[&Request], answers: &[ApiResponse]) -> String {
    let mut places: Vec<String> = batch
        .iter()
        .zip(answers)
        .filter(|(_, answer)| answer.status == 401)
        .map(|(request, _)| {
            let rest = request
                .url
                .split_once("://")
                .map_or(request.url.as_str(), |(_, rest)| rest);
            let rest = rest.split(['?', '#']).next().unwrap_or_default();
            rest.split('/').take(3).collect::<Vec<_>>().join("/")
        })
        .collect();
    places.sort();
    places.dedup();
    places.join(", ")
}

/// Which way an attempt went out: from Rust or through the app page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Path {
    Native,
    Page,
}

/// One batch's share of the session-wide forced token refresh for its 401 retry; given back on
/// every exit, drop included. A count, so one batch ending does not lift another batch's refresh.
struct ForcedRefresh<'a> {
    flag: &'a AtomicUsize,
    armed: bool,
}

impl<'a> ForcedRefresh<'a> {
    fn new(flag: &'a AtomicUsize) -> Self {
        ForcedRefresh { flag, armed: false }
    }

    fn arm(&mut self) {
        if !self.armed {
            self.flag.fetch_add(1, Ordering::SeqCst);
            self.armed = true;
        }
    }

    fn release(&mut self) {
        if self.armed {
            self.flag.fetch_sub(1, Ordering::SeqCst);
            self.armed = false;
        }
    }
}

impl Drop for ForcedRefresh<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

pub struct TabHold {
    transport: Arc<dyn Transport>,
    app: App,
    holds: Arc<AtomicUsize>,
}

impl Drop for TabHold {
    fn drop(&mut self) {
        self.holds.fetch_sub(1, Ordering::SeqCst);
        self.transport.hold(self.app, false);
    }
}

fn refused_untrusted_host() -> ApiResponse {
    ApiResponse {
        status: 0,
        body: Value::String("refused: credentials only go to Microsoft hosts over https".into()),
        retry_after: None,
    }
}

/// Keep in step with `ambiguousPlaceholder` in assets/fetch.js, which refuses the same requests.
const AMBIGUOUS_PLACEHOLDER: &str = "refused: a token placeholder must occur exactly once";

fn refused_ambiguous_placeholder() -> ApiResponse {
    ApiResponse {
        status: 0,
        body: Value::String(AMBIGUOUS_PLACEHOLDER.into()),
        retry_after: None,
    }
}

fn native_http(config: &SessionConfig) -> Option<Arc<NativeHttp>> {
    config
        .native_http
        .then(|| NativeHttp::new(config.evaluate_timeout, MAX_DOWNLOAD_BYTES))
        .flatten()
        .map(Arc::new)
}

/// The first error, unless a later one is a refusal: that decides what the app does next.
fn keep_refresh_error(kept: &mut Option<String>, line: &str) {
    if kept.is_none() || crate::error::is_refusal(line) {
        *kept = Some(line.to_owned());
    }
}

pub(crate) fn retry_wait(header: Option<&str>, default: Duration) -> Duration {
    header
        .and_then(|value| value.trim().parse::<f64>().ok())
        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use super::*;
    use crate::test_tab::{ScriptedTab, page_result};
    use crate::transport::{BoxFuture, Diagnosis, OpenedTab};

    #[test]
    fn a_page_of_another_account_gives_no_token() {
        let token_for = |expected: &str, account: serde_json::Value| {
            let payload = json!({
                "requests": [{"method": "GET", "url": "https://chat.example/", "headers": {}}],
                "resource": "https://chat.example", "scope": ".default", "marginMs": 1000,
                "concurrency": 1, "maxBytes": 1, "expectedUser": expected,
            });
            let script = format!(
                r#"{page}
                const entries = [
                  ['token', {{credentialType: 'AccessToken', tokenType: 'Bearer', secret: 't',
                    homeAccountId: 'ada.home', realm: 'home', expiresOn: String(Date.now() / 1000 + 3600),
                    target: 'https://chat.example/.default'}}],
                  ['account', {account}],
                ];
                global.location = {{hostname: 'teams.example', origin: 'https://teams.example'}};
                global.fetch = async () => ({{ok: true, status: 200, headers: new Map(), text: async () => 'null'}});
                sealedPage(entries).then(() => ({fetch})({payload}))
                  .then((value) => process.stdout.write(JSON.stringify(value)));"#,
                page = include_str!("../tests/sealed_page.js"),
                fetch = *FETCH_SCRIPT,
            );
            let output = std::process::Command::new("node")
                .args(["-e", &script])
                .output()
                .expect("node runs fetch.js");
            let answer = String::from_utf8_lossy(&output.stdout).into_owned();
            assert!(
                !answer.is_empty(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            answer
        };
        let home = json!({"homeAccountId": "ada.home", "localAccountId": "ada", "realm": "home"});
        let guest =
            json!({"homeAccountId": "ada.home", "localAccountId": "ada-guest", "realm": "other"});
        assert!(token_for("Ada", home.clone()).contains("\"status\":200"));
        assert!(token_for("ada-guest", guest).contains("\"status\":200"));
        assert!(token_for("grace", home).contains("other_account"));
    }

    #[test]
    fn a_nested_app_signs_in_as_itself_and_never_as_teams() {
        let sign_in = |client_id: &str| {
            let options = json!({"marginMs": 1000, "forceRefresh": false, "nestedApp": {
                "clientId": client_id, "scopes": "Tasks.Read", "claims": "{}",
                "redirectUri": "brk-multihub://app.example",
                "brokerRedirectUri": "https://teams.example/broker",
            }});
            let script = format!(
                r#"{page}
                const entries = [['refresh', {{credentialType: 'RefreshToken', secret: 'r',
                  clientId: 'teams', homeAccountId: 'ada.home', lastUpdatedAt: '1'}}]];
                let form = null;
                global.location = {{hostname: 'teams.example', origin: 'https://teams.example'}};
                global.fetch = async (_, request) => {{
                  form = Object.fromEntries(new URLSearchParams(request.body));
                  return {{ok: true, json: async () => ({{access_token: 'a', id_token: 'i',
                    scope: 'Tasks.Read', expires_in: 3600}})}};
                }};
                sealedPage(entries).then(() => ({acquirer})({options}))
                  .then((acquire) => acquire('https://app.example', 'Tasks.Read'))
                  .then(({{token, idToken, refreshError}}) => process.stdout.write(
                    JSON.stringify({{token, idToken, refreshError, form}})));"#,
                page = include_str!("../tests/sealed_page.js"),
                acquirer = crate::token_acquirer_script(),
            );
            let output = std::process::Command::new("node")
                .args(["-e", &script])
                .output()
                .expect("node runs fetch.js");
            serde_json::from_slice::<serde_json::Value>(&output.stdout)
                .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stderr)))
        };
        let planner = sign_in("planner");
        assert_eq!(planner["token"], "a");
        assert_eq!(planner["idToken"], "i");
        let form = &planner["form"];
        assert_eq!(form["client_id"], "planner");
        assert_eq!(form["brk_client_id"], "teams");
        assert_eq!(form["redirect_uri"], "brk-multihub://app.example");
        assert_eq!(form["scope"], "Tasks.Read openid profile offline_access");
        assert_eq!(form["claims"], "{}");

        let teams = sign_in("Teams");
        assert!(teams["token"].is_null() && teams["form"].is_null());
    }

    #[test]
    fn the_fetch_script_uses_the_shared_sign_in_check() {
        assert!(FETCH_SCRIPT.contains(ASKS_FOR_SIGN_IN_SCRIPT));
        assert!(!FETCH_SCRIPT.contains("__ASKS_FOR_SIGN_IN__"));
        assert!(!FETCH_SCRIPT.contains("__UNSEAL__"));
    }

    #[derive(Default)]
    struct HoldRecorder {
        fail_open: bool,
        holds: StdMutex<Vec<(App, bool)>>,
        on_sign_in: bool,
    }

    impl Transport for HoldRecorder {
        fn check(&self) -> BoxFuture<'_, Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn open(&self, _app: App, _with_events: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
            Box::pin(async {
                if self.fail_open {
                    return Err(Error::Cdp("websocket connect failed".into()));
                }
                Ok(None)
            })
        }

        fn wake(&self, _app: App) -> BoxFuture<'_, Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn diagnose(&self, _apps: &'static [App]) -> BoxFuture<'_, Result<Diagnosis>> {
            let login_pending = self.on_sign_in;
            Box::pin(async move {
                Ok(Diagnosis {
                    login_pending,
                    ..Diagnosis::default()
                })
            })
        }

        fn hold(&self, app: App, held: bool) {
            self.holds.lock().unwrap().push((app, held));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_dispatched_page_write_can_be_interrupted() {
        let disconnected = Arc::new(HoldRecorder {
            fail_open: true,
            ..Default::default()
        });
        let stalled = ScriptedTab::answering(vec![]);
        let config = SessionConfig {
            apps: &[App::Teams],
            ..SessionConfig::default()
        };
        let before = Session::with_transport(disconnected, config.clone())
            .await
            .unwrap();
        let after = Session::with_transport(stalled.clone(), config)
            .await
            .unwrap();
        async fn write(session: &Session) -> Error {
            session
                .request(
                    Method::Post,
                    "https://graph.microsoft.com/v1.0/me/sendMail",
                    &Scope::graph("Mail.Send"),
                    Some(json!({})),
                )
                .await
                .unwrap_err()
        }
        assert!(matches!(write(&before).await, Error::Cdp(_)));
        assert!(matches!(write(&after).await, Error::WriteInterrupted(_)));
        assert_eq!(stalled.expressions().len(), 1);
    }

    #[tokio::test]
    async fn access_overview_refuses_before_native_token_lookup() {
        let tab = ScriptedTab::answering(vec![]);
        let page = Session::with_transport(tab.clone(), SessionConfig::default())
            .await
            .unwrap();
        let native = native_session(tab.clone()).await;
        let cancelled = AtomicBool::new(false);
        use crate::AccessOverviewError;
        assert!(matches!(
            page.read_library_access_overview(
                page.cache_key(),
                "b!drive",
                "parent",
                "file",
                "Report.docx",
                &cancelled
            )
            .await,
            Err(AccessOverviewError::Unsupported)
        ));
        let key = native.cache_key();
        assert!(matches!(
            native
                .read_library_access_overview(
                    key,
                    "b!drive",
                    "parent",
                    "../file",
                    "Report.docx",
                    &cancelled
                )
                .await,
            Err(AccessOverviewError::Changed)
        ));
        cancelled.store(true, Ordering::Release);
        assert!(matches!(
            native
                .read_library_access_overview(
                    key,
                    "b!drive",
                    "parent",
                    "file",
                    "Report.docx",
                    &cancelled
                )
                .await,
            Err(AccessOverviewError::Stopped)
        ));
        cancelled.store(false, Ordering::Release);
        native.end_token_cooldowns();
        assert!(matches!(
            native
                .read_library_access_overview(
                    key,
                    "b!drive",
                    "parent",
                    "file",
                    "Report.docx",
                    &cancelled
                )
                .await,
            Err(AccessOverviewError::Stopped)
        ));
        assert!(tab.expressions().is_empty());
    }

    #[tokio::test]
    async fn folder_publication_epoch_guard_is_weak_and_revoked() {
        let session =
            Session::with_transport(ScriptedTab::answering(vec![]), SessionConfig::default())
                .await
                .unwrap();
        let key = session.cache_key();
        let guard = session.epoch_guard(key).unwrap();
        assert_eq!(guard.expected_key(), key);
        assert!(guard.is_current());
        let tenant = session.in_tenant("other");
        assert!(tenant.epoch_guard(key).is_none());
        session.end_token_cooldowns();
        assert!(!guard.is_current());
        let guard = session.epoch_guard(session.cache_key()).unwrap();
        session.revoked.store(true, Ordering::SeqCst);
        assert!(!guard.is_current());
        assert!(session.epoch_guard(session.cache_key()).is_none());
        let independent =
            Session::with_transport(ScriptedTab::answering(vec![]), SessionConfig::default())
                .await
                .unwrap();
        let guard = independent.epoch_guard(independent.cache_key()).unwrap();
        drop(independent);
        assert!(!guard.is_current());
    }

    /// The user signed in, but not every refused scope was asked for since.
    #[tokio::test]
    async fn refusals_from_before_a_sign_in_do_not_ask_for_another() {
        let session =
            Session::with_transport(ScriptedTab::answering(vec![]), SessionConfig::default())
                .await
                .unwrap();
        let reason = "teams: invalid_grant: AADSTS70043: sign-in frequency";
        session.login_ended.token_refused("mail", reason);
        assert!(session.login_ended_for().is_some());
        session.end_token_cooldowns();
        assert_eq!(session.login_ended_for(), None);
        session.login_ended.token_refused("mail", reason);
        assert!(session.login_ended_for().is_some());
    }

    #[tokio::test]
    async fn strict_content_refuses_before_native_token_lookup() {
        let tab = ScriptedTab::answering(vec![]);
        let page_only = Session::with_transport(tab.clone(), SessionConfig::default())
            .await
            .unwrap();
        let native = native_session(tab.clone()).await;
        let stopped = AtomicBool::new(false);
        let key = native.cache_key();
        use crate::GraphContentError;
        assert!(matches!(
            page_only
                .open_library_content_once(page_only.cache_key(), "b!drive", "item", 3, &stopped)
                .await,
            Err(GraphContentError::Unavailable)
        ));
        assert!(matches!(
            native
                .open_library_content_once(key, "b!drive", "../item", 3, &stopped)
                .await,
            Err(GraphContentError::InvalidRequest)
        ));
        assert!(matches!(
            native
                .open_library_content_once(key, "b!drive", "item", u64::MAX, &stopped)
                .await,
            Err(GraphContentError::InvalidRequest)
        ));
        stopped.store(true, Ordering::Release);
        assert!(matches!(
            native
                .open_library_content_once(key, "b!drive", "item", 3, &stopped)
                .await,
            Err(GraphContentError::Stopped)
        ));
        stopped.store(false, Ordering::Release);
        native.end_token_cooldowns();
        assert!(matches!(
            native
                .open_library_content_once(key, "b!drive", "item", 3, &stopped)
                .await,
            Err(GraphContentError::Stopped)
        ));
        assert!(tab.expressions().is_empty());
    }

    #[tokio::test]
    async fn a_browser_on_the_sign_in_asks_a_sign_in_not_a_tab() {
        for (on_sign_in, wants_sign_in) in [(true, true), (false, false)] {
            let transport = HoldRecorder {
                on_sign_in,
                ..HoldRecorder::default()
            };
            let session = Session::with_transport(Arc::new(transport), SessionConfig::default())
                .await
                .unwrap();
            let error = session.subscribe(App::Teams).await.err().unwrap();
            assert_eq!(
                matches!(error, Error::LoginRequired(_)),
                wants_sign_in,
                "{error}"
            );
            assert_eq!(matches!(error, Error::NoAppTab), !wants_sign_in, "{error}");
        }
    }

    #[tokio::test]
    async fn credentials_never_leave_for_a_foreign_host() {
        let session =
            Session::with_transport(Arc::new(HoldRecorder::default()), SessionConfig::default())
                .await
                .unwrap();
        let answers = session
            .batch(
                &[Request::binary_get(
                    "https://evil.com\\.asyncgw.teams.microsoft.com/x",
                )],
                &Scope::graph("x"),
            )
            .await
            .unwrap();
        assert_eq!(answers[0].status, 0);
    }

    #[tokio::test]
    async fn an_anonymous_request_with_a_body_token_is_refused() {
        let session =
            Session::with_transport(Arc::new(HoldRecorder::default()), SessionConfig::default())
                .await
                .unwrap();
        let mut request = Request::with_body(
            Method::Post,
            "https://upload.example.com/session",
            json!({"data": "{{token}}"}),
        )
        .with_body_token(
            "https://graph.microsoft.com",
            "Files.ReadWrite",
            "{{token}}",
        );
        request.anonymous = true;
        let answers = session
            .batch(&[request], &Scope::graph("Files.ReadWrite"))
            .await
            .unwrap();
        assert_eq!(answers[0].status, 0);
    }

    #[tokio::test]
    async fn an_anonymous_request_with_auth_headers_is_refused_for_foreign_hosts() {
        let session =
            Session::with_transport(Arc::new(HoldRecorder::default()), SessionConfig::default())
                .await
                .unwrap();
        let req_auth = Request::anonymous_binary_get(
            "https://evil.example/v1/objects/1/views/imgo",
            vec![("Authorization".into(), "skype_token secret".into())],
        );
        let req_skype = Request::anonymous_binary_get(
            "https://evil.example/v1/objects/1/views/imgo",
            vec![("x-skypetoken".into(), "secret".into())],
        );
        let answers = session
            .batch(&[req_auth, req_skype], &Scope::graph("x"))
            .await
            .unwrap();
        assert_eq!(answers[0].status, 0);
        assert_eq!(answers[1].status, 0);
    }

    #[tokio::test]
    async fn session_cache_id_tracks_session_and_tenant_boundaries() {
        let mut config = SessionConfig::default();
        config.native_http = true;
        let first = Session::with_transport(Arc::new(HoldRecorder::default()), config.clone())
            .await
            .unwrap();
        let second = Session::with_transport(Arc::new(HoldRecorder::default()), config)
            .await
            .unwrap();
        assert!(first.is_native());
        assert_eq!(first.cache_key(), first.clone().cache_key());
        assert_eq!(
            first.cache_key(),
            first.with_independent_page_queue().cache_key()
        );
        assert_ne!(first.cache_key(), second.cache_key());
        assert_ne!(
            first.cache_key(),
            first.in_tenant("guest-tenant").cache_key()
        );
        let before = first.cache_key();
        first.end_token_cooldowns();
        assert_ne!(before, first.cache_key());
        let before_close = first.cache_key();
        first.close().await;
        assert_ne!(before_close, first.cache_key());

        let guest = first.in_tenant("guest-tenant");
        let (clone, lifetime) = (guest.clone(), guest.lifetime());
        drop(guest);
        assert!(!lifetime.ended());
        drop(clone);
        assert!(lifetime.ended());
        assert!(!first.lifetime().ended());

        let personal = Session::with_transport(
            Arc::new(HoldRecorder::default()),
            SessionConfig::for_personal(),
        )
        .await
        .unwrap();
        assert!(!personal.is_native());
    }

    #[tokio::test]
    async fn a_body_token_placeholder_copied_into_the_data_is_refused() {
        let session =
            Session::with_transport(Arc::new(HoldRecorder::default()), SessionConfig::default())
                .await
                .unwrap();
        // A bot's card can carry the placeholder in its own data; the page would fill that copy too.
        let request = Request::with_body(
            Method::Post,
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/agents/28%3Abot/invoke",
            json!({"value": {"action": {"data": {"x": "@@t@@"}}}, "userAadToken": "@@t@@"}),
        )
        .with_body_token(
            "https://api.spaces.skype.com",
            "user_impersonation",
            "@@t@@",
        );
        let answers = session.batch(&[request], &Scope::graph("x")).await.unwrap();
        assert_eq!(answers[0].status, 0);
        assert_eq!(answers[0].body, AMBIGUOUS_PLACEHOLDER);
    }

    #[tokio::test]
    async fn tab_hold_releases_the_tab_when_dropped() {
        let recorder = Arc::new(HoldRecorder::default());
        let session = Session::with_transport(recorder.clone(), SessionConfig::default())
            .await
            .unwrap();
        let hold = session.hold_tab(App::Teams);
        assert_eq!(*recorder.holds.lock().unwrap(), vec![(App::Teams, true)]);
        drop(hold);
        assert_eq!(
            *recorder.holds.lock().unwrap(),
            vec![(App::Teams, true), (App::Teams, false)]
        );
    }

    /// A tab that OS single sign-on sends to the terms of use of a personal account once loaded.
    #[derive(Default)]
    struct PersonalTermsPage {
        wakes: AtomicUsize,
    }

    impl Transport for PersonalTermsPage {
        fn check(&self) -> BoxFuture<'_, Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn open(&self, _app: App, _with_events: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
            Box::pin(async { Ok(None) })
        }

        fn wake(&self, _app: App) -> BoxFuture<'_, Result<()>> {
            self.wakes.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }

        fn diagnose(&self, _: &'static [App]) -> BoxFuture<'_, Result<Diagnosis>> {
            Box::pin(async { Ok(Diagnosis::default()) })
        }

        fn os_sso_took_personal_account(&self) -> bool {
            self.wakes.load(Ordering::SeqCst) > 0
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_personal_account_taken_by_os_sso_ends_the_token_wait_as_a_refusal() {
        let page = Arc::new(PersonalTermsPage::default());
        let session = Session::with_transport(page.clone(), SessionConfig::default())
            .await
            .unwrap();
        let started = Instant::now();
        // The second request finds the page already there and does not reload it.
        for _ in 0..2 {
            let error = session
                .request(
                    Method::Get,
                    "https://graph.microsoft.com/v1.0/me",
                    &Scope::graph("User.Read"),
                    None,
                )
                .await
                .unwrap_err();
            assert!(
                matches!(&error, Error::LoginRequired(detail) if crate::is_consumer_token_refused(detail)),
                "{error}"
            );
        }
        assert_eq!(page.wakes.load(Ordering::SeqCst), 1);
        assert!(started.elapsed() < session.config.login_page_wait);
    }

    /// A page that the host can claim for a navigation, and that opens when the test says so.
    #[derive(Default)]
    struct LeasedPage {
        page: Arc<tokio::sync::RwLock<()>>,
        opening: tokio::sync::Notify,
        may_open: tokio::sync::Notify,
    }

    impl Transport for LeasedPage {
        fn check(&self) -> BoxFuture<'_, Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn open(&self, _app: App, _with_events: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
            Box::pin(async {
                self.opening.notify_one();
                self.may_open.notified().await;
                Ok(None)
            })
        }

        fn wake(&self, _app: App) -> BoxFuture<'_, Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn diagnose(&self, _: &'static [App]) -> BoxFuture<'_, Result<Diagnosis>> {
            Box::pin(async { Ok(Diagnosis::default()) })
        }

        fn lease_page(&self, _app: App) -> BoxFuture<'_, Option<crate::PageLease>> {
            Box::pin(async { Some(self.page.clone().read_owned().await) })
        }
    }

    #[tokio::test]
    async fn a_script_waits_for_a_navigation_and_keeps_the_next_one_away_until_it_ends() {
        let host = Arc::new(LeasedPage::default());
        let session = Session::with_transport(host.clone(), SessionConfig::default())
            .await
            .unwrap();
        let navigation = host.page.clone().try_write_owned().unwrap();
        let script = tokio::spawn(async move {
            session
                .evaluate_in_allowing(App::Teams, "1", Duration::ZERO, false)
                .await
        });
        let early = tokio::time::timeout(Duration::from_millis(20), host.opening.notified()).await;
        assert!(early.is_err(), "the script ran during the navigation");
        drop(navigation);
        host.opening.notified().await;
        assert!(host.page.try_write().is_err(), "the page is in use");
        host.may_open.notify_one();
        script.await.unwrap().unwrap();
        assert!(host.page.try_write().is_ok());
    }

    #[tokio::test]
    async fn a_tenant_session_asks_the_page_for_that_tenant_only() {
        let home =
            Session::with_transport(Arc::new(HoldRecorder::default()), SessionConfig::default())
                .await
                .unwrap();
        let guest = home.in_tenant("AAAA-Guest");
        let request = Request::get("https://graph.microsoft.com/v1.0/me");
        let tenant_of = |session: &Session| {
            let payload: Value =
                serde_json::from_str(&session.payload(&[&request], &Scope::graph("User.Read")))
                    .unwrap();
            payload["tenant"].clone()
        };
        assert_eq!(tenant_of(&home), Value::Null);
        assert_eq!(tenant_of(&guest), json!("aaaa-guest"));
        assert_eq!(home.tenant(), None);
    }

    #[tokio::test]
    async fn clones_share_extensions_and_another_tenant_has_its_own() {
        let home =
            Session::with_transport(Arc::new(HoldRecorder::default()), SessionConfig::default())
                .await
                .unwrap();
        home.extension::<StdMutex<Vec<u8>>>()
            .lock()
            .unwrap()
            .push(1);
        let shared = [home.clone(), home.with_independent_page_queue()];
        for session in &shared {
            assert_eq!(
                *session.extension::<StdMutex<Vec<u8>>>().lock().unwrap(),
                [1]
            );
        }
        let guest = home.in_tenant("AAAA-Guest");
        assert!(
            guest
                .extension::<StdMutex<Vec<u8>>>()
                .lock()
                .unwrap()
                .is_empty()
        );
    }

    fn forced_in(expression: &str) -> bool {
        expression.contains("\"forceRefresh\":true")
    }

    fn token_expiring_in(seconds: u64) -> String {
        use base64::Engine as _;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let claims = format!("{{\"exp\":{}}}", now + seconds);
        format!(
            "e30.{}.sig",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims)
        )
    }

    async fn native_session(tab: Arc<ScriptedTab>) -> Session {
        let config = SessionConfig {
            native_http: true,
            ..SessionConfig::default()
        };
        Session::with_transport(tab, config).await.unwrap()
    }

    fn ic3() -> Scope {
        Scope::new(crate::scope::IC3, "Teams.AccessAsUser.All")
    }

    /// Lets the spawned callers run until each waits on the tab or on the lookup ahead.
    async fn settle() {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn token_lookups_for_one_scope_are_shared_and_held() {
        let tab = ScriptedTab::answering(Vec::new());
        let session = native_session(tab.clone()).await;
        let callers: Vec<_> = (0..3)
            .map(|_| {
                let session = session.clone();
                tokio::spawn(async move { session.access_token(App::Teams, &ic3(), false).await })
            })
            .collect();
        settle().await;
        assert_eq!(
            tab.expressions().len(),
            1,
            "the others wait for the first lookup"
        );
        let token = token_expiring_in(3600);
        tab.push(json!(token));
        for caller in callers {
            assert_eq!(caller.await.unwrap().unwrap(), token);
        }
        assert_eq!(
            session
                .access_token(App::Teams, &ic3(), false)
                .await
                .unwrap(),
            token
        );
        assert_eq!(tab.expressions().len(), 1, "one lookup for four callers");
        tab.push(json!(token_expiring_in(3000)));
        let refreshed = session
            .access_token(App::Teams, &ic3(), true)
            .await
            .unwrap();
        assert_ne!(
            refreshed, token,
            "a forced call does not take the held token"
        );
        assert_eq!(tab.expressions().len(), 2);
        assert!(forced_in(&tab.expressions()[1]));
    }

    #[tokio::test]
    async fn callers_queued_behind_a_failed_lookup_share_its_failure() {
        let tab = ScriptedTab::answering(Vec::new());
        let session = native_session(tab.clone()).await;
        let callers: Vec<_> = (0..3)
            .map(|_| {
                let session = session.clone();
                tokio::spawn(async move { session.access_token(App::Teams, &ic3(), false).await })
            })
            .collect();
        settle().await;
        tab.push(json!({"noToken": true, "refreshError": "timeout"}));
        for caller in callers {
            assert!(matches!(
                caller.await.unwrap(),
                Err(Error::NoFreshToken { .. })
            ));
        }
        assert_eq!(
            tab.expressions().len(),
            1,
            "the failure is not looked up again in turn"
        );
        let token = token_expiring_in(3600);
        tab.push(json!(token));
        assert_eq!(
            session
                .access_token(App::Teams, &ic3(), false)
                .await
                .unwrap(),
            token,
            "a later caller tries again"
        );
        assert_eq!(tab.expressions().len(), 2);
    }

    #[tokio::test]
    async fn callers_queued_behind_a_refused_lookup_keep_the_refusal_reason() {
        let tab = ScriptedTab::answering(Vec::new());
        let session = native_session(tab.clone()).await;
        let callers: Vec<_> = (0..3)
            .map(|_| {
                let session = session.clone();
                tokio::spawn(async move { session.access_token(App::Teams, &ic3(), false).await })
            })
            .collect();
        settle().await;
        tab.push(json!({
            "noToken": true,
            "refreshError": "interaction_required: Teams web asks to sign in again"
        }));
        for caller in callers {
            let error = caller.await.unwrap().unwrap_err();
            assert!(error.refresh_refused(), "expected refusal, got {error}");
            assert!(
                error.teams_session_expired(),
                "expected expired session, got {error}"
            );
        }
        assert_eq!(tab.expressions().len(), 1);
    }

    #[tokio::test]
    async fn access_token_queued_behind_a_refused_native_send_keeps_the_refusal_reason() {
        let tab = ScriptedTab::answering(Vec::new());
        let session = native_session(tab.clone()).await;
        let sender = {
            let session = session.clone();
            tokio::spawn(async move {
                session
                    .send(Request::get("https://ic3.teams.office.com/v1/test"), &ic3())
                    .await
            })
        };
        settle().await;
        let waiter = {
            let session = session.clone();
            tokio::spawn(async move { session.access_token(App::Teams, &ic3(), false).await })
        };
        settle().await;
        // NativeHttp::token fails on the Teams tab; abort the sender's page-fallback wait once
        // the queued access_token caller has received the shared refusal.
        tab.push(json!({
            "noToken": true,
            "refreshError": "interaction_required: Teams web asks to sign in again"
        }));
        let error = waiter.await.unwrap().unwrap_err();
        sender.abort();
        assert!(error.refresh_refused(), "expected refusal, got {error}");
        assert!(
            error.teams_session_expired(),
            "expected expired session, got {error}"
        );
    }

    #[tokio::test]
    async fn callers_queued_behind_login_required_keep_login_required() {
        let tab = ScriptedTab::answering(Vec::new());
        let session = native_session(tab.clone()).await;
        let callers: Vec<_> = (0..3)
            .map(|_| {
                let session = session.clone();
                tokio::spawn(async move { session.access_token(App::Teams, &ic3(), false).await })
            })
            .collect();
        settle().await;
        tab.push(json!({
            "noToken": true,
            "refreshError": "the app is not granted Teams.AccessAsUser.All"
        }));
        for caller in callers {
            let error = caller.await.unwrap().unwrap_err();
            assert!(
                matches!(error, Error::LoginRequired(ref message) if message.contains("Teams.AccessAsUser.All")),
                "expected LoginRequired, got {error}"
            );
        }
        assert_eq!(tab.expressions().len(), 1);
    }

    #[test]
    fn one_batch_ending_keeps_the_forced_refresh_another_batch_still_needs() {
        let flag = std::sync::atomic::AtomicUsize::new(0);
        let mut first = ForcedRefresh::new(&flag);
        let mut second = ForcedRefresh::new(&flag);
        first.arm();
        first.arm();
        second.arm();
        first.release();
        assert_eq!(flag.load(Ordering::SeqCst), 1);
        drop(first);
        drop(second);
        assert_eq!(flag.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn an_abandoned_unauthorized_retry_does_not_force_later_refreshes() {
        let tab = ScriptedTab::answering(vec![page_result(401, None)]);
        let config = SessionConfig {
            unauthorized_reload_wait: Duration::from_secs(30),
            ..SessionConfig::default()
        };
        let session = Session::with_transport(tab.clone(), config).await.unwrap();
        let request = Request::get("https://graph.microsoft.com/v1.0/me");
        let scope = Scope::graph("User.Read");
        let abandoned = tokio::time::timeout(
            Duration::from_millis(100),
            session.batch(std::slice::from_ref(&request), &scope),
        )
        .await;
        assert!(abandoned.is_err(), "the 401 path waits for the reload");
        tab.push(page_result(200, None));
        session
            .batch(std::slice::from_ref(&request), &scope)
            .await
            .unwrap();
        let expressions = tab.expressions();
        assert_eq!(expressions.len(), 2);
        assert!(!forced_in(&expressions[1]), "the next request still forces");
    }

    #[tokio::test(start_paused = true)]
    async fn a_presence_401_gets_a_new_token_without_reloading_the_tabs() {
        let tab = ScriptedTab::answering(vec![page_result(401, None), page_result(200, None)]);
        let config = SessionConfig {
            unauthorized_reload_wait: Duration::from_secs(30),
            ..SessionConfig::default()
        };
        let session = Session::with_transport(tab.clone(), config).await.unwrap();
        let request =
            Request::get("https://teams.cloud.microsoft/ups/emea/v1/presence/getpresence/");
        let scope = Scope::new("https://presence.teams.microsoft.com", "user_impersonation");
        // the reload path waits 30 s, so it would not be done in 10
        let answers = tokio::time::timeout(
            Duration::from_secs(10),
            session.batch(std::slice::from_ref(&request), &scope),
        )
        .await
        .expect("no reload wait for presence")
        .unwrap();
        assert_eq!(answers[0].status, 200);
        let expressions = tab.expressions();
        assert_eq!(expressions.len(), 2);
        assert!(
            forced_in(&expressions[1]),
            "the retry still takes a new token"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_refusal_that_a_reload_cannot_change_leaves_the_tabs_alone() {
        let mailbox = json!({"message": "Failed to execute Office365 backend request GetCalendarViewRequest_User. Response Status Code: Unauthorized"});
        let policy = json!({"error": {"message": "Unauthorized: Additional claims required {\"access_token\":{\"capolids\":{\"essential\":true}}}"}});
        for (body, tries) in [(mailbox, 1), (policy, 2)] {
            let mut refusal = page_result(401, None);
            refusal["results"][0]["body"] = body;
            let tab = ScriptedTab::answering(vec![refusal.clone(), refusal]);
            let config = SessionConfig {
                unauthorized_reload_wait: Duration::from_secs(30),
                ..SessionConfig::default()
            };
            let session = Session::with_transport(tab.clone(), config).await.unwrap();
            let request = Request::get("https://graph.microsoft.com/v1.0/me/joinedTeams");
            let started = tokio::time::Instant::now();
            let answers = session
                .batch(std::slice::from_ref(&request), &Scope::graph("User.Read"))
                .await
                .unwrap();
            assert_eq!(answers[0].status, 401);
            assert_eq!(tab.expressions().len(), tries);
            assert!(started.elapsed() < Duration::from_secs(10));
        }
    }

    #[test]
    fn only_presence_skips_the_reload() {
        assert!(!reload_helps(&Scope::new(
            "https://presence.teams.microsoft.com",
            "user_impersonation"
        )));
        assert!(!reload_helps(&Scope::new(
            "https://noam.presence.teams.microsoft.com",
            "user_impersonation"
        )));
        for gov in [
            "https://presence.gcc.teams.microsoft.com",
            "https://presence.gov.teams.microsoft.us",
            "https://presence.dod.teams.microsoft.us",
        ] {
            assert!(
                !reload_helps(&Scope::new(gov, "user_impersonation")),
                "{gov}"
            );
        }
        assert!(reload_helps(&Scope::new(
            "https://presence.teams.microsoft.com.evil.example",
            "user_impersonation"
        )));
        assert!(reload_helps(&Scope::graph("User.Read")));
        assert!(reload_helps(&Scope::new(
            "https://api.spaces.skype.com",
            "user_impersonation"
        )));
    }

    #[tokio::test(start_paused = true)]
    async fn a_traced_batch_records_each_attempt_and_every_wait() {
        let tab = ScriptedTab::answering(vec![
            page_result(401, None),
            page_result(429, Some("3")),
            page_result(201, None),
        ]);
        let session = Session::with_transport(tab.clone(), SessionConfig::default())
            .await
            .unwrap();
        let (trace, lines) = crate::trace::collecting("POST epconv");
        let answers = session
            .batch_traced(
                &[Request::get("https://graph.microsoft.com/v1.0/me")],
                &Scope::graph("User.Read"),
                &trace,
            )
            .await
            .unwrap();
        assert_eq!(answers[0].status, 201);
        assert_eq!(
            *lines.lock().unwrap(),
            vec![
                "POST epconv attempt 1 HTTP 401 in 0 ms, token and request in page",
                "POST epconv 401: reload + 5 s",
                "POST epconv retry wait 2 s",
                "POST epconv attempt 2 HTTP 429 in 0 ms, token and request in page",
                "POST epconv 429: wait 3 s",
                "POST epconv attempt 3 HTTP 201 in 0 ms, token and request in page",
            ]
        );
        let expressions = tab.expressions();
        assert!(forced_in(&expressions[1]));
        assert!(!forced_in(&expressions[2]));
    }

    #[tokio::test(start_paused = true)]
    async fn a_traced_batch_waiting_for_a_token_says_it_reloads() {
        let tab = ScriptedTab::answering(vec![json!({})]);
        let session = Session::with_transport(tab.clone(), SessionConfig::default())
            .await
            .unwrap();
        let (trace, lines) = crate::trace::collecting("POST epconv");
        let request = [Request::get("https://graph.microsoft.com/v1.0/me")];
        let scope = Scope::graph("User.Read");
        let dropped = tokio::time::timeout(
            Duration::from_millis(4500),
            session.batch_traced(&request, &scope, &trace),
        )
        .await;
        assert!(dropped.is_err(), "the token never shows up");
        assert_eq!(
            *lines.lock().unwrap(),
            vec![
                "POST epconv attempt 1 pending 2000 ms, reloading pages for a token",
                "POST epconv attempt 1 pending 4000 ms, reloading pages for a token",
                "POST epconv attempt 1 cancelled after 4500 ms, reloading pages for a token",
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_dropped_traced_batch_says_how_long_it_waited() {
        let tab = ScriptedTab::answering(Vec::new());
        let session = Session::with_transport(tab.clone(), SessionConfig::default())
            .await
            .unwrap();
        let (trace, lines) = crate::trace::collecting("POST epconv");
        let request = [Request::get("https://graph.microsoft.com/v1.0/me")];
        let scope = Scope::graph("User.Read");
        let dropped = tokio::time::timeout(
            Duration::from_millis(4500),
            session.batch_traced(&request, &scope, &trace),
        )
        .await;
        assert!(dropped.is_err(), "the page never answers");
        assert_eq!(
            *lines.lock().unwrap(),
            vec![
                "POST epconv attempt 1 pending 2000 ms, in page",
                "POST epconv attempt 1 pending 4000 ms, in page",
                "POST epconv attempt 1 cancelled after 4500 ms, in page",
            ]
        );
    }

    #[test]
    fn a_refusal_replaces_an_earlier_refresh_error_and_nothing_else_does() {
        let mut kept = None;
        keep_refresh_error(&mut kept, "teams: HTTP 0");
        keep_refresh_error(&mut kept, "outlook: timeout");
        assert_eq!(kept.as_deref(), Some("teams: HTTP 0"));
        keep_refresh_error(&mut kept, "outlook: invalid_grant: AADSTS50076");
        keep_refresh_error(&mut kept, "teams: HTTP 0");
        assert_eq!(kept.as_deref(), Some("outlook: invalid_grant: AADSTS50076"));
    }

    #[test]
    fn retry_after_seconds_parse() {
        let default = Duration::from_secs(2);
        assert_eq!(retry_wait(Some("7"), default), Duration::from_secs(7));
        assert_eq!(
            retry_wait(Some(" 1.5 "), default),
            Duration::from_millis(1500)
        );
    }

    #[test]
    fn retry_after_falls_back() {
        let default = Duration::from_secs(2);
        assert_eq!(retry_wait(None, default), default);
        assert_eq!(
            retry_wait(Some("Wed, 21 Oct 2026 07:28:00 GMT"), default),
            default
        );
        assert_eq!(retry_wait(Some("-3"), default), default);
        assert_eq!(retry_wait(Some("1e20"), default), default);
    }

    #[tokio::test]
    async fn personal_session_does_not_panic_on_teams_lookups_or_persist_msal_key() {
        let session = Session::with_transport(
            Arc::new(HoldRecorder::default()),
            SessionConfig::for_personal(),
        )
        .await
        .unwrap();
        assert_eq!(session.persist_msal_key().await.unwrap(), false);
        assert_eq!(
            session
                .cdp_in(App::Teams, "Storage.getCookies", json!({}))
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            session
                .evaluate_in_allowing(App::Teams, "1", Duration::ZERO, false)
                .await
                .unwrap(),
            None
        );
        session.drop_connection(App::Teams).await;
        let token_err = session
            .run_with_token(
                App::Teams,
                &Scope::graph("User.Read"),
                "return token;",
                &json!({}),
                false,
                false,
            )
            .await;
        assert!(matches!(token_err, Err(Error::NoAppTab)), "{token_err:?}");
    }

    struct RestingTab {
        inner: Arc<ScriptedTab>,
        resting: AtomicBool,
        opens: AtomicUsize,
    }

    impl Transport for RestingTab {
        fn check(&self) -> BoxFuture<'_, Result<()>> {
            self.inner.check()
        }

        fn open(&self, app: App, with_events: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            self.resting.store(false, Ordering::SeqCst);
            self.inner.open(app, with_events)
        }

        fn wake(&self, app: App) -> BoxFuture<'_, Result<()>> {
            self.inner.wake(app)
        }

        fn diagnose(&self, apps: &'static [App]) -> BoxFuture<'_, Result<Diagnosis>> {
            self.inner.diagnose(apps)
        }

        fn resting(&self) -> bool {
            self.resting.load(Ordering::SeqCst)
        }
    }

    #[tokio::test]
    async fn a_write_after_sleep_reopens_the_tab_instead_of_using_the_dead_connection() {
        let tab = ScriptedTab::answering(vec![json!(1), json!(2)]);
        let transport = Arc::new(RestingTab {
            inner: tab,
            resting: AtomicBool::new(false),
            opens: AtomicUsize::new(0),
        });
        let session = Session::with_transport(transport.clone(), SessionConfig::default())
            .await
            .unwrap();
        session
            .evaluate_in_allowing(App::Teams, "1", Duration::ZERO, true)
            .await
            .unwrap();
        assert_eq!(transport.opens.load(Ordering::SeqCst), 1);
        transport.resting.store(true, Ordering::SeqCst);
        let answer = session
            .evaluate_in_allowing(App::Teams, "2", Duration::ZERO, true)
            .await
            .unwrap();
        assert_eq!(answer, Some(json!(2)));
        assert_eq!(transport.opens.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_failed_page_write_is_not_sent_again() {
        let tab = ScriptedTab::answering(Vec::new());
        let session = Session::with_transport(
            tab.clone(),
            SessionConfig {
                evaluate_timeout: Duration::from_millis(50),
                ..SessionConfig::default()
            },
        )
        .await
        .unwrap();
        let pending = {
            let session = session.clone();
            tokio::spawn(async move {
                session
                    .evaluate_in_allowing(App::Teams, "write", Duration::ZERO, true)
                    .await
            })
        };
        let started = Instant::now();
        while tab.expressions().is_empty() {
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "the write never reached the tab"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let outcome = pending.await.unwrap();
        assert!(outcome.is_err(), "{outcome:?}");
        assert_eq!(tab.expressions(), ["write"]);
    }

    struct FailFirstRead {
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
        opens: Arc<AtomicUsize>,
        evaluates: Arc<AtomicUsize>,
    }

    impl Transport for FailFirstRead {
        fn check(&self) -> BoxFuture<'_, Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn open(&self, app: App, _with_events: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
            let entered = self.entered.clone();
            let release = self.release.clone();
            let opens = self.opens.clone();
            let evaluates = self.evaluates.clone();
            Box::pin(async move {
                if app != App::Teams {
                    return Ok(None);
                }
                opens.fetch_add(1, Ordering::SeqCst);
                let crate::events::TabChannel {
                    control,
                    mut commands,
                    ..
                } = crate::events::TabChannel::new(false);
                tokio::spawn(async move {
                    while let Some(mut command) = commands.recv().await {
                        if !command.begin_dispatch() {
                            continue;
                        }
                        if command.method != "Runtime.evaluate" {
                            command.respond(Ok(json!({})));
                            continue;
                        }
                        let n = evaluates.fetch_add(1, Ordering::SeqCst) + 1;
                        if n == 1 {
                            entered.notify_one();
                            release.notified().await;
                            command.respond(Err(Error::Cdp("tab closed".into())));
                        } else {
                            command.respond(Ok(json!({"result": {"value": 1}})));
                        }
                    }
                });
                Ok(Some((control, None)))
            })
        }

        fn wake(&self, _app: App) -> BoxFuture<'_, Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn diagnose(&self, _apps: &'static [App]) -> BoxFuture<'_, Result<Diagnosis>> {
            Box::pin(async { Ok(Diagnosis::default()) })
        }
    }

    #[tokio::test]
    async fn a_revoked_session_answers_at_once_and_wakes_no_tab() {
        #[derive(Default)]
        struct Counting {
            opens: AtomicUsize,
            wakes: AtomicUsize,
            entered: tokio::sync::Notify,
        }
        impl Transport for Counting {
            fn check(&self) -> BoxFuture<'_, Result<()>> {
                Box::pin(async { Ok(()) })
            }

            fn open(
                &self,
                _app: App,
                _with_events: bool,
            ) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
                self.opens.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(None) })
            }

            fn wake(&self, _app: App) -> BoxFuture<'_, Result<()>> {
                self.wakes.fetch_add(1, Ordering::SeqCst);
                self.entered.notify_one();
                Box::pin(async { Ok(()) })
            }

            fn diagnose(&self, _apps: &'static [App]) -> BoxFuture<'_, Result<Diagnosis>> {
                Box::pin(async { Ok(Diagnosis::default()) })
            }
        }
        let withdrawn = |outcome: Result<ApiResponse>| matches!(&outcome, Err(Error::LoginRequired(detail)) if detail == PERSONAL_SESSION_WITHDRAWN);
        let ask = |session: Session| async move {
            let url = "https://graph.microsoft.com/v1.0/me";
            let scope = Scope::graph("User.Read");
            session.request(Method::Get, url, &scope, None).await
        };
        let config = SessionConfig {
            token_poll: Duration::from_millis(10),
            ..SessionConfig::default()
        };
        let transport = Arc::new(Counting::default());
        let session = Session::with_transport(transport.clone(), config.clone())
            .await
            .unwrap();
        session.revoke();
        assert!(withdrawn(ask(session).await));
        assert_eq!(transport.opens.load(Ordering::SeqCst), 0);
        assert_eq!(transport.wakes.load(Ordering::SeqCst), 0);

        // Withdrawn while the request waits for a token: it does not wait for the full minute.
        let transport = Arc::new(Counting::default());
        let session = Session::with_transport(transport.clone(), config)
            .await
            .unwrap();
        let waiting = tokio::spawn(ask(session.clone()));
        transport.entered.notified().await;
        session.revoke();
        let outcome = tokio::time::timeout(Duration::from_secs(5), waiting).await;
        assert!(withdrawn(outcome.unwrap().unwrap()));
        assert!(session.no_token_until.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_revoked_read_does_not_retry_on_a_new_tab() {
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let transport = Arc::new(FailFirstRead {
            entered: entered.clone(),
            release: release.clone(),
            opens: Arc::new(AtomicUsize::new(0)),
            evaluates: Arc::new(AtomicUsize::new(0)),
        });
        let session = Session::with_transport(transport.clone(), SessionConfig::default())
            .await
            .unwrap();
        let pending = {
            let session = session.clone();
            tokio::spawn(async move {
                session
                    .evaluate_in_allowing(App::Teams, "read", Duration::ZERO, false)
                    .await
            })
        };
        entered.notified().await;
        session.revoke();
        release.notify_one();
        let outcome = pending.await.unwrap();
        assert!(
            matches!(&outcome, Err(Error::LoginRequired(detail)) if detail == PERSONAL_SESSION_WITHDRAWN),
            "{outcome:?}"
        );
        assert_eq!(transport.evaluates.load(Ordering::SeqCst), 1);
        assert_eq!(transport.opens.load(Ordering::SeqCst), 1);
    }
}
