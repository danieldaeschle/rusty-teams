use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::account_context::TeamsContext;
use app_base::diagnostics::SessionDiagnostics;
use calling::EngineEvent;
use chatsvc::{
    Calendar, CalendarSource, Confirmed, EventKind, MessageEvent, Realtime, RealtimeConfig,
    RealtimeEvent, StatusKind, TypingEvent,
};
use chrono::{DateTime, Local, Offset, Utc};
use graph::Graph;
use session::{Session, SessionConfig, Transport};
use store::Store;
use store::account::Account;
use teams_core::{ChatsvcFolderSource, CoreEvent, SyncEngine};
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::Instant;

use crate::browser_sign_in::BrowserSignInState;
use crate::call::calendar::AgendaLoad;
use crate::call::{CallLauncher, fetch_window};
use crate::folder_login::{FolderAnswer, FolderLogin};
use crate::presence_link::{self, LinkSignal};
use crate::renewal_wait::RenewalWait;

pub type Engine = SyncEngine<Graph>;

const FORWARD_HEAL_PAUSE: Duration = Duration::from_secs(2);
const CLEANUP_QUIET: Duration = Duration::from_secs(120);
/// Between two chats whose list line is looked up after a sync.
const LINE_FILL_PAUSE: Duration = Duration::from_millis(500);
const CONNECT_RETRY: Duration = Duration::from_secs(8);
/// Personal accounts stay on the stop message. A later work sign-in in the same browser is picked up without a restart, and without the 8s sign-in loop.
const UNSUPPORTED_RETRY: Duration = Duration::from_secs(60);
/// How long the work path waits to read the signed-in personal account before declining an
/// automatic handoff that could otherwise open a different profile.
const PERSONAL_ACCOUNT_WAIT: Duration = Duration::from_secs(10);
/// How often that wait looks again while the Teams Free tab or its account metadata is still loading.
const PERSONAL_ACCOUNT_POLL: Duration = Duration::from_millis(250);
/// How long to wait before looking for that account again when it was not ready: a relaunched
/// browser can take longer than one look to load Teams Free.
const PERSONAL_ACCOUNT_RETRY: Duration = Duration::from_secs(5);
const TENANT_HINTS_TRIES: usize = 5;
const TENANT_HINTS_RETRY: Duration = Duration::from_secs(1);
/// How often the chat list and the folders are read again while live updates are off or failing,
/// and how soon a failed read is tried again.
const REFRESH_INTERVAL: Duration = Duration::from_secs(120);
/// The same while live updates arrive: pushes carry new messages and thread changes, and a
/// reconnect or a message loss resyncs at once, so this only catches what Teams never pushes
/// (folder edits on another client, a new team).
const LIVE_REFRESH_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// The chat list alone while live updates arrive: no push carries a read done on another device,
/// so this clears its unread mark.
const LIVE_CHATS_INTERVAL: Duration = Duration::from_secs(3 * 60);
/// How often the sync loop checks which read is due.
const SYNC_TICK: Duration = Duration::from_secs(60);
const REFRESH_SETTLE: Duration = Duration::from_secs(2);
const REQUEST_COUNT_INTERVAL: Duration = Duration::from_secs(10 * 60);
const CALENDAR_INTERVAL: Duration = Duration::from_secs(5 * 60);
const CALENDAR_MIN_GAP: Duration = Duration::from_secs(30);
const ORG_LIST_MAX_RETRY: Duration = Duration::from_secs(300);
const REALTIME_RETRY: Duration = Duration::from_secs(15);
/// Failed starts in a row double the wait up to this; each start looks up a token in the tab.
const REALTIME_RETRY_MAX: Duration = Duration::from_secs(5 * 60);
const ARRIVAL_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(8),
];
const PRESENCE_RESUBSCRIBE: Duration = Duration::from_secs(30 * 60);
/// First wait before a failed presence refresh after a reconnect runs again; it doubles up to the cap.
const PRESENCE_REFRESH_RETRY: Duration = Duration::from_secs(10);
const PRESENCE_REFRESH_RETRY_MAX: Duration = Duration::from_secs(160);
/// About twenty minutes of retries; an error that lasts longer waits for the next reconnect.
const PRESENCE_REFRESH_ATTEMPTS: u32 = 10;
const MAX_ERROR_CHARS: usize = 120;
const IMAGE_DIRECTORY: &str = "images";
const MAX_ARRIVAL_PREVIEWS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    Connecting,
    Online,
    NoBrowser,
    NoAppTab,
    LoginRequired,
    /// Work Teams refused a personal Microsoft account (e.g. AADSTS9002332). Do not re-prompt sign-in; retry about once a minute.
    UnsupportedAccount,
    /// The browser is signed in as somebody else than the one the cache belongs to.
    OtherAccount,
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveState {
    Off,
    Connecting,
    Live,
    Reconnecting,
    MessageLoss,
    Failed,
}

/// What a nudge to the sync loop asks for. Nudges that arrive together are merged into the larger one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Resync {
    /// The chat list: unread marks, new chats, renames. A new message's preview and order are
    /// already stored by `fetch_newer`.
    Chats,
    /// The chat list and the folders, as on the interval: pushes may have been missed.
    Full,
}

/// How many chats a sync has read of those it reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncProgress {
    pub done: usize,
    pub total: usize,
}

impl SyncProgress {
    pub fn share(self) -> f32 {
        self.done.min(self.total) as f32 / self.total.max(1) as f32
    }
}

pub enum BackendEvent {
    Connection(ConnectionState),
    BrowserSignIn(BrowserSignInState),
    /// The host of the page the managed sign-in window shows, while it is open.
    SignInHost(Option<String>),
    /// The managed browser does not answer and is restarted, or it answers again.
    BrowserRestart(Option<crate::connection_banner::BrowserRestart>),
    /// Microsoft ended the login while the tokens already there still work, or it works again.
    LoginEnded(bool),
    Workplace(crate::workplace_link::Workplace),
    Engine(Arc<Engine>),
    // Registration stays at home; conversation metadata belongs to this org.
    Calls(Arc<CallLauncher>, Arc<Session>),
    CallPresence(crate::call::actions::CallPresenceHandle),
    Calendar(AgendaLoad),
    CalendarNudge(mpsc::UnboundedSender<()>),
    Ring(EngineEvent),
    ThreadChanged(String),
    IncomingImages(Vec<teams_core::ImageRef>),
    Core(CoreEvent),
    Live(LiveState),
    Typing(TypingEvent),
    Synced {
        at: DateTime<Utc>,
        full: bool,
        /// The read has every message that live updates may have missed before it.
        closes_gap: bool,
    },
    /// The chat list was read after live updates were missed, since this time. The messages of its
    /// chats were not. `quiet`: nothing is known to be lost, the messages are
    /// only looked for.
    MissedUpdates {
        since: DateTime<Utc>,
        quiet: bool,
    },
    /// New messages may be missing until a read closes the gap: after a sleep, or when a personal
    /// account could not be read.
    MayHaveMissed,
    /// `None` when the sync is over, also after an error or a stop.
    SyncProgress(Option<SyncProgress>),
    LiveRetry(Arc<Notify>),
    Orgs(Vec<app_base::orgs::Org>),
    /// Opens the account's guest orgs on the home org's session.
    Opener(OrgOpener),
    /// Microsoft refused the open guest org's tokens while the home org still signs in.
    GuestOrgRefused(String),
    OrgMessage(crate::org_watch::OrgMessage),
    /// The guest account was removed from this org (AADSTS50020): drop it from the org list.
    OrgGone(String),
    /// Another org refuses to renew its session (`needed`), or works again.
    OrgSignIn {
        org_id: String,
        needed: bool,
    },
    /// The proxy in front of the browser blocks the live updates of another org (`blocked`), or
    /// they work again.
    OrgLiveBlocked {
        org_id: String,
        blocked: bool,
    },
    /// Work path refused a personal MSA; the UI should persist the personal context and
    /// relaunch into the personal profile. `account` is the consumer account name when the
    /// work sign-in window resolved it.
    SwitchToPersonal {
        account: Option<String>,
    },
    /// Work path discovered a guest tenant for a consumer-home account after startup; the UI
    /// should persist it as the active guest org and relaunch into its tenant-scoped session.
    SwitchToGuest {
        tenant: String,
    },
    /// Work path refused a consumer token once; the UI should relaunch the work window with
    /// OS single sign-on off, so the account picker shows (issue #350).
    RetryWithoutOsSso,
    /// The personal Teams Free session, once connected, so the outbox can send through it.
    PersonalSession(Session),
    /// What a personal account tells others about the user's presence.
    PersonalActivity(PersonalActivity),
    PersonalSyncWake(Arc<tokio::sync::Notify>),
}

#[derive(Clone)]
pub struct PersonalActivity {
    pub activity: watch::Receiver<bool>,
    pub presence: presence_link::Unregister,
}

impl BackendEvent {
    pub fn kind(&self) -> String {
        match self {
            BackendEvent::Connection(_) => "Connection".into(),
            BackendEvent::BrowserSignIn(_) => "BrowserSignIn".into(),
            BackendEvent::SignInHost(_) => "SignInHost".into(),
            BackendEvent::BrowserRestart(_) => "BrowserRestart".into(),
            BackendEvent::LoginEnded(ended) => format!("LoginEnded({ended})"),
            BackendEvent::Workplace(_) => "Workplace".into(),
            BackendEvent::Engine(_) => "Engine".into(),
            BackendEvent::Calls(..) => "Calls".into(),
            BackendEvent::CallPresence(_) => "CallPresence".into(),
            BackendEvent::Calendar(_) => "Calendar".into(),
            BackendEvent::CalendarNudge(_) => "CalendarNudge".into(),
            BackendEvent::Ring(_) => "Ring".into(),
            BackendEvent::ThreadChanged(_) => "ThreadChanged".into(),
            BackendEvent::IncomingImages(_) => "IncomingImages".into(),
            BackendEvent::Core(event) => {
                let debug = format!("{event:?}");
                let name = debug.split(['{', '(', ' ']).next().unwrap_or_default();
                format!("Core::{name}")
            }
            BackendEvent::Live(_) => "Live".into(),
            BackendEvent::Typing(_) => "Typing".into(),
            BackendEvent::Synced { .. } => "Synced".into(),
            BackendEvent::MissedUpdates { .. } => "MissedUpdates".into(),
            BackendEvent::MayHaveMissed => "MayHaveMissed".into(),
            BackendEvent::SyncProgress(_) => "SyncProgress".into(),
            BackendEvent::LiveRetry(_) => "LiveRetry".into(),
            BackendEvent::Orgs(_) => "Orgs".into(),
            BackendEvent::Opener(_) => "Opener".into(),
            BackendEvent::GuestOrgRefused(_) => "GuestOrgRefused".into(),
            BackendEvent::OrgMessage(_) => "OrgMessage".into(),
            BackendEvent::OrgSignIn { .. } => "OrgSignIn".into(),
            BackendEvent::OrgLiveBlocked { .. } => "OrgLiveBlocked".into(),
            BackendEvent::OrgGone(_) => "OrgGone".into(),
            BackendEvent::SwitchToPersonal { .. } => "SwitchToPersonal".into(),
            BackendEvent::SwitchToGuest { .. } => "SwitchToGuest".into(),
            BackendEvent::RetryWithoutOsSso => "RetryWithoutOsSso".into(),
            BackendEvent::PersonalSession(_) => "PersonalSession".into(),
            BackendEvent::PersonalActivity(_) => "PersonalActivity".into(),
            BackendEvent::PersonalSyncWake(_) => "PersonalSyncWake".into(),
        }
    }
}

/// A backend's events on their way to its `AppState`, and the log of its account.
#[derive(Clone)]
pub(crate) struct EventSender {
    events: mpsc::UnboundedSender<BackendEvent>,
    log: SessionDiagnostics,
}

impl EventSender {
    fn channel(log: SessionDiagnostics) -> (EventSender, mpsc::UnboundedReceiver<BackendEvent>) {
        let (events, receiver) = mpsc::unbounded_channel();
        (EventSender { events, log }, receiver)
    }

    #[cfg(test)]
    pub(crate) fn test_channel() -> (EventSender, mpsc::UnboundedReceiver<BackendEvent>) {
        EventSender::channel(SessionDiagnostics::default())
    }

    pub(crate) fn send(
        &self,
        event: BackendEvent,
    ) -> Result<(), mpsc::error::SendError<BackendEvent>> {
        self.events.send(event)
    }

    pub(crate) async fn closed(&self) {
        self.events.closed().await;
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.events.is_closed()
    }

    pub(crate) fn log(&self) -> &SessionDiagnostics {
        &self.log
    }

    pub(crate) fn record(&self, message: impl AsRef<str>) {
        self.log.record(message);
    }
}

pub fn classify_session_error(error: &session::Error) -> ConnectionState {
    match error {
        other if other.other_account() => ConnectionState::OtherAccount,
        session::Error::NoBrowser { .. } | session::Error::BrowserStuck => {
            ConnectionState::NoBrowser
        }
        session::Error::NoAppTab => ConnectionState::NoAppTab,
        session::Error::LoginRequired(detail) if session::is_consumer_token_refused(detail) => {
            ConnectionState::UnsupportedAccount
        }
        session::Error::NoFreshToken { detail, .. }
            if session::is_consumer_token_refused(detail) =>
        {
            ConnectionState::UnsupportedAccount
        }
        session::Error::LoginRequired(_) | session::Error::NoFreshToken { .. } => {
            ConnectionState::LoginRequired
        }
        other if session::is_consumer_token_refused(&other.to_string()) => {
            ConnectionState::UnsupportedAccount
        }
        other => ConnectionState::Failed(shorten(&other.to_string())),
    }
}

pub fn classify_core_error(error: &teams_core::Error) -> ConnectionState {
    match error {
        teams_core::Error::Graph(graph::Error::Session(inner)) => classify_session_error(inner),
        other => ConnectionState::Failed(shorten(&other.to_string())),
    }
}

/// Like [`classify_session_error`], but an expired Teams session waits for Teams to renew it.
/// A real refusal by Microsoft (e.g. MFA, `invalid_grant`) aborts any pending wait right away.
fn session_error_state(error: &session::Error, renewal: &RenewalWait) -> ConnectionState {
    if error.teams_session_expired() {
        renewal.expired_by(&error.to_string())
    } else {
        if error.refresh_refused() || matches!(error, session::Error::LoginRequired(_)) {
            renewal.abort();
        }
        classify_session_error(error)
    }
}

/// Like [`classify_core_error`], but an expired Teams session waits for Teams to renew it.
fn core_error_state(error: &teams_core::Error, renewal: &RenewalWait) -> ConnectionState {
    match error {
        teams_core::Error::Graph(graph::Error::Session(inner)) => {
            session_error_state(inner, renewal)
        }
        other => classify_core_error(other),
    }
}

/// What to do when the work path is served a consumer token (a personal MSA signed in).
///
/// First time, the Windows account may have signed in silently through OS single sign-on:
/// mark it and relaunch the work window without SSO, so Microsoft's account picker shows
/// (issue #350). If the picker is already behind us, the user chose the personal account:
/// follow it into the personal path as before.
async fn refuse_consumer_token(refusal: &RefusalOnce, events: &EventSender) {
    if refusal
        .guest_active
        .load(std::sync::atomic::Ordering::SeqCst)
    {
        // Windows may have signed in with another personal account than the guest.
        if refusal.handled.get().is_none()
            && let ConsumerRefusal::RetryWithoutOsSso =
                consumer_refusal(crate::account_context::os_sso_refused(&refusal.account))
            && crate::account_context::mark_os_sso_refused(&refusal.account)
            && refusal.handled.set(()).is_ok()
        {
            let _ = events.send(BackendEvent::RetryWithoutOsSso);
        }
        return;
    }
    let hints = answered_tenant_hints(&refusal.transport).await;
    if let Some(tenant) = select_consumer_guest_tenant(None, &hints, &refusal.account) {
        if refusal.handled.set(()).is_ok() {
            events.record(format!(
                "orgs: discovered guest tenant {tenant} after consumer refusal; relaunching in guest tenant"
            ));
            let _ = events.send(BackendEvent::SwitchToGuest { tenant });
        }
        return;
    }
    let account = &refusal.account;
    if refusal.handled.get().is_none() {
        match consumer_refusal(crate::account_context::os_sso_refused(account)) {
            ConsumerRefusal::FollowPersonal => {
                if follow_personal_account(refusal, events).await {
                    let _ = refusal.handled.set(());
                }
            }
            ConsumerRefusal::RetryWithoutOsSso
                if crate::account_context::mark_os_sso_refused(account) =>
            {
                let _ = refusal.handled.set(());
                let _ = events.send(BackendEvent::RetryWithoutOsSso);
            }
            // No marker on disk: a retry would repeat on every start, so follow the account.
            ConsumerRefusal::RetryWithoutOsSso => {
                if follow_personal_account(refusal, events).await {
                    let _ = refusal.handled.set(());
                }
            }
        }
    }
    follow_late_account(refusal, events).await;
    std::future::pending::<()>().await;
}

/// Asks again while the page does not answer: without the guest tenant the account would change to
/// Teams Free.
async fn answered_tenant_hints(transport: &Arc<dyn session::Transport>) -> session::TenantHints {
    for _ in 0..TENANT_HINTS_TRIES {
        if let Some(hints) = transport.tenant_hints().await {
            return hints;
        }
        tokio::time::sleep(TENANT_HINTS_RETRY).await;
    }
    session::TenantHints::default()
}

/// Goes on looking for the personal account until one of the refused loops has found it.
async fn follow_late_account(refusal: &RefusalOnce, events: &EventSender) {
    while refusal.handled.get().is_none() {
        tokio::time::sleep(PERSONAL_ACCOUNT_RETRY).await;
        let account = refusal.transport.personal_account().await;
        if let Some(account) = account.filter(|account| !account.trim().is_empty())
            && refusal.handled.set(()).is_ok()
        {
            let account = Some(account);
            let _ = events.send(BackendEvent::SwitchToPersonal { account });
        }
    }
}

/// Switches only when the signed-in personal account is ready and can be named; an unnamed
/// destination could be another account in an existing Teams Free profile, so leave the stop banner up.
async fn follow_personal_account(refusal: &RefusalOnce, events: &EventSender) -> bool {
    let deadline = Instant::now() + PERSONAL_ACCOUNT_WAIT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, refusal.transport.personal_account()).await {
            Ok(Some(account)) if !account.trim().is_empty() => {
                let _ = events.send(BackendEvent::SwitchToPersonal {
                    account: Some(account),
                });
                return true;
            }
            Ok(_) if Instant::now() < deadline => {
                tokio::time::sleep(PERSONAL_ACCOUNT_POLL).await;
            }
            Ok(_) | Err(_) => break,
        }
    }
    events.record(
        "connection: personal account refusal without a ready account name; staying on sign-in",
    );
    false
}

/// One decision per session: the sync and realtime loops and the call engine can refuse at the
/// same time, and a second look at the marker (already written) would wrongly adopt the personal
/// context.
#[derive(Clone)]
struct RefusalOnce {
    account: Account,
    transport: Arc<dyn Transport>,
    handled: Arc<std::sync::OnceLock<()>>,
    guest_active: Arc<std::sync::atomic::AtomicBool>,
}

/// The request count is for the whole process, so one loop logs it.
static REQUEST_COUNT_STARTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConsumerRefusal {
    /// OS single sign-on may have picked the Windows account: show the account picker.
    RetryWithoutOsSso,
    /// The picker is behind us: the user chose the personal account.
    FollowPersonal,
}

fn consumer_refusal(os_sso_refused: bool) -> ConsumerRefusal {
    // Only Windows reads the marker: the Linux/macOS browser sign-in already follows the
    // account, so a retry would change nothing there.
    if cfg!(windows) && !os_sso_refused {
        ConsumerRefusal::RetryWithoutOsSso
    } else {
        ConsumerRefusal::FollowPersonal
    }
}

/// How long to wait before the next connect or refresh after `state`.
fn retry_after(state: &ConnectionState) -> Duration {
    match state {
        ConnectionState::UnsupportedAccount => UNSUPPORTED_RETRY,
        _ => CONNECT_RETRY,
    }
}

/// How many live starts in a row find the browser on the sign-in page before the app asks for
/// it. One can be Teams that signs in by itself and only passes there.
const SIGN_IN_PENDING_STARTS: u32 = 2;

fn live_start_waits_for_sign_in(error: &chatsvc::Error) -> bool {
    matches!(error, chatsvc::Error::Session(inner) if inner.sign_in_pending())
}

const LOGIN_WATCH_INTERVAL: Duration = Duration::from_secs(10);

/// Time between two removals of a dead login. Teams needs some time to sign in again, and when
/// that does not work a page that reloads every few seconds helps nobody.
const FORGET_SIGN_IN_GAP: Duration = Duration::from_secs(120);

fn may_forget_sign_in(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|last| now.saturating_duration_since(last) >= FORGET_SIGN_IN_GAP)
}

/// The hidden page inside the app shows itself once Teams goes to the Microsoft page. With a dead
/// login Teams stays on its cached chats and never goes.
async fn send_teams_to_sign_in(
    log: &SessionDiagnostics,
    session: &Session,
    last: &mut Option<Instant>,
) {
    let shows_itself = cfg!(windows) || session.shows_sign_in_itself();
    if !shows_itself || !may_forget_sign_in(*last, Instant::now()) {
        return;
    }
    match session.forget_dead_sign_in().await {
        Ok(true) => {
            *last = Some(Instant::now());
            log.record("live: Teams asked to sign in again, removed its old login");
        }
        Ok(false) => {}
        Err(error) => {
            log.record(format!("live: old login not removed: {error}"));
        }
    }
}

pub(crate) fn live_start_refused(error: &chatsvc::Error) -> bool {
    matches!(error, chatsvc::Error::Session(inner) if inner.refresh_refused())
}

fn live_session_expired(error: &chatsvc::Error) -> bool {
    matches!(error, chatsvc::Error::Session(inner) if inner.teams_session_expired())
}

pub(crate) fn live_start_blocked_by_proxy(error: &chatsvc::Error) -> bool {
    matches!(error, chatsvc::Error::Session(inner) if inner.proxy_blocks_tokens())
}

/// What a sync that worked says about the connection: online, unless live updates are refused.
fn connection_after_sync(live_refused: bool, renewal: &RenewalWait) -> ConnectionState {
    if live_refused {
        renewal.refused()
    } else {
        ConnectionState::Online
    }
}

fn account_removed(error: &teams_core::Error) -> bool {
    matches!(error, teams_core::Error::Graph(graph::Error::Session(inner)) if inner.account_removed())
}

fn refresh_refused(error: &teams_core::Error) -> bool {
    matches!(error, teams_core::Error::Graph(graph::Error::Session(inner)) if inner.refresh_refused())
}

pub(crate) fn image_directory(account: &Account) -> Option<std::path::PathBuf> {
    account
        .data_local_dir()
        .map(|folder| folder.join(IMAGE_DIRECTORY))
}

/// Rebuilds the database once, and saving anything waits for it: only while nobody is there.
pub(crate) fn clear_deleted_text(store: Arc<Store>, log: SessionDiagnostics) {
    if !app_base::user_activity::untouched_for(CLEANUP_QUIET) {
        return;
    }
    tokio::task::spawn_blocking(move || {
        if let Err(error) = store.finish_deleted_text_cleanup() {
            log.record(format!("old deleted messages are cleared later: {error}"));
        }
    });
}

fn shorten(text: &str) -> String {
    text.chars().take(MAX_ERROR_CHARS).collect()
}

pub fn live_state_for(kind: StatusKind) -> LiveState {
    match kind {
        StatusKind::Connected => LiveState::Live,
        StatusKind::Disconnected => LiveState::Reconnecting,
        StatusKind::MessageLoss => LiveState::MessageLoss,
        StatusKind::Error => LiveState::Failed,
    }
}

pub(crate) fn link_signal_for(kind: StatusKind) -> Option<LinkSignal> {
    match kind {
        StatusKind::Connected => Some(LinkSignal::Connected),
        StatusKind::Disconnected => Some(LinkSignal::Disconnected),
        StatusKind::MessageLoss | StatusKind::Error => None,
    }
}

pub fn start(
    account: Account,
    store: Arc<Store>,
    transport: Arc<dyn Transport>,
    ringable: bool,
    activity: watch::Receiver<bool>,
    presence: presence_link::Unregister,
) -> mpsc::UnboundedReceiver<BackendEvent> {
    start_with_context(
        account,
        store,
        transport,
        ringable,
        activity,
        TeamsContext::Work,
        None,
        None,
        presence,
        SessionDiagnostics::default(),
    )
}

/// Starts the account's home org into `store`. Its events bring an [`OrgOpener`] for the other orgs.
#[allow(clippy::too_many_arguments)]
pub fn start_with_context(
    account: Account,
    store: Arc<Store>,
    transport: Arc<dyn Transport>,
    ringable: bool,
    activity: watch::Receiver<bool>,
    context: TeamsContext,
    personal_account: Option<String>,
    guest_tenant: Option<String>,
    presence: presence_link::Unregister,
    log: SessionDiagnostics,
) -> mpsc::UnboundedReceiver<BackendEvent> {
    let (sender, receiver) = EventSender::channel(log);
    if REQUEST_COUNT_STARTED.set(()).is_ok() {
        crate::runtime::handle().spawn(request_count_loop());
    }
    crate::runtime::handle().spawn(supervise(
        account,
        store,
        transport,
        ringable,
        activity,
        context,
        personal_account,
        guest_tenant,
        presence,
        sender,
    ));
    receiver
}

/// Picks a guest tenant to host the work session when the signed-in account's home tenant is the
/// Microsoft consumer tenant (which cannot call work-only endpoints like IC3 or Spaces).
fn select_consumer_guest_tenant(
    explicit: Option<&str>,
    hints: &session::TenantHints,
    account: &Account,
) -> Option<String> {
    if let Some(tenant) = explicit.map(str::trim).filter(|tenant| !tenant.is_empty()) {
        return Some(tenant.to_ascii_lowercase());
    }
    if !hints.is_consumer_home() {
        return None;
    }
    if let Some(tenant) = hints
        .guest_tenants
        .iter()
        .map(|tenant| tenant.trim())
        .find(|tenant| !tenant.is_empty())
    {
        return Some(tenant.to_ascii_lowercase());
    }
    let orgs = app_base::orgs::Orgs::path(account)
        .map(|path| app_base::orgs::Orgs::load(&path))
        .unwrap_or_default();
    orgs.active_guest()
        .or_else(|| orgs.list.iter().find(|org| org.guest))
        .map(|org| org.id.to_ascii_lowercase())
}

#[allow(clippy::too_many_arguments)]
async fn supervise(
    account: Account,
    store: Arc<Store>,
    transport: Arc<dyn Transport>,
    ringable: bool,
    activity: watch::Receiver<bool>,
    context: TeamsContext,
    personal_account: Option<String>,
    guest_tenant: Option<String>,
    presence: presence_link::Unregister,
    events: EventSender,
) {
    let _ = events.send(BackendEvent::Connection(ConnectionState::Connecting));
    if matches!(context, TeamsContext::Personal) {
        let sync_wake = Arc::new(tokio::sync::Notify::new());
        let _ = events.send(BackendEvent::PersonalActivity(PersonalActivity {
            activity,
            presence,
        }));
        let _ = events.send(BackendEvent::PersonalSyncWake(sync_wake.clone()));
        crate::personal_sync::supervise_personal(
            store,
            transport,
            events,
            personal_account,
            sync_wake,
        )
        .await;
        return;
    }
    let home = Home::connect(account, transport, &events).await;
    let primary_guest = if let Some(tenant) = guest_tenant
        .as_deref()
        .map(str::trim)
        .filter(|tenant| !tenant.is_empty())
        .map(str::to_ascii_lowercase)
    {
        Some(tenant)
    } else {
        let hints = home.transport.tenant_hints().await.unwrap_or_default();
        if let Some(tenant) = select_consumer_guest_tenant(None, &hints, &home.account) {
            if home.refusal.handled.set(()).is_ok() {
                events.record(format!(
                    "orgs: consumer home account found guest tenant {tenant}; relaunching in guest tenant"
                ));
                // Stays when a custom database keeps the app from switching.
                let _ = events.send(BackendEvent::Connection(
                    ConnectionState::UnsupportedAccount,
                ));
                let _ = events.send(BackendEvent::SwitchToGuest { tenant });
            }
            return;
        }
        None
    };
    if let Some(ref tenant) = primary_guest {
        home.refusal
            .guest_active
            .store(true, std::sync::atomic::Ordering::SeqCst);
        events.record(format!(
            "orgs: consumer home account starting work session in guest tenant {tenant}"
        ));
    }
    let watches = OrgWatches::default();
    if let Some(ref tenant) = primary_guest {
        watches.opened(tenant);
    }
    let org_session = match primary_guest.as_deref() {
        Some(tenant) => home.session.in_tenant(tenant),
        None => home.session.clone(),
    };
    tokio::spawn(org_list(
        org_session.clone(),
        watches.clone(),
        events.clone(),
    ));
    tokio::spawn(msal_key_loop(org_session, events.log().clone()));
    let org = OrgBackend::open(
        &home,
        primary_guest.as_deref().map(|tenant| (tenant, None)),
        store,
        &events,
    );
    // Calls stay on the home tenant's registration, like rings for the home org while a guest org is open.
    let ring_events = events.clone();
    // The engine may be the only one to see the refusal: once Microsoft sends the tab to
    // teams.live.com, sync and live only find no Teams tab, and the engine retries on its own
    // schedule (issue #924).
    let refusal = home.refusal.clone();
    let refusal_events = events.clone();
    let launcher = CallLauncher::start_in_tenant(
        home.transport.clone(),
        primary_guest.clone(),
        ringable,
        events.log().clone(),
        move |event| {
            let _ = ring_events.send(BackendEvent::Ring(event));
        },
        async move {
            let state = ConnectionState::UnsupportedAccount;
            let _ = refusal_events.send(BackendEvent::Connection(state));
            refuse_consumer_token(&refusal, &refusal_events).await;
        },
    );
    let _ = events.send(BackendEvent::Calls(
        launcher.clone(),
        Arc::new(org.session.clone()),
    ));
    let (call_presence, call_presence_rx) = crate::call::actions::CallPresenceHandle::new();
    let _ = events.send(BackendEvent::CallPresence(call_presence));
    let _ = events.send(BackendEvent::Opener(OrgOpener {
        home: home.clone(),
        home_engine: org.engine.clone(),
        launcher,
        log: events.log().clone(),
        activity: activity.clone(),
        presence: presence.clone(),
        watches,
    }));
    org.run(activity, call_presence_rx, presence, events).await;
}

/// Opens a guest org of a signed-in account on its home session, with the org's own cache and
/// events, and stops that org's watch while it is open.
#[derive(Clone)]
pub struct OrgOpener {
    home: Home,
    home_engine: Arc<Engine>,
    launcher: Arc<CallLauncher>,
    log: SessionDiagnostics,
    activity: watch::Receiver<bool>,
    presence: presence_link::Unregister,
    watches: OrgWatches,
}

impl OrgOpener {
    pub fn open(&self, org: &app_base::orgs::Org, store: Arc<Store>) -> OpenOrg {
        self.watches.opened(&org.id);
        let (events, receiver) = EventSender::channel(self.log.clone());
        let owner = (!org.member).then_some(&self.home_engine);
        let org = OrgBackend::open(&self.home, Some((org.id.as_str(), owner)), store, &events);
        let _ = events.send(BackendEvent::Calls(
            self.launcher.clone(),
            Arc::new(org.session.clone()),
        ));
        let (call_presence, call_presence_rx) = crate::call::actions::CallPresenceHandle::new();
        let _ = events.send(BackendEvent::CallPresence(call_presence));
        let task = crate::runtime::handle().spawn(org.run(
            self.activity.clone(),
            call_presence_rx,
            self.presence.clone(),
            events,
        ));
        OpenOrg {
            events: Some(receiver),
            task: task.abort_handle(),
        }
    }
}

/// A guest org's running sync. Dropping it stops the sync; the org gets no watch again until
/// it is opened again.
pub struct OpenOrg {
    pub events: Option<mpsc::UnboundedReceiver<BackendEvent>>,
    task: tokio::task::AbortHandle,
}

impl Drop for OpenOrg {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The watches of the orgs that are not open, and the orgs that must not get one.
#[derive(Clone, Default)]
struct OrgWatches(Arc<std::sync::Mutex<WatchList>>);

#[derive(Default)]
struct WatchList {
    running: std::collections::HashMap<String, tokio::task::AbortHandle>,
    opened: std::collections::HashSet<String>,
}

impl OrgWatches {
    fn opened(&self, tenant: &str) {
        if let Ok(mut list) = self.0.lock() {
            if let Some(watch) = list.running.remove(tenant) {
                watch.abort();
            }
            list.opened.insert(tenant.to_owned());
        }
    }

    fn start(&self, tenant: &str, watch: impl Future<Output = ()> + Send + 'static) {
        let Ok(mut list) = self.0.lock() else {
            return;
        };
        if !list.opened.contains(tenant) {
            let task = tokio::spawn(watch);
            list.running.insert(tenant.to_owned(), task.abort_handle());
        }
    }
}

/// What the orgs of one signed-in account share: the home tenant's session, the transport it
/// runs on and the consumer token decision.
#[derive(Clone)]
struct Home {
    account: Account,
    session: Session,
    transport: Arc<dyn Transport>,
    refusal: RefusalOnce,
    renewal: Arc<RenewalWait>,
}

impl Home {
    async fn connect(
        account: Account,
        transport: Arc<dyn Transport>,
        events: &EventSender,
    ) -> Home {
        let refusal = RefusalOnce {
            account: account.clone(),
            transport: transport.clone(),
            handled: Arc::default(),
            guest_active: Arc::default(),
        };
        let renewal = Arc::new(RenewalWait::new(events.log().clone()));
        let session = loop {
            match Session::with_transport(transport.clone(), SessionConfig::for_app()).await {
                Ok(session) => {
                    renewal.renewed();
                    break session;
                }
                Err(error) => {
                    let state = session_error_state(&error, &renewal);
                    let switch = matches!(state, ConnectionState::UnsupportedAccount);
                    let wait = retry_after(&state);
                    let _ = events.send(BackendEvent::Connection(state));
                    if switch {
                        refuse_consumer_token(&refusal, events).await;
                    }
                    // UnsupportedAccount waits a minute: no sign-in loop, and a work account in the same browser is picked up.
                    tokio::time::sleep(wait).await;
                }
            }
        };
        Home {
            account,
            session,
            transport,
            refusal,
            renewal,
        }
    }
}

/// One org's sync: its engine on the org's own cache and the loops that keep it current.
struct OrgBackend {
    home: Home,
    session: Session,
    guest_tenant: Option<String>,
    store: Arc<Store>,
    engine: Arc<Engine>,
}

impl OrgBackend {
    /// Builds the org's engine and hands it to the window.
    fn open(
        home: &Home,
        guest: Option<(&str, Option<&Arc<Engine>>)>,
        store: Arc<Store>,
        events: &EventSender,
    ) -> OrgBackend {
        // Chat files of a guest org go to the home OneDrive: the guest tenant has none.
        let session = match guest {
            Some((tenant, _)) => home.session.in_tenant(tenant),
            None => home.session.clone(),
        };
        let build = || {
            let graph = Graph::new(session.clone());
            let engine = match guest {
                Some((_, Some(owner))) => {
                    SyncEngine::new(graph.with_home_drive(home.session.clone()), store.clone())
                        .with_home_engine(owner.clone())
                }
                _ => SyncEngine::new(graph, store.clone()),
            };
            engine.with_folder_source(Arc::new(ChatsvcFolderSource::new(&session)))
        };
        let engine = image_directory(&home.account)
            .and_then(|directory| {
                build()
                    .with_image_dir(&directory, teams_core::IMAGE_CACHE_MAX_BYTES)
                    .ok()
            })
            .unwrap_or_else(build);
        let engine = Arc::new(engine);
        let _ = events.send(BackendEvent::Engine(engine.clone()));
        OrgBackend {
            home: home.clone(),
            session,
            guest_tenant: guest.map(|(tenant, _)| tenant.to_owned()),
            store,
            engine,
        }
    }

    async fn run(
        self,
        activity: watch::Receiver<bool>,
        call_presence: watch::Receiver<chatsvc::EndpointPresence>,
        presence: presence_link::Unregister,
        events: EventSender,
    ) {
        let OrgBackend {
            home,
            session,
            guest_tenant,
            store,
            engine,
        } = self;
        let at_work = activity.clone();
        // Owned here, so stopping a guest org stops all of its loops.
        let mut tasks = tokio::task::JoinSet::new();
        tasks.spawn(forward_core_events(engine.clone(), events.clone()));
        let (nudge, nudges) = mpsc::unbounded_channel();
        let resend = Arc::new(Notify::new());
        let link = presence_link::start(
            &session,
            activity.clone(),
            call_presence,
            resend.clone(),
            &presence,
            events.log().clone(),
        );
        let live_retry = Arc::new(Notify::new());
        let live_refused = Arc::new(AtomicBool::new(false));
        let live = Arc::new(AtomicBool::new(false));
        let gaps = Arc::new(AtomicU64::new(0));
        let first_read_started = Arc::new(AtomicBool::new(false));
        let missed = Arc::new(MissedUpdates::default());
        let network_back = Arc::new(Notify::new());
        // The banner's retry and a finished sign-in reconnect everything at once, not only live updates.
        let reconnect = Arc::new(Notify::new());
        let _ = events.send(BackendEvent::LiveRetry(reconnect.clone()));
        tasks.spawn(reconnect_loop(
            reconnect,
            [home.session.clone(), session.clone()],
            nudge.clone(),
            live_retry.clone(),
        ));
        tasks.spawn(realtime_loop(
            session.clone(),
            home.refusal.clone(),
            engine.clone(),
            events.clone(),
            nudge,
            activity,
            resend,
            link,
            live_retry,
            live_refused.clone(),
            live.clone(),
            gaps.clone(),
            first_read_started.clone(),
            missed.clone(),
            network_back.clone(),
            home.renewal.clone(),
            crate::wake::subscribe(),
        ));
        // A guest has no calendar in the org it visits: the home org keeps the Outlook calendar.
        if guest_tenant.is_none() {
            tasks.spawn(login_watch(home.session.clone(), events.clone()));
            tasks.spawn(crate::workplace_link::run(
                session.clone(),
                engine.clone(),
                store.clone(),
                at_work,
                events.clone(),
            ));
            tasks.spawn(calendar_loop(
                home.account.clone(),
                home.session.clone(),
                store,
                events.clone(),
            ));
        }
        let open_guest = guest_tenant.map(|tenant| (tenant, home.session.clone()));
        tasks.spawn(presence_resubscribe_loop(engine.clone()));
        refresh_loop(
            engine,
            home.refusal,
            events,
            nudges,
            open_guest,
            live_refused,
            live,
            gaps,
            first_read_started,
            missed,
            network_back,
            home.renewal,
        )
        .await;
    }
}

/// Offers a new sign-in once Microsoft kept refusing tokens for as long as Teams gets to renew.
async fn login_watch(session: Session, events: EventSender) {
    let mut told = false;
    while !events.is_closed() {
        tokio::time::sleep(LOGIN_WATCH_INTERVAL).await;
        let ended = session
            .login_ended_for()
            .is_some_and(|lasted| lasted >= crate::renewal_wait::WAIT);
        if ended != told {
            told = ended;
            let _ = events.send(BackendEvent::LoginEnded(ended));
        }
    }
}

/// Runs a reconnect asked for by the UI: token waits may start again at once, the chat list
/// refreshes now and live updates connect again.
async fn reconnect_loop(
    reconnect: Arc<Notify>,
    sessions: [Session; 2],
    nudge: mpsc::UnboundedSender<Resync>,
    live_retry: Arc<Notify>,
) {
    loop {
        reconnect.notified().await;
        for session in &sessions {
            session.end_token_cooldowns();
        }
        // After a sign-in pushes may have been missed: chat list and folders, as on the interval.
        if nudge.send(Resync::Full).is_err() {
            return;
        }
        live_retry.notify_one();
    }
}

/// Gives the MSAL cache key an expiry once the page is signed in, so the next start can read the
/// token cache. WebView2 drops session cookies with the process just like Chromium does. One
/// success is enough: the expiry is renewed on the next start, and repeated CDP calls would wake a
/// parked WebView2.
async fn msal_key_loop(session: Session, log: SessionDiagnostics) {
    if !session.can_persist_msal_key() {
        return;
    }
    let mut wait = Duration::from_secs(5);
    loop {
        tokio::time::sleep(wait).await;
        let outcome =
            tokio::time::timeout(Duration::from_secs(10), session.persist_msal_key()).await;
        match outcome {
            Ok(Ok(true)) => {
                log.record("msal: key cookie persisted");
                return;
            }
            Ok(Ok(false)) => {
                wait = (wait * 2).min(Duration::from_secs(300));
            }
            Ok(Err(error)) => {
                log.record(format!("msal: key cookie not persisted: {error}"));
                wait = (wait * 2).min(Duration::from_secs(300));
            }
            Err(_) => {
                log.record("msal: key cookie persistence timed out");
                wait = (wait * 2).min(Duration::from_secs(300));
            }
        }
    }
}

/// Lists organizations after sign-in and keeps watches for the other organizations.
async fn org_list(home: Session, watches: OrgWatches, events: EventSender) {
    let mut retry = CONNECT_RETRY;
    loop {
        match chatsvc::list_tenants(&home).await {
            Ok(tenants) => {
                let ambiguous = chatsvc::home_is_ambiguous(&tenants);
                let home_user_id = if ambiguous {
                    crate::org_watch::own_object_id(&home, events.log()).await
                } else {
                    None
                };
                let tenants = chatsvc::settle_home(tenants, home_user_id.as_deref());
                if !ambiguous || tenants.iter().any(|tenant| tenant.home) {
                    let own_ids = crate::org_watch::own_ids(&home, &tenants, events.log()).await;
                    let mut orgs = Vec::with_capacity(tenants.len());
                    for tenant in tenants {
                        let org = app_base::orgs::Org {
                            id: tenant.id,
                            name: tenant.name,
                            guest: !tenant.home,
                            member: !tenant.home && !tenant.guest,
                        };
                        if org.guest {
                            watches.start(
                                &org.id,
                                crate::org_watch::watch(
                                    home.in_tenant(&org.id),
                                    org.clone(),
                                    tenant.user_id,
                                    own_ids.clone(),
                                    events.clone(),
                                ),
                            );
                        }
                        orgs.push(org);
                    }
                    let _ = events.send(BackendEvent::Orgs(orgs));
                    return;
                }
            }
            Err(error) => {
                events.record(format!("orgs: tenant list not loaded: {error}"));
            }
        }
        tokio::select! {
            _ = events.closed() => return,
            _ = tokio::time::sleep(retry) => retry = (retry * 2).min(ORG_LIST_MAX_RETRY),
        }
    }
}

async fn forward_core_events(engine: Arc<Engine>, events: EventSender) {
    let mut receiver = engine.subscribe();
    loop {
        let event = match receiver.recv().await {
            Ok(event) => event,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => CoreEvent::SidebarChanged,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        };
        if let CoreEvent::Error { message } = &event {
            events.record(format!("sync: {message}"));
        }
        if events.send(BackendEvent::Core(event)).is_err() {
            return;
        }
    }
}

/// When the sync loop last read what, to decide which read a tick needs.
#[derive(Debug, Default)]
struct SyncClock {
    /// The last full read that worked. Cleared by a failed one, so it is tried again.
    full_ok: Option<Instant>,
    /// The last full read started, worked or not.
    full_tried: Option<Instant>,
    /// The last chat list read that worked, alone or as part of a full read.
    chats_ok: Option<Instant>,
    /// The last chat list read started, worked or not.
    chats_tried: Option<Instant>,
}

impl SyncClock {
    /// While live updates are off or failing, a full read every [`REFRESH_INTERVAL`]. While live,
    /// a full read every [`LIVE_REFRESH_INTERVAL`] and the chat list every [`LIVE_CHATS_INTERVAL`].
    /// A failed read is tried again after [`REFRESH_INTERVAL`] either way.
    fn due(&self, live: bool, now: Instant) -> Option<Resync> {
        // Reads start a moment after their tick, so the next tick comes a little short of them.
        const SLACK: Duration = Duration::from_secs(5);
        let due = |at: Option<Instant>, every: Duration| {
            at.is_none_or(|at| now.saturating_duration_since(at) + SLACK >= every)
        };
        let full = due(self.full_tried, REFRESH_INTERVAL)
            && (!live || due(self.full_ok, LIVE_REFRESH_INTERVAL));
        if full {
            Some(Resync::Full)
        } else if live
            && due(self.chats_ok, LIVE_CHATS_INTERVAL)
            && due(self.chats_tried, REFRESH_INTERVAL)
        {
            Some(Resync::Chats)
        } else {
            None
        }
    }

    fn record(&mut self, resync: Resync, started: Instant, chats_ok: bool, folders_ok: bool) {
        self.chats_tried = Some(started);
        if chats_ok {
            self.chats_ok = Some(started);
        }
        if resync == Resync::Full {
            self.full_tried = Some(started);
            self.full_ok = (chats_ok && folders_ok).then_some(started);
        }
    }
}

/// `open_guest` is the open guest org's tenant id with the home session.
async fn refresh_loop(
    engine: Arc<Engine>,
    refusal: RefusalOnce,
    events: EventSender,
    mut nudges: mpsc::UnboundedReceiver<Resync>,
    open_guest: Option<(String, Session)>,
    live_refused: Arc<AtomicBool>,
    live: Arc<AtomicBool>,
    gaps: Arc<AtomicU64>,
    first_read_started: Arc<AtomicBool>,
    missed: Arc<MissedUpdates>,
    network_back: Arc<Notify>,
    renewal: Arc<RenewalWait>,
) {
    let mut interval = tokio::time::interval(SYNC_TICK);
    let mut sync_failing = false;
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut forwards_healing = false;
    let mut folder_login = FolderLogin::default();
    let mut clock = SyncClock::default();
    let mut pending_resync: Option<Resync> = None;
    loop {
        let resync = if let Some(resync) = pending_resync.take() {
            resync
        } else {
            tokio::select! {
                _ = interval.tick() => {
                    let due = clock.due(live.load(Ordering::SeqCst), Instant::now());
                    // Every tick while it asks, so the banner goes soon after the sign-in.
                    let Some(resync) = due.max(folder_login.asks().then_some(Resync::Full)) else {
                        continue;
                    };
                    resync
                }
                nudge = nudges.recv() => {
                    let Some(mut resync) = nudge else {
                        return;
                    };
                    tokio::time::sleep(REFRESH_SETTLE).await;
                    while let Ok(more) = nudges.try_recv() {
                        resync = resync.max(more);
                    }
                    resync
                }
            }
        };
        let started = Instant::now();
        // Before the read: a live connect from here on may come after the chat list snapshot.
        first_read_started.store(true, Ordering::SeqCst);
        // Before the read as well: only a list read after the connect shows all that was missed, and
        // only a full one knows the channels.
        let looks_for = match resync {
            Resync::Full => missed.take(),
            Resync::Chats => None,
        };
        let live_before = live.load(Ordering::SeqCst);
        let gaps_before = gaps.load(Ordering::SeqCst);
        let read = match resync {
            Resync::Full => engine.refresh_sidebar().await,
            Resync::Chats => engine.refresh_recent_sidebar().await,
        };
        match read {
            Ok(summary) => {
                // Without the marks nobody knows which channels have new posts.
                let closes_gap = || {
                    live_before && summary.marks_read && gaps.load(Ordering::SeqCst) == gaps_before
                };
                // Only a live start waiting out its backoff hears this; nothing is kept for later.
                if std::mem::take(&mut sync_failing) {
                    network_back.notify_waiters();
                }
                if !std::mem::replace(&mut forwards_healing, true) {
                    let engine = engine.clone();
                    tokio::spawn(async move { engine.heal_all_forwards(FORWARD_HEAL_PAUSE).await });
                }
                clear_deleted_text(engine.store().clone(), events.log().clone());
                // Returns at once while a run is going or when no listed line is unknown and no
                // listed departure waits for its check. Stops
                // when the app no longer listens (sign-out, org switch), like the other loops here.
                let line_engine = engine.clone();
                let line_events = events.clone();
                tokio::spawn(async move {
                    line_engine
                        .fill_unknown_lines(LINE_FILL_PAUSE, || !line_events.is_closed())
                        .await
                });
                // Sidebar success proves the session works; folders can stall on a token wait and must not hold the banner.
                // Not while live updates are refused: chats can still load on access tokens that
                // have not expired yet, and calling that online would hide the sign-in the session
                // needs.
                // While folders ask for a sign-in only the read below says so again: `LoginRequired`
                // opens the window, and Teams may have renewed the login since.
                if !folder_login.asks() {
                    let _ = events.send(BackendEvent::Connection(connection_after_sync(
                        live_refused.load(Ordering::SeqCst),
                        &renewal,
                    )));
                }
                let _ = events.send(BackendEvent::Synced {
                    at: Utc::now(),
                    full: false,
                    closes_gap: closes_gap(),
                });
                // After another drop this list can be older than the connect. The read that the
                // connect asked for looks for both.
                if let Some(looked_for) = looks_for
                    && !missed.noted_again(looked_for)
                {
                    let Missed { since, quiet, .. } = looked_for;
                    let _ = events.send(BackendEvent::MissedUpdates { since, quiet });
                    // Without the marks the channels are not known: look once more, not for good.
                    if !summary.marks_read && !looked_for.second_look {
                        missed.add(Missed {
                            since,
                            quiet: true,
                            second_look: true,
                        });
                    }
                }
                if resync == Resync::Chats {
                    clock.record(resync, started, true, false);
                    continue;
                }
                let folder_list = engine.refresh_folder_list().await;
                // A guest org's refusal has its own sign-in window.
                if open_guest.is_none() {
                    let error = folder_list.as_ref().err().map(ToString::to_string);
                    let read = folder_login.read_ended(error.as_deref(), Instant::now());
                    if let Some(line) = read.line {
                        events.record(line);
                    }
                    if let Some(login) = read.login {
                        renewal.folders_ask(login == FolderAnswer::SignIn);
                    }
                    let state = match read.login {
                        Some(FolderAnswer::SignIn) => Some(ConnectionState::LoginRequired),
                        Some(FolderAnswer::Works) => Some(connection_after_sync(
                            live_refused.load(Ordering::SeqCst),
                            &renewal,
                        )),
                        None => None,
                    };
                    if let Some(state) = state {
                        let _ = events.send(BackendEvent::Connection(state));
                    }
                }
                let folders = engine.finish_folder_refresh(folder_list).await;
                let folder_chats = engine.fill_folder_chats().await;
                if let Err(error) = &folder_chats {
                    folder_login.sync_failed(&error.to_string());
                    events.record(format!("sync: folder chats unavailable: {error}"));
                }
                // A transient folder-chat failure must shorten the next full read the same
                // way a failed folder list does. Recording success here would wait out the
                // live interval (ten minutes) before trying the missing chats again.
                clock.record(
                    resync,
                    started,
                    summary.marks_read,
                    folders.is_ok() && matches!(folder_chats, Ok(true)),
                );
                match folders {
                    Ok(_) if resync == Resync::Full => {
                        let _ = events.send(BackendEvent::Synced {
                            at: Utc::now(),
                            full: true,
                            closes_gap: closes_gap(),
                        });
                    }
                    Ok(_) => {}
                    Err(error) => events.record(format!(
                        "sync: chat folders and channel layout not refreshed: {error}"
                    )),
                }
            }
            Err(error) => {
                clock.record(resync, started, false, false);
                if let Some(looked_for) = looks_for {
                    missed.add(looked_for);
                }
                sync_failing = true;
                folder_login.sync_failed(&error.to_string());
                if let Some((tenant, _)) = &open_guest
                    && account_removed(&error)
                {
                    events.record(format!("orgs: the guest org removed the account: {error}"));
                    let _ = events.send(BackendEvent::OrgGone(tenant.clone()));
                    // No more refreshes: the org stays open only until its call is done. The other
                    // loops of this org (live updates, the call's events) run on until it closes.
                    while !events.is_closed() {
                        tokio::time::sleep(CONNECT_RETRY).await;
                    }
                    return;
                }
                // The plain sign-in window shows the home org's Teams and closes again, so the guest org needs its own.
                if let Some((tenant, home)) = &open_guest
                    && refresh_refused(&error)
                    && chatsvc::list_tenants(home).await.is_ok()
                {
                    events.record(format!("orgs: guest org refused: {error}"));
                    let _ = events.send(BackendEvent::GuestOrgRefused(tenant.clone()));
                    tokio::time::sleep(CONNECT_RETRY).await;
                    continue;
                }
                let state = core_error_state(&error, &renewal);
                let switch = matches!(state, ConnectionState::UnsupportedAccount);
                let wait = retry_after(&state);
                let _ = events.send(BackendEvent::Connection(state));
                if switch {
                    refuse_consumer_token(&refusal, &events).await;
                }
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    nudge = nudges.recv() => {
                        let Some(mut resync) = nudge else {
                            return;
                        };
                        while let Ok(more) = nudges.try_recv() {
                            resync = resync.max(more);
                        }
                        pending_resync = Some(resync);
                    }
                }
            }
        }
    }
}

async fn realtime_loop(
    session: Session,
    refusal: RefusalOnce,
    engine: Arc<Engine>,
    events: EventSender,
    nudge: mpsc::UnboundedSender<Resync>,
    mut activity: watch::Receiver<bool>,
    resend: Arc<Notify>,
    link: mpsc::UnboundedSender<LinkSignal>,
    live_retry: Arc<Notify>,
    live_refused: Arc<AtomicBool>,
    live: Arc<AtomicBool>,
    gaps: Arc<AtomicU64>,
    first_read_started: Arc<AtomicBool>,
    missed: Arc<MissedUpdates>,
    network_back: Arc<Notify>,
    renewal: Arc<RenewalWait>,
    mut wake_rx: tokio::sync::broadcast::Receiver<crate::wake::WakeEvent>,
) {
    let mut gap = LiveGap::new(gaps);
    let mut failed_starts = 0u32;
    let mut pending_starts = 0;
    let mut last_failure = None;
    let mut last_forget = None;
    let mut last_awaited_sign_in = false;
    // Counts presence refreshes after a reconnect or wake, so that a newer one ends an older retry.
    // The guard ends them all when this loop ends or is aborted with its org.
    let presence_pass = Arc::new(AtomicU64::new(0));
    let _end_presence_retries = EndPresenceRetries(presence_pass.clone());
    loop {
        let _ = events.send(BackendEvent::Live(LiveState::Connecting));
        let config = RealtimeConfig {
            initially_active: *activity.borrow(),
            retry: Some(live_retry.clone()),
            ..RealtimeConfig::default()
        };
        let (start, woke) =
            crate::live_backoff::noticing_resume(Realtime::start_with(&session, config)).await;
        if woke && !live_refused.load(Ordering::SeqCst) && !last_awaited_sign_in {
            failed_starts = 0;
        }
        match start {
            Ok(mut realtime) => {
                // A live connection needs a fresh chat token: the session works.
                renewal.renewed();
                pending_starts = 0;
                last_failure = None;
                last_awaited_sign_in = false;
                let started = tokio::time::Instant::now();
                let mut proven = false;
                let liveness = realtime.liveness();
                let mut probe_task: Option<crate::wake::AbortOnDrop> = None;
                let mut wake_open = true;
                // Ignore wake events queued while this fresh connection was starting.
                while wake_rx.try_recv().is_ok() {}
                // Signed in again: sync now, so the app shows itself online without waiting.
                if live_refused.swap(false, Ordering::SeqCst) {
                    let _ = nudge.send(Resync::Full);
                }
                loop {
                    let event = tokio::select! {
                        event = realtime.recv() => event,
                        Ok(()) = activity.changed() => {
                            realtime.set_activity(*activity.borrow_and_update());
                            continue;
                        }
                        _ = resend.notified() => {
                            realtime.resend_activity();
                            continue;
                        }
                        wake = crate::wake::next(&mut wake_rx), if wake_open => {
                            let Some(wake_event) = wake else {
                                wake_open = false;
                                continue;
                            };
                            // The connection can look alive although pushes got lost in the sleep.
                            gap.missed();
                            let _ = events.send(BackendEvent::MayHaveMissed);
                            if probe_task.as_ref().is_some_and(|task| !task.is_finished()) {
                                events.record("wake: work chat probe skipped (already in flight)");
                                continue;
                            }
                            let liveness = liveness.clone();
                            let engine = engine.clone();
                            let nudge = nudge.clone();
                            let resend = resend.clone();
                            let live_retry = live_retry.clone();
                            let first_read_started = first_read_started.clone();
                            let presence_pass = presence_pass.clone();
                            let events = events.clone();
                            let missed = missed.clone();
                            let before_sleep = gap.before_sleep(Utc::now());
                            probe_task = Some(crate::wake::AbortOnDrop(tokio::spawn(async move {
                                let probe_started = Instant::now();
                                let outcome =
                                    liveness.confirm_after_wake(crate::wake::CONFIRM_WAIT).await;
                                events.record(format!(
                                    "wake: work chat probe {outcome:?} in {}ms (source={})",
                                    probe_started.elapsed().as_millis(),
                                    wake_event.source
                                ));
                                let action = connected_wake_action(&outcome);
                                if outcome == Confirmed::Unsupported {
                                    live_retry.notify_one();
                                }
                                if action.resend_activity {
                                    resend.notify_one();
                                }
                                if action.resync && first_read_started.load(Ordering::SeqCst) {
                                    // The connection held, but what was pushed during the sleep
                                    // may never have arrived.
                                    missed.note(before_sleep, true);
                                    let _ = nudge.send(Resync::Full);
                                }
                                if action.refresh_presence {
                                    tokio::spawn(refresh_presence_until_done(
                                        events.log().clone(),
                                        next_presence_pass(&presence_pass),
                                        presence_pass,
                                        "wake",
                                        move || {
                                            let engine = engine.clone();
                                            async move { engine.presence_reconnected().await }
                                        },
                                    ));
                                }
                            })));
                            continue;
                        }
                    };
                    let Some(event) = event else { break };
                    if !proven && proves_live(&event) {
                        proven = true;
                        failed_starts = 0;
                    }
                    if !matches!(event, RealtimeEvent::Status(_)) {
                        gap.pushed(Utc::now());
                        // The page transport says nothing when it recovers from an error. The native
                        // one names its endpoint right before it says that it is connected.
                        if !matches!(event, RealtimeEvent::Endpoint(_)) && gap.closed_by_push() {
                            live.store(true, Ordering::SeqCst);
                            missed.note(gap.take_since(), false);
                            let _ = nudge.send(Resync::Full);
                            let _ = events.send(BackendEvent::Live(LiveState::Live));
                        }
                    }
                    match event {
                        RealtimeEvent::Message(message) => {
                            live.store(true, Ordering::SeqCst);
                            let _ = events.send(BackendEvent::Live(LiveState::Live));
                            if let Some(conversation_id) = thread_signal(&message) {
                                let _ = events.send(BackendEvent::ThreadChanged(conversation_id));
                            }
                            let receipt_engine = engine.clone();
                            let receipt_event = message.clone();
                            engine.handle_pin_event(&message);
                            engine.handle_draft_event(&message);
                            if message.conversation_id.as_deref() == Some(chatsvc::ACTIVITY_FEED_ID)
                            {
                                let activity_engine = engine.clone();
                                tokio::spawn(
                                    async move { activity_engine.refresh_activity().await },
                                );
                            }
                            tokio::spawn(async move {
                                receipt_engine.handle_receipt_event(&receipt_event).await
                            });
                            tokio::spawn(handle_message_event(
                                engine.clone(),
                                nudge.clone(),
                                events.clone(),
                                message,
                            ));
                        }
                        RealtimeEvent::Typing(typing) => {
                            let _ = events.send(BackendEvent::Typing(typing));
                        }
                        RealtimeEvent::Status(status) => {
                            if status.kind != StatusKind::Connected {
                                events.record(format!("live: {:?} {}", status.kind, status.detail));
                            }
                            let was_live = live.load(Ordering::SeqCst);
                            live.store(live_after(status.kind, was_live), Ordering::SeqCst);
                            if status.kind == StatusKind::Connected && !was_live {
                                // statuses pushed while we where down are gone, read them again
                                let engine = engine.clone();
                                tokio::spawn(refresh_presence_until_done(
                                    events.log().clone(),
                                    next_presence_pass(&presence_pass),
                                    presence_pass.clone(),
                                    "reconnect",
                                    move || {
                                        let engine = engine.clone();
                                        async move { engine.presence_reconnected().await }
                                    },
                                ));
                            }
                            let read_started = first_read_started.load(Ordering::SeqCst);
                            if let Some(resync) = gap.resync_after(status.kind, read_started) {
                                if resync == Resync::Full {
                                    missed.note(gap.take_since(), false);
                                }
                                let _ = nudge.send(resync);
                            }
                            if status.kind == StatusKind::Connected {
                                gap.pushed(Utc::now());
                            }
                            let _ = events.send(BackendEvent::Live(live_state_for(status.kind)));
                            if let Some(signal) = link_signal_for(status.kind) {
                                let _ = link.send(signal);
                            }
                            let receipt_engine = engine.clone();
                            let receipt_status = status.clone();
                            tokio::spawn(async move {
                                receipt_engine.handle_receipt_status(&receipt_status).await
                            });
                        }
                        RealtimeEvent::SuggestedReplies(replies) => {
                            engine.handle_suggested_replies(&replies);
                        }
                        RealtimeEvent::Presence(updates) => {
                            engine.apply_presence(&updates);
                            if engine.concerns_me(&updates) {
                                let engine = engine.clone();
                                tokio::spawn(async move { engine.refresh_own_status().await });
                            }
                        }
                        RealtimeEvent::Endpoint(endpoint) => {
                            let _ = link.send(LinkSignal::Endpoint(endpoint.endpoint_id.clone()));
                            let engine = engine.clone();
                            tokio::spawn(async move { engine.presence_endpoint(endpoint).await });
                        }
                    }
                }
                drop(probe_task);
                live.store(false, Ordering::SeqCst);
                gap.lost(Utc::now());
                let _ = events.send(BackendEvent::Live(LiveState::Reconnecting));
                let _ = link.send(LinkSignal::Disconnected);
                // A start that drops before it worked counts as a failed one, or it would loop at
                // the base wait.
                if start_worked(proven, started.elapsed()) {
                    failed_starts = 0;
                } else {
                    failed_starts = failed_starts.saturating_add(1);
                    events.record(format!(
                        "live: ended right after start (try {failed_starts}, next in {} s)",
                        realtime_retry(failed_starts).as_secs()
                    ));
                }
            }
            Err(error) => {
                live.store(false, Ordering::SeqCst);
                gap.lost(Utc::now());
                pending_starts = if live_start_waits_for_sign_in(&error) {
                    pending_starts + 1
                } else {
                    0
                };
                let refused = session.tenant().is_none()
                    && (live_start_refused(&error)
                        || live_session_expired(&error)
                        || pending_starts >= SIGN_IN_PENDING_STARTS);
                let awaiting = awaits_sign_in(&error);
                last_awaited_sign_in = awaiting;
                failed_starts = failures_after_error(failed_starts, awaiting);
                // waiting on a sign-in gives the same line every few seconds, once is enough
                let failure = error.to_string();
                if !awaiting || last_failure.as_ref() != Some(&failure) {
                    events.record(format!(
                        "live: start failed (try {failed_starts}, next in {} s): {failure}",
                        realtime_retry(failed_starts).as_secs()
                    ));
                }
                last_failure = Some(failure);
                // Microsoft refused the session's renewal: retrying every few seconds cannot heal
                // it, a sign-in can, so the app asks for one (#297). An expired Teams session
                // first waits for Teams to renew it. A guest org's refusal has its own path in
                // the sync loop. Any other failure clears the mark.
                live_refused.store(refused, Ordering::SeqCst);
                if refused {
                    let state = match &error {
                        chatsvc::Error::Session(inner) => session_error_state(inner, &renewal),
                        _ => ConnectionState::LoginRequired,
                    };
                    let asks = matches!(state, ConnectionState::LoginRequired);
                    let _ = events.send(BackendEvent::Connection(state));
                    if asks && renewal.waited_out() {
                        send_teams_to_sign_in(events.log(), &session, &mut last_forget).await;
                    }
                }
                if session::is_consumer_token_refused(&error.to_string()) {
                    let _ = events.send(BackendEvent::Connection(
                        ConnectionState::UnsupportedAccount,
                    ));
                    // The work path cannot recover while this account stays signed in.
                    refuse_consumer_token(&refusal, &events).await;
                }
                let _ = events.send(BackendEvent::Live(LiveState::Failed));
                let _ = link.send(LinkSignal::Disconnected);
            }
        }
        let wait = crate::live_backoff::jittered(realtime_retry(failed_starts));
        let skip_wake = live_refused.load(Ordering::SeqCst) || last_awaited_sign_in;
        match wait_for_realtime_retry(
            events.log(),
            wait,
            skip_wake,
            &live_retry,
            &network_back,
            &mut wake_rx,
        )
        .await
        {
            RetryOutcome::Elapsed => {}
            RetryOutcome::Signaled => failed_starts = 0,
            RetryOutcome::Woke => {
                failed_starts = 0;
                if first_read_started.load(Ordering::SeqCst) {
                    let _ = nudge.send(Resync::Full);
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetryOutcome {
    Elapsed,
    Signaled,
    Woke,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WakeAction {
    resend_activity: bool,
    refresh_presence: bool,
    resync: bool,
}

/// Follow-up work after probing a connected work chat socket on wake.
/// `Reconnected` skips refresh/resync because `StatusKind::Connected && !was_live` handles both.
fn connected_wake_action(outcome: &Confirmed) -> WakeAction {
    match outcome {
        // The native probe already sent `user.activity` to confirm the socket.
        Confirmed::Alive => WakeAction {
            resend_activity: false,
            refresh_presence: true,
            resync: true,
        },
        // `runner.rs` calls `confirmAlive()` on `retry`, which already sends `user.activity`.
        Confirmed::Unsupported => WakeAction {
            resend_activity: false,
            refresh_presence: true,
            resync: true,
        },
        Confirmed::Reconnected => WakeAction {
            resend_activity: false,
            refresh_presence: false,
            resync: false,
        },
        Confirmed::Unconfirmed => WakeAction {
            resend_activity: false,
            refresh_presence: false,
            resync: true,
        },
    }
}

/// Waits between realtime connection attempts.
/// While `skip_wake` is true (awaiting sign-in / refused session), wake signals do not end the
/// wait early so the app never spins against a dead login.
async fn wait_for_realtime_retry(
    log: &SessionDiagnostics,
    wait: Duration,
    skip_wake: bool,
    live_retry: &Notify,
    network_back: &Notify,
    wake_rx: &mut tokio::sync::broadcast::Receiver<crate::wake::WakeEvent>,
) -> RetryOutcome {
    let sleep = async {
        if skip_wake {
            tokio::time::sleep(wait).await;
            false
        } else {
            crate::live_backoff::sleep_noticing_resume(wait).await
        }
    };
    tokio::pin!(sleep);
    let mut wake_open = true;
    loop {
        tokio::select! {
            resumed = &mut sleep => {
                return if resumed { RetryOutcome::Woke } else { RetryOutcome::Elapsed };
            }
            _ = live_retry.notified() => return RetryOutcome::Signaled,
            _ = network_back.notified() => return RetryOutcome::Signaled,
            wake = crate::wake::next(wake_rx), if wake_open => {
                let Some(event) = wake else {
                    wake_open = false;
                    continue;
                };
                if skip_wake {
                    log.record(format!(
                        "wake: work chat retry skipped (awaiting sign-in, source={})",
                        event.source
                    ));
                    continue;
                }
                log.record(format!(
                    "wake: work chat retry triggered (source={})",
                    event.source
                ));
                return RetryOutcome::Woke;
            }
        }
    }
}

/// Whether live updates count as working after this status. A message loss keeps the socket up
/// and is followed by no new connect, so it keeps the state; its full resync is queued apart.
fn live_after(kind: StatusKind, live: bool) -> bool {
    match kind {
        StatusKind::Connected => true,
        // An error can mean pushes stopped while the socket stays up (a failed registration), so
        // fall back to the 120 s cadence until the next connect.
        StatusKind::Disconnected | StatusKind::Error => false,
        StatusKind::MessageLoss => live,
    }
}

/// No push for this long can be a sleep of the computer.
const PUSH_PAUSE: chrono::TimeDelta = chrono::TimeDelta::minutes(1);
/// How long after a sleep the wake or the dead connection can still go unnoticed.
const SLEEP_NOTICED: chrono::TimeDelta = chrono::TimeDelta::minutes(5);

/// Tracks whether pushes may have been missed since live updates last worked.
#[derive(Debug, Default)]
struct LiveGap {
    open: bool,
    /// A push closed the gap, but the connect after it can still come.
    connect_expected: bool,
    connected: bool,
    /// When the last push arrived, or the connect if none did yet. A drop is noticed only later, after a sleep hours later.
    last_push: Option<DateTime<Utc>>,
    /// The longest recent time without a push: the last push before it and the first one after.
    pause: Option<(DateTime<Utc>, DateTime<Utc>)>,
    /// When the last push before the gap arrived.
    since: Option<DateTime<Utc>>,
    /// Counts the times pushes may have been missed, for the reads that run meanwhile.
    count: Arc<AtomicU64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Missed {
    since: DateTime<Utc>,
    /// No loss is known, or the agents heard of it already.
    quiet: bool,
    /// The chat list was read for it once, but not which channels have new posts.
    second_look: bool,
}

/// The live updates that were missed and that no read of the chat list covers yet. The live loop
/// notes them before it asks for the read, and the sync loop takes them when a read begins.
#[derive(Debug, Default)]
struct MissedUpdates(std::sync::Mutex<Option<Missed>>);

impl MissedUpdates {
    fn noted(&self) -> std::sync::MutexGuard<'_, Option<Missed>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn note(&self, since: DateTime<Utc>, quiet: bool) {
        self.add(Missed {
            since,
            quiet,
            second_look: false,
        });
    }

    fn add(&self, missed: Missed) {
        let mut noted = self.noted();
        *noted = Some(noted.map_or(missed, |known| Missed {
            since: known.since.min(missed.since),
            quiet: known.quiet && missed.quiet,
            second_look: known.second_look && missed.second_look,
        }));
    }

    fn take(&self) -> Option<Missed> {
        self.noted().take()
    }

    /// Whether more was missed since the last `take`. What that one took is then added to it.
    fn noted_again(&self, taken: Missed) -> bool {
        let again = self.noted().is_some();
        if again {
            self.add(taken);
        }
        again
    }
}

impl LiveGap {
    fn new(count: Arc<AtomicU64>) -> Self {
        Self {
            count,
            ..Self::default()
        }
    }

    fn pushed(&mut self, at: DateTime<Utc>) {
        let Some(before) = self.last_push.replace(at) else {
            return;
        };
        let known = self.recent_pause(at).map(|(from, until)| until - from);
        if at - before > known.unwrap_or(PUSH_PAUSE) {
            self.pause = Some((before, at));
        }
    }

    fn recent_pause(&self, now: DateTime<Utc>) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        self.pause.filter(|(_, until)| now - *until < SLEEP_NOTICED)
    }

    /// The last push before a sleep that just ended, else the last one. The first pushes after a
    /// sleep can be handled before the wake or the dead connection is noticed.
    fn before_sleep(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        let before = self.recent_pause(now).map(|(before, _)| before);
        before.or(self.last_push).unwrap_or(now)
    }

    /// Since when pushes were missed, for the read that a connect or a message loss asks for.
    fn take_since(&mut self) -> DateTime<Utc> {
        let since = self.since.take();
        since.unwrap_or_else(|| self.before_sleep(Utc::now()))
    }

    /// Whether this push shows that a gap is over. It can also be one from before the connect, so
    /// the connect asks for a read again.
    fn closed_by_push(&mut self) -> bool {
        let closed = std::mem::take(&mut self.open);
        self.connect_expected |= closed;
        closed
    }

    fn lost(&mut self, now: DateTime<Utc>) {
        self.open = true;
        let since = self.before_sleep(now);
        self.since.get_or_insert(since);
        self.missed();
    }

    /// Pushes may have been missed although the connection did not end.
    fn missed(&self) {
        self.count.fetch_add(1, Ordering::SeqCst);
    }

    /// The resync this status asks for: a full one after a connect that follows a loss, or a
    /// message loss. The first connect reads the chat list again when the first read started
    /// before it: that read may have taken its snapshot before the socket subscribed.
    fn resync_after(&mut self, kind: StatusKind, read_started: bool) -> Option<Resync> {
        match kind {
            StatusKind::Connected => {
                let first = !std::mem::replace(&mut self.connected, true);
                let expected = std::mem::take(&mut self.connect_expected);
                if std::mem::take(&mut self.open) || expected {
                    Some(Resync::Full)
                } else if first && read_started {
                    Some(Resync::Chats)
                } else {
                    None
                }
            }
            StatusKind::MessageLoss => {
                self.missed();
                Some(Resync::Full)
            }
            StatusKind::Disconnected | StatusKind::Error => {
                self.lost(Utc::now());
                None
            }
        }
    }
}

/// A start counts as working once it stayed up this long, or once something arrived on it.
const REALTIME_PROVEN_AFTER: Duration = Duration::from_secs(60);

/// Anything but a status that is not Connected shows the connection carries pushes.
fn proves_live(event: &RealtimeEvent) -> bool {
    match event {
        RealtimeEvent::Status(status) => status.kind == StatusKind::Connected,
        _ => true,
    }
}

fn start_worked(proven: bool, up_for: Duration) -> bool {
    proven || up_for >= REALTIME_PROVEN_AFTER
}

/// The session was refused, or its tab shows the sign-in page after that.
fn awaits_sign_in(error: &chatsvc::Error) -> bool {
    live_start_refused(error)
        || live_session_expired(error)
        || matches!(
            error,
            chatsvc::Error::Session(session::Error::LoginRequired(_))
        )
}

/// Nothing signals a finished sign-in here on Windows, so a start that awaits one keeps the base
/// wait and live updates come back soon after it.
fn failures_after_error(failed_starts: u32, awaits_sign_in: bool) -> u32 {
    if awaits_sign_in {
        1
    } else {
        failed_starts.saturating_add(1)
    }
}

/// The wait before the next start; after a start that worked and then ended, the base wait.
fn realtime_retry(failed_starts: u32) -> Duration {
    crate::live_backoff::doubling(REALTIME_RETRY, REALTIME_RETRY_MAX, failed_starts)
}

/// The realtime loop is gone: no pass starts any more.
const PRESENCE_PASSES_ENDED: u64 = u64::MAX;

/// The number of a new presence refresh pass, taken when it is spawned: a loop that ends before
/// the task first runs still ends it. A probe can still ask after the loop ended; its number is
/// never the current one.
fn next_presence_pass(pass: &AtomicU64) -> u64 {
    let next = |current: u64| (current != PRESENCE_PASSES_ENDED).then(|| current + 1);
    pass.try_update(Ordering::SeqCst, Ordering::SeqCst, next)
        .map_or(0, |previous| previous + 1)
}

/// Ends every presence refresh retry of a realtime loop once that loop is gone.
struct EndPresenceRetries(Arc<AtomicU64>);

impl Drop for EndPresenceRetries {
    fn drop(&mut self) {
        self.0.store(PRESENCE_PASSES_ENDED, Ordering::SeqCst);
    }
}

/// Subscribes to presence again and reads every watched person once, after the live link or the
/// computer came back. A failed pass would leave everyone as they were before the gap, a call
/// that ended still red, until each person changes again: so it runs again, with a growing wait,
/// until it works, a newer pass or the end of the realtime loop takes over, or the attempts run out.
async fn refresh_presence_until_done<F, Fut>(
    log: SessionDiagnostics,
    mine: u64,
    pass: Arc<AtomicU64>,
    after: &'static str,
    mut refresh: F,
) where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = teams_core::Result<()>>,
{
    let mut failures = 0u32;
    while pass.load(Ordering::SeqCst) == mine {
        let Err(error) = refresh().await else {
            if failures > 0 {
                log.record(format!(
                    "presence: refresh after {after} worked after {failures} retries"
                ));
            }
            return;
        };
        failures += 1;
        if failures == 1 {
            log.record(format!("presence: refresh after {after} failed: {error}"));
        }
        if failures >= PRESENCE_REFRESH_ATTEMPTS {
            log.record(format!(
                "presence: refresh after {after} gave up after {failures} attempts: {error}"
            ));
            return;
        }
        let wait = crate::live_backoff::doubling(
            PRESENCE_REFRESH_RETRY,
            PRESENCE_REFRESH_RETRY_MAX,
            failures,
        );
        tokio::time::sleep(wait).await;
    }
}

async fn presence_resubscribe_loop(engine: Arc<Engine>) {
    let mut interval = tokio::time::interval(PRESENCE_RESUBSCRIBE);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval.tick().await;
    loop {
        interval.tick().await;
        let _ = engine.resubscribe_presence().await;
    }
}

/// A thread update or a new message in a chat can start or end a meeting (the call bubble is a message).
pub fn thread_signal(event: &MessageEvent) -> Option<String> {
    match event.kind {
        EventKind::ThreadUpdate | EventKind::NewMessage => event.conversation_id.clone(),
        _ => None,
    }
}

pub fn refresh_plan(event: &MessageEvent) -> Option<RefreshPlan> {
    let conversation_id = event.conversation_id.clone()?;
    match event.kind {
        EventKind::MessageUpdate => Some(match event.message_id.clone() {
            Some(message_id) => RefreshPlan::Message {
                conversation_id,
                message_id,
            },
            None => RefreshPlan::Newer { conversation_id },
        }),
        EventKind::NewMessage => Some(match event.message_id.clone() {
            Some(message_id) => RefreshPlan::Arrival {
                conversation_id,
                message_id,
            },
            None => RefreshPlan::Newer { conversation_id },
        }),
        EventKind::ThreadActivity => Some(RefreshPlan::Activity { conversation_id }),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshPlan {
    Newer {
        conversation_id: String,
    },
    /// Someone was added, removed or left, or the chat has a new name: the line about it is among
    /// the messages, but no message event announces it.
    Activity {
        conversation_id: String,
    },
    Arrival {
        conversation_id: String,
        message_id: String,
    },
    Message {
        conversation_id: String,
        message_id: String,
    },
}

/// The chat list read a live event asks for. A new message or a thread change can mark a chat
/// unread, rename it or add it; the folders only change on the interval or after a reconnect.
fn event_resync(kind: &EventKind, unknown: bool) -> Option<Resync> {
    let changes_list = matches!(
        kind,
        EventKind::NewMessage | EventKind::ThreadUpdate | EventKind::ThreadActivity
    );
    (unknown || changes_list).then_some(Resync::Chats)
}

/// Joining a large meeting sends one activity per person. They share one read.
const ACTIVITY_WAIT: Duration = Duration::from_millis(500);

/// True for the first activity of a chat until [`ACTIVITY_WAIT`] is over. Two loaded accounts or
/// orgs can be in the same chat, and each reads it for itself.
async fn waits_for_more_activity(store: &Arc<Store>, conversation_id: &str) -> bool {
    static WAITING: Mutex<BTreeSet<(usize, String)>> = Mutex::new(BTreeSet::new());
    let chat = (Arc::as_ptr(store) as usize, conversation_id.to_owned());
    if !WAITING.lock().unwrap().insert(chat.clone()) {
        return false;
    }
    tokio::time::sleep(ACTIVITY_WAIT).await;
    WAITING.lock().unwrap().remove(&chat);
    true
}

async fn handle_message_event(
    engine: Arc<Engine>,
    nudge: mpsc::UnboundedSender<Resync>,
    events: EventSender,
    event: MessageEvent,
) {
    let Some(plan) = refresh_plan(&event) else {
        if let Some(resync) = event_resync(&event.kind, false) {
            let _ = nudge.send(resync);
        }
        return;
    };
    if let RefreshPlan::Activity { conversation_id } = &plan
        && !waits_for_more_activity(engine.store(), conversation_id).await
    {
        return;
    }
    let outcome = match &plan {
        RefreshPlan::Newer { conversation_id }
        | RefreshPlan::Activity { conversation_id }
        | RefreshPlan::Arrival {
            conversation_id, ..
        } => engine.fetch_newer(conversation_id).await.map(|_| ()),
        RefreshPlan::Message {
            conversation_id,
            message_id,
        } => engine
            .refresh_message(conversation_id, message_id)
            .await
            .map(|_| ()),
    };
    let unknown = matches!(outcome, Err(teams_core::Error::UnknownConversation(_)));
    if let Some(resync) = event_resync(&event.kind, unknown) {
        let _ = nudge.send(resync);
    }
    if let (
        Ok(()),
        RefreshPlan::Arrival {
            conversation_id,
            message_id,
        },
    ) = (outcome, &plan)
    {
        let _ = engine
            .fetch_until_cached(conversation_id, message_id, &ARRIVAL_RETRY_DELAYS)
            .await;
        if let Ok(records) = engine
            .store()
            .messages_by_id(conversation_id, std::slice::from_ref(message_id))
            && let Some(record) = records.get(message_id)
        {
            let previews = arrival_previews(record);
            if !previews.is_empty() {
                let ready_at = Utc::now();
                if (ready_at - record.created_at).num_seconds() >= 5 {
                    events.record(format!(
                        "images: slow arrival, sent to notification {} ms, notification to preview request {} ms",
                        (event.received_at - record.created_at).num_milliseconds(),
                        (ready_at - event.received_at).num_milliseconds(),
                    ));
                }
                let _ = events.send(BackendEvent::IncomingImages(previews));
            }
        }
    }
}

fn arrival_previews(record: &store::MessageRecord) -> Vec<teams_core::ImageRef> {
    teams_core::images(record)
        .into_iter()
        .filter(|image| chatsvc::is_inline_image_preview(&image.url))
        .take(MAX_ARRIVAL_PREVIEWS)
        .collect()
}

async fn calendar_loop(account: Account, session: Session, store: Arc<Store>, events: EventSender) {
    let calendar = Calendar::new(&session);
    let (nudge, mut nudges) = mpsc::unbounded_channel();
    let _ = events.send(BackendEvent::CalendarNudge(nudge));
    let mut interval = tokio::time::interval(CALENDAR_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_fetch: Option<tokio::time::Instant> = None;
    let mut deferred_fetch: Option<tokio::time::Instant> = None;
    loop {
        tokio::select! {
            _ = interval.tick() => {}
            _ = tokio::time::sleep_until(deferred_fetch.unwrap_or_else(tokio::time::Instant::now)), if deferred_fetch.is_some() => {}
            nudge = nudges.recv() => {
                if nudge.is_none() {
                    return;
                }
                while nudges.try_recv().is_ok() {}
                if let Some(fetched) = last_fetch.filter(|fetched| fetched.elapsed() < CALENDAR_MIN_GAP) {
                    deferred_fetch = Some(fetched + CALENDAR_MIN_GAP);
                    continue;
                }
            }
        }
        deferred_fetch = None;
        last_fetch = Some(tokio::time::Instant::now());
        let (start, end) = fetch_window(Utc::now(), Local::now().offset().fix());
        let calendar_store = store.clone();
        let log = events.log().clone();
        let accounts = match tokio::task::spawn_blocking(move || {
            let accounts = store::load_calendar_accounts(&calendar_store);
            if let Err(error) = store::finish_google_token_cleanup(&calendar_store) {
                log.record(format!(
                    "calls: Google credential cleanup deferred: {error}"
                ));
            }
            accounts
        })
        .await
        {
            Ok(accounts) => accounts,
            Err(error) => {
                events.record(format!("calls: calendar accounts not loaded: {error}"));
                continue;
            }
        };
        let mut fetched_accounts = accounts.clone();
        let mut combined = Vec::new();
        let mut failed_sources = Vec::new();
        if accounts.outlook_selected {
            match calendar.calendar_view(start, end).await {
                Ok(fetched) => combined.extend(fetched),
                Err(error) => {
                    failed_sources.push(CalendarSource::Outlook);
                    events.record(format!(
                        "calls: outlook calendar not loaded: {}",
                        shorten(&error.to_string())
                    ));
                }
            }
        }
        match crate::google_calendar_sync::fetch_google_events(
            &account,
            &store,
            &mut fetched_accounts,
            start,
            end,
            &mut Vec::new(),
            events.log(),
        )
        .await
        {
            Ok((google_events, account_errors)) => {
                // Only refreshed tokens: a calendar toggle made during the fetch stays.
                let _ = store::merge_google_tokens(&store, &fetched_accounts);
                combined.extend(google_events);
                if !account_errors.is_empty() {
                    failed_sources.push(CalendarSource::Google);
                }
                for message in account_errors {
                    events.record(format!(
                        "calls: google account not loaded: {}",
                        shorten(&message)
                    ));
                }
            }
            Err(error) => {
                failed_sources.push(CalendarSource::Google);
                events.record(format!(
                    "calls: google calendar not loaded: {}",
                    shorten(&error)
                ));
            }
        }
        let outlook_failed = failed_sources.contains(&CalendarSource::Outlook);
        if combined.is_empty() && outlook_failed && !accounts.has_google() {
            continue;
        }
        let home = {
            use store::CalendarProvider;
            let source = match accounts.home.provider {
                CalendarProvider::Outlook => chatsvc::CalendarSource::Outlook,
                CalendarProvider::Google => chatsvc::CalendarSource::Google,
                CalendarProvider::CalDav => chatsvc::CalendarSource::CalDav,
            };
            Some(chatsvc::HomeCalendar {
                source,
                account_id: accounts.home.account_id.as_str(),
                calendar_id: accounts.home.calendar_id.as_str(),
            })
        };
        let load = AgendaLoad {
            events: chatsvc::merge_calendar_events(combined, home),
            window: start..end,
            failed_sources,
        };
        if events.send(BackendEvent::Calendar(load)).is_err() {
            return;
        }
    }
}

/// Requests per minute by endpoint family, every ten minutes, so a change in sync traffic shows.
async fn request_count_loop() {
    let mut since = tokio::time::Instant::now();
    loop {
        tokio::time::sleep(REQUEST_COUNT_INTERVAL).await;
        let counts = session::take_request_counts();
        let minutes = since.elapsed().as_secs_f64() / 60.0;
        since = tokio::time::Instant::now();
        // Quiet once nothing is sent any more, e.g. after sign-out.
        if !counts.is_empty() {
            crate::diagnostics::record(request_count_line(&counts, minutes));
        }
    }
}

fn request_count_line(counts: &[(&str, u64)], minutes: f64) -> String {
    let total: u64 = counts.iter().map(|(_, count)| count).sum();
    let per_minute = |count: u64| count as f64 / minutes.max(1.0 / 60.0);
    let families: Vec<String> = counts
        .iter()
        .map(|(family, count)| format!("{family} {:.1}", per_minute(*count)))
        .collect();
    format!(
        "requests: {total} in the last {minutes:.0} min, per min {:.1}: {}",
        per_minute(total),
        if families.is_empty() {
            "none".to_owned()
        } else {
            families.join(", ")
        }
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_start_that_drops_at_once_still_backs_off() {
        assert!(!start_worked(false, Duration::from_secs(5)));
        assert!(start_worked(false, REALTIME_PROVEN_AFTER));
        assert!(start_worked(true, Duration::ZERO));
        let mut failed_starts = 0;
        for _ in 0..3 {
            if !start_worked(false, Duration::from_secs(1)) {
                failed_starts += 1;
            }
        }
        assert_eq!(realtime_retry(failed_starts), REALTIME_RETRY * 4);
    }

    #[test]
    fn a_start_that_awaits_a_sign_in_keeps_the_base_wait() {
        let failed = |error| awaits_sign_in(&chatsvc::Error::Session(error));
        assert!(failed(session::Error::LoginRequired("x".into())));
        assert!(failed(session::Error::NoFreshToken {
            scope: "s".into(),
            detail: "invalid_grant".into(),
        }));
        assert!(!failed(session::Error::NoAppTab));
        let mut failed_starts = 0;
        for _ in 0..4 {
            failed_starts = failures_after_error(failed_starts, true);
        }
        assert_eq!(realtime_retry(failed_starts), REALTIME_RETRY);
        failed_starts = failures_after_error(failed_starts, false);
        assert_eq!(realtime_retry(failed_starts), REALTIME_RETRY * 2);
    }

    #[test]
    fn only_a_connected_status_or_a_push_proves_the_connection() {
        let status = |kind| {
            RealtimeEvent::Status(chatsvc::StatusEvent {
                kind,
                detail: String::new(),
            })
        };
        assert!(proves_live(&status(StatusKind::Connected)));
        assert!(!proves_live(&status(StatusKind::Disconnected)));
        assert!(proves_live(&RealtimeEvent::Presence(Vec::new())));
    }

    use std::time::Duration;

    use super::*;

    fn after(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    #[test]
    fn sync_clock_reads_fully_every_two_minutes_until_live() {
        let start = Instant::now();
        let mut clock = SyncClock::default();
        assert_eq!(clock.due(false, start), Some(Resync::Full));
        clock.record(Resync::Full, start, true, true);
        assert_eq!(clock.due(false, after(start, 60)), None);
        assert_eq!(clock.due(false, after(start, 119)), Some(Resync::Full));
    }

    #[test]
    fn sync_clock_reads_the_chat_list_every_three_minutes_and_all_every_ten_while_live() {
        let start = Instant::now();
        let mut clock = SyncClock::default();
        assert_eq!(clock.due(true, start), Some(Resync::Full));
        clock.record(Resync::Full, start, true, true);
        assert_eq!(clock.due(true, after(start, 120)), None);
        assert_eq!(clock.due(true, after(start, 180)), Some(Resync::Chats));
        clock.record(Resync::Chats, after(start, 180), true, false);
        assert_eq!(clock.due(true, after(start, 300)), None);
        assert_eq!(clock.due(true, after(start, 360)), Some(Resync::Chats));
        // A chat list read for a new message counts too.
        clock.record(Resync::Chats, after(start, 340), true, false);
        assert_eq!(clock.due(true, after(start, 360)), None);
        assert_eq!(clock.due(true, after(start, 599)), Some(Resync::Full));
    }

    #[test]
    fn a_failed_chat_list_read_is_tried_again_after_two_minutes_while_live() {
        let start = Instant::now();
        let mut clock = SyncClock::default();
        clock.record(Resync::Full, start, true, true);
        clock.record(Resync::Chats, after(start, 180), false, false);
        assert_eq!(clock.due(true, after(start, 240)), None);
        assert_eq!(clock.due(true, after(start, 299)), Some(Resync::Chats));
    }

    #[test]
    fn a_failed_folder_chat_fill_retries_the_full_read_after_two_minutes_while_live() {
        let start = Instant::now();
        let mut clock = SyncClock::default();
        clock.record(Resync::Full, start, true, true);
        // The chat list and folders succeeded; filling a folder chat did not.
        clock.record(Resync::Full, after(start, 600), true, false);
        assert_eq!(clock.due(true, after(start, 660)), None);
        assert_eq!(
            clock.due(true, after(start, 719)),
            Some(Resync::Full),
            "ten minutes would leave the missing chat out until the live interval"
        );
    }

    #[test]
    fn a_failed_full_read_is_tried_again_on_the_two_minute_cadence_while_live() {
        let start = Instant::now();
        let mut clock = SyncClock::default();
        clock.record(Resync::Full, start, true, true);
        // A reconnect asks for a full read 2 minutes in, and its folder read fails.
        clock.record(Resync::Full, after(start, 120), true, false);
        assert_eq!(clock.due(true, after(start, 180)), None);
        assert_eq!(clock.due(true, after(start, 240)), Some(Resync::Full));
        // The chat list failing fails the full read too.
        clock.record(Resync::Full, after(start, 240), false, false);
        assert_eq!(clock.due(true, after(start, 360)), Some(Resync::Full));
        clock.record(Resync::Full, after(start, 360), true, true);
        assert_eq!(clock.due(true, after(start, 480)), None);
    }

    #[test]
    fn a_push_handled_before_the_wake_does_not_hide_the_sleep() {
        let at = |second| DateTime::from_timestamp(second, 0).unwrap();
        let mut gap = LiveGap::default();
        assert_eq!(gap.before_sleep(at(5)), at(5));
        gap.pushed(at(10));
        assert_eq!(gap.before_sleep(at(7200)), at(10));
        gap.pushed(at(7200));
        gap.pushed(at(7201));
        assert_eq!(gap.before_sleep(at(7202)), at(10));
        gap.pushed(at(7280));
        assert_eq!(gap.before_sleep(at(7290)), at(10), "a short pause after it");
        gap.lost(at(7290));
        assert_eq!(gap.take_since(), at(10));
        assert_eq!(gap.before_sleep(at(9000)), at(7280), "a later sleep");
    }

    #[test]
    fn missed_updates_keep_their_first_time_until_a_read_takes_them() {
        let missed = MissedUpdates::default();
        let at = |second| DateTime::from_timestamp(second, 0).unwrap();
        let one = |since, quiet| Missed {
            since,
            quiet,
            second_look: false,
        };
        let taken = |since, quiet| Some(one(since, quiet));
        assert_eq!(missed.take(), None);
        missed.note(at(20), true);
        missed.note(at(10), true);
        missed.note(at(30), true);
        assert_eq!(missed.take(), taken(at(10), true));
        assert_eq!(missed.take(), None);
        assert!(!missed.noted_again(one(at(10), false)));
        assert_eq!(missed.take(), None);
        // A second drop while the read for the first one runs.
        missed.note(at(20), true);
        assert!(missed.noted_again(one(at(10), false)));
        assert_eq!(missed.take(), taken(at(10), false));
        // A sleep after a second look was noted gets a second look of its own.
        let second_look = Missed {
            second_look: true,
            ..one(at(10), true)
        };
        missed.add(second_look);
        assert_eq!(missed.take(), Some(second_look));
        missed.add(second_look);
        missed.note(at(20), true);
        assert_eq!(missed.take(), taken(at(10), true));

        // The drop is noticed long after the last push, and again while it lasts.
        let mut gap = LiveGap::default();
        gap.pushed(at(40));
        gap.lost(Utc::now());
        gap.lost(Utc::now());
        assert_eq!(gap.take_since(), at(40));
        // A push from before the connect does not replace it.
        gap.lost(Utc::now());
        assert!(gap.closed_by_push());
        assert!(!gap.closed_by_push());
        let connected = |gap: &mut LiveGap| gap.resync_after(StatusKind::Connected, true);
        assert_eq!(connected(&mut gap), Some(Resync::Full));
        assert_eq!(connected(&mut gap), None);
        gap = LiveGap::default();
        // A message loss comes without a drop.
        gap.pushed(at(50));
        assert_eq!(gap.take_since(), at(50));
    }

    #[test]
    fn a_reconnect_or_message_loss_resyncs_and_a_first_connect_after_the_first_read_reads_again() {
        let mut gap = LiveGap::default();
        // A connect during the first read or after it: the snapshot may predate the subscription.
        assert_eq!(
            gap.resync_after(StatusKind::Connected, true),
            Some(Resync::Chats)
        );
        assert_eq!(
            gap.resync_after(StatusKind::Connected, true),
            None,
            "only the first connect"
        );
        assert_eq!(gap.resync_after(StatusKind::Disconnected, true), None);
        assert_eq!(
            gap.resync_after(StatusKind::Connected, true),
            Some(Resync::Full)
        );
        assert_eq!(gap.resync_after(StatusKind::Connected, true), None);
        assert_eq!(
            gap.resync_after(StatusKind::MessageLoss, true),
            Some(Resync::Full)
        );
        assert_eq!(gap.resync_after(StatusKind::Error, true), None);
        assert_eq!(
            gap.resync_after(StatusKind::Connected, true),
            Some(Resync::Full)
        );
        gap.lost(Utc::now());
        assert_eq!(
            gap.resync_after(StatusKind::Connected, true),
            Some(Resync::Full)
        );
        // Every loss counts, a connect does not: a read that saw the count change is not enough.
        assert_eq!(gap.count.load(Ordering::SeqCst), 4);
        // A first connect before the first read started needs none: that read follows it.
        let mut early_start = LiveGap::default();
        assert_eq!(early_start.resync_after(StatusKind::Connected, false), None);
        assert_eq!(early_start.resync_after(StatusKind::Connected, true), None);
        // A message loss on a connected socket resyncs once and stays on the live cadence.
        assert!(live_after(StatusKind::MessageLoss, true));
        assert!(!live_after(StatusKind::Error, true));
        assert!(!live_after(StatusKind::MessageLoss, false));
        assert!(live_after(StatusKind::Connected, false));
        assert!(!live_after(StatusKind::Disconnected, true));
    }

    #[test]
    fn live_events_read_only_the_chat_list_and_merge_into_a_full_resync() {
        assert_eq!(
            event_resync(&EventKind::NewMessage, false),
            Some(Resync::Chats)
        );
        assert_eq!(
            event_resync(&EventKind::ThreadUpdate, false),
            Some(Resync::Chats)
        );
        assert_eq!(
            event_resync(&EventKind::MessageUpdate, true),
            Some(Resync::Chats)
        );
        assert_eq!(event_resync(&EventKind::MessageUpdate, false), None);
        assert_eq!(event_resync(&EventKind::ReadReceipt, false), None);
        assert_eq!(Resync::Chats.max(Resync::Full), Resync::Full);
    }

    #[test]
    fn request_count_line_gives_rates_per_family() {
        assert_eq!(
            request_count_line(&[("csa folders", 30), ("chatsvc chat list", 5)], 10.0),
            "requests: 35 in the last 10 min, per min 3.5: csa folders 3.0, chatsvc chat list 0.5"
        );
        assert_eq!(
            request_count_line(&[], 10.0),
            "requests: 0 in the last 10 min, per min 0.0: none"
        );
    }

    #[test]
    fn an_opened_org_stops_its_watch_and_gets_no_new_one() {
        let _runtime = crate::runtime::handle().enter();
        let watches = OrgWatches::default();
        let running = |watches: &OrgWatches| watches.0.lock().unwrap().running.contains_key("a");
        watches.start("a", std::future::pending());
        assert!(running(&watches));
        watches.opened("a");
        assert!(!running(&watches));
        watches.start("a", std::future::pending());
        assert!(!running(&watches));
    }

    #[test]
    fn a_dead_login_is_not_removed_again_right_after() {
        let now = Instant::now();
        assert!(may_forget_sign_in(None, now));
        assert!(!may_forget_sign_in(
            Some(now),
            now + Duration::from_secs(15)
        ));
        assert!(may_forget_sign_in(Some(now), now + FORGET_SIGN_IN_GAP));
    }

    #[test]
    fn only_the_open_sign_in_page_counts_as_waiting() {
        let login = |detail: &str| {
            chatsvc::Error::Session(session::Error::LoginRequired(detail.to_owned()))
        };
        assert!(live_start_waits_for_sign_in(&login(
            "sign in in the browser window"
        )));
        assert!(!live_start_waits_for_sign_in(&login(
            "the Teams web app is not granted x"
        )));
    }

    #[test]
    fn a_refused_live_start_asks_for_sign_in_until_live_works_again() {
        let refused = chatsvc::Error::Session(session::Error::NoFreshToken {
            scope: "s".into(),
            detail:
                " (token refresh failed in teams: interaction_required: the refresh token expired)"
                    .into(),
        });
        assert!(live_start_refused(&refused));
        let waiting = chatsvc::Error::Session(session::Error::NoFreshToken {
            scope: "s".into(),
            detail: " [teams: https://teams.cloud.microsoft/]".into(),
        });
        assert!(!live_start_refused(&waiting));
        assert!(!live_start_refused(&chatsvc::Error::UnexpectedAnswer(
            "x".into()
        )));
        let renewing = chatsvc::Error::Session(session::Error::NoFreshToken {
            scope: "s".into(),
            detail: " (token refresh failed in teams: Teams web renews its tokens itself)".into(),
        });
        assert!(live_session_expired(&renewing));
        assert!(awaits_sign_in(&renewing));
        assert!(!live_session_expired(&waiting));
        let renewal = RenewalWait::default();
        assert_eq!(
            connection_after_sync(true, &renewal),
            ConnectionState::LoginRequired
        );
        assert_eq!(
            connection_after_sync(false, &renewal),
            ConnectionState::Online
        );
    }

    #[test]
    fn an_expired_teams_session_waits_but_a_refusal_asks_to_sign_in() {
        let renewal = RenewalWait::default();
        let error = |detail: &str| session::Error::NoFreshToken {
            scope: "s".into(),
            detail: detail.into(),
        };
        let mfa = error(" (token refresh failed in teams: invalid_grant: AADSTS50076: MFA)");
        assert_eq!(
            session_error_state(&mfa, &renewal),
            ConnectionState::LoginRequired
        );
        let expired = error(
            " (token refresh failed in teams: interaction_required: Teams web asks to sign in again)",
        );
        assert_eq!(
            session_error_state(&expired, &renewal),
            ConnectionState::Connecting
        );
        let core = teams_core::Error::Graph(graph::Error::Session(expired));
        assert_eq!(
            core_error_state(&core, &renewal),
            ConnectionState::Connecting
        );
        // Live updates refused while the session expired: the sync keeps waiting too.
        assert_eq!(
            connection_after_sync(true, &renewal),
            ConnectionState::Connecting
        );
    }

    #[test]
    fn arrival_previews_warm_only_a_bounded_set_of_teams_pictures() {
        let host = "https://eu-api.asm.skype.com/v1/objects";
        let mut html = format!(
            "<img src='https://example.org/tracker'><img src='{host}/1/views/imgpsh_fullsize'>"
        );
        for id in 0..=MAX_ARRIVAL_PREVIEWS {
            html.push_str(&format!("<img src='{host}/{id}/views/imgo'>"));
        }
        let record = store::MessageRecord {
            body_html: html,
            ..Default::default()
        };
        let previews = arrival_previews(&record);
        assert_eq!(previews.len(), MAX_ARRIVAL_PREVIEWS);
        for (id, preview) in previews.iter().enumerate() {
            assert_eq!(preview.url, format!("{host}/{id}/views/imgo"));
        }
    }

    fn event(kind: EventKind, conversation: Option<&str>, message: Option<&str>) -> MessageEvent {
        MessageEvent {
            resource_type: "x".into(),
            kind,
            conversation_id: conversation.map(str::to_owned),
            message_id: message.map(str::to_owned),
            received_at: Utc::now(),
        }
    }

    #[test]
    fn new_message_waits_for_its_arrival() {
        assert_eq!(
            refresh_plan(&event(EventKind::NewMessage, Some("c"), Some("m"))),
            Some(RefreshPlan::Arrival {
                conversation_id: "c".into(),
                message_id: "m".into()
            })
        );
        assert_eq!(
            refresh_plan(&event(EventKind::NewMessage, Some("c"), None)),
            Some(RefreshPlan::Newer {
                conversation_id: "c".into()
            })
        );
    }

    #[test]
    fn a_thread_activity_loads_its_line_and_the_chat_list() {
        assert_eq!(
            refresh_plan(&event(EventKind::ThreadActivity, Some("c"), Some("m"))),
            Some(RefreshPlan::Activity {
                conversation_id: "c".into()
            })
        );
        assert_eq!(
            event_resync(&EventKind::ThreadActivity, false),
            Some(Resync::Chats)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn activities_that_come_together_are_read_once() {
        let [store, other] = [(); 2].map(|()| Arc::new(Store::open_in_memory().unwrap()));
        let (first, second, elsewhere) = tokio::join!(
            waits_for_more_activity(&store, "together"),
            waits_for_more_activity(&store, "together"),
            waits_for_more_activity(&other, "together")
        );
        assert!(first && !second);
        assert!(elsewhere, "another account in the same chat");
        assert!(
            waits_for_more_activity(&store, "together").await,
            "a later one"
        );
    }

    #[test]
    fn update_refreshes_one_message() {
        assert_eq!(
            refresh_plan(&event(EventKind::MessageUpdate, Some("c"), Some("m"))),
            Some(RefreshPlan::Message {
                conversation_id: "c".into(),
                message_id: "m".into()
            })
        );
        assert_eq!(
            refresh_plan(&event(EventKind::MessageUpdate, Some("c"), None)),
            Some(RefreshPlan::Newer {
                conversation_id: "c".into()
            })
        );
    }

    #[test]
    fn thread_updates_and_new_messages_signal_a_possible_meeting_change() {
        assert_eq!(
            thread_signal(&event(EventKind::ThreadUpdate, Some("c"), None)).as_deref(),
            Some("c")
        );
        assert_eq!(
            thread_signal(&event(EventKind::NewMessage, Some("c"), Some("m"))).as_deref(),
            Some("c")
        );
        assert_eq!(
            thread_signal(&event(EventKind::Typing, Some("c"), None)),
            None
        );
        assert_eq!(
            thread_signal(&event(EventKind::ThreadUpdate, None, None)),
            None
        );
    }

    #[test]
    fn typing_and_missing_conversation_are_ignored() {
        assert_eq!(
            refresh_plan(&event(EventKind::Typing, Some("c"), None)),
            None
        );
        assert_eq!(
            refresh_plan(&event(EventKind::NewMessage, None, None)),
            None
        );
    }

    #[test]
    fn session_errors_map_to_states() {
        assert_eq!(
            classify_session_error(&session::Error::NoAppTab),
            ConnectionState::NoAppTab
        );
        assert_eq!(
            classify_session_error(&session::Error::LoginRequired("x".into())),
            ConnectionState::LoginRequired
        );
        assert_eq!(
            classify_session_error(&session::Error::NoFreshToken {
                scope: "https://ic3.teams.office.com/Teams.AccessAsUser.All".into(),
                detail: " (token refresh failed in teams: invalid_request: AADSTS9002332: \
                    Application 'ic3'(IC3 Gateway) is configured for use by Azure Active Directory \
                    users only. Please do not use the /consumers endpoint to serve this request.)"
                    .into(),
            }),
            ConnectionState::UnsupportedAccount
        );
        assert_eq!(
            classify_session_error(&session::Error::LoginRequired(
                "invalid_request: AADSTS9002332: Application 'ic3' is configured for Azure AD users only"
                    .into()
            )),
            ConnectionState::UnsupportedAccount
        );
        assert_eq!(
            classify_session_error(&session::Error::LoginRequired(
                session::OS_SSO_TOOK_PERSONAL_ACCOUNT.into()
            )),
            ConnectionState::UnsupportedAccount
        );
        assert_eq!(live_state_for(StatusKind::Connected), LiveState::Live);
    }

    #[test]
    fn a_personal_account_retries_slowly_and_other_failures_keep_the_short_wait() {
        assert_eq!(
            retry_after(&ConnectionState::UnsupportedAccount),
            Duration::from_secs(60)
        );
        assert_eq!(
            retry_after(&ConnectionState::LoginRequired),
            Duration::from_secs(8)
        );
        assert_eq!(
            retry_after(&ConnectionState::Failed("down".into())),
            Duration::from_secs(8)
        );
    }

    #[test]
    fn a_refused_consumer_token_follows_the_account_once_os_sso_was_retried() {
        assert_eq!(consumer_refusal(true), ConsumerRefusal::FollowPersonal);
        #[cfg(windows)]
        assert_eq!(consumer_refusal(false), ConsumerRefusal::RetryWithoutOsSso);
        #[cfg(not(windows))]
        assert_eq!(consumer_refusal(false), ConsumerRefusal::FollowPersonal);
    }

    #[test]
    fn only_connect_and_disconnect_move_the_link() {
        assert_eq!(
            link_signal_for(StatusKind::Connected),
            Some(LinkSignal::Connected)
        );
        assert_eq!(
            link_signal_for(StatusKind::Disconnected),
            Some(LinkSignal::Disconnected)
        );
        assert_eq!(link_signal_for(StatusKind::MessageLoss), None);
        assert_eq!(link_signal_for(StatusKind::Error), None);
    }

    struct AccountTransport(Option<&'static str>);

    impl Transport for AccountTransport {
        fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn open(
            &self,
            _: session::App,
            _: bool,
        ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
            Box::pin(async { Ok(None) })
        }

        fn wake(&self, _: session::App) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn diagnose(
            &self,
            _: &'static [session::App],
        ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
            Box::pin(async { Ok(session::Diagnosis::default()) })
        }

        fn personal_account(&self) -> session::BoxFuture<'_, Option<String>> {
            Box::pin(async move { self.0.map(str::to_owned) })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_refusal_without_an_account_does_not_start_personal_sync() {
        let (events, mut receiver) = EventSender::test_channel();
        let refusal = RefusalOnce {
            account: Account::default(),
            transport: Arc::new(AccountTransport(None)),
            handled: Arc::default(),
            guest_active: Arc::default(),
        };
        assert!(!follow_personal_account(&refusal, &events).await);
        assert!(receiver.try_recv().is_err());

        let refusal = RefusalOnce {
            account: Account::default(),
            transport: Arc::new(AccountTransport(Some("ada@example.test"))),
            handled: Arc::default(),
            guest_active: Arc::default(),
        };
        assert!(follow_personal_account(&refusal, &events).await);
        match receiver.try_recv() {
            Ok(BackendEvent::SwitchToPersonal { account }) => {
                assert_eq!(account.as_deref(), Some("ada@example.test"));
            }
            _ => panic!("expected a named personal switch"),
        }
    }

    struct LateAccountTransport {
        remaining_empty: std::sync::atomic::AtomicUsize,
    }

    impl Transport for LateAccountTransport {
        fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn open(
            &self,
            _: session::App,
            _: bool,
        ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
            Box::pin(async { Ok(None) })
        }

        fn wake(&self, _: session::App) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn diagnose(
            &self,
            _: &'static [session::App],
        ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
            Box::pin(async { Ok(session::Diagnosis::default()) })
        }

        fn personal_account(&self) -> session::BoxFuture<'_, Option<String>> {
            Box::pin(async move {
                if self
                    .remaining_empty
                    .fetch_sub(1, std::sync::atomic::Ordering::SeqCst)
                    > 0
                {
                    None
                } else {
                    Some("ada@example.test".to_owned())
                }
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_account_name_still_starts_the_personal_handoff() {
        let (events, mut receiver) = EventSender::test_channel();
        let refusal = RefusalOnce {
            account: Account::default(),
            transport: Arc::new(LateAccountTransport {
                remaining_empty: std::sync::atomic::AtomicUsize::new(2),
            }),
            handled: Arc::default(),
            guest_active: Arc::default(),
        };
        assert!(follow_personal_account(&refusal, &events).await);
        match receiver.try_recv() {
            Ok(BackendEvent::SwitchToPersonal { account }) => {
                assert_eq!(account.as_deref(), Some("ada@example.test"));
            }
            _ => panic!("expected a named personal switch"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_account_that_is_ready_after_the_first_look_is_followed_once() {
        let (events, mut receiver) = EventSender::test_channel();
        let refusal = RefusalOnce {
            account: Account::default(),
            transport: Arc::new(LateAccountTransport {
                remaining_empty: std::sync::atomic::AtomicUsize::new(20),
            }),
            handled: Arc::default(),
            guest_active: Arc::default(),
        };
        // Two loops can be refused at the same time.
        tokio::join!(
            follow_late_account(&refusal, &events),
            follow_late_account(&refusal, &events)
        );
        assert!(matches!(
            receiver.try_recv(),
            Ok(BackendEvent::SwitchToPersonal { account: Some(account) }) if account == "ada@example.test"
        ));
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn connected_wake_action_avoids_double_sync_on_reconnect_and_refreshes_on_alive() {
        assert_eq!(
            connected_wake_action(&Confirmed::Alive),
            WakeAction {
                resend_activity: false,
                refresh_presence: true,
                resync: true,
            }
        );
        assert_eq!(
            connected_wake_action(&Confirmed::Unsupported),
            WakeAction {
                resend_activity: false,
                refresh_presence: true,
                resync: true,
            }
        );
        assert_eq!(
            connected_wake_action(&Confirmed::Reconnected),
            WakeAction {
                resend_activity: false,
                refresh_presence: false,
                resync: false,
            }
        );
        assert_eq!(
            connected_wake_action(&Confirmed::Unconfirmed),
            WakeAction {
                resend_activity: false,
                refresh_presence: false,
                resync: true,
            }
        );
    }

    #[tokio::test(start_paused = true)]
    async fn wake_resets_work_chat_backoff_unless_awaiting_sign_in() {
        let live_retry = Notify::new();
        let network_back = Notify::new();
        let (wake_tx, mut wake_rx) = tokio::sync::broadcast::channel(4);

        // Allowed wake ends a long backoff immediately and asks to reset failures.
        let started = Instant::now();
        wake_tx
            .send(crate::wake::WakeEvent {
                source: crate::wake::WakeSource::Clock,
                gap: Some(Duration::from_secs(120)),
            })
            .unwrap();
        assert_eq!(
            wait_for_realtime_retry(
                &Default::default(),
                Duration::from_secs(300),
                false,
                &live_retry,
                &network_back,
                &mut wake_rx,
            )
            .await,
            RetryOutcome::Woke
        );
        assert_eq!(started.elapsed(), Duration::ZERO);

        // Refused / sign-in-required session ignores wake and waits out the full backoff.
        let started = Instant::now();
        wake_tx
            .send(crate::wake::WakeEvent {
                source: crate::wake::WakeSource::Logind,
                gap: None,
            })
            .unwrap();
        assert_eq!(
            wait_for_realtime_retry(
                &Default::default(),
                Duration::from_secs(15),
                true,
                &live_retry,
                &network_back,
                &mut wake_rx,
            )
            .await,
            RetryOutcome::Elapsed
        );
        assert_eq!(started.elapsed(), Duration::from_secs(15));

        // External Retry button / network_back resets backoff without returning Woke.
        live_retry.notify_one();
        assert_eq!(
            wait_for_realtime_retry(
                &Default::default(),
                Duration::from_secs(60),
                true,
                &live_retry,
                &network_back,
                &mut wake_rx,
            )
            .await,
            RetryOutcome::Signaled
        );
        network_back.notify_one();
        assert_eq!(
            wait_for_realtime_retry(
                &Default::default(),
                Duration::from_secs(60),
                true,
                &live_retry,
                &network_back,
                &mut wake_rx,
            )
            .await,
            RetryOutcome::Signaled
        );
        // Dropped wake sender disables the wake arm without spinning.
        drop(wake_tx);
        let (_, mut closed_rx) = tokio::sync::broadcast::channel::<crate::wake::WakeEvent>(1);
        let started = Instant::now();
        assert_eq!(
            wait_for_realtime_retry(
                &Default::default(),
                Duration::from_secs(5),
                false,
                &live_retry,
                &network_back,
                &mut closed_rx,
            )
            .await,
            RetryOutcome::Elapsed
        );
        assert_eq!(started.elapsed(), Duration::from_secs(5));
    }

    fn refused() -> teams_core::Result<()> {
        Err(teams_core::Error::Io(std::io::Error::other(
            "Access is denied for this document",
        )))
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_presence_refresh_runs_again_until_it_works() {
        let calls = Arc::new(AtomicU64::new(0));
        let counted = calls.clone();
        let started = Instant::now();
        refresh_presence_until_done(
            Default::default(),
            1,
            Arc::new(AtomicU64::new(1)),
            "reconnect",
            move || {
                let call = counted.fetch_add(1, Ordering::SeqCst);
                async move { if call < 2 { refused() } else { Ok(()) } }
            },
        )
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(started.elapsed(), PRESENCE_REFRESH_RETRY * 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_newer_presence_refresh_ends_the_older_retry() {
        let pass = Arc::new(AtomicU64::new(0));
        let calls = Arc::new(AtomicU64::new(0));
        let counted = calls.clone();
        let older = tokio::spawn(refresh_presence_until_done(
            Default::default(),
            next_presence_pass(&pass),
            pass.clone(),
            "reconnect",
            move || {
                counted.fetch_add(1, Ordering::SeqCst);
                async { refused() }
            },
        ));
        while calls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(pass.load(Ordering::SeqCst), 1);
        refresh_presence_until_done(
            Default::default(),
            next_presence_pass(&pass),
            pass,
            "wake",
            || async { Ok(()) },
        )
        .await;
        older.await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn the_end_of_the_realtime_loop_ends_its_retries() {
        let pass = Arc::new(AtomicU64::new(0));
        let calls = Arc::new(AtomicU64::new(0));
        let counted = calls.clone();
        let guard = EndPresenceRetries(pass.clone());
        let retry = tokio::spawn(refresh_presence_until_done(
            Default::default(),
            next_presence_pass(&pass),
            pass,
            "reconnect",
            move || {
                counted.fetch_add(1, Ordering::SeqCst);
                async { refused() }
            },
        ));
        while calls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        drop(guard);
        retry.await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_loop_that_ends_before_its_retry_first_runs_still_ends_it() {
        let pass = Arc::new(AtomicU64::new(0));
        let calls = Arc::new(AtomicU64::new(0));
        let counted = calls.clone();
        let guard = EndPresenceRetries(pass.clone());
        let retry = refresh_presence_until_done(
            Default::default(),
            next_presence_pass(&pass),
            pass,
            "reconnect",
            move || {
                counted.fetch_add(1, Ordering::SeqCst);
                async { refused() }
            },
        );
        drop(guard);
        retry.await;
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn no_presence_refresh_starts_after_its_loop_ended() {
        let pass = Arc::new(AtomicU64::new(3));
        drop(EndPresenceRetries(pass.clone()));
        let late = next_presence_pass(&pass);
        assert_ne!(late, pass.load(Ordering::SeqCst));
    }

    #[tokio::test(start_paused = true)]
    async fn an_error_that_lasts_stops_the_retries() {
        let calls = Arc::new(AtomicU64::new(0));
        let counted = calls.clone();
        refresh_presence_until_done(
            Default::default(),
            1,
            Arc::new(AtomicU64::new(1)),
            "reconnect",
            move || {
                counted.fetch_add(1, Ordering::SeqCst);
                async { refused() }
            },
        )
        .await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            u64::from(PRESENCE_REFRESH_ATTEMPTS)
        );
    }

    #[test]
    fn presence_refresh_retries_stay_within_a_few_minutes() {
        let wait = |failures| {
            crate::live_backoff::doubling(
                PRESENCE_REFRESH_RETRY,
                PRESENCE_REFRESH_RETRY_MAX,
                failures,
            )
        };
        assert_eq!(wait(1), Duration::from_secs(10));
        assert_eq!(wait(4), Duration::from_secs(80));
        assert_eq!(wait(9), PRESENCE_REFRESH_RETRY_MAX);
    }

    #[test]
    fn selects_guest_tenant_for_consumer_home_account() {
        let account = Account::named("guest-tenant-test").unwrap();
        let consumer_with_guest = session::TenantHints {
            home_tenant: Some(session::CONSUMER_TENANT_ID.to_owned()),
            guest_tenants: vec!["aaaa-0001".to_owned(), "bbbb-0002".to_owned()],
        };
        assert_eq!(
            select_consumer_guest_tenant(None, &consumer_with_guest, &account),
            Some("aaaa-0001".to_owned())
        );

        let work_home = session::TenantHints {
            home_tenant: Some("cccc-0003".to_owned()),
            guest_tenants: vec!["aaaa-0001".to_owned()],
        };
        assert_eq!(
            select_consumer_guest_tenant(None, &work_home, &account),
            None
        );
        assert_eq!(
            select_consumer_guest_tenant(Some("DDDD-0004"), &work_home, &account),
            Some("dddd-0004".to_owned())
        );

        let consumer_without_guest = session::TenantHints {
            home_tenant: Some(session::CONSUMER_TENANT_ID.to_owned()),
            guest_tenants: Vec::new(),
        };
        assert_eq!(
            select_consumer_guest_tenant(None, &consumer_without_guest, &account),
            None
        );
    }

    struct BusyPage(std::sync::atomic::AtomicUsize);

    impl Transport for BusyPage {
        fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn open(
            &self,
            _: session::App,
            _: bool,
        ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
            Box::pin(async { Ok(None) })
        }

        fn wake(&self, _: session::App) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn diagnose(
            &self,
            _: &'static [session::App],
        ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
            Box::pin(async { Ok(session::Diagnosis::default()) })
        }

        fn tenant_hints(&self) -> session::BoxFuture<'_, Option<session::TenantHints>> {
            let asked = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move {
                (asked == 2).then(|| session::TenantHints {
                    guest_tenants: vec!["aaaa-0001".into()],
                    ..Default::default()
                })
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_page_that_does_not_answer_is_asked_again_for_the_tenants() {
        let page: Arc<dyn Transport> = Arc::new(BusyPage(Default::default()));
        let hints = answered_tenant_hints(&page).await;
        assert_eq!(hints.guest_tenants, ["aaaa-0001"]);
    }

    #[tokio::test(start_paused = true)]
    async fn consumer_refusal_does_not_switch_to_personal_when_guest_is_active() {
        let (sender, mut receiver) = EventSender::test_channel();
        let handled = Arc::new(std::sync::OnceLock::new());
        handled.set(()).unwrap();
        let refusal = RefusalOnce {
            account: Account::named("guest-active-test").unwrap(),
            transport: Arc::new(AccountTransport(Some("ada@example.test"))),
            handled,
            guest_active: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        };
        refuse_consumer_token(&refusal, &sender).await;
        assert!(receiver.try_recv().is_err());
    }
}
