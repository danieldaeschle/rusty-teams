//! The light page of a personal account (Teams Free): like a parked work tab, the hidden one moves to
//! a static page of its own origin, but here every request runs in that page, so it is in use all
//! the time. What differs from a work account:
//!
//! - No navigation while a script runs in the page ([`ParkClock::lease`]) or a call holds the tab.
//! - The page's own scripts need a Teams access token that only the running web app renews. The
//!   full page comes back shortly before the token ends, and the light one follows once there is a
//!   new token. The web app renews no token that is still good, so an earlier reload is no use.
//! - The message socket lives in the page, and so would one for calls. After each change to the
//!   light page this checks that they are back, which takes a working sign-in. If not, the full
//!   page returns, and after `MAX_PARK_FAILURES` the tab stays on it until the next start.
//! - No navigation without a network: it would trade a working page for an error page.
//!
//! The light page only saves memory: whatever goes wrong here ends on the full page, which is how
//! a personal account ran before.

use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use session::{App, BoxFuture, OpenedTab, ParkClock, TabControl};

use crate::park_landing::{Attempt, PARK_WAIT, landed};

const POLL: Duration = Duration::from_secs(15);
/// The web app renews a token in the last five minutes before it ends.
const RENEW_BEFORE_SECS: i64 = 4 * 60;
/// With less left the full page stays: it would have to come back soon.
const LIGHT_NEEDS_SECS: i64 = 20 * 60;
/// Five minutes.
const POLLS_WITHOUT_PEOPLE: u32 = 20;
const CLAIM_WAIT: Duration = Duration::from_secs(10);
const CLAIM_STEP: Duration = Duration::from_millis(100);
const NAVIGATE_WAIT: Duration = Duration::from_secs(15);
const CONTROL_WAIT: Duration = Duration::from_secs(5);
/// How long scripts wait at most for the full page to stop redirecting itself.
const SETTLE_WAIT: Duration = Duration::from_secs(10);
const SETTLE_STEP: Duration = Duration::from_millis(500);
/// The same loaded document in so many reads in a row counts as settled.
const SETTLED_READS: u32 = 4;
/// `timeOrigin` differs for each document, while the web app changes its URL without a new one.
const DOCUMENT_EXPRESSION: &str =
    "({ started: performance.timeOrigin, loaded: document.readyState === 'complete' })";
/// How long the sockets may take to come back on the light page.
const CONNECT_WAIT: Duration = Duration::from_secs(40);
const CHECK_STEP: Duration = Duration::from_secs(1);
/// Keeps the full page, for comparing and for support.
const FULL_PAGE_VARIABLE: &str = "RUSTY_TEAMS_FULL_PAGE";

/// Seconds left of the tokens the page's scripts use, found by what they are for. It counts the
/// same entries as `findBearer` in `personal_cookie_fetch.js`. No token value leaves the page.
static TOKENS_EXPRESSION: LazyLock<String> =
    LazyLock::new(|| TOKENS_TEMPLATE.replace("__TOKEN_CACHE__", &session::TOKEN_CACHE_SCRIPT));

const TOKENS_TEMPLATE: &str = r#"(async () => {
  const readTokenCache = __TOKEN_CACHE__;
  const unsealed = (window.__rustyTeamsUnsealed = window.__rustyTeamsUnsealed || new Map());
  const now = Date.now();
  const found = {signIn: null, people: null, refresh: false};
  const entries = [];
  const homes = new Set();
  let active = null;
  for (const [key, entry] of await readTokenCache(unsealed)) {
    if (key.endsWith('active-account-filters') && entry.homeAccountId) active = entry.homeAccountId;
    if (entry.credentialType === 'AccessToken' && entry.homeAccountId) homes.add(entry.homeAccountId);
    entries.push(entry);
  }
  if (!active && homes.size > 1) return found;
  const home = active || [...homes][0];
  for (const entry of entries) {
    if (typeof entry.secret !== 'string' || !entry.secret) continue;
    if (home && entry.homeAccountId !== home) continue;
    const left = Math.floor((Number(entry.expiresOn) * 1000 - now) / 1000);
    if (entry.credentialType === 'RefreshToken') {
      if (!entry.expiresOn || left > 0) found.refresh = true;
      continue;
    }
    if (entry.credentialType !== 'AccessToken') continue;
    if (entry.tokenType && entry.tokenType !== 'Bearer') continue;
    if (!(left > 0)) continue;
    const target = String(entry.target || '');
    if (/auth\.fl\.teams\.microsoft\.com/i.test(target)) found.signIn = Math.max(found.signIn || 0, left);
    if (/mtsvc\.fl\.teams\.microsoft\.com/i.test(target)) found.people = Math.max(found.people || 0, left);
  }
  return found;
})()"#;

/// Whether the server of the page answers, whatever it says. Past every cache.
const ONLINE_EXPRESSION: &str = r#"(async () => {
  try {
    const url = '/robots.txt?now=' + Date.now();
    await fetch(url, {cache: 'no-store', signal: AbortSignal.timeout(5000)});
    return true;
  } catch (error) {
    return false;
  }
})()"#;

/// `null` for a socket the app has not started.
const SOCKETS_EXPRESSION: &str = r#"(() => {
  const ready = (name) => (window[name] && window[name].ready ? window[name].ready() : null);
  return {
    messages: ready('__chatsvcPersonalTrouter'),
    calls: ready('__callingTrouter'),
  };
})()"#;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Tokens {
    /// For the sign-in of chats, calls and presence.
    sign_in: Option<i64>,
    /// For names, pictures and setting the own status.
    people: Option<i64>,
    refresh: bool,
}

impl Tokens {
    /// The token that ends first, among the ones the full page had.
    fn shortest(&self, with_people: bool) -> i64 {
        let sign_in = self.sign_in.unwrap_or_default();
        match with_people {
            true => sign_in.min(self.people.unwrap_or_default()),
            false => sign_in,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
struct Sockets {
    messages: Option<bool>,
    calls: Option<bool>,
}

impl Sockets {
    /// `with_calls` tells whether the page had a socket for calls before it was changed.
    fn connected(&self, with_calls: bool) -> bool {
        self.messages == Some(true) && self.calls.unwrap_or(!with_calls)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Stay,
    /// Go to the light page.
    Lighten,
    /// Back to the full page, which renews the tokens.
    Renew,
}

/// `with_people` tells whether the full page had the `people` token.
fn step(parked: bool, tokens: &Tokens, with_people: bool, quiet: bool, in_call: bool) -> Step {
    if in_call {
        return Step::Stay;
    }
    if parked {
        return match tokens.shortest(with_people) < RENEW_BEFORE_SECS {
            true => Step::Renew,
            false => Step::Stay,
        };
    }
    let lasts = tokens.refresh && tokens.shortest(with_people) >= LIGHT_NEEDS_SECS;
    match quiet && lasts {
        true => Step::Lighten,
        false => Step::Stay,
    }
}

/// How a return to the full page went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Return {
    Loaded,
    Failed,
    /// Something else needs the page, or it is another one by now.
    NotTried,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Navigation {
    Loaded,
    Failed,
    /// A call came in first and keeps the page it has.
    Held,
}

/// Runs the navigation `answer` asks for. A call that comes in before the new page replaced the
/// old one stops it: the callbacks of the call arrive through the old page.
async fn navigate_unless_held(
    clock: &ParkClock,
    answer: impl Future<Output = session::Result<Value>>,
    stop: impl Future<Output = session::Result<Value>>,
) -> Navigation {
    if clock.held() {
        return Navigation::Held;
    }
    let loaded = |answer: &session::Result<Value>| {
        answer
            .as_ref()
            .is_ok_and(|answer| answer.get("errorText").is_none())
    };
    tokio::pin!(answer);
    let interrupted = tokio::select! {
        biased;
        answer = tokio::time::timeout(NAVIGATE_WAIT, &mut answer) => match answer {
            Ok(answer) if loaded(&answer) => return Navigation::Loaded,
            Ok(_) => return Navigation::Failed,
            Err(_) => Navigation::Failed,
        },
        () = clock.until_held() => Navigation::Held,
    };
    // Else it could still arrive later and cut the scripts that start now.
    let _ = tokio::time::timeout(CONTROL_WAIT, stop).await;
    // The new page may have come before the stop.
    match tokio::time::timeout(CONTROL_WAIT, answer).await {
        Ok(answer) if loaded(&answer) => Navigation::Loaded,
        _ => interrupted,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
struct Document {
    started: f64,
    loaded: bool,
}

/// Tells when a page that may redirect itself has stopped doing so.
#[derive(Debug, Default)]
struct Settling {
    last: Option<Document>,
    same: u32,
}

impl Settling {
    /// Takes one read, `None` when the page could not be read. True once the page has settled.
    fn settled(&mut self, read: Option<Document>) -> bool {
        let loaded = read.filter(|document| document.loaded);
        self.same = match loaded {
            Some(_) if loaded == self.last => self.same + 1,
            Some(_) => 1,
            None => 0,
        };
        self.last = loaded;
        self.same >= SETTLED_READS
    }
}

/// What the loop remembers between two polls.
#[derive(Debug, Default)]
struct Watch {
    /// Whether the full page had the `people` token, so the light one needs it too.
    /// `None` until a full page was seen: the app can start on a tab that is already light.
    with_people: Option<bool>,
    /// Polls in a row that found a full page without the `people` token.
    without_people: u32,
    /// The full page had a socket for calls, so the light one has to get it back.
    with_calls: bool,
    /// The light page was checked since it loaded.
    checked: bool,
    /// This moved the tab since the full page was last read, so a tab that cannot be read is its
    /// to repair. It leaves any other full page alone.
    moved: bool,
    unreadable: Unreadable,
}

/// A tab whose storage cannot be read, such as the browser's error page after a navigation
/// without a network. Nothing in the app reloads a personal tab, so this has to.
#[derive(Debug, Default)]
struct Unreadable {
    polls: u32,
    reloads: u32,
}

impl Watch {
    /// The web app renews the `people` token only when it asks for something with it, which a
    /// hidden page may never do. A full page that goes without for a while has nothing to keep.
    fn needs_people(&mut self, parked: bool, tokens: &Tokens) -> bool {
        if parked || tokens.people.is_some() {
            self.without_people = 0;
        } else {
            self.without_people += 1;
        }
        if tokens.people.is_some() {
            self.with_people = Some(true);
        } else if self.without_people >= POLLS_WITHOUT_PEOPLE {
            self.with_people = Some(false);
        } else if !parked {
            self.with_people.get_or_insert(false);
        }
        self.with_people.unwrap_or(true)
    }
}

impl Unreadable {
    /// Counts one more poll. True when it is time to load the full page again: after two polls,
    /// since a loading page cannot be read either, then once a minute.
    fn reload_now(&mut self) -> bool {
        self.polls += 1;
        if self.polls < 2 << self.reloads.min(1) {
            return false;
        }
        self.polls = 0;
        self.reloads += 1;
        true
    }
}

/// The page of a personal account, wherever it is loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonalPage {
    /// Another one after a restart of the browser.
    pub id: String,
    pub parked: bool,
}

pub trait PageHost: Send + Sync {
    /// A sign-in window is open, or the browser starts or stops.
    fn in_use(&self) -> bool;

    /// `None` when it cannot be told, `Some(None)` without a page, e.g. while the browser
    /// restarts or signs in.
    fn page(&self) -> BoxFuture<'_, Option<Option<PersonalPage>>>;

    /// Unlike `Transport::open` this is no use of the page that keeps it loaded.
    fn open(&self) -> BoxFuture<'_, session::Result<Option<OpenedTab>>>;

    /// Where to go for the light page.
    fn way_to_light_page(&self) -> String {
        App::Personal.park_url(false).to_owned()
    }
}

/// A page of no site that goes on to `url` by itself after two seconds. In that time
/// [`Page::end_old_process`] ends the process of the web app, so `url` gets a new one. A page of
/// the same site would get the old one again, with some 200 MB that no garbage collection of the
/// page gives back.
#[cfg(any(windows, target_os = "macos"))]
fn in_new_process(url: &str) -> String {
    format!("data:text/html,<script>setTimeout(()=>location.replace('{url}'),2000)</script>")
}

#[cfg(any(windows, target_os = "macos"))]
impl PageHost for webview::WebViewTransport {
    fn in_use(&self) -> bool {
        self.login_visible()
    }

    fn page(&self) -> BoxFuture<'_, Option<Option<PersonalPage>>> {
        Box::pin(async move {
            let page = self.loaded_page(App::Personal);
            Some(page.map(|(load, url)| PersonalPage {
                id: load.to_string(),
                parked: App::Personal.is_park_url(&url),
            }))
        })
    }

    fn open(&self) -> BoxFuture<'_, session::Result<Option<OpenedTab>>> {
        Box::pin(self.open_unnoticed(App::Personal, false))
    }

    /// Only where this was measured.
    fn way_to_light_page(&self) -> String {
        match cfg!(windows) {
            true => in_new_process(App::Personal.park_url(false)),
            false => App::Personal.park_url(false).to_owned(),
        }
    }
}

pub fn spawn(
    clock: Arc<ParkClock>,
    host: Arc<dyn PageHost>,
    log: app_base::diagnostics::SessionDiagnostics,
) {
    let keep_full = std::env::var_os(FULL_PAGE_VARIABLE).is_some_and(|value| value == "1");
    let page = Page { host, clock, log };
    app_base::runtime::handle().spawn(async move {
        let mut watch = Watch::default();
        loop {
            tokio::time::sleep(POLL).await;
            if !keep_full {
                page.poll(&mut watch).await;
            } else if page.leave_light(&mut watch).await {
                return;
            }
        }
    });
}

struct Page {
    host: Arc<dyn PageHost>,
    clock: Arc<ParkClock>,
    log: app_base::diagnostics::SessionDiagnostics,
}

impl Page {
    fn record(&self, line: &str) {
        self.log.record(format!("personal page: {line}"));
    }

    /// For a tab that an earlier run of the app left light. True once the full page can be read.
    async fn leave_light(&self, watch: &mut Watch) -> bool {
        if self.host.in_use() {
            return false;
        }
        let Some(tab) = self.tab().await else {
            return false;
        };
        watch.moved |= tab.parked;
        if !watch.moved {
            return true;
        }
        if !tab.parked && self.read::<Tokens>(&TOKENS_EXPRESSION).await.is_some() {
            return true;
        }
        // The network check runs in the page, and it cannot work on an error page.
        let load = if tab.parked {
            self.online().await
        } else {
            watch.unreadable.reload_now()
        };
        if load {
            self.full_page(&tab, "the light page is turned off").await;
        }
        false
    }

    async fn poll(&self, watch: &mut Watch) {
        if self.host.in_use() {
            return;
        }
        let Some(tab) = self.tab().await else {
            return;
        };
        let parked = tab.parked;
        watch.moved |= parked;
        let Some(tokens) = self.read::<Tokens>(&TOKENS_EXPRESSION).await else {
            if watch.moved && watch.unreadable.reload_now() {
                self.full_page(&tab, "the page cannot be read").await;
            }
            return;
        };
        watch.unreadable = Unreadable::default();
        watch.moved = parked;
        let with_people = watch.needs_people(parked, &tokens);
        let quiet = self.clock.due(Instant::now()) && !self.clock.given_up();
        let in_call = self.clock.held();
        // An earlier return to the full page did not work.
        if parked && self.clock.given_up() {
            if !in_call && self.online().await {
                self.full_page(&tab, "the light page failed too often")
                    .await;
            }
            return;
        }
        match step(parked, &tokens, with_people, quiet, in_call) {
            Step::Stay if parked && !watch.checked && !in_call => {
                watch.checked = self.check(&tab, watch.with_calls).await;
            }
            Step::Stay => {}
            // Without a network the working page would be lost for an error page.
            Step::Renew => {
                if self.online().await {
                    watch.moved = true;
                    self.full_page(&tab, "the sign-in ends soon").await;
                }
            }
            Step::Lighten => {
                let sockets = self.read::<Sockets>(SOCKETS_EXPRESSION).await;
                let sockets = sockets.unwrap_or_default();
                if !sockets.connected(false) || !self.online().await {
                    return;
                }
                watch.with_calls = sockets.calls.is_some();
                // A short call can have come and gone during these reads.
                if !self.clock.due(Instant::now()) {
                    return;
                }
                watch.moved = true;
                match self.lighten(&tab).await {
                    Attempt::Landed => {
                        watch.checked = false;
                        watch.checked = self.check(&tab, watch.with_calls).await;
                    }
                    Attempt::Failed => self.failed(&tab, "it did not load").await,
                    Attempt::Inconclusive => watch.checked = false,
                }
            }
        }
    }

    async fn tab(&self) -> Option<PersonalPage> {
        self.host.page().await?
    }

    /// Whether `tab` is still the one in use. A browser that restarted meanwhile has a new tab,
    /// which starts up by itself.
    async fn still_has(&self, tab: &PersonalPage) -> bool {
        self.tab().await.is_some_and(|now| now.id == tab.id)
    }

    async fn control(&self) -> Option<TabControl> {
        let opened = tokio::time::timeout(CONTROL_WAIT, self.host.open())
            .await
            .ok()?;
        Some(opened.ok()??.0)
    }

    async fn read<T: serde::de::DeserializeOwned>(&self, expression: &str) -> Option<T> {
        let answer = self.control().await?.evaluate(expression).await.ok()?;
        serde_json::from_value(answer).ok()
    }

    async fn online(&self) -> bool {
        self.read::<bool>(ONLINE_EXPRESSION).await == Some(true)
    }

    /// Claims the page when no script runs in it. Never queues: a waiting navigation would hold
    /// back every new script behind a long upload.
    async fn claim(&self) -> Option<tokio::sync::OwnedRwLockWriteGuard<()>> {
        let deadline = Instant::now() + CLAIM_WAIT;
        loop {
            if let Some(claim) = self.clock.try_claim_page() {
                // A call or a sign-in window that came in meanwhile keeps its page.
                let free = !self.clock.held() && !self.host.in_use();
                return free.then_some(claim);
            }
            if self.clock.held() || Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(CLAIM_STEP).await;
        }
    }

    /// Scripts wait meanwhile, so it has a time limit.
    async fn navigate(&self, control: &TabControl, url: &str) -> Navigation {
        let answer = control.call("Page.navigate", json!({ "url": url }));
        let stop = control.call("Page.stopLoading", json!({}));
        navigate_unless_held(&self.clock, answer, stop).await
    }

    async fn lighten(&self, tab: &PersonalPage) -> Attempt {
        let attempt = self.clock.mark_use();
        let Some(_page) = self.claim().await else {
            return Attempt::Inconclusive;
        };
        let Some(control) = self.control().await else {
            return Attempt::Inconclusive;
        };
        if !self.still_has(tab).await || !self.clock.may_navigate(attempt) {
            return Attempt::Inconclusive;
        }
        let way = self.host.way_to_light_page();
        match self.navigate(&control, &way).await {
            Navigation::Loaded => {}
            Navigation::Failed => return Attempt::Failed,
            Navigation::Held => return Attempt::Inconclusive,
        }
        if way != App::Personal.park_url(false) {
            self.end_old_process(&control).await;
            self.until_light().await;
        }
        let read_page = || async {
            let page = self.host.page().await?;
            Some(page.map(|page| page.parked))
        };
        landed(read_page, &self.clock, attempt, PARK_WAIT).await
    }

    /// The service worker of the web app outlives its page by half a minute and keeps the process
    /// for as long. Stopping it works only once the page is gone. Should that fail, the light page
    /// runs in the old process, which costs memory and nothing else.
    async fn end_old_process(&self, control: &TabControl) {
        for method in ["ServiceWorker.enable", "ServiceWorker.stopAllWorkers"] {
            let _ = tokio::time::timeout(CONTROL_WAIT, control.call(method, json!({}))).await;
        }
    }

    /// Scripts wait meanwhile: the page of no site has neither storage nor sign-in.
    async fn until_light(&self) {
        let light = async {
            while self.tab().await.is_some_and(|tab| !tab.parked) {
                tokio::time::sleep(SETTLE_STEP).await;
            }
        };
        let _ = tokio::time::timeout(NAVIGATE_WAIT, light).await;
    }

    /// Whether the light page was found working. One that does not work gives way to the full
    /// page; a call or a missing network says nothing, and the next poll checks again.
    async fn check(&self, tab: &PersonalPage, with_calls: bool) -> bool {
        let deadline = Instant::now() + CONNECT_WAIT;
        let mut sockets = Sockets::default();
        while Instant::now() < deadline {
            tokio::time::sleep(CHECK_STEP).await;
            if self.clock.held() || self.host.in_use() {
                return false;
            }
            // An answer after the deadline does not count.
            let left = deadline.saturating_duration_since(Instant::now());
            let reading = self.read(SOCKETS_EXPRESSION);
            if let Ok(Some(read)) = tokio::time::timeout(left, reading).await {
                sockets = read;
            }
            if sockets.connected(with_calls) {
                let tokens = self.read::<Tokens>(&TOKENS_EXPRESSION).await;
                if tokens.is_none_or(|tokens| tokens.sign_in.is_none()) {
                    self.failed(tab, "its sign-in cannot be read").await;
                    return false;
                }
                self.clock.keep_parking_after(true);
                self.release_memory().await;
                self.record("light page on, everything is connected");
                return true;
            }
        }
        if self.online().await {
            let Sockets { messages, calls } = sockets;
            let reason = format!("not connected again (messages {messages:?}, calls {calls:?})");
            self.failed(tab, &reason).await;
        }
        false
    }

    /// Without a new process the light page runs in the web app's old process, which keeps some
    /// 200 MB of it until the next garbage collection. On an idle page that may never come.
    async fn release_memory(&self) {
        if let Some(control) = self.control().await {
            let collect = control.call("HeapProfiler.collectGarbage", json!({}));
            let _ = tokio::time::timeout(CONTROL_WAIT, collect).await;
        }
    }

    async fn failed(&self, tab: &PersonalPage, reason: &str) {
        match self.full_page(tab, reason).await {
            Return::NotTried => {}
            // Counts as well. The next polls try the full page again.
            Return::Failed => {
                self.clock.keep_parking_after(false);
            }
            Return::Loaded => {
                if !self.clock.keep_parking_after(false) {
                    self.record(
                        "the light page failed too often, the full page stays until the next start",
                    );
                }
            }
        }
    }

    /// Loads the web app again, unless a call or a running script needs the page; the next poll
    /// tries again then. The quiet period starts over.
    async fn full_page(&self, tab: &PersonalPage, reason: &str) -> Return {
        let Some(_page) = self.claim().await else {
            return Return::NotTried;
        };
        let Some(control) = self.control().await else {
            return Return::NotTried;
        };
        if !self.still_has(tab).await || self.clock.held() {
            return Return::NotTried;
        }
        self.record(&format!("full page: {reason}"));
        self.clock.touch();
        let start_url = App::Personal.start_url(false);
        match self.navigate(&control, start_url).await {
            Navigation::Loaded => {}
            Navigation::Failed => {
                self.record("the full page did not load");
                return Return::Failed;
            }
            Navigation::Held => {
                self.record("a call keeps the page");
                return Return::NotTried;
            }
        }
        self.settle().await;
        Return::Loaded
    }

    /// A navigation answers before the web app has run, which can then redirect once more and cut
    /// a script that started meanwhile. Call this with the page still claimed.
    async fn settle(&self) {
        let settling = async {
            let mut settling = Settling::default();
            while !settling.settled(self.read(DOCUMENT_EXPRESSION).await) {
                tokio::time::sleep(SETTLE_STEP).await;
            }
        };
        if tokio::time::timeout(SETTLE_WAIT, settling).await.is_err() {
            self.record("the full page did not settle in time");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(sign_in: i64, people: i64) -> Tokens {
        Tokens {
            sign_in: (sign_in > 0).then_some(sign_in),
            people: (people > 0).then_some(people),
            refresh: true,
        }
    }

    const HOUR: i64 = 3600;

    #[tokio::test(start_paused = true)]
    async fn a_call_stops_a_navigation_that_has_not_replaced_the_page() {
        let page = || async { Ok(json!({"loaderId": "1"})) };
        let stopped = || async { Ok(json!({})) };
        let clock = ParkClock::new();
        assert_eq!(
            navigate_unless_held(&clock, page(), stopped()).await,
            Navigation::Loaded
        );

        let ring = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            clock.hold(true);
        };
        let aborted = async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            Ok(json!({"errorText": "net::ERR_ABORTED"}))
        };
        let started = tokio::time::Instant::now();
        let (outcome, ()) = tokio::join!(navigate_unless_held(&clock, aborted, stopped()), ring);
        assert_eq!(outcome, Navigation::Held);
        assert!(started.elapsed() < Duration::from_secs(3));

        // Held from the start: the command is never sent.
        let sent = async { panic!("a held page is not navigated") };
        assert_eq!(
            navigate_unless_held(&clock, sent, stopped()).await,
            Navigation::Held
        );

        clock.hold(false);
        let never = std::future::pending();
        assert_eq!(
            navigate_unless_held(&clock, never, stopped()).await,
            Navigation::Failed
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_page_that_came_before_the_stop_counts_as_loaded() {
        let clock = ParkClock::new();
        let page = async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            Ok(json!({"loaderId": "1"}))
        };
        let ring = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            clock.hold(true);
        };
        let stop = async { Ok(json!({})) };
        let (outcome, ()) = tokio::join!(navigate_unless_held(&clock, page, stop), ring);
        assert_eq!(outcome, Navigation::Loaded);
    }

    #[test]
    fn a_quiet_page_with_a_lasting_sign_in_gets_light() {
        let good = tokens(8 * HOUR, 8 * HOUR);
        assert_eq!(step(false, &good, true, true, false), Step::Lighten);
        assert_eq!(step(false, &good, true, false, false), Step::Stay);
        assert_eq!(step(false, &good, true, true, true), Step::Stay);
        // Not signed in, a sign-in that ends soon, or nothing to renew it with.
        for bad in [
            tokens(0, 0),
            tokens(60, 8 * HOUR),
            tokens(8 * HOUR, 60),
            Tokens {
                refresh: false,
                ..good
            },
        ] {
            assert_eq!(step(false, &bad, true, true, false), Step::Stay, "{bad:?}");
        }
        // An account whose full page has no token for people does without it.
        assert_eq!(
            step(false, &tokens(8 * HOUR, 0), false, true, false),
            Step::Lighten
        );
    }

    #[test]
    fn the_full_page_returns_before_a_token_ends_but_not_in_a_call() {
        let good = tokens(8 * HOUR, 8 * HOUR);
        assert_eq!(step(true, &good, true, true, false), Step::Stay);
        for ending in [tokens(60, 8 * HOUR), tokens(8 * HOUR, 60), tokens(0, 0)] {
            assert_eq!(step(true, &ending, true, false, false), Step::Renew);
            assert_eq!(step(true, &ending, true, false, true), Step::Stay);
        }
        assert_eq!(
            step(true, &tokens(8 * HOUR, 0), false, true, false),
            Step::Stay
        );
    }

    #[test]
    fn a_page_that_redirects_itself_settles_only_on_its_last_document() {
        let page = |started: f64, loaded: bool| Some(Document { started, loaded });
        let mut settling = Settling::default();
        let early = [page(1.0, false), page(1.0, true), page(1.0, true), None];
        assert!(!early.into_iter().any(|read| settling.settled(read)));
        for _ in 1..SETTLED_READS {
            assert!(!settling.settled(page(1.0, true)));
        }
        assert!(!settling.settled(page(2.0, true)), "a new document");
        for _ in 2..SETTLED_READS {
            assert!(!settling.settled(page(2.0, true)));
        }
        assert!(settling.settled(page(2.0, true)));
    }

    #[test]
    fn a_tab_found_light_gets_its_token_for_people_back() {
        let without = tokens(8 * HOUR, 0);
        let mut watch = Watch::default();
        assert!(watch.needs_people(true, &without));
        // The full page has none either, so this account does without it.
        assert!(!watch.needs_people(false, &without));
        assert!(!watch.needs_people(true, &without));
        assert!(watch.needs_people(false, &tokens(8 * HOUR, 8 * HOUR)));
        assert!(watch.needs_people(true, &without));
    }

    #[test]
    fn both_sockets_must_be_back_unless_calls_never_started() {
        let read = |text: &str| serde_json::from_str::<Sockets>(text).unwrap();
        for with_calls in [true, false] {
            assert!(read(r#"{"messages":true,"calls":true}"#).connected(with_calls));
            assert!(!read(r#"{"messages":true,"calls":false}"#).connected(with_calls));
            assert!(!read(r#"{"messages":null,"calls":true}"#).connected(with_calls));
            assert!(!read("{}").connected(with_calls));
        }
        let no_calls = read(r#"{"messages":true,"calls":null}"#);
        assert!(no_calls.connected(false));
        assert!(!no_calls.connected(true), "calls worked before the change");
    }

    #[tokio::test]
    async fn a_navigation_waits_for_scripts_and_scripts_wait_for_it() {
        let clock = ParkClock::new();
        let script = clock.lease().await;
        assert!(clock.try_claim_page().is_none());
        drop(script);
        let navigation = clock.try_claim_page().unwrap();
        let waiting = tokio::time::timeout(Duration::from_millis(20), clock.lease()).await;
        assert!(waiting.is_err());
        drop(navigation);
        let _script = clock.lease().await;
    }

    #[test]
    fn an_unreadable_page_is_loaded_again_once_a_minute() {
        let mut page = Unreadable::default();
        let mut reloads = Vec::new();
        for poll in 1..=15 {
            if page.reload_now() {
                reloads.push(poll);
            }
        }
        assert_eq!(reloads, [2, 6, 10, 14]);
    }

    #[test]
    fn a_renewed_sign_in_is_enough_when_the_people_token_does_not_come_back() {
        let mut watch = Watch::default();
        assert!(watch.needs_people(false, &tokens(8 * HOUR, 8 * HOUR)));
        assert!(watch.needs_people(true, &tokens(60, 60)));
        let renewed = tokens(8 * HOUR, 0);
        for _ in 1..POLLS_WITHOUT_PEOPLE {
            let with_people = watch.needs_people(false, &renewed);
            assert_eq!(step(false, &renewed, with_people, true, false), Step::Stay);
        }
        let with_people = watch.needs_people(false, &renewed);
        assert_eq!(
            step(false, &renewed, with_people, true, false),
            Step::Lighten
        );
        let with_people = watch.needs_people(true, &renewed);
        assert_eq!(step(true, &renewed, with_people, true, false), Step::Stay);
        assert!(watch.needs_people(false, &tokens(8 * HOUR, HOUR)));
    }

    /// The page's requests skip these entries, so one of them must not keep the page light.
    #[test]
    fn only_tokens_the_requests_can_use_are_counted() {
        for rule in [
            "entry.tokenType && entry.tokenType !== 'Bearer'",
            "home && entry.homeAccountId !== home",
            "!entry.expiresOn || left > 0",
        ] {
            assert!(TOKENS_EXPRESSION.contains(rule), "{rule}");
        }
    }

    #[test]
    fn the_page_answers_are_read_as_written() {
        let answer = json!({"signIn": 120, "people": null, "refresh": true});
        let read: Tokens = serde_json::from_value(answer).unwrap();
        assert_eq!(read, tokens(120, 0));
        for name in ["__chatsvcPersonalTrouter", "__callingTrouter"] {
            assert!(SOCKETS_EXPRESSION.contains(name));
        }
    }

    /// A tab that reaches the light page two seconds after the navigation, as on Windows. Somebody
    /// asks for the page at the same moment.
    struct ForwardingHost {
        clock: Arc<ParkClock>,
        sent: Arc<std::sync::Mutex<Vec<String>>>,
        left: Arc<std::sync::Mutex<Option<tokio::time::Instant>>>,
    }

    impl PageHost for ForwardingHost {
        fn in_use(&self) -> bool {
            false
        }

        fn page(&self) -> BoxFuture<'_, Option<Option<PersonalPage>>> {
            let left = *self.left.lock().unwrap();
            let parked = left.is_some_and(|left| left.elapsed() >= Duration::from_secs(2));
            let id = "1".to_owned();
            Box::pin(async move { Some(Some(PersonalPage { id, parked })) })
        }

        fn open(&self) -> BoxFuture<'_, session::Result<Option<OpenedTab>>> {
            let mut tab = session::TabChannel::new(false);
            let (clock, sent, left) = (self.clock.clone(), self.sent.clone(), self.left.clone());
            Box::pin(async move {
                tokio::spawn(async move {
                    while let Some(call) = tab.commands.recv().await {
                        if call.method == "Page.navigate" {
                            *left.lock().unwrap() = Some(tokio::time::Instant::now());
                            clock.touch();
                        }
                        let left = *left.lock().unwrap();
                        if left.is_some_and(|left| left.elapsed() < Duration::from_secs(2)) {
                            sent.lock().unwrap().push(call.method.to_string());
                        }
                        call.respond(Ok(json!({})));
                    }
                });
                Ok(Some((tab.control, tab.events)))
            })
        }

        fn way_to_light_page(&self) -> String {
            "data:text/html,".to_owned()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_old_process_ends_and_scripts_wait_until_the_light_page_is_there() {
        let clock = ParkClock::new();
        let (sent, left) = (Arc::default(), Arc::default());
        let host = ForwardingHost {
            clock: clock.clone(),
            sent: Arc::clone(&sent),
            left,
        };
        let page = Page {
            host: Arc::new(host),
            clock,
            log: app_base::diagnostics::SessionDiagnostics::default(),
        };
        let tab = page.tab().await.unwrap();
        page.lighten(&tab).await;
        assert!(page.tab().await.unwrap().parked);
        let before_the_light_page = [
            "Page.navigate",
            "ServiceWorker.enable",
            "ServiceWorker.stopAllWorkers",
        ];
        assert_eq!(*sent.lock().unwrap(), before_the_light_page);
    }
}
