use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::bidi::Bidi;
use crate::config::{Config, Engine};
use crate::devtools::Devtools;
use crate::error::BrowserError;
use crate::http;
use crate::launch::{LaunchRequest, Launcher, Owner, SystemLauncher};
use crate::pipe::PipeConnection;
use crate::targets::{self, APPS, App, LoginState, Mode, Tab};
use session::{
    PERSONAL_SIGN_IN_EXPRESSION, PersonalSignIn, parse_personal_sign_in, ready_personal_account,
};

const OPEN_TAB_TIMEOUT: Duration = Duration::from_secs(10);
const CDP_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a fresh browser may take to show its first tab.
const START_TAB_WAIT: Duration = Duration::from_secs(3);
/// How often a stopped browser's process is looked at.
const EXIT_POLL: Duration = Duration::from_millis(20);
/// How long Firefox gets to answer `browser.close`.
const QUIT_ANSWER: Duration = Duration::from_secs(2);
/// How long Firefox gets to quit by itself after `browser.close` before SIGTERM. Firefox 162 on
/// Linux quit in about 2 s and had written its cookies after 5 s.
const QUIT_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub running: bool,
    pub mode: Mode,
    pub tabs: Vec<Tab>,
    pub login_state: LoginState,
    /// The host of the page a pending sign-in shows.
    pub sign_in_host: Option<String>,
}

impl Status {
    /// The Teams Free tab when the window has no usable work Teams tab: a sign-in that ended on
    /// a personal Microsoft account (ADR 0031). Its token is checked with
    /// [`Browser::personal_sign_in`].
    pub fn personal_only_tab(&self) -> Option<&Tab> {
        targets::personal_only_tab(&self.tabs)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RendererState {
    Ok,
    Hung,
    NoTab,
}

impl RendererState {
    pub fn label(self) -> &'static str {
        match self {
            RendererState::Ok => "ok",
            RendererState::Hung => "hung",
            RendererState::NoTab => "no tab",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Timeouts {
    pub start: Duration,
    pub stop: Duration,
    pub probe: Duration,
    pub poll: Duration,
    pub profile_release: Duration,
    pub msal_key: Duration,
    pub jitter_min: Duration,
    pub jitter_max: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Timeouts {
            start: Duration::from_secs(20),
            stop: Duration::from_secs(15),
            probe: Duration::from_secs(5),
            poll: Duration::from_millis(250),
            msal_key: Duration::from_millis(500),
            profile_release: Duration::from_secs(2),
            jitter_min: Duration::ZERO,
            jitter_max: Duration::ZERO,
        }
    }
}

struct Inner {
    config: Config,
    launcher: Arc<dyn Launcher>,
    timeouts: Timeouts,
    operation: Mutex<()>,
    wanted: AtomicBool,
    /// The idle work browser was stopped on purpose and must not come back until a call needs it.
    asleep: AtomicBool,
    /// Teams of this profile runs behind the MCAS proxy, loaded from the marker next to the
    /// mode file.
    mcas: AtomicBool,
    /// Set for a Firefox browser, which speaks WebDriver BiDi instead of CDP.
    bidi: Option<Bidi>,
    /// How long the Teams page has fresh tokens but none for IC3, for the sign-in fallback.
    other_wait: std::sync::Mutex<Option<crate::sign_in_ready::OtherWait>>,
    /// When the home sign-in window opened, in unix ms. 0 while there is none.
    sign_in_since_ms: AtomicU64,
    /// The port's owner, kept while the port answers; this profile's browser only while its
    /// process runs, so a listener that replaced it is checked again.
    owner: std::sync::Mutex<Option<Owner>>,
    /// Counts the app's launches of the browser, so watchers reconnect at once.
    launches: tokio::sync::watch::Sender<u64>,
    restart_due: tokio::sync::watch::Sender<Option<tokio::time::Instant>>,
    restart_asked: AtomicBool,
    /// The user name of the account that signs in, when the app knows one.
    login_hint: std::sync::OnceLock<Box<dyn Fn() -> Option<String> + Send + Sync>>,
    /// Whether a call runs through the page, when the app can tell.
    page_held: std::sync::OnceLock<Box<dyn Fn() -> bool + Send + Sync>>,
    /// Work or personal surface(s) this browser session opens and parks.
    apps: &'static [App],
    /// The app's end of the debugging pipe of the browser it started last, for Chromium on
    /// Linux and macOS. Replaced on every launch; closed once that browser is gone.
    pipe: std::sync::Mutex<Option<PipeConnection>>,
}

#[derive(Clone)]
pub struct Browser {
    inner: Arc<Inner>,
}

/// Marker that Teams runs behind the MCAS proxy, next to the mode file
/// (`rusty-teams-chrome.mode` gives `rusty-teams-chrome.mcas`).
fn mcas_marker(config: &Config) -> std::path::PathBuf {
    config.mode_file.with_extension("mcas")
}

fn write_mcas_marker(marker: &std::path::Path) -> std::io::Result<()> {
    std::fs::write(marker, "mcas")
}

/// A marker that is gone already is fine.
fn remove_mcas_marker(marker: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_file(marker) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// The Teams start URLs among `urls` with `login_hint` added; the others unchanged.
fn with_login_hint(urls: Vec<String>, hint: Option<&str>) -> Vec<String> {
    let Some(hint) = hint.map(str::trim).filter(|hint| hint.contains('@')) else {
        return urls;
    };
    let teams = [
        App::Teams.start_url(false),
        App::Teams.start_url(true),
        App::Personal.start_url(false),
        App::Personal.start_url(true),
    ];
    urls.into_iter()
        .map(|start| {
            let is_teams = teams.iter().any(|teams| start.starts_with(teams));
            match url::Url::parse(&start) {
                Ok(mut url) if is_teams => {
                    url.query_pairs_mut().append_pair("login_hint", hint);
                    url.into()
                }
                _ => start,
            }
        })
        .collect()
}

pub(crate) fn start_urls(apps: &[App], mcas: bool) -> Vec<String> {
    apps.iter()
        .map(|app| app.start_url(mcas).to_owned())
        .collect()
}

pub(crate) fn park_urls(apps: &[App], mcas: bool) -> Vec<String> {
    apps.iter()
        .map(|app| app.park_url(mcas).to_owned())
        .collect()
}

/// Teams opened in a guest tenant, as its deep links do; that tenant's sign-in (e.g. MFA) shows there.
/// `None` for anything that is not a tenant id.
pub fn tenant_start_url(tenant_id: &str) -> Option<String> {
    tenant_url(tenant_id, false)
}

fn tenant_url(tenant_id: &str, mcas: bool) -> Option<String> {
    let is_tenant_id = !tenant_id.is_empty()
        && tenant_id
            .chars()
            .all(|character| character.is_ascii_hexdigit() || character == '-');
    is_tenant_id.then(|| format!("{}?tenantId={tenant_id}", App::Teams.start_url(mcas)))
}

/// The normal start URLs, with Teams pointed at `tenant_id` so a later load stays in that org.
pub(crate) fn start_urls_for_tenant(mcas: bool, tenant_id: &str) -> Vec<String> {
    let mut urls = start_urls(&APPS, mcas);
    if let Some(teams) = tenant_url(tenant_id, mcas) {
        for url in &mut urls {
            if url.starts_with(App::Teams.start_url(mcas)) {
                *url = teams;
                break;
            }
        }
    }
    urls
}

pub(crate) fn jitter_between(min: Duration, max: Duration, random: u64) -> Duration {
    let span = max.saturating_sub(min).as_millis() as u64;
    if span == 0 {
        min
    } else {
        min + Duration::from_millis(random % (span + 1))
    }
}

pub(crate) fn random_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher, RandomState};
    RandomState::new().build_hasher().finish()
}

static NO_WINDOWS: AtomicBool = AtomicBool::new(false);

/// For a start without a screen: every sign-in window fails with [`BrowserError::NoWindow`].
pub fn open_no_windows() {
    NO_WINDOWS.store(true, Ordering::Relaxed);
}

impl Browser {
    pub fn detect() -> Result<Browser, BrowserError> {
        Ok(Browser::new(Config::detect()?))
    }

    pub fn detect_with_profile_names(
        chrome_profile: &str,
        firefox_profile: &str,
    ) -> Result<Browser, BrowserError> {
        Ok(Browser::new(Config::detect_with_profile_names(
            chrome_profile,
            firefox_profile,
        )?))
    }

    pub fn new(config: Config) -> Browser {
        Browser::with_apps(config, &APPS)
    }

    pub fn with_apps(config: Config, apps: &'static [App]) -> Browser {
        let launcher = Arc::new(SystemLauncher::new(config.clone()));
        Browser::with_launcher_apps(config, launcher, Timeouts::default(), apps)
    }

    pub fn with_launcher(
        config: Config,
        launcher: Arc<dyn Launcher>,
        timeouts: Timeouts,
    ) -> Browser {
        Browser::with_launcher_apps(config, launcher, timeouts, &APPS)
    }

    pub fn with_launcher_apps(
        config: Config,
        launcher: Arc<dyn Launcher>,
        timeouts: Timeouts,
        apps: &'static [App],
    ) -> Browser {
        let bidi = (config.engine == Engine::Firefox).then(|| Bidi::new(config.shared_port()));
        let mcas = AtomicBool::new(mcas_marker(&config).exists());
        Browser {
            inner: Arc::new(Inner {
                bidi,
                config,
                launcher,
                timeouts,
                operation: Mutex::new(()),
                wanted: AtomicBool::new(false),
                asleep: AtomicBool::new(false),
                mcas,
                other_wait: std::sync::Mutex::new(None),
                sign_in_since_ms: AtomicU64::new(0),
                owner: std::sync::Mutex::new(None),
                launches: tokio::sync::watch::Sender::new(0),
                restart_due: tokio::sync::watch::Sender::new(None),
                restart_asked: AtomicBool::new(false),
                login_hint: std::sync::OnceLock::new(),
                page_held: std::sync::OnceLock::new(),
                apps,
                pipe: std::sync::Mutex::new(None),
            }),
        }
    }

    pub fn config(&self) -> &Config {
        &self.inner.config
    }

    /// Where to read the user name of the account that signs in: the one the app is signed in as,
    /// or before that the one its user named. Teams passes a `login_hint` of its start URL on to
    /// its sign-in, so a sign-in in a fresh profile already names the account. Set once; later
    /// calls are ignored.
    pub fn set_login_hint(&self, hint: impl Fn() -> Option<String> + Send + Sync + 'static) {
        let _ = self.inner.login_hint.set(Box::new(hint));
    }

    /// Where to read whether a call runs through the page: the watchdog restarts no browser then.
    /// Set once; later calls are ignored.
    pub fn set_page_held(&self, held: impl Fn() -> bool + Send + Sync + 'static) {
        let _ = self.inner.page_held.set(Box::new(held));
    }

    pub(crate) fn page_held(&self) -> bool {
        self.inner.page_held.get().is_some_and(|held| held())
    }

    /// The app this profile is managing: `Personal` for a browser built with `PERSONAL_APPS`,
    /// `Teams` otherwise. `probe_renderer`/`teams_sign_in_ready` use this instead of hardcoding
    /// Teams, so one browser can serve either surface (ADR 0031).
    fn primary_app(&self) -> App {
        self.inner.apps.first().copied().unwrap_or(App::Teams)
    }

    /// The shared BiDi session of a Firefox browser; `None` for Chromium.
    pub fn bidi(&self) -> Option<&Bidi> {
        self.inner.bidi.as_ref()
    }

    /// The open debugging pipe of the browser this app started, when it talks over one.
    pub fn pipe(&self) -> Option<PipeConnection> {
        if !self.inner.config.uses_pipe() {
            return None;
        }
        self.inner
            .pipe
            .lock()
            .ok()?
            .clone()
            .filter(|pipe| !pipe.is_closed())
    }

    /// The channel to the running Chromium: its pipe, or its port. `None` while a pipe
    /// browser is not running.
    fn devtools(&self) -> Option<Devtools> {
        if self.inner.config.uses_pipe() {
            self.pipe().map(Devtools::Pipe)
        } else {
            Some(Devtools::Port(self.inner.config.port()))
        }
    }

    fn set_pipe(&self, pipe: Option<PipeConnection>) {
        if let Ok(mut held) = self.inner.pipe.lock()
            && let Some(previous) = std::mem::replace(&mut *held, pipe)
        {
            previous.shutdown();
        }
    }

    pub async fn status(&self) -> Result<Status, BrowserError> {
        if !self.is_running().await {
            return Ok(Status {
                running: false,
                mode: Mode::Visible,
                tabs: Vec::new(),
                login_state: LoginState::Unknown,
                sign_in_host: None,
            });
        }
        let tabs = self.tabs().await?;
        let from_teams = self.from_teams(&tabs).await;
        Ok(Status {
            running: true,
            mode: self.mode(),
            login_state: targets::login_state(&tabs, self.inner.apps, &from_teams),
            sign_in_host: targets::sign_in_page(&tabs, self.inner.apps, &from_teams)
                .and_then(|tab| tab.host.clone()),
            tabs,
        })
    }

    /// The [`targets::provider_candidates`] whose tab started on Teams: Chromium answers from the
    /// tab's history, Firefox from the first page its session saw in the tab.
    async fn from_teams(&self, tabs: &[Tab]) -> HashSet<String> {
        let candidates = targets::provider_candidates(tabs, self.inner.apps);
        if let Some(bidi) = &self.inner.bidi {
            return bidi.started_on_teams(candidates.iter().map(|tab| tab.id.as_str()));
        }
        let Some(devtools) = self.devtools() else {
            return HashSet::new();
        };
        let devtools = &devtools;
        let answers =
            futures_util::future::join_all(candidates.into_iter().map(|tab| async move {
                let history = devtools
                    .page_call(&tab.id, "Page.getNavigationHistory", json!({}), CDP_TIMEOUT)
                    .await;
                history
                    .is_ok_and(|history| targets::started_on_teams(&history))
                    .then(|| tab.id.clone())
            }))
            .await;
        answers.into_iter().flatten().collect()
    }

    pub async fn is_running(&self) -> bool {
        let running = if self.inner.config.uses_pipe() {
            // An open pipe to a live process: a slow answer is no sign of a dead browser, and
            // a hung renderer is the watchdog's probe to find.
            self.pipe().is_some() && self.inner.launcher.child_alive() != Some(false)
        } else if self.inner.bidi.is_none() {
            match self.devtools() {
                Some(devtools) => devtools.answers().await,
                None => false,
            }
        } else {
            http::request(self.inner.config.port(), "GET", "/", Duration::from_secs(2))
                .await
                .is_ok_and(|response| response.status == 200)
        };
        if !running {
            self.forget_owner();
        }
        running
    }

    /// Whether the browser process is still there: on the pipe the process this app started,
    /// which may still be writing its profile after its pipe closed; on a port, [`is_running`].
    ///
    /// [`is_running`]: Browser::is_running
    async fn alive(&self) -> bool {
        if !self.inner.config.uses_pipe() {
            return self.is_running().await;
        }
        self.inner
            .launcher
            .child_alive()
            .unwrap_or_else(|| self.pipe().is_some())
    }

    /// Whether the browser answers on its debugging channel now.
    async fn answers(&self) -> bool {
        if !self.inner.config.uses_pipe() {
            return self.is_running().await;
        }
        match self.devtools() {
            Some(devtools) => devtools.answers().await,
            None => false,
        }
    }

    pub async fn probe_renderer(&self) -> RendererState {
        let tabs = match self.tabs().await {
            Ok(tabs) => tabs,
            // Firefox keeps the session of a lost connection and refuses every new one until it
            // ends. A sign-in window stays: a restart would close it while the user types.
            Err(BrowserError::SessionTaken(_)) if !self.is_visible_managed() => {
                return RendererState::Hung;
            }
            // On the pipe `is_running` only sees a live process, so a browser that stopped
            // answering shows up here and nowhere else.
            Err(_) if self.inner.config.uses_pipe() => return RendererState::Hung,
            Err(_) => return RendererState::NoTab,
        };
        let Some(tab) = targets::app_tab(&tabs, self.primary_app()) else {
            return RendererState::NoTab;
        };
        if let Some(bidi) = &self.inner.bidi {
            let probe =
                tokio::time::timeout(self.inner.timeouts.probe, bidi.evaluate(&tab.id, "1+1"));
            return match probe.await {
                Ok(Ok(_)) => RendererState::Ok,
                _ => RendererState::Hung,
            };
        }
        let Some(devtools) = self.devtools() else {
            return RendererState::Hung;
        };
        let params = json!({ "expression": "1+1" });
        match devtools
            .page_call(
                &tab.id,
                "Runtime.evaluate",
                params,
                self.inner.timeouts.probe,
            )
            .await
        {
            Ok(_) => RendererState::Ok,
            Err(_) => RendererState::Hung,
        }
    }

    pub(crate) async fn restart_hung(&self) -> Result<(), BrowserError> {
        let _guard = self.inner.operation.lock().await;
        let headless = self.mode() == Mode::Headless;
        self.stop_locked(true).await?;
        self.launch_locked(headless).await?;
        if headless {
            self.dedupe_app_tabs_locked().await;
        }
        Ok(())
    }

    pub async fn tabs(&self) -> Result<Vec<Tab>, BrowserError> {
        if self.port_taken().await {
            return Err(BrowserError::PortTaken(self.inner.config.port()));
        }
        let tabs = if let Some(bidi) = &self.inner.bidi {
            bidi.tabs().await?
        } else {
            let devtools = self.devtools().ok_or_else(|| {
                BrowserError::NoBrowser("the browser's debugging pipe is closed".into())
            })?;
            targets::parse_tabs(&devtools.target_list().await?)?
        };
        self.note_mcas(&tabs);
        Ok(tabs)
    }

    /// Once Teams shows up behind the MCAS proxy, later launches and parking go there too.
    /// The marker next to the mode file keeps that across app restarts.
    fn note_mcas(&self, tabs: &[Tab]) {
        if self.behind_mcas() || !targets::has_mcas_app_tab(tabs) {
            return;
        }
        log::info!("Teams runs behind the Defender for Cloud Apps proxy: using the proxied origin");
        self.inner.mcas.store(true, Ordering::SeqCst);
        let marker = mcas_marker(&self.inner.config);
        if let Err(error) = write_mcas_marker(&marker) {
            log::warn!(
                "could not remember the MCAS proxy in {}: {error}",
                marker.display()
            );
        }
    }

    /// True when this profile's Teams runs behind the MCAS proxy: start and park go there.
    pub fn behind_mcas(&self) -> bool {
        self.inner.mcas.load(Ordering::SeqCst)
    }

    /// Teams signed in on its own host, so the MCAS proxy is not needed (anymore).
    fn forget_mcas(&self) {
        if !self.behind_mcas() {
            return;
        }
        log::info!(
            "Teams signed in without the Defender for Cloud Apps proxy: using the plain origin"
        );
        self.inner.mcas.store(false, Ordering::SeqCst);
        let marker = mcas_marker(&self.inner.config);
        if let Err(error) = remove_mcas_marker(&marker) {
            log::warn!("could not remove {}: {error}", marker.display());
        }
    }

    pub async fn ensure_running(&self) -> Result<(), BrowserError> {
        let _guard = self.inner.operation.lock().await;
        self.inner.wanted.store(true, Ordering::SeqCst);
        let waking = self.inner.asleep.load(Ordering::SeqCst);
        if self.is_running().await {
            if self.port_taken().await {
                return Err(BrowserError::PortTaken(self.inner.config.port()));
            }
            #[cfg(target_os = "macos")]
            {
                crate::launch::FIRST_CHROME_START.call_once(|| {});
                crate::launch::FIRST_FIREFOX_START.call_once(|| {});
            }
            self.adopt_session_locked().await?;
            self.ensure_tabs_locked().await?;
            self.inner.asleep.store(false, Ordering::SeqCst);
            return Ok(());
        }
        // A sleeping session comes back on the park page, not the Teams web app.
        let urls = if waking {
            park_urls(self.inner.apps, self.behind_mcas())
        } else {
            start_urls(self.inner.apps, self.behind_mcas())
        };
        match self.launch_with_urls_locked(true, urls).await {
            Ok(()) => {}
            Err(BrowserError::PortBusy(_)) => self.ensure_tabs_locked().await?,
            Err(error) => return Err(error),
        }
        self.dedupe_app_tabs_locked().await;
        self.inner.asleep.store(false, Ordering::SeqCst);
        Ok(())
    }

    pub async fn wake(&self, app: App) -> Result<(), BrowserError> {
        let _guard = self.inner.operation.lock().await;
        let tabs = self.tabs().await?;
        let candidates = tabs.iter().filter(|tab| tab.app == Some(app));
        let Some(tab) = candidates
            .clone()
            .find(|tab| tab.parked)
            .or_else(|| candidates.clone().next())
        else {
            return self.open_tab(app).await;
        };
        if let Some(bidi) = &self.inner.bidi {
            let navigate = bidi.navigate(&tab.id, app.start_url(self.behind_mcas()));
            return tokio::time::timeout(CDP_TIMEOUT, navigate)
                .await
                .map_err(|_| BrowserError::Cdp("browsingContext.navigate timed out".into()))?;
        }
        let Some(devtools) = self.devtools() else {
            return Err(BrowserError::NoBrowser(
                "the browser's debugging pipe is closed".into(),
            ));
        };
        devtools
            .page_call(
                &tab.id,
                "Page.navigate",
                json!({ "url": app.start_url(self.behind_mcas()) }),
                CDP_TIMEOUT,
            )
            .await
            .map(|_| ())
    }

    pub async fn ensure_tabs(&self) -> Result<(), BrowserError> {
        let _guard = self.inner.operation.lock().await;
        self.ensure_tabs_locked().await
    }

    /// The PID and the `.app` of our browser while it runs without a window, on macOS.
    pub fn windowless_app(&self) -> Option<(u32, std::path::PathBuf)> {
        if self.mode() != Mode::Headless {
            return None;
        }
        self.inner.launcher.app_bundle()
    }

    pub fn is_visible_managed(&self) -> bool {
        self.inner.config.mode_file.exists() && self.mode() == Mode::Visible
    }

    pub async fn teams_has_msal_cache(&self) -> bool {
        self.teams_msal_cache(false).await
    }

    /// Same cache check as [`Browser::teams_has_msal_cache`], including a tab parked on `robots.txt`.
    /// Sleep uses this: the park page is the Teams origin, so the token cache is still readable.
    pub async fn teams_has_msal_cache_on_parked_tab(&self) -> bool {
        self.teams_msal_cache(true).await
    }

    async fn teams_msal_cache(&self, allow_parked: bool) -> bool {
        let Ok(tabs) = self.tabs().await else {
            return false;
        };
        let Some(tab) = targets::app_tab(&tabs, App::Teams) else {
            return false;
        };
        if tab.parked && !allow_parked {
            return false;
        }
        let expression = "(() => { let access = false, refresh = false; for (let i = 0; i < localStorage.length; i++) { const key = localStorage.key(i) || ''; if (key.includes('accesstoken')) access = true; if (key.includes('refreshtoken')) refresh = true; } return access && refresh; })()";
        if let Some(bidi) = &self.inner.bidi {
            let evaluate = tokio::time::timeout(
                self.inner.timeouts.probe,
                bidi.evaluate(&tab.id, expression),
            );
            return matches!(evaluate.await, Ok(Ok(Value::Bool(true))));
        }
        let Some(devtools) = self.devtools() else {
            return Default::default();
        };
        let params = json!({ "expression": expression, "returnByValue": true });
        devtools
            .page_call(
                &tab.id,
                "Runtime.evaluate",
                params,
                self.inner.timeouts.probe,
            )
            .await
            .ok()
            .and_then(|value| value.pointer("/result/value")?.as_bool())
            .unwrap_or(false)
    }

    /// True when the app tab is signed in. For Work: the Teams page holds a still-valid access
    /// token for IC3, plain or decrypted from a sealed cache entry; other fresh tokens count
    /// only after `IC3_GRACE`. For Personal there is no IC3 token — ADR 0031 checks a fresh
    /// auth.fl.teams access token in page storage instead. Key names and expired unsealed
    /// entries do not count.
    pub async fn teams_sign_in_ready(&self) -> bool {
        if self.primary_app() == App::Personal {
            let Ok(tabs) = self.tabs().await else {
                return false;
            };
            let Some(tab) = targets::app_tab(&tabs, App::Personal) else {
                return false;
            };
            if tab.parked {
                return false;
            }
            return self.personal_sign_in_ready(tab).await;
        }
        use crate::sign_in_ready::{PageTokens, sign_in_ready};
        let tokens = self.teams_page_tokens().await;
        let Ok(mut wait) = self.inner.other_wait.lock() else {
            return tokens == PageTokens::Ic3;
        };
        let waited = wait.is_some();
        let ready = sign_in_ready(tokens, &mut wait, std::time::Instant::now());
        if ready && tokens == PageTokens::OnlyOther && waited {
            log::warn!(
                "Teams has no chat (IC3) token after sign-in, going on with its other tokens"
            );
        }
        ready
    }

    /// True when the Teams page holds a fresh access token of `realm` that the refused guest call
    /// can use, or one cached at or after `since_ms`. Any other fresh token of that tenant does
    /// not count: MFA often leaves those in the cache.
    pub async fn teams_guest_sign_in_ready(&self, realm: &str, since_ms: u64) -> bool {
        if tenant_start_url(realm).is_none() {
            return false;
        }
        let expression = crate::sign_in_ready::guest_page_expression(realm, since_ms);
        self.teams_page_flag(&expression).await
    }

    async fn teams_page_tokens(&self) -> crate::sign_in_ready::PageTokens {
        use crate::sign_in_ready::PageTokens;
        let Ok(tabs) = self.tabs().await else {
            return PageTokens::None;
        };
        let Some(tab) = targets::app_tab(&tabs, App::Teams) else {
            return PageTokens::None;
        };
        if tab.parked {
            return PageTokens::None;
        }
        let since_ms = self.inner.sign_in_since_ms.load(Ordering::SeqCst);
        let tokens = self.page_tokens_of(tab, since_ms).await;
        // only forget when no tab at all is proxied, else a plain tab next to a proxied one
        // would flip the flag on every poll. any fresh token shows the plain host works
        if tokens != PageTokens::None && !targets::has_mcas_app_tab(&tabs) {
            self.forget_mcas();
        }
        tokens
    }

    /// `since_ms` 0 counts every token, else only the ones of a sign-in after it
    async fn page_tokens_of(&self, tab: &Tab, since_ms: u64) -> crate::sign_in_ready::PageTokens {
        use crate::sign_in_ready::{PageTokens, page_tokens};
        let expression = crate::sign_in_ready::page_expression(since_ms);
        let expression = expression.as_str();
        if let Some(bidi) = &self.inner.bidi {
            let evaluate = tokio::time::timeout(
                self.inner.timeouts.probe,
                bidi.evaluate(&tab.id, expression),
            );
            return match evaluate.await {
                Ok(Ok(value)) => page_tokens(&value),
                _ => PageTokens::None,
            };
        }
        let Some(devtools) = self.devtools() else {
            return crate::sign_in_ready::PageTokens::None;
        };
        let params = json!({
            "expression": expression,
            "returnByValue": true,
            "awaitPromise": true
        });
        devtools
            .page_call(
                &tab.id,
                "Runtime.evaluate",
                params,
                self.inner.timeouts.probe,
            )
            .await
            .ok()
            .and_then(|value| value.pointer("/result/value").cloned())
            .map_or(PageTokens::None, |value| page_tokens(&value))
    }

    async fn teams_page_flag(&self, expression: &str) -> bool {
        self.teams_page_value(expression)
            .await
            .is_some_and(|value| crate::sign_in_ready::guest_sign_in_ready(&value))
    }

    /// What `expression` gives on the Teams tab. `None` without such a tab, or when it is parked.
    async fn teams_page_value(&self, expression: &str) -> Option<Value> {
        let tabs = self.tabs().await.ok()?;
        let tab = targets::app_tab(&tabs, App::Teams)?;
        if tab.parked {
            return None;
        }
        if let Some(bidi) = &self.inner.bidi {
            let evaluate = tokio::time::timeout(
                self.inner.timeouts.probe,
                bidi.evaluate(&tab.id, expression),
            );
            evaluate.await.ok()?.ok()
        } else {
            let devtools = self.devtools()?;
            let params = json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": true
            });
            devtools
                .page_call(
                    &tab.id,
                    "Runtime.evaluate",
                    params,
                    self.inner.timeouts.probe,
                )
                .await
                .ok()
                .and_then(|value| value.pointer("/result/value").cloned())
        }
    }

    /// Closes the login pages of `tenants` (Chromium only; Firefox keeps them). Returns how many.
    pub async fn close_tenant_login_tabs(&self, tenants: &[String]) -> usize {
        if self.inner.bidi.is_some() || tenants.is_empty() {
            return 0;
        }
        let _guard = self.inner.operation.lock().await;
        if self.port_taken().await {
            return 0;
        }
        let Some(devtools) = self.devtools() else {
            return 0;
        };
        let Ok(list) = devtools.target_list().await else {
            return 0;
        };
        let mut closed = 0;
        for id in targets::tenant_login_tab_ids(&list, tenants) {
            if devtools.close_tab(&id).await.is_ok() {
                closed += 1;
            }
        }
        closed
    }

    /// Personal (`teams.live.com`) ready check and account name: a fresh auth.fl.teams access
    /// token in page storage (used by consumer authz inside the page). Bearers never leave the
    /// page (ADR 0031).
    pub async fn personal_sign_in(&self, tab: &Tab) -> PersonalSignIn {
        let expression = PERSONAL_SIGN_IN_EXPRESSION.as_str();
        if let Some(bidi) = &self.inner.bidi {
            let evaluate = tokio::time::timeout(
                self.inner.timeouts.probe,
                bidi.evaluate(&tab.id, expression),
            );
            return match evaluate.await {
                Ok(Ok(value)) => parse_personal_sign_in(&value),
                _ => PersonalSignIn::default(),
            };
        }
        let Some(devtools) = self.devtools() else {
            return PersonalSignIn::default();
        };
        let params = json!({
            "expression": expression,
            "returnByValue": true,
            "awaitPromise": true
        });
        devtools
            .page_call(
                &tab.id,
                "Runtime.evaluate",
                params,
                self.inner.timeouts.probe,
            )
            .await
            .ok()
            .and_then(|value| value.pointer("/result/value").cloned())
            .map(|value| parse_personal_sign_in(&value))
            .unwrap_or_default()
    }

    pub async fn personal_sign_in_ready(&self, tab: &Tab) -> bool {
        self.personal_sign_in(tab).await.ready
    }

    /// The account name the personal tab names, when that same account is ready.
    pub async fn personal_account(&self) -> Option<String> {
        ready_personal_account(&self.personal_sign_in_report().await)
    }

    /// Ready flag and account name from the Teams Free tab, if any. Also from a parked one: it has
    /// the same storage.
    pub async fn personal_sign_in_report(&self) -> PersonalSignIn {
        let Ok(tabs) = self.tabs().await else {
            return PersonalSignIn::default();
        };
        let Some(tab) = targets::app_tab(&tabs, App::Personal) else {
            return PersonalSignIn::default();
        };
        self.personal_sign_in(tab).await
    }

    /// Closes the page tabs of `app` in this browser, including parked ones. Used to clear
    /// leftover personal tabs out of the work profile before a work sign-in.
    pub async fn close_app_tabs(&self, app: App) -> Result<usize, BrowserError> {
        tokio::time::timeout(CDP_TIMEOUT, self.close_app_tabs_inner(app))
            .await
            .map_err(|_| BrowserError::Cdp("closing app tabs timed out".into()))?
    }

    async fn close_app_tabs_inner(&self, app: App) -> Result<usize, BrowserError> {
        let _guard = self.inner.operation.lock().await;
        if self.port_taken().await {
            return Ok(0);
        }
        let tabs = self.tabs().await?;
        let ids = targets::app_tab_ids(&tabs, app);
        if ids.is_empty() {
            return Ok(0);
        }
        if let Some(bidi) = &self.inner.bidi {
            let mut closed = 0;
            for id in ids {
                if bidi.close_tab(&id).await.is_ok() {
                    closed += 1;
                }
            }
            return Ok(closed);
        }
        let Some(devtools) = self.devtools() else {
            return Ok(0);
        };
        let mut closed = 0;
        for id in ids {
            if devtools.close_tab(&id).await.is_ok() {
                closed += 1;
            }
        }
        Ok(closed)
    }

    pub async fn login_window(&self) -> Result<(), BrowserError> {
        // the window starts on the plain host, behind MCAS the sign-in redirects to the proxy
        // by itself. So a user who is not behind MCAS anymore gets the plain origin back.
        self.open_window(start_urls(self.inner.apps, false), true)
            .await
    }

    /// Brings the open sign-in window forward: selects its Teams tab and answers the
    /// browser's PID, so the app can raise that program. `None` when no window is open.
    pub async fn show_login_window(&self) -> Option<u32> {
        if !self.has_idle_login_window().await {
            return None;
        }
        self.select_sign_in_tab().await;
        self.browser_process().await
    }

    /// True when our visible sign-in browser runs and no restart is under way.
    async fn has_idle_login_window(&self) -> bool {
        let restarting = self.is_busy();
        let in_window_mode = self.is_visible_managed();
        if restarting || !in_window_mode {
            return false;
        }
        let running = self.is_running().await;
        running && !self.port_taken().await
    }

    /// Selects the pending sign-in page, or else the Teams tab.
    async fn select_sign_in_tab(&self) {
        let probe = self.inner.timeouts.probe;
        let found = tokio::time::timeout(probe, self.sign_in_tab_id()).await;
        let Ok(Some(tab_id)) = found else {
            log::debug!("no sign-in tab found to select");
            return;
        };
        let tab_was_selected = match &self.inner.bidi {
            Some(bidi) => self.select_tab_with_bidi(bidi, &tab_id).await,
            None => self.select_tab_with_devtools(&tab_id).await,
        };
        if !tab_was_selected {
            log::debug!("could not select the tab of the sign-in window");
        }
    }

    /// The sign-in page (Microsoft's or the organization's own), else the Teams tab.
    async fn sign_in_tab_id(&self) -> Option<String> {
        let tabs = self.tabs().await.ok()?;
        if let Some(microsoft_sign_in) = tabs.iter().find(|tab| tab.login) {
            return Some(microsoft_sign_in.id.clone());
        }
        let from_teams = self.from_teams(&tabs).await;
        let sign_in_page = targets::sign_in_page(&tabs, self.inner.apps, &from_teams);
        let tab = sign_in_page.or_else(|| targets::app_tab(&tabs, self.primary_app()))?;
        Some(tab.id.clone())
    }

    /// Firefox and Zen, over WebDriver BiDi.
    async fn select_tab_with_bidi(&self, bidi: &Bidi, tab_id: &str) -> bool {
        let probe = self.inner.timeouts.probe;
        let activated = tokio::time::timeout(probe, bidi.activate(tab_id)).await;
        matches!(activated, Ok(Ok(())))
    }

    /// Chromium, over the DevTools protocol.
    async fn select_tab_with_devtools(&self, tab_id: &str) -> bool {
        let Some(devtools) = self.devtools() else {
            return false;
        };
        let probe = self.inner.timeouts.probe;
        let brought_to_front = devtools
            .page_call(tab_id, "Page.bringToFront", json!({}), probe)
            .await;
        brought_to_front.is_ok()
    }

    /// The PID of the browser, known from its port or looked up.
    async fn browser_process(&self) -> Option<u32> {
        if let Some(pid) = self.known_process() {
            return Some(pid);
        }
        let launcher = self.inner.launcher.clone();
        let port = self.inner.config.port();
        tokio::task::spawn_blocking(move || launcher.window_pid(port))
            .await
            .ok()
            .flatten()
    }

    /// The visible window, opened on `urls` unless it is already showing.
    /// A guest sign-in passes that tenant's Teams URL.
    pub async fn login_window_at(&self, urls: Vec<String>) -> Result<(), BrowserError> {
        self.open_window(urls, false).await
    }

    async fn open_window(&self, urls: Vec<String>, home: bool) -> Result<(), BrowserError> {
        if NO_WINDOWS.load(Ordering::Relaxed) {
            return Err(BrowserError::NoWindow);
        }
        let _guard = self.inner.operation.lock().await;
        // a showing window can be in the middle of a sign-in, leave its storage alone
        if self.is_visible_managed() && self.is_running().await && !self.port_taken().await {
            return Ok(());
        }
        if home && self.primary_app() == App::Teams {
            let script = session::forget_sign_in_script(session::AfterForget::Blank);
            if !self.port_taken().await
                && self.teams_page_value(&script).await == Some(Value::Bool(true))
            {
                log::info!("Teams asked to sign in again: removed its old login");
            }
        }
        if home {
            self.clear_stale_teams_auth_locked().await;
        }
        let since_ms = if home { unix_millis() } else { 0 };
        self.inner
            .sign_in_since_ms
            .store(since_ms, Ordering::SeqCst);
        self.inner.wanted.store(true, Ordering::SeqCst);
        self.inner.asleep.store(false, Ordering::SeqCst);
        self.stop_locked(false).await?;
        self.launch_with_urls_locked(false, urls).await
    }

    /// Clears stale MSAL and `tmp.auth.v1.*` entries from the Teams tab's `localStorage` before
    /// reopening the visible sign-in window, so Teams performs a top-level OAuth navigation
    /// instead of showing cached chats with no login form. No-op when a fresh IC3 token exists.
    async fn clear_stale_teams_auth_locked(&self) {
        if self.primary_app() != App::Teams || self.port_taken().await {
            return;
        }
        let Ok(tabs) = self.tabs().await else {
            return;
        };
        let Some(tab) = targets::app_tab(&tabs, App::Teams) else {
            return;
        };
        // the health of the cache: every valid token counts, also one from before the last
        // sign-in window. the cutoff is only for when the current sign-in is done
        if self.page_tokens_of(tab, 0).await == crate::sign_in_ready::PageTokens::Ic3 {
            return;
        }
        let expression = crate::sign_in_ready::CLEAR_STALE_AUTH_EXPRESSION;
        let removed = if let Some(bidi) = &self.inner.bidi {
            tokio::time::timeout(
                self.inner.timeouts.probe,
                bidi.evaluate(&tab.id, expression),
            )
            .await
            .ok()
            .and_then(|outcome| outcome.ok())
            .and_then(|value| value.as_u64())
        } else if let Some(devtools) = self.devtools() {
            let params = json!({ "expression": expression, "returnByValue": true });
            devtools
                .page_call(
                    &tab.id,
                    "Runtime.evaluate",
                    params,
                    self.inner.timeouts.probe,
                )
                .await
                .ok()
                .and_then(|value| value.pointer("/result/value")?.as_u64())
        } else {
            None
        };
        if let Some(count) = removed
            && count > 0
        {
            log::info!(
                "Cleared {count} stale Teams auth entries before opening the sign-in window"
            );
        }
    }

    pub async fn headless(&self) -> Result<(), BrowserError> {
        self.headless_on(start_urls(self.inner.apps, self.behind_mcas()))
            .await
    }

    /// Headless on the park page, so sign-in does not reload the Teams web app (ADR 0059).
    pub async fn headless_parked(&self) -> Result<(), BrowserError> {
        self.headless_on(park_urls(self.inner.apps, self.behind_mcas()))
            .await
    }

    /// Headless again, with Teams opened in `tenant_id` so the shared tab stays in the guest org
    /// after its sign-in window hides. A plain load (`teams.cloud.microsoft/` without `tenantId`)
    /// is the home org.
    pub async fn headless_on_tenant(&self, tenant_id: &str) -> Result<(), BrowserError> {
        self.headless_on(start_urls_for_tenant(self.behind_mcas(), tenant_id))
            .await
    }

    async fn headless_on(&self, urls: Vec<String>) -> Result<(), BrowserError> {
        let _guard = self.inner.operation.lock().await;
        if self.inner.config.mode_file.exists()
            && self.mode() == Mode::Headless
            && self.is_running().await
            && !self.port_taken().await
        {
            return Ok(());
        }
        self.inner.wanted.store(true, Ordering::SeqCst);
        self.inner.asleep.store(false, Ordering::SeqCst);
        self.stop_locked(false).await?;
        self.launch_with_urls_locked(true, urls).await
    }

    /// Every cookie the running browser holds, in the CDP `Storage.getCookies` shape.
    pub async fn cookies(&self) -> Result<Value, BrowserError> {
        if let Some(bidi) = self.bidi() {
            return crate::bidi_transport::all_cookies(bidi).await;
        }
        let Some(devtools) = self.devtools() else {
            return Err(BrowserError::NoBrowser(
                "the browser's debugging pipe is closed".into(),
            ));
        };
        devtools
            .browser_call("Storage.getCookies", json!({}), CDP_TIMEOUT)
            .await
    }

    /// Writes cookies from [`Browser::cookies`] / `Storage.setCookies` parameters.
    pub async fn set_cookies(&self, params: Value) -> Result<(), BrowserError> {
        if let Some(bidi) = self.bidi() {
            return crate::bidi_transport::set_cookies(bidi, &params).await;
        }
        let Some(devtools) = self.devtools() else {
            return Err(BrowserError::NoBrowser(
                "the browser's debugging pipe is closed".into(),
            ));
        };
        devtools
            .browser_call("Storage.setCookies", params, CDP_TIMEOUT)
            .await
            .map(drop)
    }

    pub async fn stop(&self) -> Result<(), BrowserError> {
        let _guard = self.inner.operation.lock().await;
        self.inner.wanted.store(false, Ordering::SeqCst);
        self.stop_locked(false).await
    }

    /// Stops the idle headless browser. The watchdog leaves it down until [`Browser::wake_from_sleep`].
    /// `stop` keeps the MSAL cache-key cookie, so the next start can still read the token cache.
    pub async fn fall_asleep(&self) -> Result<(), BrowserError> {
        self.fall_asleep_if(|| true, false).await
    }

    /// Like [`Browser::fall_asleep`], but only if `still_idle` still holds after the operation lock.
    /// Rechecks the sign-in window, login state and, for Chromium, that the Teams tab is parked.
    pub async fn fall_asleep_if_idle(
        &self,
        still_idle: impl FnOnce() -> bool + Send,
    ) -> Result<(), BrowserError> {
        self.fall_asleep_if(still_idle, true).await
    }

    async fn fall_asleep_if(
        &self,
        still_idle: impl FnOnce() -> bool + Send,
        recheck: bool,
    ) -> Result<(), BrowserError> {
        let _guard = self.inner.operation.lock().await;
        // Same lock as wake and stop, so a wake cannot reclaim the process and then lose it.
        if recheck && !self.sleep_still_allowed(still_idle).await {
            return Ok(());
        }
        self.inner.asleep.store(true, Ordering::SeqCst);
        self.inner.wanted.store(false, Ordering::SeqCst);
        if let Err(error) = self.stop_locked(false).await {
            self.inner.asleep.store(false, Ordering::SeqCst);
            self.inner.wanted.store(true, Ordering::SeqCst);
            return Err(error);
        }
        log::info!("managed browser asleep");
        Ok(())
    }

    async fn sleep_still_allowed(&self, still_idle: impl FnOnce() -> bool + Send) -> bool {
        if !still_idle() || self.is_visible_managed() || self.is_asleep() {
            return false;
        }
        let Ok(status) = self.status().await else {
            return false;
        };
        if !status.running || status.login_state == LoginState::Required {
            return false;
        }
        if self.behind_mcas() {
            return false;
        }
        if self.inner.bidi.is_none()
            && !status
                .tabs
                .iter()
                .any(|tab| tab.app == Some(App::Teams) && tab.parked)
        {
            return false;
        }
        true
    }

    pub fn is_asleep(&self) -> bool {
        self.inner.asleep.load(Ordering::SeqCst)
    }

    /// Starts the sleeping browser headless: parked for a token lookup, or on the Teams start URL to renew.
    pub async fn wake_from_sleep(&self, parked: bool) -> Result<(), BrowserError> {
        let _guard = self.inner.operation.lock().await;
        if !self.inner.asleep.load(Ordering::SeqCst) && self.is_running().await {
            return Ok(());
        }
        self.inner.wanted.store(true, Ordering::SeqCst);
        let mcas = self.behind_mcas();
        let urls = if parked && !mcas {
            park_urls(self.inner.apps, mcas)
        } else {
            start_urls(self.inner.apps, mcas)
        };
        if self.is_running().await {
            // Sleep holds this lock until the process is gone. A live process here was not asleep.
            self.inner.asleep.store(false, Ordering::SeqCst);
            return Ok(());
        }
        self.launch_with_urls_locked(true, urls).await?;
        self.inner.asleep.store(false, Ordering::SeqCst);
        log::info!(
            "managed browser awake on {}",
            if parked && !mcas {
                "the park page"
            } else {
                "Teams"
            }
        );
        Ok(())
    }

    /// Like [`Browser::stop`], but kills the listener when it does not close in time.
    /// `Ok` only when nothing listens on the port any more.
    pub async fn stop_or_kill(&self) -> Result<(), BrowserError> {
        let _guard = self.inner.operation.lock().await;
        self.inner.wanted.store(false, Ordering::SeqCst);
        self.inner.asleep.store(false, Ordering::SeqCst);
        self.stop_locked(true).await
    }

    pub(crate) fn is_wanted(&self) -> bool {
        self.inner.wanted.load(Ordering::SeqCst)
    }

    pub(crate) fn set_wanted(&self, wanted: bool) {
        self.inner.wanted.store(wanted, Ordering::SeqCst);
    }

    pub fn is_busy(&self) -> bool {
        self.inner.operation.try_lock().is_err()
    }

    /// The browser-level DevTools socket of this profile's browser while the app wants it, on the
    /// loopback port the app checked: never an address the port's answer points elsewhere.
    #[cfg(target_os = "linux")]
    pub(crate) async fn devtools_url(&self) -> Option<String> {
        if !self.is_wanted() || self.inner.config.uses_pipe() {
            return None;
        }
        let Some(info) = crate::devtools::version(self.inner.config.port()).await else {
            self.forget_owner();
            return None;
        };
        if self.port_taken().await {
            return None;
        }
        let path = url::Url::parse(&info.websocket_url).ok()?.path().to_owned();
        path.starts_with("/devtools/browser/")
            .then(|| format!("ws://127.0.0.1:{}{path}", self.inner.config.port()))
    }

    /// Where the identity broker's sign-in interception attaches while the app wants the
    /// browser: its debugging pipe, or the browser-level socket on its port.
    #[cfg(target_os = "linux")]
    pub(crate) async fn sso_channel(&self) -> Option<crate::broker_sso::SsoChannel> {
        if !self.inner.config.uses_pipe() {
            return self
                .devtools_url()
                .await
                .map(crate::broker_sso::SsoChannel::Socket);
        }
        if !self.is_wanted() {
            return None;
        }
        self.pipe().map(crate::broker_sso::SsoChannel::Pipe)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn launches(&self) -> tokio::sync::watch::Receiver<u64> {
        self.inner.launches.subscribe()
    }

    /// When the watchdog restarts a browser that does not answer, `None` while it answers.
    pub fn restart_due(&self) -> tokio::sync::watch::Receiver<Option<tokio::time::Instant>> {
        self.inner.restart_due.subscribe()
    }

    pub(crate) fn set_restart_due(&self, due: Option<tokio::time::Instant>) {
        self.inner
            .restart_due
            .send_if_modified(|shown| std::mem::replace(shown, due) != due);
    }

    /// Lets the watchdog restart a browser that does not answer now, not when the restart is due.
    pub fn ask_restart(&self) {
        self.inner.restart_asked.store(true, Ordering::SeqCst);
    }

    pub(crate) fn take_restart_request(&self) -> bool {
        self.inner.restart_asked.swap(false, Ordering::SeqCst)
    }

    fn mode(&self) -> Mode {
        std::fs::read_to_string(&self.inner.config.mode_file)
            .map(|content| Mode::from_mode_file(&content))
            .unwrap_or(Mode::Visible)
    }

    async fn ensure_tabs_locked(&self) -> Result<(), BrowserError> {
        let tabs = self.tabs().await?;
        let from_teams = self.from_teams(&tabs).await;
        let sign_in_pending = targets::sign_in_pending(&tabs, self.inner.apps, &from_teams);
        for app in self.inner.apps.iter().copied() {
            if targets::app_tab(&tabs, app).is_none() && !sign_in_pending {
                self.open_tab(app).await?;
            }
        }
        Ok(())
    }

    pub(crate) fn jitter(&self) -> Duration {
        let timeouts = &self.inner.timeouts;
        jitter_between(timeouts.jitter_min, timeouts.jitter_max, random_u64())
    }

    async fn dedupe_app_tabs_locked(&self) {
        if let Err(error) = self.try_dedupe_app_tabs().await {
            log::warn!("could not close duplicate Teams tabs: {error}");
        }
    }

    async fn try_dedupe_app_tabs(&self) -> Result<(), BrowserError> {
        let tabs = self.tabs().await?;
        if let Some(bidi) = &self.inner.bidi {
            for id in targets::closable_tab_ids(&tabs, self.inner.apps, &Default::default()) {
                bidi.close_tab(&id).await?;
            }
            return Ok(());
        }
        let devtools = self
            .devtools()
            .ok_or_else(|| BrowserError::NoBrowser(self.inner.config.port().to_string()))?;
        let result = devtools
            .browser_call("Target.getTargets", json!({}), CDP_TIMEOUT)
            .await?;
        let attached = targets::attached_target_ids(&result);
        for id in targets::closable_tab_ids(&tabs, self.inner.apps, &attached) {
            devtools.close_tab(&id).await?;
        }
        Ok(())
    }

    async fn open_tab(&self, app: App) -> Result<(), BrowserError> {
        self.open_url(&app.start_url(self.behind_mcas())).await
    }

    async fn open_url(&self, url: &str) -> Result<(), BrowserError> {
        if let Some(bidi) = &self.inner.bidi {
            return tokio::time::timeout(OPEN_TAB_TIMEOUT, bidi.open_tab(url))
                .await
                .map_err(|_| BrowserError::Cdp("opening the app tab timed out".into()))?;
        }
        let devtools = self.devtools().ok_or_else(|| {
            BrowserError::NoBrowser("the browser's debugging pipe is closed".into())
        })?;
        devtools.open_url(url, OPEN_TAB_TIMEOUT).await
    }

    async fn launch_locked(&self, headless: bool) -> Result<(), BrowserError> {
        self.launch_with_urls_locked(headless, start_urls(self.inner.apps, self.behind_mcas()))
            .await
    }

    async fn launch_with_urls_locked(
        &self,
        headless: bool,
        start_urls: Vec<String>,
    ) -> Result<(), BrowserError> {
        let config = &self.inner.config;
        tokio::time::sleep(self.jitter()).await;
        if self.is_running().await {
            if self.port_taken().await {
                return Err(BrowserError::PortTaken(config.port()));
            }
            #[cfg(target_os = "macos")]
            {
                crate::launch::FIRST_CHROME_START.call_once(|| {});
                crate::launch::FIRST_FIREFOX_START.call_once(|| {});
            }
            return Err(BrowserError::PortBusy(config.port()));
        }
        let hint = self.inner.login_hint.get().and_then(|hint| hint());
        let request = LaunchRequest {
            headless,
            start_urls: with_login_hint(start_urls, hint.as_deref()),
        };
        self.forget_owner();
        if config.uses_pipe() && self.alive().await {
            // The previous browser of this app outlived its pipe: a new one would only hand its
            // start over to it through the profile lock.
            self.set_pipe(None);
            let launcher = self.inner.launcher.clone();
            let port = config.port();
            let _ = tokio::task::spawn_blocking(move || launcher.kill_listener(port)).await;
        }
        if config.uses_pipe() || config.engine == Engine::Firefox {
            let launcher = self.inner.launcher.clone();
            tokio::task::spawn_blocking(move || launcher.stop_profile_holder())
                .await
                .map_err(|error| BrowserError::Launch(std::io::Error::other(error)))??;
        }
        config.renew_port();
        let pipe = self.inner.launcher.spawn(&request)?;
        if config.uses_pipe() && pipe.is_none() {
            return Err(BrowserError::Launch(std::io::Error::other(
                "the browser was started without its debugging pipe",
            )));
        }
        self.set_pipe(pipe);
        self.inner.launches.send_modify(|launches| *launches += 1);
        let mode = if headless {
            Mode::Headless
        } else {
            Mode::Visible
        };
        if let Some(parent) = config.mode_file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&config.mode_file, mode.file_content())?;
        self.wait_until_running().await?;
        if let Some(bidi) = &self.inner.bidi
            && request
                .start_urls
                .iter()
                .all(|url| targets::is_app_url(url))
            && let Err(error) = bidi.note_launched().await
        {
            log::warn!("could not note the launched tabs: {error}");
        }
        self.open_ignored_start_urls(&request.start_urls).await
    }

    /// Opens the start URLs as tabs when the browser showed its own startup page instead.
    /// Best effort: the browser is already up, so a failure here only logs; `ensure_tabs` and the
    /// watchdog open a missing app tab later.
    async fn open_ignored_start_urls(&self, start_urls: &[String]) -> Result<(), BrowserError> {
        if let Err(error) = self.try_open_ignored_start_urls(start_urls).await {
            log::warn!("could not check the browser's start tabs: {error}");
        }
        Ok(())
    }

    async fn try_open_ignored_start_urls(&self, start_urls: &[String]) -> Result<(), BrowserError> {
        let deadline = tokio::time::Instant::now() + START_TAB_WAIT;
        let poll = self.inner.timeouts.poll;
        let tabs = loop {
            let tabs = self.tabs().await?;
            if targets::start_tabs_settled(&tabs) || tokio::time::Instant::now() >= deadline {
                break tabs;
            }
            tokio::time::sleep(poll).await;
        };
        if !targets::start_urls_ignored(&tabs) {
            return Ok(());
        }
        // A browser may list its own page a moment before the command-line tabs: look again.
        tokio::time::sleep(poll * 2).await;
        if !targets::start_urls_ignored(&self.tabs().await?) {
            return Ok(());
        }
        log::info!("the browser ignored its start URLs: opening them as tabs");
        for url in start_urls {
            if let Err(error) = self.open_url(url).await {
                log::warn!("could not open a start URL as a tab: {error}");
            }
        }
        Ok(())
    }

    async fn wait_until_stopped(&self) -> bool {
        let timeouts = &self.inner.timeouts;
        let deadline = tokio::time::Instant::now() + timeouts.stop;
        while tokio::time::Instant::now() < deadline && self.alive().await {
            tokio::time::sleep(timeouts.poll).await;
        }
        !self.alive().await
    }

    async fn wait_until_running(&self) -> Result<(), BrowserError> {
        let timeouts = &self.inner.timeouts;
        let deadline = tokio::time::Instant::now() + timeouts.start;
        while tokio::time::Instant::now() < deadline {
            // The owner is told only once the port answers; checked before, a listener that
            // binds in between would pass.
            if self.answers().await {
                if self.port_taken().await {
                    return Err(BrowserError::PortTaken(self.inner.config.port()));
                }
                return Ok(());
            }
            tokio::time::sleep(timeouts.poll).await;
        }
        if self.inner.config.uses_pipe() {
            // A browser that never answered on its pipe (one that dropped descriptors 3 and 4)
            // must not stay behind: close the pipe and stop the process.
            self.set_pipe(None);
            let launcher = self.inner.launcher.clone();
            let port = self.inner.config.port();
            let _ = tokio::task::spawn_blocking(move || launcher.kill_listener(port)).await;
            return Err(BrowserError::PipeTimeout {
                seconds: timeouts.start.as_secs(),
            });
        }
        Err(BrowserError::StartTimeout {
            port: self.inner.config.port(),
            seconds: timeouts.start.as_secs(),
        })
    }

    /// A Firefox that still holds the session of an earlier, crashed app run cannot be driven;
    /// restart it so this process gets the session.
    async fn adopt_session_locked(&self) -> Result<(), BrowserError> {
        let Some(bidi) = &self.inner.bidi else {
            return Ok(());
        };
        match bidi.connect().await {
            Err(BrowserError::SessionTaken(_)) if !self.page_held() => {
                self.stop_locked(true).await?;
                self.launch_locked(true).await
            }
            outcome => outcome,
        }
    }

    /// Asks the browser to quit: Chromium over CDP, Firefox through its BiDi session and then
    /// SIGTERM, which also stops a Firefox whose session another process holds.
    async fn close_gracefully(&self) {
        if let Some(bidi) = &self.inner.bidi {
            // The window that just signed in is stopped to go headless: keep its MSAL key first.
            let budget = self.inner.timeouts.msal_key;
            match tokio::time::timeout(budget, crate::bidi_transport::keep_msal_cache_key(bidi))
                .await
            {
                Ok(Ok(())) => {}
                Ok(Err(error)) => log::warn!("MSAL cache key not kept across the restart: {error}"),
                Err(_) => {
                    log::warn!("MSAL cache key not kept within the {budget:?} stop budget")
                }
            }
            let launcher = self.inner.launcher.clone();
            let port = self.inner.config.port();
            let pid = {
                let launcher = launcher.clone();
                tokio::task::spawn_blocking(move || launcher.browser_pid(port))
                    .await
                    .ok()
                    .flatten()
            };
            let asked_at = std::time::Instant::now();
            // NOTE: https://w3c.github.io/webdriver-bidi/#command-browser-close closes the
            // connections in parallel with the answer, so a dropped connection still means a quit.
            let asked =
                match tokio::time::timeout(QUIT_ANSWER, crate::bidi_transport::quit(bidi)).await {
                    Ok(Ok(())) => true,
                    Ok(Err(BrowserError::SessionTaken(_) | BrowserError::NoBrowser(_))) => false,
                    Ok(Err(error)) => {
                        log::info!("browser.close: {error}");
                        true
                    }
                    Err(_) => {
                        log::warn!("browser.close got no answer within {QUIT_ANSWER:?}");
                        true
                    }
                };
            let term_at = if asked {
                asked_at + QUIT_GRACE
            } else {
                asked_at
            };
            let give_up = asked_at + crate::process::EXIT_WAIT;
            let _ = tokio::task::spawn_blocking(move || match pid {
                Some(pid) => launcher.stop_pid(&pid, term_at, give_up),
                None => {
                    std::thread::sleep(
                        term_at.saturating_duration_since(std::time::Instant::now()),
                    );
                    launcher.terminate_listener(port)
                }
            })
            .await;
        } else if let Some(devtools) = self.devtools()
            && devtools.answers().await
        {
            let budget = self.inner.timeouts.msal_key;
            if let Err(error) = tokio::time::timeout(budget, keep_msal_cache_key(&devtools)).await {
                log::warn!("MSAL cache key not kept within the {budget:?} stop budget: {error}");
            }
            devtools.close_browser().await;
        }
    }

    /// True when another program answers on the port: it is never driven, adopted, closed or
    /// killed. A listener whose owner cannot be told is taken as this profile's browser.
    pub async fn port_taken(&self) -> bool {
        if self.inner.config.uses_pipe() {
            // No port: only the process that started the browser holds its pipe.
            return false;
        }
        let port = self.inner.config.port();
        if !crate::launch::answers(port).await {
            self.forget_owner();
            return false;
        }
        let cached = self.inner.owner.lock().ok().and_then(|owner| *owner);
        match cached {
            Some(Owner::Other) => return true,
            // While this browser runs it holds the port, so no other program can listen on it.
            Some(Owner::This { pid }) if self.inner.launcher.alive(pid) => return false,
            _ => {}
        }
        let launcher = self.inner.launcher.clone();
        let owner = tokio::task::spawn_blocking(move || launcher.runs_own_profile(port))
            .await
            .ok()
            .flatten();
        if let Ok(mut cached) = self.inner.owner.lock() {
            *cached = owner;
        }
        owner == Some(Owner::Other)
    }

    fn forget_owner(&self) {
        if let Ok(mut owner) = self.inner.owner.lock() {
            *owner = None;
        }
    }

    async fn stop_locked(&self, kill_fallback: bool) -> Result<(), BrowserError> {
        self.forget_owner();
        if !self.alive().await || self.port_taken().await {
            if self.inner.config.uses_pipe() || self.inner.config.engine == Engine::Firefox {
                // No debugging channel of this process answers, but another browser may still
                // hold the profile: one an earlier app version left on a port, or a Firefox
                // that closed its port and hung.
                self.set_pipe(None);
                let launcher = self.inner.launcher.clone();
                tokio::task::spawn_blocking(move || launcher.stop_profile_holder())
                    .await
                    .map_err(|error| BrowserError::Launch(std::io::Error::other(error)))??;
            }
            return Ok(());
        }
        let pid = self.known_process();
        self.forget_owner();
        self.close_gracefully().await;
        let timeouts = &self.inner.timeouts;
        if !self.wait_until_stopped().await {
            if self.port_taken().await {
                return Err(BrowserError::PortTaken(self.inner.config.port()));
            }
            if let Some(pipe) = self.pipe() {
                // Chromium quits once its command stream ends.
                pipe.shutdown();
                self.wait_until_stopped().await;
            }
            if kill_fallback && self.alive().await {
                let launcher = self.inner.launcher.clone();
                let port = self.inner.config.port();
                let _ = tokio::task::spawn_blocking(move || launcher.kill_listener(port)).await;
                self.wait_until_stopped().await;
            }
        }
        if self.inner.config.uses_pipe() && !self.alive().await {
            self.set_pipe(None);
        }
        self.forget_owner();
        if self.alive().await {
            return Err(BrowserError::StopTimeout {
                port: self.inner.config.port(),
                seconds: timeouts.stop.as_secs(),
            });
        }
        if self.inner.config.engine == Engine::Firefox {
            // The port can close while the process still holds the profile (Zen, #820).
            let launcher = self.inner.launcher.clone();
            tokio::task::spawn_blocking(move || launcher.stop_profile_holder())
                .await
                .map_err(|error| BrowserError::Launch(std::io::Error::other(error)))??;
        }
        self.wait_until_profile_released(pid).await;
        Ok(())
    }

    /// The browser still writes its profile after the debugging port closed, and Chromium drops its
    /// profile lock even before that, so only the end of process `pid` tells that the profile is
    /// free. Without a known process the whole time is waited.
    async fn wait_until_profile_released(&self, pid: Option<u32>) {
        let limit = self.inner.timeouts.profile_release;
        let Some(pid) = pid else {
            return tokio::time::sleep(limit).await;
        };
        let deadline = tokio::time::Instant::now() + limit;
        while self.inner.launcher.alive(pid) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(EXIT_POLL).await;
        }
    }

    /// The process of this profile's browser, when its end can be told.
    fn known_process(&self) -> Option<u32> {
        match self.inner.owner.lock().ok().and_then(|owner| *owner) {
            Some(Owner::This { pid }) if self.inner.launcher.alive(pid) => Some(pid),
            _ => None,
        }
    }
}

fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// Gives MSAL's session-cookie cache key an expiry so the next start can still read the token
/// cache (#84). Best effort: a failure only means one more sign-in, so it is logged and the stop goes on.
async fn keep_msal_cache_key(devtools: &Devtools) {
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let outcome = async {
        let cookies = devtools
            .browser_call("Storage.getCookies", json!({}), CDP_TIMEOUT)
            .await?;
        let Some(params) = session::msal_key::persisted_key_cookies(&cookies, now_secs) else {
            return Ok(());
        };
        devtools
            .browser_call("Storage.setCookies", params, CDP_TIMEOUT)
            .await
            .map(|_| ())
    }
    .await;
    if let Err(error) = outcome {
        log::warn!("MSAL cache key not kept across the restart: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_stays_in_range() {
        let (min, max) = (Duration::from_millis(500), Duration::from_secs(2));
        assert_eq!(jitter_between(min, max, 0), min);
        assert_eq!(jitter_between(min, max, 1500), max);
        assert_eq!(jitter_between(min, max, 1501), Duration::from_millis(500));
        assert_eq!(jitter_between(min, min, 99), min);
        assert!((0..50).all(|seed| (min..=max).contains(&jitter_between(
            min,
            max,
            random_u64().wrapping_add(seed)
        ))));
    }

    #[test]
    fn a_guest_tenant_opens_teams_in_that_tenant_and_nothing_else() {
        assert_eq!(
            tenant_start_url("aaaa-01").as_deref(),
            Some("https://teams.cloud.microsoft/?tenantId=aaaa-01")
        );
        assert_eq!(tenant_start_url("x&y"), None);
        assert_eq!(tenant_start_url(""), None);
        assert_eq!(
            start_urls_for_tenant(false, "aaaa-01"),
            ["https://teams.cloud.microsoft/?tenantId=aaaa-01"]
        );
        assert_eq!(
            start_urls_for_tenant(true, "aaaa-01"),
            ["https://teams.cloud.microsoft.mcas.ms/?tenantId=aaaa-01"]
        );
        assert_eq!(
            start_urls_for_tenant(false, "not a tenant"),
            start_urls(&APPS, false)
        );
    }

    #[test]
    fn only_teams_starts() {
        assert_eq!(start_urls(&APPS, false), ["https://teams.cloud.microsoft/"]);
        assert_eq!(
            start_urls(&APPS, true),
            ["https://teams.cloud.microsoft.mcas.ms/"]
        );
        assert_eq!(
            start_urls(&crate::targets::PERSONAL_APPS, false),
            ["https://teams.live.com/"]
        );
    }

    #[test]
    fn personal_ready_expression_checks_for_an_auth_fl_teams_access_token() {
        assert!(PERSONAL_SIGN_IN_EXPRESSION.contains("auth\\.fl\\.teams\\.microsoft\\.com"));
        assert!(PERSONAL_SIGN_IN_EXPRESSION.contains("AccessToken"));
        assert!(PERSONAL_SIGN_IN_EXPRESSION.contains("expiresOn"));
        assert!(PERSONAL_SIGN_IN_EXPRESSION.contains("username"));
    }

    #[test]
    fn a_personal_sign_in_report_carries_the_account_name_when_present() {
        assert_eq!(
            parse_personal_sign_in(&json!({"ready": true, "account": " ada@example.test "})),
            PersonalSignIn {
                ready: true,
                account: Some("ada@example.test".to_owned()),
            }
        );
        assert_eq!(
            parse_personal_sign_in(&json!({"ready": true, "account": null})),
            PersonalSignIn {
                ready: true,
                account: None,
            }
        );
        assert_eq!(
            parse_personal_sign_in(&Value::Bool(true)),
            PersonalSignIn {
                ready: true,
                account: None,
            }
        );
        assert_eq!(
            parse_personal_sign_in(&json!({"ready": false})),
            PersonalSignIn::default()
        );
        assert_eq!(
            parse_personal_sign_in(&json!({"ready": true, "account": " "})),
            PersonalSignIn {
                ready: true,
                account: None,
            }
        );
    }

    #[test]
    fn the_known_account_rides_on_the_teams_start_urls() {
        let hint = Some("Ada+Lovelace@contoso.example");
        assert_eq!(
            with_login_hint(start_urls(&APPS, false), hint),
            ["https://teams.cloud.microsoft/?login_hint=Ada%2BLovelace%40contoso.example"]
        );
        assert_eq!(
            with_login_hint(start_urls_for_tenant(true, "aaaa-01"), hint),
            [
                "https://teams.cloud.microsoft.mcas.ms/?tenantId=aaaa-01&login_hint=Ada%2BLovelace%40contoso.example"
            ]
        );
        let other = vec!["https://outlook.cloud.microsoft/mail/".to_owned()];
        assert_eq!(with_login_hint(other.clone(), hint), other);
        assert_eq!(
            with_login_hint(start_urls(&APPS, false), None),
            start_urls(&APPS, false)
        );
        assert_eq!(
            with_login_hint(start_urls(&APPS, false), Some(" ")),
            start_urls(&APPS, false)
        );
        assert_eq!(
            with_login_hint(start_urls(&APPS, false), Some("not-a-name")),
            start_urls(&APPS, false)
        );
    }

    #[test]
    fn mcas_marker_sits_next_to_the_mode_file_and_comes_and_goes() {
        let dir = tempfile::tempdir().unwrap();
        let mode_file = dir.path().join("rusty-teams-chrome.mode");
        let marker = mode_file.with_extension("mcas");
        assert!(marker.ends_with("rusty-teams-chrome.mcas"));
        write_mcas_marker(&marker).unwrap();
        assert!(marker.exists());
        remove_mcas_marker(&marker).unwrap();
        assert!(!marker.exists());
        // removing twice is not an error
        remove_mcas_marker(&marker).unwrap();
    }
}
