//! Personal Teams Free sync into the store (ADR 0031 / #169).
//!
//! Uses page-fetch chatsvc/CSA on `teams.live.com`. No Graph SyncEngine.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chatsvc::personal::{
    MessagesPage, PersonalCookieTransport, conversations_page_url, fetch_conversations_page,
    fetch_folders, fetch_messages_page, fetch_thread, fetch_updates, sync_token_from_updates,
};
use chatsvc::{Folder, FolderKind, Folders};
use chrono::{DateTime, Utc};
use futures_util::{Stream, StreamExt as _};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use session::{PersonalAccountCheck, Session, SessionConfig, Transport};
use store::{FolderRecord, MemberRecord, Store, SyncState, UNKNOWN_USER_NAME};
use teams_core::native::{
    NativeMember, aggregator_members, chat_type, graph_chat, graph_chat_from_aggregator,
    graph_member, graph_message,
};
use teams_core::{CoreEvent, chat_record, message_record};

use crate::account_context::{AccountContext, TeamsContext};
use crate::backend::{BackendEvent, ConnectionState, EventSender, SyncProgress};
use app_base::diagnostics::SessionDiagnostics;

const KEEP_KEY_LIMIT: Duration = Duration::from_secs(10);
const CONNECT_RETRY: Duration = Duration::from_secs(8);
const SYNC_INTERVAL: Duration = Duration::from_secs(8);
const COLD_START_TOKEN_MISSING: &str = "no auth.fl.teams access token on the personal page";
const COLD_START_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];
const REALTIME_WAKE_DEBOUNCE: Duration = Duration::from_millis(250);
const FOLDERS_SYNC_INTERVAL: Duration = Duration::from_secs(60);
/// Same budget as the Linux/macOS browser start: a page that is not ready yet is not a logout.
const PERSONAL_UNVERIFIED_WAIT: Duration = Duration::from_secs(20);
const UNVERIFIED_POLL: Duration = Duration::from_millis(250);
const CONVERSATIONS_PAGE_SIZE: usize = 200;
const MAX_CONVERSATION_PAGES: usize = 10;
const OWNER_ROLE: &str = "admin";
/// How many chat rows a pass keeps in its snapshot and retitles. Personal accounts hold far
/// fewer; anything beyond this still gets a per-chat read instead of being dropped.
const TRACKED_CHATS: usize = 500;
const META_USER_ID: &str = "me_user_id";
/// Microsoft account that owns the personal cache and its queued sends.
pub(crate) const PERSONAL_CACHE_ACCOUNT: &str = "personal.account";
/// Account name the current personal session reported. Compared with the cache owner when the
/// handoff did not save an expected name.
pub(crate) const PERSONAL_CACHE_ACCOUNT_LIVE: &str = "personal.account.live";
/// Teams user id that owns the personal cache. Kept when a later session is a different person.
pub(crate) const PERSONAL_CACHE_USER: &str = "personal.user";
/// Teams user id the current personal session reported.
pub(crate) const PERSONAL_CACHE_USER_LIVE: &str = "personal.user.live";
/// A [`KeptLoginHint`] as JSON.
const PERSONAL_LOGIN_HINT: &str = "personal.login_hint";
const META_DISPLAY_NAME: &str = "me_display_name";
// "me_tenant_id" could hold another member tenant than the home one, before the home tenant
// was told apart from them.
const META_TENANT_ID: &str = "me_home_tenant_id";
/// Chats whose newest messages still have to be read. Kept over a restart: the chat row already
/// names the new message, so nothing else would tell that reading it failed.
const META_TO_READ: &str = "personal.chats_to_read";
/// The rosters of the last run. Reading them all takes many seconds with a hundred chats.
/// v2: rosters now also carry the chat's bots; a v1 cache would hide them
/// until the roster version changes.
const META_ROSTERS: &str = "personal.rosters_v2";
/// Member names can change without a new roster version, so rosters this old are read again, a few
/// in each pass.
const ROSTER_MAX_AGE: chrono::Duration = chrono::Duration::days(1);
const MAX_READ_WAIT: Duration = Duration::from_secs(60 * 60);
/// What a chat row takes from the thread when the chat list leaves it out.
const THREAD_PROPERTIES: [&str; 5] = [
    "topic",
    "picture",
    "createdat",
    "productThreadType",
    "threadType",
];
/// How often chats are read again although their newest message is the same. Catches an edit or a
/// reaction in the chats where the store cannot tell.
const REREAD_INTERVAL: Duration = Duration::from_secs(5 * 60);
const META_CSA_SYNC_TOKEN: &str = "personal.csa_sync_token.v2";
const MAX_PROFILE_NAME_LOOKUPS: usize = 16;
const PROFILE_RETRY_COOLDOWN: Duration = Duration::from_secs(5 * 60);

#[derive(Default)]
struct ProfileNameCache {
    names: HashMap<String, Option<String>>,
    retry_after: HashMap<String, Instant>,
    in_flight: bool,
    dirty: bool,
}

struct InFlightGuard(Arc<Mutex<ProfileNameCache>>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.lock().expect("profile cache lock").in_flight = false;
    }
}
const META_ACTIVITY_FEED: &str = "activity_feed";
const ACTIVITY_SYNC_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Default)]
struct ActivitySyncState {
    last_sync: Option<Instant>,
    in_flight: bool,
}

/// Kept with the session: another account has a feed of its own.
type ActivityMarks = Mutex<chatsvc::PendingActivityMarks>;

pub(crate) fn record_personal_activity(
    session: &Session,
    store: &Store,
    record: impl FnOnce(&mut chatsvc::PendingActivityMarks),
) {
    let marks = session.extension::<ActivityMarks>();
    let mut marks = marks.lock().expect("pending activity marks lock");
    record(&mut marks);
    let Some(mut snapshot) = teams_core::stored_activity_feed(store) else {
        return;
    };
    marks.apply(&mut snapshot);
    if let Ok(serialized) = serde_json::to_string(&snapshot) {
        let _ = store.set_meta(META_ACTIVITY_FEED, &serialized);
    }
}

struct ActivityInFlightGuard(Arc<Mutex<ActivitySyncState>>);

impl Drop for ActivityInFlightGuard {
    fn drop(&mut self) {
        self.0.lock().expect("activity sync lock").in_flight = false;
    }
}

fn activity_sync_due(last_sync: Option<Instant>, now: Instant) -> bool {
    last_sync
        .is_none_or(|previous| now.saturating_duration_since(previous) >= ACTIVITY_SYNC_INTERVAL)
}

/// How many requests a pass has open at a time. Each lane is its own connection to the page, so
/// the pass neither waits for calls, presence and sends nor holds them up.
const LANES: usize = 4;

type Lanes = [PersonalCookieTransport; LANES];

fn lanes(session: &Session) -> Lanes {
    std::array::from_fn(|_| PersonalCookieTransport::new(&session.with_independent_page_queue()))
}

/// What runs beside the passes, each on its own connection for as long as the session lasts. A new
/// connection counts as a use of the page, and one every 30 seconds would keep the page from ever
/// getting light ([`session::ParkClock`]).
struct Beside {
    activity: Session,
    names: Session,
}

impl Beside {
    fn new(session: &Session) -> Self {
        Beside {
            activity: session.with_independent_page_queue(),
            names: session.with_independent_page_queue(),
        }
    }
}

/// Runs `fetch` for every chat, [`LANES`] at a time, started in the order of `chat_ids`. Each takes
/// a lane that is free, so a slow request holds up only its own.
fn on_lanes<'a, L: Sync, T, F>(
    lanes: &'a [L; LANES],
    chat_ids: Vec<String>,
    fetch: impl Fn(&'a L, String) -> F + 'a,
) -> impl Stream<Item = T> + 'a
where
    F: Future<Output = T> + 'a,
    T: 'a,
{
    let free = Arc::new(Mutex::new(lanes.iter().collect::<Vec<_>>()));
    let fetch = Arc::new(fetch);
    futures_util::stream::iter(chat_ids)
        .map(move |chat_id| {
            let (free, fetch) = (free.clone(), fetch.clone());
            async move {
                let lane = free.lock().ok().and_then(|mut free| free.pop());
                let answer = fetch(lane.unwrap_or(&lanes[0]), chat_id).await;
                if let (Some(lane), Ok(mut free)) = (lane, free.lock()) {
                    free.push(lane);
                }
                answer
            }
        })
        .buffer_unordered(LANES)
}

/// What the server last said about a chat's newest message.
type LastMessage = (Option<i64>, Option<String>, bool);

fn last_message_of(chat: &store::ChatRecord) -> LastMessage {
    (
        chat.last_message_at.map(|at| at.timestamp_millis()),
        chat.last_message_preview.clone(),
        chat.last_message_deleted,
    )
}

#[derive(Debug, Clone, PartialEq)]
struct Roster {
    /// The [`roster_version`] the members were read at.
    version: String,
    members: Vec<NativeMember>,
    /// The thread's [`THREAD_PROPERTIES`]. `None` when the thread was not read.
    properties: Option<Value>,
    /// When the thread was read, or when a repeated read failed.
    read_at: DateTime<Utc>,
    /// The server does not give this chat any more; this is what was known before.
    refused: bool,
}

impl Roster {
    fn new(version: String, members: &[NativeMember], properties: Option<&Value>) -> Roster {
        Roster {
            version,
            members: members.to_vec(),
            properties: properties.cloned(),
            read_at: Utc::now(),
            refused: false,
        }
    }
}

type Rosters = HashMap<String, Roster>;

/// A chat whose messages could not be read: its newest message then, how often, and when last.
struct ReadFailure {
    last_message: LastMessage,
    times: u32,
    at: Instant,
}

impl ReadFailure {
    /// Doubles from one pass to an hour, so a chat that never answers is not asked on every pass.
    /// A newer message ends the wait.
    fn waits(&self, last_message: &LastMessage, elapsed: Duration) -> bool {
        let wait = SYNC_INTERVAL.saturating_mul(1 << self.times.min(9));
        self.last_message == *last_message && elapsed < wait.min(MAX_READ_WAIT)
    }
}

#[derive(Default)]
struct SyncCache {
    /// The newest message each chat had when its messages were read. The store words some
    /// previews its own way and some chats have no messages, so comparing with the store alone
    /// would read those chats again on every pass.
    read_up_to: HashMap<String, LastMessage>,
    read_up_to_since: Option<Instant>,
    read_failures: HashMap<String, ReadFailure>,
    rosters: Rosters,
    profile_cache: Arc<Mutex<ProfileNameCache>>,
    full_conversations_synced: bool,
    last_folders_sync: Option<Instant>,
    last_marked_unread: HashMap<String, bool>,
    activity_sync: Arc<Mutex<ActivitySyncState>>,
}

/// The signed-in display name recorded by [`remember_me`], for the outbox's personal send
/// (`imdisplayname` on a posted message). Empty when sync has not run yet.
pub(crate) fn my_display_name(store: &Store) -> String {
    store
        .meta(META_DISPLAY_NAME)
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Waits until the next pass is due. A wake from sleep ends the wait: what came meanwhile is
/// missing until then.
async fn next_pass_due(
    wakes: &mut tokio::sync::broadcast::Receiver<crate::wake::WakeEvent>,
    sync_wake: &tokio::sync::Notify,
    events: &EventSender,
) {
    tokio::select! {
        () = tokio::time::sleep(SYNC_INTERVAL) => {}
        () = sync_wake.notified() => tokio::time::sleep(REALTIME_WAKE_DEBOUNCE).await,
        Some(_) = crate::wake::next(wakes) => {
            let _ = events.send(BackendEvent::MayHaveMissed);
        }
    }
}

pub(crate) async fn supervise_personal(
    store: Arc<Store>,
    transport: Arc<dyn Transport>,
    events: EventSender,
    expected_personal_account: Option<String>,
    sync_wake: Arc<tokio::sync::Notify>,
) {
    let _ = events.send(BackendEvent::Connection(ConnectionState::Connecting));
    let mut wakes = crate::wake::subscribe();
    // Told at once, also while a pass runs: its end can take long when the network is slow to return.
    let _wake_notes = crate::wake::AbortOnDrop(tokio::spawn({
        let events = events.clone();
        let mut wakes = crate::wake::subscribe();
        async move {
            while crate::wake::next(&mut wakes).await.is_some() {
                let _ = events.send(BackendEvent::MayHaveMissed);
            }
        }
    }));
    let expected_personal_account = expected_personal_account
        .map(|account| account.trim().to_owned())
        .filter(|account| !account.is_empty());
    let mut cache = SyncCache {
        rosters: saved_rosters(&store),
        ..Default::default()
    };
    loop {
        let mut unverified_since: Option<Instant> = None;
        let mut logged_unverified = false;
        let session = loop {
            match Session::with_transport(transport.clone(), SessionConfig::for_personal()).await {
                Ok(session) => {
                    let check = check_personal_session(
                        events.log(),
                        &session,
                        expected_personal_account.as_deref(),
                    )
                    .await;
                    let unverified_for = unverified_since.map(|started| started.elapsed());
                    match connect_personal_check(check, unverified_for) {
                        ConnectPersonalCheck::Ready => break session,
                        ConnectPersonalCheck::Wait => {
                            if !logged_unverified {
                                events.record(
                                    "personal sync: the Teams Free profile could not verify the expected Microsoft account",
                                );
                                logged_unverified = true;
                            }
                            unverified_since.get_or_insert_with(Instant::now);
                            let _ =
                                events.send(BackendEvent::Connection(ConnectionState::Connecting));
                            tokio::time::sleep(UNVERIFIED_POLL).await;
                        }
                        ConnectPersonalCheck::LoginRequired => {
                            let message = match check {
                                PersonalAccountCheck::Mismatch => {
                                    "the Teams Free profile is signed in to a different Microsoft account"
                                }
                                PersonalAccountCheck::Unverified | PersonalAccountCheck::Match => {
                                    "the Teams Free profile could not verify the expected Microsoft account"
                                }
                            };
                            events.record(format!("personal sync: {message}"));
                            let _ = events
                                .send(BackendEvent::Connection(ConnectionState::LoginRequired));
                            unverified_since = None;
                            logged_unverified = false;
                            tokio::time::sleep(CONNECT_RETRY).await;
                        }
                    }
                }
                Err(error) => {
                    unverified_since = None;
                    logged_unverified = false;
                    let _ = events.send(BackendEvent::Connection(
                        crate::backend::classify_session_error(&error),
                    ));
                    tokio::time::sleep(CONNECT_RETRY).await;
                }
            }
        };
        remember_personal_cache_account(&store, &session, expected_personal_account.as_deref())
            .await;
        // Lets the outbox send through the same page-fetch session once it is connected.
        let _ = events.send(BackendEvent::PersonalSession(session.clone()));
        let mut live_user_notified = meta_text(&store, PERSONAL_CACHE_USER_LIVE).is_some();
        let lanes = lanes(&session);
        let beside = Beside::new(&session);
        let connected_at = Instant::now();
        let mut first_pass = true;
        let mut cold_start_attempts: u32 = 0;
        let mut logged_sync_unverified = false;
        let mut cache_key_kept = false;
        loop {
            match sync_personal_check(
                check_personal_session(
                    events.log(),
                    &session,
                    expected_personal_account.as_deref(),
                )
                .await,
            ) {
                SyncPersonalCheck::Continue => {
                    logged_sync_unverified = false;
                    crate::backend::clear_deleted_text(store.clone(), events.log().clone());
                    if !cache_key_kept {
                        let kept = tokio::time::timeout(KEEP_KEY_LIMIT, session.persist_msal_key());
                        cache_key_kept = matches!(kept.await, Ok(Ok(true)));
                    }
                    if !live_user_notified {
                        if meta_text(&store, PERSONAL_CACHE_USER_LIVE).is_none() {
                            remember_personal_cache_account(
                                &store,
                                &session,
                                expected_personal_account.as_deref(),
                            )
                            .await;
                        }
                        if let Some(live_user) = meta_text(&store, PERSONAL_CACHE_USER_LIVE) {
                            let stored_account = meta_text(&store, PERSONAL_CACHE_ACCOUNT);
                            let stored_user = meta_text(&store, PERSONAL_CACHE_USER);
                            let cached_user = meta_text(&store, META_USER_ID);
                            let live_account = meta_text(&store, PERSONAL_CACHE_ACCOUNT_LIVE);
                            if personal_cache_belongs_to_session(
                                stored_account.as_deref(),
                                stored_user.as_deref(),
                                cached_user.as_deref(),
                                expected_personal_account.as_deref(),
                                live_account.as_deref(),
                                Some(live_user.as_str()),
                            ) {
                                // Resume queued sends and receipts only when the discovered user
                                // owns this cache.
                                let _ = events.send(BackendEvent::PersonalSession(session.clone()));
                                live_user_notified = true;
                            }
                        }
                    }
                }
                SyncPersonalCheck::Skip => {
                    let _ = events.send(BackendEvent::MayHaveMissed);
                    if !logged_sync_unverified {
                        events.record(
                            "personal sync: the Teams Free profile could not verify the expected Microsoft account",
                        );
                        logged_sync_unverified = true;
                    }
                    next_pass_due(&mut wakes, &sync_wake, &events).await;
                    continue;
                }
                SyncPersonalCheck::LoginRequired => {
                    events.record(
                        "personal sync: the Teams Free profile is signed in to a different Microsoft account",
                    );
                    let _ = events.send(BackendEvent::Connection(ConnectionState::LoginRequired));
                    tokio::time::sleep(CONNECT_RETRY).await;
                    break;
                }
            }
            match sync_once(&session, &beside, &lanes, &store, &events, &mut cache).await {
                Ok(()) => {
                    if std::mem::take(&mut first_pass) {
                        events.record(format!(
                            "personal sync: first pass done {} ms after the page answered",
                            connected_at.elapsed().as_millis()
                        ));
                    }
                    let _ = events.send(BackendEvent::Connection(ConnectionState::Online));
                    let _ = events.send(BackendEvent::Synced {
                        at: Utc::now(),
                        full: false,
                        // A wake during the pass: what it read can be from before the sleep.
                        closes_gap: wakes.is_empty(),
                    });
                }
                Err(error) => {
                    let message = error.to_string();
                    events.record(format!("personal sync: {message}"));
                    let (delay, is_cold_start_retry) =
                        sync_error_delay(first_pass, &message, cold_start_attempts);
                    if is_cold_start_retry {
                        cold_start_attempts = cold_start_attempts.saturating_add(1);
                        let _ = events.send(BackendEvent::Connection(ConnectionState::Connecting));
                    } else {
                        let _ = events.send(BackendEvent::Connection(ConnectionState::Failed(
                            message.chars().take(120).collect(),
                        )));
                    }
                    tokio::time::sleep(delay).await;
                    continue;
                }
            }
            next_pass_due(&mut wakes, &sync_wake, &events).await;
        }
    }
}

fn is_cold_start_token_missing(error: &chatsvc::Error) -> bool {
    error.to_string().contains(COLD_START_TOKEN_MISSING)
}

/// On a cold start before the hidden page finishes loading its MSAL cache, retry quickly
/// (1s -> 2s -> 4s) while staying in `Connecting` instead of flashing `Failed` and sleeping 8s.
fn sync_error_delay(
    first_pass: bool,
    error_message: &str,
    cold_start_attempts: u32,
) -> (Duration, bool) {
    if first_pass
        && error_message.contains(COLD_START_TOKEN_MISSING)
        && let Some(delay) = COLD_START_RETRY_DELAYS.get(cold_start_attempts as usize)
    {
        return (*delay, true);
    }
    (SYNC_INTERVAL, false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectPersonalCheck {
    Ready,
    Wait,
    LoginRequired,
}

fn connect_personal_check(
    check: PersonalAccountCheck,
    unverified_for: Option<Duration>,
) -> ConnectPersonalCheck {
    match check {
        PersonalAccountCheck::Match => ConnectPersonalCheck::Ready,
        PersonalAccountCheck::Mismatch => ConnectPersonalCheck::LoginRequired,
        PersonalAccountCheck::Unverified => {
            if unverified_for.is_some_and(|elapsed| elapsed >= PERSONAL_UNVERIFIED_WAIT) {
                ConnectPersonalCheck::LoginRequired
            } else {
                ConnectPersonalCheck::Wait
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncPersonalCheck {
    Continue,
    Skip,
    LoginRequired,
}

fn sync_personal_check(check: PersonalAccountCheck) -> SyncPersonalCheck {
    match check {
        PersonalAccountCheck::Match => SyncPersonalCheck::Continue,
        PersonalAccountCheck::Mismatch => SyncPersonalCheck::LoginRequired,
        PersonalAccountCheck::Unverified => SyncPersonalCheck::Skip,
    }
}

pub(crate) async fn check_personal_session(
    log: &SessionDiagnostics,
    session: &Session,
    expected: Option<&str>,
) -> PersonalAccountCheck {
    if session.is_revoked() {
        return PersonalAccountCheck::Mismatch;
    }
    let Some(expected) = expected else {
        return PersonalAccountCheck::Match;
    };
    match session.personal_sign_in().await {
        Ok(sign_in) => session::check_personal_account(Some(expected), &sign_in),
        Err(error) => {
            log.record(format!(
                "personal sync: could not read the Teams Free account: {error}"
            ));
            PersonalAccountCheck::Unverified
        }
    }
}

async fn sync_once(
    session: &Session,
    beside: &Beside,
    lanes: &Lanes,
    store: &Arc<Store>,
    events: &EventSender,
    cache: &mut SyncCache,
) -> chatsvc::Result<()> {
    let show_progress = !cache.full_conversations_synced;
    let max_pages = if show_progress {
        MAX_CONVERSATION_PAGES
    } else {
        1
    };
    let token = store.meta(META_CSA_SYNC_TOKEN).ok().flatten();
    let csa = async {
        match fetch_updates(&lanes[0], token.as_deref()).await {
            Ok(updates) => Ok(updates),
            Err(error) if token.is_some() && !is_cold_start_token_missing(&error) => {
                // A stale token must not wedge the feed; fall back to the initial sync once.
                events
                    .log()
                    .record_debug(format!("personal CSA sync token was rejected: {error}"));
                let _ = store.set_meta(META_CSA_SYNC_TOKEN, "0");
                fetch_updates(&lanes[0], None).await
            }
            Err(error) => Err(error),
        }
    };
    let should_sync_folders = cache
        .last_folders_sync
        .is_none_or(|at| at.elapsed() >= FOLDERS_SYNC_INTERVAL);
    let folders_fut = async {
        if should_sync_folders {
            Some(fetch_folders(&lanes[2]).await)
        } else {
            None
        }
    };
    let (csa_result, conversations_result, folders_result) = tokio::join!(
        csa,
        fetch_all_conversations(&lanes[1], max_pages),
        folders_fut
    );
    if let Some(ref result) = folders_result
        && !matches!(result, Err(error) if is_cold_start_token_missing(error))
    {
        cache.last_folders_sync = Some(Instant::now());
    }
    let mut name_hints = HashMap::new();
    let updates = match csa_result {
        Ok(updates) => {
            remember_me(store, &updates);
            infer_me_from_chats(store, &updates);
            name_hints = name_hints_from_updates(&updates);
            Ok(updates)
        }
        Err(error) => Err(error),
    };

    let conversations = match (updates, conversations_result) {
        (Ok(updates), Ok(conversations)) => {
            cache.full_conversations_synced = true;
            (Some(updates), conversations)
        }
        (Err(csa_error), Ok(conversations)) => {
            events.log().record_debug(format!(
                "personal CSA updates failed, continuing with chatsvc: {csa_error}"
            ));
            cache.full_conversations_synced = true;
            (None, conversations)
        }
        (Ok(updates), Err(chatsvc_error)) => {
            events.log().record_debug(format!(
                "personal chatsvc conversations failed, continuing with CSA: {chatsvc_error}"
            ));
            (Some(updates), Vec::new())
        }
        (Err(csa_error), Err(_)) => return Err(csa_error),
    };
    let (updates, conversations) = conversations;
    let mut folders_changed = false;
    if let Some(result) = folders_result {
        match result {
            Ok(folders) => {
                folders_changed = store_personal_folders(store, &folders);
            }
            Err(error) => {
                events.record(format!("personal folders: not refreshed: {error}"));
            }
        }
    }
    collect_name_hints_from_conversations(&conversations, &mut name_hints);
    {
        let profile_cache = cache.profile_cache.lock().expect("profile cache lock");
        add_known_names(store, &profile_cache.names, &mut name_hints);
    }

    let my_user_id = store.meta(META_USER_ID).ok().flatten().unwrap_or_default();
    let stored = StoredChats::load(store);

    let csa_chats = updates
        .as_ref()
        .map(|updates| map_csa_chats(store, updates, &my_user_id, &stored, &name_hints))
        .unwrap_or_default();
    if let Some(updates) = &updates {
        remember_listed_mris(updates);
    }
    let csa_ids_with_members: HashSet<String> = csa_chats
        .iter()
        .filter(|chat| !chat.members.is_empty())
        .map(|chat| chat.id.clone())
        .collect();
    let chatsvc_chats = map_chatsvc_conversations(
        lanes,
        store,
        &conversations,
        &my_user_id,
        &stored,
        &name_hints,
        &csa_ids_with_members,
        &mut cache.rosters,
    )
    .await;

    let mut chats = merge_chats(csa_chats, chatsvc_chats);
    listed_departures_move_the_chat(&mut chats);
    let hidden_until = collect_hidden_until(updates.as_ref(), &conversations);
    let cleared: Vec<(String, i64)> =
        collect_until(updates.as_ref(), &conversations, &["clearHistoryTime"])
            .into_iter()
            .collect();
    let cleared = store.clear_histories(&cleared, |conversation_id| {
        for event in [
            CoreEvent::MessagesChanged {
                conversation_id: conversation_id.to_owned(),
            },
            CoreEvent::SidebarChanged,
        ] {
            let _ = events.send(BackendEvent::Core(event));
        }
    });
    match (cleared, &updates) {
        (Ok(()), Some(updates)) => remember_sync_token(store, updates),
        (Ok(()), None) => {}
        // Without the new token the next pass gets the same changes again.
        (Err(error), _) => events.log().record_debug(format!(
            "a removed chat history was not deleted here: {error}"
        )),
    }
    let mut hidden_ids = Vec::new();
    chats.retain(|chat| {
        let is_hidden = hidden_until.get(&chat.id).is_some_and(|&until_ms| {
            chat.last_message_at
                .is_none_or(|last| last.timestamp_millis() <= until_ms)
        });
        if is_hidden {
            hidden_ids.push(chat.id.clone());
            false
        } else {
            true
        }
    });
    let removed_hidden = if hidden_ids.is_empty() {
        0
    } else {
        store.remove_chats(&hidden_ids).unwrap_or(0)
    };
    if cache
        .read_up_to_since
        .is_none_or(|since| since.elapsed() >= REREAD_INTERVAL)
    {
        cache.read_up_to_since = Some(Instant::now());
        cache.read_up_to.clear();
    }
    let mut to_read = chats_to_read(store);
    let refresh: HashSet<_> = chats
        .iter()
        .filter(|chat| {
            let last_message = last_message_of(chat);
            let waits = cache
                .read_failures
                .get(&chat.id)
                .is_some_and(|failure| failure.waits(&last_message, failure.at.elapsed()));
            !waits
                && (to_read.contains(&chat.id)
                    || cache.read_up_to.get(&chat.id) != Some(&last_message)
                        && chat_needs_messages(stored.get(store, &chat.id).as_ref(), store, chat))
        })
        .map(|chat| chat.id.clone())
        .collect();

    to_read.extend(refresh.iter().cloned());
    set_chats_to_read(store, &to_read);
    let changed_chats: Vec<_> = chats
        .iter()
        .filter(|chat| chat_changed(stored.get(store, &chat.id).as_ref(), chat))
        .cloned()
        .collect();
    if store_changed_chats(store, &changed_chats) || folders_changed || removed_hidden > 0 {
        let _ = events.send(BackendEvent::Core(CoreEvent::SidebarChanged));
    }
    for chat in &chats {
        let previous = cache
            .last_marked_unread
            .insert(chat.id.clone(), chat.marked_unread);
        if previous != Some(chat.marked_unread) && (chat.marked_unread || previous == Some(true)) {
            let _ = events.send(BackendEvent::Core(CoreEvent::ChatUnreadMarkChanged {
                chat_id: chat.id.clone(),
                marked_unread: chat.marked_unread,
            }));
        }
    }

    let FetchedMessages { read, changed } =
        fetch_changed_messages(lanes, store, events, &chats, &refresh, show_progress).await;
    let fetched = read.len();
    for chat in chats.iter().filter(|chat| refresh.contains(&chat.id)) {
        if read.contains(&chat.id) {
            cache.read_failures.remove(&chat.id);
            continue;
        }
        let last_message = last_message_of(chat);
        let times = cache
            .read_failures
            .get(&chat.id)
            .filter(|failure| failure.last_message == last_message)
            .map_or(0, |failure| failure.times + 1);
        let failure = ReadFailure {
            last_message,
            times,
            at: Instant::now(),
        };
        cache.read_failures.insert(chat.id.clone(), failure);
    }
    to_read.retain(|chat_id| !read.contains(chat_id));
    set_chats_to_read(store, &to_read);
    cache.read_up_to.extend(
        chats
            .iter()
            .filter(|chat| read.contains(&chat.id))
            .map(|chat| (chat.id.clone(), last_message_of(chat))),
    );
    // Names come from messages first; members who have never sent a message in the chat
    // (or 1:1 chats without a message yet) fall back to the middle-tier user profile endpoint
    // in a detached background task. Only sync_once writes enriched chats to the store, so
    // background lookups can never overwrite newer titles or member lists.
    let (cached_names, names_dirty) = {
        let mut profile_cache = cache.profile_cache.lock().expect("profile cache lock");
        let dirty = std::mem::take(&mut profile_cache.dirty);
        (profile_cache.names.clone(), dirty)
    };
    let retitled = (fetched > 0 || changed || names_dirty)
        && enrich_titles_from_messages_with_profiles(store, &my_user_id, &cached_names);
    let previews_changed = backfill_missing_previews(store, &to_read);
    // Unread counts are counted from the stored messages, so new or changed ones (an edit, a
    // deletion) reload the chat list too. Emit SidebarChanged before spawning Activity sync so
    // a stalled 48:notifications fetch never delays chat updates.
    if retitled || previews_changed || changed {
        let _ = events.send(BackendEvent::Core(CoreEvent::SidebarChanged));
    }
    spawn_profile_name_resolution(&beside.names, store, cache.profile_cache.clone());
    spawn_personal_activity_sync(&beside.activity, store, events, cache.activity_sync.clone());
    Ok(())
}

/// Fetches the consumer `48:notifications` feed on `teams.live.com` off the chat sync path
/// (at most one fetch in flight, throttled to `ACTIVITY_SYNC_INTERVAL`). `session` has a page
/// queue of its own, see [`Beside`].
fn spawn_personal_activity_sync(
    session: &Session,
    store: &Arc<Store>,
    events: &EventSender,
    activity_sync: Arc<Mutex<ActivitySyncState>>,
) {
    let now = Instant::now();
    {
        let mut state = activity_sync.lock().expect("activity sync lock");
        if state.in_flight || !activity_sync_due(state.last_sync, now) {
            return;
        }
        state.in_flight = true;
        state.last_sync = Some(now);
    }
    let transport = PersonalCookieTransport::new(session);
    let marks = session.extension::<ActivityMarks>();
    let store = store.clone();
    let events = events.clone();
    tokio::spawn(async move {
        let _guard = ActivityInFlightGuard(activity_sync);
        let feed = chatsvc::ActivityFeed::with_conversation_url(
            transport,
            chatsvc::personal::activity_feed_url(),
        );
        let mut snapshot = match feed.snapshot().await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                events
                    .log()
                    .record_debug(format!("personal activity feed sync failed: {error}"));
                return;
            }
        };
        if persist_activity_snapshot(&marks, &store, &mut snapshot) {
            let _ = events.send(BackendEvent::Core(CoreEvent::ActivityChanged));
        }
    });
}

/// Stores `snapshot` under `activity_feed` meta when it differs from the saved value,
/// preserving pending local read marks until the server confirms them.
/// Returns `true` when the stored value changed.
fn persist_activity_snapshot(
    marks: &ActivityMarks,
    store: &Store,
    snapshot: &mut chatsvc::ActivitySnapshot,
) -> bool {
    let mut marks = marks.lock().expect("pending activity marks lock");
    marks.settle(snapshot);
    let previous = match store.meta(META_ACTIVITY_FEED) {
        Ok(Some(text)) => serde_json::from_str::<chatsvc::ActivitySnapshot>(&text).ok(),
        Ok(None) => None,
        Err(error) => {
            log::warn!("could not read stored personal activity feed: {error}");
            return false;
        }
    };
    if previous.as_ref() == Some(snapshot) {
        return false;
    }
    let Ok(serialized) = serde_json::to_string(snapshot) else {
        return false;
    };
    match store.set_meta(META_ACTIVITY_FEED, &serialized) {
        Ok(()) => true,
        Err(error) => {
            log::warn!("could not store personal activity feed: {error}");
            false
        }
    }
}

async fn fetch_all_conversations(
    transport: &PersonalCookieTransport,
    max_pages: usize,
) -> chatsvc::Result<Vec<Value>> {
    let mut all = Vec::new();
    let mut next_url = Some(conversations_page_url(CONVERSATIONS_PAGE_SIZE));
    for _ in 0..max_pages {
        let Some(url) = next_url.take() else {
            break;
        };
        let page = fetch_conversations_page(transport, &url).await?;
        if page.conversations.is_empty() {
            break;
        }
        all.extend(page.conversations);
        next_url = page.next_url;
    }
    Ok(all)
}

fn timestamp_ms_field(value: &Value, key: &str) -> Option<i64> {
    let field = value.get(key)?;
    let ms = field
        .as_i64()
        .or_else(|| field.as_str().and_then(|text| text.trim().parse().ok()))?;
    (ms > 0).then_some(ms)
}

/// The latest of the times `names` on the chat or in its properties.
fn until_from_chat(chat: &Value, names: &[&str]) -> Option<i64> {
    let props = chat.get("properties");
    names
        .iter()
        .flat_map(|name| {
            [
                timestamp_ms_field(chat, name),
                props.and_then(|props| timestamp_ms_field(props, name)),
            ]
        })
        .flatten()
        .max()
}

/// Collects `historyHiddenTime` / `clearHistoryTime` (epoch ms) from CSA updates and chatsvc
/// conversations so hidden/cleared personal chats stay out of the list until a newer message
/// arrives (matching `hidden_chats.rs` for work accounts).
fn collect_hidden_until(updates: Option<&Value>, conversations: &[Value]) -> HashMap<String, i64> {
    collect_until(
        updates,
        conversations,
        &["historyHiddenTime", "clearHistoryTime"],
    )
}

fn collect_until(
    updates: Option<&Value>,
    conversations: &[Value],
    names: &[&str],
) -> HashMap<String, i64> {
    let mut hidden: HashMap<String, i64> = HashMap::new();
    let csa_chats = updates
        .and_then(|u| u.get("chats"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    for chat in csa_chats.chain(conversations.iter()) {
        let Some(id) = chat.get("id").and_then(Value::as_str) else {
            continue;
        };
        if let Some(until_ms) = until_from_chat(chat, names) {
            hidden
                .entry(id.to_owned())
                .and_modify(|existing| *existing = (*existing).max(until_ms))
                .or_insert(until_ms);
        }
    }
    hidden
}

/// Turns the CSA `chats` array into store rows.
fn map_csa_chats(
    store: &Store,
    updates: &Value,
    my_user_id: &str,
    stored: &StoredChats,
    name_hints: &HashMap<String, String>,
) -> Vec<store::ChatRecord> {
    updates
        .get("chats")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|chat| {
            let (bots, members): (Vec<_>, Vec<_>) = aggregator_members(chat)
                .into_iter()
                .partition(|member| member.is_bot());
            let named = |members: Vec<NativeMember>| {
                members
                    .into_iter()
                    .map(|mut member| {
                        if member.name.is_none() {
                            member.name = name_hints.get(&member.user_id).cloned();
                        }
                        graph_member(&member, None)
                    })
                    .collect()
            };
            let graph = graph_chat_from_aggregator(chat, named(members), named(bots))?;
            let mut record = chat_record(&graph, my_user_id);
            record.read_from_server = false;
            keep_local_read(stored.get(store, &record.id).as_ref(), &mut record);
            Some(record)
        })
        .collect()
}

/// The server will not give this chat, so asking again is no use.
fn refused(error: &chatsvc::Error) -> bool {
    matches!(
        error,
        chatsvc::Error::AccessDenied
            | chatsvc::Error::Session(session::Error::Api {
                status: 403 | 404,
                ..
            })
    )
}

/// Changes when the members, the name or the picture of a chat do. Empty when the list does not
/// tell.
fn roster_version(conversation: &Value) -> String {
    let thread = &conversation["threadProperties"];
    match thread.get("rosterVersion") {
        Some(version) => json!([version, thread["topic"], thread["picture"]]).to_string(),
        None => String::new(),
    }
}

fn used_properties(properties: &Value) -> Value {
    THREAD_PROPERTIES
        .iter()
        .filter_map(|key| Some(((*key).to_owned(), properties.get(key)?.clone())))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// The listed chats with the oldest rosters past [`ROSTER_MAX_AGE`], at most one per lane.
fn old_rosters(
    rosters: &Rosters,
    conversations: &[Value],
    csa_ids_with_members: &HashSet<String>,
) -> HashSet<String> {
    let before = Utc::now() - ROSTER_MAX_AGE;
    let mut old: Vec<_> = conversations
        .iter()
        .filter_map(|conversation| {
            let chat_id = conversation.get("id").and_then(Value::as_str)?;
            let roster = rosters.get(chat_id)?;
            let needed = !roster.version.is_empty() && !csa_ids_with_members.contains(chat_id);
            (needed && roster.read_at < before).then(|| (roster.read_at, chat_id.to_owned()))
        })
        .collect();
    old.sort();
    old.into_iter()
        .take(LANES)
        .map(|(_, chat_id)| chat_id)
        .collect()
}

/// A roster with the exact account of each member. Calls and presence need it, and the app learns
/// it only from the roster itself.
#[derive(Serialize, Deserialize)]
struct SavedRoster {
    version: String,
    members: Vec<NativeMember>,
    accounts: Vec<String>,
    properties: Value,
    read_at: DateTime<Utc>,
}

fn saved_rosters(store: &Store) -> Rosters {
    let saved: HashMap<String, SavedRoster> = store
        .meta(META_ROSTERS)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    saved
        .into_iter()
        .map(|(chat_id, roster)| {
            for account in &roster.accounts {
                chatsvc::personal::remember_mri(account);
            }
            let roster = Roster {
                version: roster.version,
                members: roster.members,
                properties: Some(roster.properties),
                read_at: roster.read_at,
                refused: false,
            };
            (chat_id, roster)
        })
        .collect()
}

/// Leaves out chats the server refused: the next run asks for them again.
fn save_rosters(store: &Store, rosters: &Rosters) {
    let read: HashMap<&String, SavedRoster> = rosters
        .iter()
        .filter(|(_, roster)| !roster.version.is_empty() && !roster.refused)
        .filter_map(|(chat_id, roster)| {
            let saved = SavedRoster {
                version: roster.version.clone(),
                members: roster.members.clone(),
                accounts: roster
                    .members
                    .iter()
                    .map(|member| chatsvc::personal::mri_for_user_id(&member.user_id))
                    .collect(),
                properties: roster.properties.clone()?,
                read_at: roster.read_at,
            };
            Some((chat_id, saved))
        })
        .collect();
    if let Ok(text) = serde_json::to_string(&read) {
        let _ = store.set_meta(META_ROSTERS, &text);
    }
}

/// Turns consumer `chatsvc/consumer/v1/users/ME/conversations` rows into store rows, fetching
/// `threads/{id}` rosters when a `19:…` thread is new or its `rosterVersion` changed.
#[allow(clippy::too_many_arguments)]
async fn map_chatsvc_conversations(
    lanes: &Lanes,
    store: &Store,
    conversations: &[Value],
    my_user_id: &str,
    stored: &StoredChats,
    name_hints: &HashMap<String, String>,
    csa_ids_with_members: &HashSet<String>,
    rosters: &mut Rosters,
) -> Vec<store::ChatRecord> {
    let old_rosters = old_rosters(rosters, conversations, csa_ids_with_members);
    let unknown_rosters = conversations
        .iter()
        .filter(|conversation| personal_chat_type(conversation, None).is_some())
        .filter_map(|conversation| {
            let chat_id = conversation.get("id").and_then(Value::as_str)?;
            let version = roster_version(conversation);
            let known = !chat_id.starts_with("19:")
                || csa_ids_with_members.contains(chat_id)
                || !old_rosters.contains(chat_id)
                    && rosters
                        .get(chat_id)
                        .is_some_and(|roster| roster.version == version)
                || version.is_empty()
                    && stored
                        .get(store, chat_id)
                        .is_some_and(|existing| !existing.members.is_empty());
            (!known).then(|| chat_id.to_owned())
        })
        .collect();
    let mut threads: HashMap<String, chatsvc::Result<Value>> =
        on_lanes(lanes, unknown_rosters, async |lane, chat_id: String| {
            let thread = fetch_thread(lane, &chat_id).await;
            (chat_id, thread)
        })
        .collect()
        .await;
    let rosters_read = !threads.is_empty();
    let mut records = Vec::new();
    for conversation in conversations {
        let Some(chat_id) = conversation.get("id").and_then(Value::as_str) else {
            continue;
        };
        if personal_chat_type(conversation, None).is_none() {
            continue;
        }
        let stored_chat = stored.get(store, chat_id);
        let (members, thread_properties) =
            if chat_id.starts_with("19:") && !csa_ids_with_members.contains(chat_id) {
                let version = roster_version(conversation);
                if let Some(roster) = rosters.get(chat_id)
                    && roster.version == version
                    && !threads.contains_key(chat_id)
                {
                    (roster.members.clone(), roster.properties.clone())
                } else if version.is_empty()
                    && let Some(existing) = stored_chat
                        .as_ref()
                        .filter(|existing| !existing.members.is_empty())
                {
                    let reused = stored_native_members(existing);
                    rosters.insert(chat_id.to_owned(), Roster::new(version, &reused, None));
                    (reused, None)
                } else {
                    let thread = match threads.remove(chat_id) {
                        Some(thread) => thread,
                        None => fetch_thread(&lanes[0], chat_id).await,
                    };
                    match thread {
                        Ok(thread) => {
                            let parsed = personal_thread_members(&thread);
                            let props = thread.get("properties").map(used_properties);
                            let roster = Roster::new(version, &parsed, props.as_ref());
                            rosters.insert(chat_id.to_owned(), roster);
                            (parsed, props)
                        }
                        Err(error) => {
                            log::warn!("personal thread roster for {chat_id}: {error}");
                            let fallback = rosters
                                .get(chat_id)
                                .map(|roster| (roster.members.clone(), roster.properties.clone()))
                                .unwrap_or_else(|| {
                                    let preserved = stored_chat
                                        .as_ref()
                                        .map(stored_native_members)
                                        .unwrap_or_default();
                                    (preserved, None)
                                });
                            if refused(&error) {
                                let roster = Roster {
                                    refused: true,
                                    ..Roster::new(version, &fallback.0, fallback.1.as_ref())
                                };
                                rosters.insert(chat_id.to_owned(), roster);
                            } else if let Some(roster) = rosters.get_mut(chat_id) {
                                roster.read_at = Utc::now();
                            }
                            fallback
                        }
                    }
                }
            } else if chat_id.starts_with("8:") {
                chatsvc::personal::remember_mri(chat_id);
                let mut list = Vec::new();
                if !my_user_id.is_empty() {
                    list.push(NativeMember {
                        user_id: my_user_id.to_owned(),
                        owner: false,
                        guest: false,
                        name: name_hints.get(my_user_id).cloned(),
                    });
                }
                let peer_id = chatsvc::graph_events::user_id(chat_id);
                if !peer_id.is_empty() && peer_id != my_user_id {
                    list.push(NativeMember {
                        user_id: peer_id.to_owned(),
                        owner: false,
                        guest: false,
                        name: name_hints.get(peer_id).cloned(),
                    });
                }
                (list, None)
            } else {
                (Vec::new(), None)
            };

        if let Some(record) = chat_record_from_conversation(
            conversation,
            thread_properties.as_ref(),
            members,
            name_hints,
            my_user_id,
            stored_chat.as_ref(),
        ) {
            records.push(record);
        }
    }
    if rosters_read {
        save_rosters(store, rosters);
    }
    records
}

fn chat_record_from_conversation(
    conversation: &Value,
    thread_properties: Option<&Value>,
    members: Vec<NativeMember>,
    name_hints: &HashMap<String, String>,
    my_user_id: &str,
    stored: Option<&store::ChatRecord>,
) -> Option<store::ChatRecord> {
    let kind = personal_chat_type(conversation, thread_properties)?;
    let mut normalized = conversation.clone();
    let props = normalized
        .as_object_mut()?
        .entry("threadProperties")
        .or_insert_with(|| json!({}));
    if !props.is_object() {
        *props = json!({});
    }
    if let (Some(target), Some(extra)) = (
        props.as_object_mut(),
        thread_properties.and_then(Value::as_object),
    ) {
        for key in THREAD_PROPERTIES {
            if !target.contains_key(key)
                && let Some(value) = extra.get(key)
            {
                target.insert(key.to_owned(), value.clone());
            }
        }
    }
    if let Some(target) = props.as_object_mut() {
        let product = match kind {
            "oneOnOne" => "OneToOneChat",
            "meeting" => "Meeting",
            _ => "Chat",
        };
        target.insert("productThreadType".to_owned(), json!(product));
        if kind == "oneOnOne" {
            target.remove("topic");
        }
    }
    let (bots, members): (Vec<_>, Vec<_>) = members.into_iter().partition(|member| member.is_bot());
    let named = |members: Vec<NativeMember>| {
        members
            .into_iter()
            .map(|mut member| {
                if member.name.is_none() {
                    member.name = name_hints.get(&member.user_id).cloned();
                }
                graph_member(&member, None)
            })
            .collect()
    };
    let graph = graph_chat(&normalized, named(members), named(bots))?;
    let mut record = chat_record(&graph, my_user_id);
    record.read_from_server = false;
    if thread_properties.is_none() && record.picture_url.is_none() {
        if let Some(existing) = stored {
            record.picture_url = existing.picture_url.clone();
            record.picture_known = existing.picture_known;
        } else {
            record.picture_known = false;
        }
    }
    keep_local_read(stored, &mut record);
    Some(record)
}

fn stored_native_members(chat: &store::ChatRecord) -> Vec<NativeMember> {
    chat.members
        .iter()
        .chain(&chat.bots)
        .filter_map(|member| {
            let user_id = member.user_id.as_ref()?.clone();
            let name =
                (!is_placeholder_name(&member.display_name)).then(|| member.display_name.clone());
            Some(NativeMember {
                user_id,
                owner: false,
                guest: false,
                name,
            })
        })
        .collect()
}

/// Stores the changed chats and says whether the store now holds any of them differently. The
/// store keeps some of what a listing names (an older line, one it cannot read), so a chat it
/// keeps as it was does not reload the chat list. The store compares each row in its write, so a
/// write the app made meanwhile (a chat marked unread) is not missed.
fn store_changed_chats(store: &Store, chats: &[store::ChatRecord]) -> bool {
    if chats.is_empty() {
        return false;
    }
    match store.upsert_chats_changed(chats) {
        Ok(changed) => changed,
        Err(error) => {
            log::warn!("personal chats not stored: {error}");
            false
        }
    }
}

fn chat_changed(stored: Option<&store::ChatRecord>, incoming: &store::ChatRecord) -> bool {
    let Some(stored) = stored else {
        return true;
    };
    stored.kind != incoming.kind
        || stored.title != incoming.title
        || stored.member_summary != incoming.member_summary
        || stored.members != incoming.members
        || stored.bots != incoming.bots
        || !same_millis(stored.last_message_at, incoming.last_message_at)
        // The store keeps the line when the listed message has none of its own (a call, a
        // departure, a rename); its newer time still counts above.
        || (!incoming.keeps_stored_preview
            && (!same_millis(stored.preview_at, incoming.preview_at)
                || stored.last_message_preview != incoming.last_message_preview
                || stored.last_message_deleted != incoming.last_message_deleted))
        || !same_millis(stored.last_read_at, incoming.last_read_at)
        // The store keeps the unread state when the listed message is a system event.
        || (!incoming.last_event_system && stored.unread != incoming.unread)
        // The store takes the picture only from a listing that knows it, and does not keep
        // whether it did.
        || (incoming.picture_known && stored.picture_url != incoming.picture_url)
}

/// Classifies a consumer chatsvc conversation into `"oneOnOne"`, `"group"`, `"meeting"`, or
/// `None` for channels and service streams (`48:notifications`, `topic`, `space`).
fn personal_chat_type(
    conversation: &Value,
    thread_properties: Option<&Value>,
) -> Option<&'static str> {
    let id = conversation.get("id").and_then(Value::as_str)?;
    if id == chatsvc::personal::NOTES_CONVERSATION_ID {
        return Some("oneOnOne");
    }
    if id.starts_with("48:") || id.ends_with("@thread.tacv2") {
        return None;
    }
    if id.starts_with("8:") {
        return Some("oneOnOne");
    }
    let props = conversation.get("threadProperties").or(thread_properties);
    let thread_type = props
        .and_then(|props| props.get("threadType"))
        .or_else(|| thread_properties.and_then(|props| props.get("threadType")))
        .and_then(Value::as_str);
    if matches!(thread_type, Some("topic" | "space")) {
        return None;
    }
    let product_type = props
        .and_then(|props| props.get("productThreadType"))
        .or_else(|| thread_properties.and_then(|props| props.get("productThreadType")))
        .and_then(Value::as_str);
    match product_type {
        Some("OneToOneChat" | "TeamsForLifeOneToOneChat" | "ConsumerOneToOneChat") => {
            return Some("oneOnOne");
        }
        Some("Meeting") => return Some("meeting"),
        Some("Chat" | "TeamsForLifeGroupChat" | "ConsumerGroupChat") => return Some("group"),
        Some(_) => return None,
        None => {}
    }
    let is_one_on_one = props
        .and_then(|props| props.get("isOneOnOne"))
        .or_else(|| thread_properties.and_then(|props| props.get("isOneOnOne")))
        .is_some_and(|value| {
            value.as_bool() == Some(true)
                || value
                    .as_str()
                    .is_some_and(|text| text.eq_ignore_ascii_case("true"))
        });
    if is_one_on_one || thread_type == Some("oneOnOne") {
        return Some("oneOnOne");
    }
    if let Some(kind) = chat_type(conversation) {
        return Some(kind);
    }
    if id.starts_with("19:") {
        let topic_empty = props
            .and_then(|props| props.get("topic"))
            .or_else(|| thread_properties.and_then(|props| props.get("topic")))
            .and_then(Value::as_str)
            .is_none_or(|topic| topic.trim().is_empty());
        let two_members = props
            .and_then(|props| props.get("memberCount"))
            .and_then(|value| {
                value
                    .as_u64()
                    .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
            })
            == Some(2);
        if id.starts_with("19:uni01_") && topic_empty && two_members {
            return Some("oneOnOne");
        }
        return Some("group");
    }
    None
}

/// The chat list names the members of some chats, which then need no roster of their own.
fn remember_listed_mris(updates: &Value) {
    let chats = updates.get("chats").and_then(Value::as_array);
    for member in chats
        .into_iter()
        .flatten()
        .filter_map(|chat| chat.get("members").and_then(Value::as_array))
        .flatten()
    {
        if let Some(mri) = member.get("mri").and_then(Value::as_str) {
            chatsvc::personal::remember_mri(mri);
        }
    }
}

/// Parses members from `GET /api/chatsvc/consumer/v1/threads/{id}`, accepting `8:live:…`,
/// legacy Skype `8:<handle>`, and `8:orgid:…` MRIs. Bots (`28:…`) keep their
/// prefix, which is how the rest tells them apart from people.
fn personal_thread_members(thread: &Value) -> Vec<NativeMember> {
    thread
        .get("members")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|member| {
            let mri = member
                .get("id")
                .or_else(|| member.get("mri"))
                .and_then(Value::as_str)?;
            let user_id = if store::is_bot_id(mri) {
                mri
            } else if mri.starts_with("8:") {
                chatsvc::personal::remember_mri(mri);
                chatsvc::graph_events::user_id(mri)
            } else {
                return None;
            };
            if user_id.is_empty() {
                return None;
            }
            Some(NativeMember {
                user_id: user_id.to_owned(),
                owner: member
                    .get("role")
                    .and_then(Value::as_str)
                    .is_some_and(|role| role.eq_ignore_ascii_case(OWNER_ROLE)),
                guest: member
                    .get("role")
                    .and_then(Value::as_str)
                    .is_some_and(|role| role.eq_ignore_ascii_case("guest")),
                name: member
                    .get("friendlyName")
                    .or_else(|| member.get("displayName"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned),
            })
        })
        .collect()
}

fn collect_name_hints_from_conversations(
    conversations: &[Value],
    names: &mut HashMap<String, String>,
) {
    for conversation in conversations {
        let Some(from) = conversation
            .pointer("/lastMessage/from")
            .and_then(Value::as_str)
            .map(mri_user_id)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        if let Some(name) = conversation
            .pointer("/lastMessage/imDisplayName")
            .or_else(|| conversation.pointer("/lastMessage/imdisplayname"))
            .or_else(|| conversation.pointer("/lastMessage/fromDisplayNameInToken"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            names.entry(from).or_insert_with(|| name.to_owned());
        }
    }
}

/// A listed departure or rename keeps a work account's chat at its stored time, because the work
/// sync then reads the chat for a message sent before the event (`SyncEngine::fill_unknown_lines`).
/// Teams Free has no such read, so here the listed time still moves the chat.
fn listed_departures_move_the_chat(chats: &mut [store::ChatRecord]) {
    for chat in chats {
        chat.keeps_stored_time = false;
    }
}

/// Combines CSA and chatsvc chat rows by id, keeping richer members/titles and the newer preview.
fn merge_chats(
    csa_chats: Vec<store::ChatRecord>,
    chatsvc_chats: Vec<store::ChatRecord>,
) -> Vec<store::ChatRecord> {
    let mut by_id: HashMap<String, store::ChatRecord> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for chat in csa_chats {
        order.push(chat.id.clone());
        by_id.insert(chat.id.clone(), chat);
    }
    for incoming in chatsvc_chats {
        match by_id.get_mut(&incoming.id) {
            Some(existing) => {
                if existing.bots.is_empty() && !incoming.bots.is_empty() {
                    existing.bots = incoming.bots;
                }
                if existing.members.is_empty() && !incoming.members.is_empty() {
                    existing.members = incoming.members;
                    if existing.member_summary.is_empty() {
                        existing.member_summary = incoming.member_summary;
                    }
                }
                if is_placeholder_name(&existing.title) && !is_placeholder_name(&incoming.title) {
                    existing.title = incoming.title;
                }
                if existing.picture_url.is_none() && incoming.picture_url.is_some() {
                    existing.picture_url = incoming.picture_url;
                    existing.picture_known = incoming.picture_known;
                }
                if incoming.last_message_at > existing.last_message_at {
                    // A newer time asks for the chat's messages. Without a message it can read
                    // (a property change, a type it cannot map), the other list's line stays
                    // and the store keeps the chat at its newest stored message, as when one
                    // list names it alone; otherwise everything that describes the newer
                    // message comes along, so the store and the change check read the line and
                    // flags of one message.
                    existing.last_message_at = incoming.last_message_at;
                    existing.unread = incoming.unread;
                    if incoming.without_last_message {
                        existing.without_last_message = true;
                    } else {
                        existing.preview_at = incoming.preview_at;
                        existing.last_message_preview = incoming.last_message_preview;
                        existing.last_message_sender_id = incoming.last_message_sender_id;
                        existing.last_message_sender_name = incoming.last_message_sender_name;
                        existing.last_message_deleted = incoming.last_message_deleted;
                        existing.last_event_system = incoming.last_event_system;
                        existing.keeps_stored_preview = incoming.keeps_stored_preview;
                        existing.without_last_message = false;
                    }
                }
                if incoming.marked_unread && incoming.last_message_at >= existing.last_message_at {
                    // Only chatsvc carries `consumptionHorizonBookmark`; CSA updates omit it.
                    existing.marked_unread = true;
                    existing.mark_changed_at = incoming.mark_changed_at;
                    existing.unread = true;
                    existing.last_read_at = incoming.last_read_at;
                } else if incoming.last_read_at > existing.last_read_at {
                    existing.last_read_at = incoming.last_read_at;
                    if existing
                        .last_message_at
                        .zip(existing.last_read_at)
                        .is_some_and(|(msg, read)| read >= msg)
                    {
                        existing.unread = false;
                    }
                }
            }
            None => {
                order.push(incoming.id.clone());
                by_id.insert(incoming.id.clone(), incoming);
            }
        }
    }
    order
        .into_iter()
        .filter_map(|id| by_id.remove(&id))
        .collect()
}

fn chats_to_read(store: &Store) -> HashSet<String> {
    store
        .meta(META_TO_READ)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn set_chats_to_read(store: &Store, chat_ids: &HashSet<String>) {
    if *chat_ids != chats_to_read(store) {
        let _ = store.set_meta(META_TO_READ, &json!(chat_ids).to_string());
    }
}

/// Shorter syncs say nothing.
const PROGRESS_AFTER: Duration = Duration::from_secs(1);

/// Tells the chat list how far a longer sync is. Dropping it ends the display, so a sync that
/// fails or is stopped leaves nothing behind.
struct ProgressReport {
    events: EventSender,
    started: Instant,
    progress: SyncProgress,
    shown: bool,
}

impl ProgressReport {
    fn new(events: EventSender, total: usize) -> Self {
        ProgressReport {
            events,
            started: Instant::now(),
            progress: SyncProgress { done: 0, total },
            shown: false,
        }
    }

    fn read_one(&mut self) {
        self.progress.done += 1;
        if self.started.elapsed() >= PROGRESS_AFTER {
            self.show();
        }
    }

    fn show(&mut self) {
        if self.progress.total > 1 {
            self.shown = true;
            let _ = self
                .events
                .send(BackendEvent::SyncProgress(Some(self.progress)));
        }
    }

    /// Waits for the next chat. A slow one must not keep the progress away.
    async fn during<T>(&mut self, next: impl Future<Output = T>) -> T {
        let mut next = std::pin::pin!(next);
        if !self.shown {
            let left = PROGRESS_AFTER.saturating_sub(self.started.elapsed());
            tokio::select! {
                biased;
                answer = &mut next => return answer,
                () = tokio::time::sleep(left) => self.show(),
            }
        }
        next.await
    }
}

impl Drop for ProgressReport {
    fn drop(&mut self) {
        if self.shown {
            let _ = self.events.send(BackendEvent::SyncProgress(None));
        }
    }
}

/// Fetches and stores messages for the chats named by `refresh`. Returns the chats that were read,
/// and those the server refuses for good.
async fn fetch_changed_messages(
    lanes: &Lanes,
    store: &Store,
    events: &EventSender,
    chats: &[store::ChatRecord],
    refresh: &HashSet<String>,
    show_progress: bool,
) -> FetchedMessages {
    let mut read = HashSet::new();
    let mut changed = false;
    let mut wanted: Vec<_> = chats
        .iter()
        .filter(|chat| refresh.contains(&chat.id))
        .collect();
    wanted.sort_by_key(|chat| std::cmp::Reverse(chat.last_message_at));
    let wanted: Vec<String> = wanted.into_iter().map(|chat| chat.id.clone()).collect();
    let mut progress = show_progress.then(|| ProgressReport::new(events.clone(), wanted.len()));
    let mut answers = std::pin::pin!(on_lanes(lanes, wanted, async |lane, chat_id: String| {
        let page = fetch_messages_page(lane, &chat_id, None).await;
        (chat_id, page)
    }));
    loop {
        let next = match progress.as_mut() {
            Some(report) => report.during(answers.next()).await,
            None => answers.next().await,
        };
        let Some((chat_id, answer)) = next else {
            break;
        };
        if let Some(report) = progress.as_mut() {
            report.read_one();
        }
        let page = match answer {
            Ok(page) => page,
            Err(error) => {
                events
                    .log()
                    .record_debug(format!("personal messages for {chat_id}: {error}"));
                if refused(&error) {
                    read.insert(chat_id);
                }
                continue;
            }
        };
        let records: Vec<_> = page
            .messages
            .iter()
            .filter_map(|native| {
                let graph = graph_message(&chat_id, native)?;
                message_record(&chat_id, &graph)
            })
            .collect();
        if !records.is_empty() {
            let newest = records.iter().map(|record| record.created_at).max();
            // What the store wrote, not what the read names: the store keeps what a read lacks
            // (link previews, a subject), so a message read again unchanged writes nothing.
            match store.upsert_messages_with_sync_state(
                &chat_id,
                &records,
                false,
                |state, prior_newest, _prior_oldest| {
                    note_newest_page(state, &page, newest, prior_newest);
                },
            ) {
                Ok((_, written)) => {
                    changed |= !written.added.is_empty() || !written.updated.is_empty();
                }
                Err(error) => {
                    events.log().record_debug(format!(
                        "personal messages and cursor for {chat_id} not stored: {error}"
                    ));
                    continue;
                }
            }
            let _ = events.send(BackendEvent::Core(CoreEvent::MessagesChanged {
                conversation_id: chat_id.clone(),
            }));
        }
        read.insert(chat_id);
    }
    FetchedMessages { read, changed }
}

/// What a pass's message reads did: the chats read, and whether any message was new or changed.
struct FetchedMessages {
    read: HashSet<String>,
    changed: bool,
}

fn covered_from(page: &MessagesPage) -> Option<DateTime<Utc>> {
    page.covered_from_ms
        .and_then(DateTime::from_timestamp_millis)
}

/// Moves the paging state after a read of the newest page, whose newest message is `newest`.
/// `prior_newest` is the newest stored message before it: only a cache without `newest_seen`
/// needs it, as a message sent from here is stored without the ones before it being read.
pub(crate) fn note_newest_page(
    state: &mut SyncState,
    page: &MessagesPage,
    newest: Option<DateTime<Utc>>,
    prior_newest: Option<DateTime<Utc>>,
) {
    let covered = covered_from(page);
    let known = state.newest_seen.or(prior_newest);
    let gap = page.next_url.is_some()
        && matches!((covered, known), (Some(covered), Some(known)) if covered > known);
    let first_read = state.older_cursor.is_none() && state.oldest_loaded.is_none();
    if first_read || gap {
        state.older_cursor = page.next_url.clone();
        state.has_more = page.next_url.is_some();
    }
    // After a gap, stored messages before it show again once older pages reach them. A cache
    // from before paging has no boundary and keeps showing all of its messages. Neither has a page
    // that holds the whole chat: a reaction moves an old message past `covered`, and with no older
    // page to read it would stay hidden.
    if gap || (first_read && known.is_none() && state.has_more) {
        state.oldest_loaded = covered.or(state.oldest_loaded);
    }
    state.newest_seen = state.newest_seen.max(newest);
}

/// Moves the paging state after a read of the older page at `cursor`. `oldest` is the oldest
/// message stored now. A sync that moved the cursor meanwhile wins.
fn note_older_page(
    state: &mut SyncState,
    page: &MessagesPage,
    cursor: Option<&str>,
    oldest: Option<DateTime<Utc>>,
) {
    if state.older_cursor.as_deref() != cursor {
        return;
    }
    state.older_cursor = page.next_url.clone();
    state.has_more = page.next_url.is_some();
    state.oldest_loaded = if state.has_more {
        let boundary = state.oldest_loaded.or(oldest);
        boundary.into_iter().chain(covered_from(page)).min()
    } else {
        state.oldest_loaded.into_iter().chain(oldest).min()
    };
}

async fn verify_older_history_owner(store: &Store, session: &Session) -> teams_core::Result<bool> {
    let nonempty = |value: Option<String>| {
        value
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
    };
    let expected_account = nonempty(store.meta(PERSONAL_CACHE_ACCOUNT)?);
    let expected_user =
        nonempty(store.meta(PERSONAL_CACHE_USER)?).or(nonempty(store.meta(META_USER_ID)?));
    if expected_account.is_none() && expected_user.is_none() {
        return Err(teams_core::Error::Folders(
            "personal cache owner is not verified yet".to_owned(),
        ));
    }
    if let Some(account) = expected_account.as_deref() {
        match check_personal_session(&Default::default(), session, Some(account)).await {
            PersonalAccountCheck::Match => {}
            PersonalAccountCheck::Mismatch => return Ok(false),
            PersonalAccountCheck::Unverified => {
                return Err(teams_core::Error::Folders(
                    "personal account could not be verified yet".to_owned(),
                ));
            }
        }
    }
    let live_user = if expected_account.is_none() {
        // Teams-user-ID-only caches must verify the live user on the current session instead of
        // trusting a persisted `personal.user.live` value from an earlier connection, and must
        // retry discovery if startup probes failed.
        match probe_personal_user_id(session).await {
            Some(user) => {
                let _ = store.set_meta(PERSONAL_CACHE_USER_LIVE, &user);
                Some(user)
            }
            None => {
                return Err(teams_core::Error::Folders(
                    "personal user identity could not be verified yet".to_owned(),
                ));
            }
        }
    } else {
        match nonempty(store.meta(PERSONAL_CACHE_USER_LIVE)?) {
            Some(user) => Some(user),
            None => probe_personal_user_id(session).await.inspect(|user| {
                let _ = store.set_meta(PERSONAL_CACHE_USER_LIVE, user);
            }),
        }
    };
    if let (Some(expected), Some(live)) = (expected_user.as_deref(), live_user.as_deref()) {
        if expected != live {
            return Ok(false);
        }
    } else if expected_account.is_none() {
        return Err(teams_core::Error::Folders(
            "personal user identity could not be verified yet".to_owned(),
        ));
    }
    Ok(true)
}

/// Loads one older page of messages for a personal chat on demand when the user scrolls up,
/// storing the fetched messages in SQLite so future opens are served from cache.
pub async fn load_older_personal(
    session: Session,
    store: Arc<Store>,
    conversation_id: String,
) -> teams_core::Result<Vec<store::MessageRecord>> {
    if !verify_older_history_owner(&store, &session).await? {
        return Ok(Vec::new());
    }
    let existing_state = store.sync_state(&conversation_id)?;
    if let Some(state) = &existing_state
        && !state.has_more
        && state.older_cursor.is_none()
    {
        return Ok(Vec::new());
    }
    let cursor = existing_state
        .as_ref()
        .and_then(|state| state.older_cursor.clone());
    let previously_oldest = existing_state
        .as_ref()
        .and_then(|state| state.oldest_loaded);
    let transport = PersonalCookieTransport::new(&session);
    let page = fetch_messages_page(&transport, &conversation_id, cursor.as_deref()).await?;
    if !verify_older_history_owner(&store, &session).await? {
        return Ok(Vec::new());
    }
    let mut records: Vec<_> = page
        .messages
        .iter()
        .filter_map(|native| {
            let graph = graph_message(&conversation_id, native)?;
            message_record(&conversation_id, &graph)
        })
        .collect();
    // The service still lists the messages of a removed history. They say nothing about where
    // this page ends either: one changed lately can come before newer messages.
    if let Some(until) = store.history_cleared_until(&conversation_id)? {
        records.retain(|record| record.created_at.timestamp_millis() > until);
    }
    let oldest = records.iter().map(|record| record.created_at).min();
    store.upsert_messages_with_sync_state(
        &conversation_id,
        &records,
        true,
        |state, _prior_newest, prior_oldest| {
            let oldest = prior_oldest.into_iter().chain(oldest).min();
            note_older_page(state, &page, cursor.as_deref(), oldest);
        },
    )?;
    // When seeding cursor for an already-cached chat, return only newly-discovered older records
    // (or the batch if we had no prior oldest timestamp) so the spinner stops immediately.
    if cursor.is_none()
        && let Some(previously_oldest) = previously_oldest
    {
        return Ok(records
            .into_iter()
            .filter(|record| record.created_at < previously_oldest)
            .collect());
    }
    Ok(records)
}

/// Backfills `last_message_preview` / `last_message_deleted` from the newest stored message
/// for personal chats whose list row arrived with no preview (such as voice notes or deleted
/// messages). Returns `true` when any chat row changed.
fn backfill_missing_previews(store: &Store, pending: &HashSet<String>) -> bool {
    let Ok(chats) = store.recent_chats(TRACKED_CHATS) else {
        return false;
    };
    let mut updated = Vec::new();
    for mut chat in chats.into_iter().filter(|chat| !pending.contains(&chat.id)) {
        let Ok(messages) = store.messages(&chat.id, None, 1) else {
            continue;
        };
        let Some(latest) = messages.first() else {
            continue;
        };
        if let Some(chat_at) = chat.last_message_at
            && latest.created_at < chat_at
        {
            continue;
        }
        if latest.deleted {
            if !chat.last_message_deleted {
                chat.last_message_deleted = true;
                chat.last_message_preview = None;
                chat.preview_at = Some(latest.created_at);
                updated.push(chat);
            }
            continue;
        }
        if !chat.last_message_deleted
            && chat
                .last_message_preview
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty())
        {
            continue;
        }
        if chat.last_message_deleted
            && chat
                .last_message_at
                .is_some_and(|chat_at| latest.created_at <= chat_at)
        {
            continue;
        }
        chat.last_message_deleted = false;
        let preview = teams_core::preview_text(&latest.body_html)
            .filter(|text| !text.trim().is_empty())
            .or_else(|| {
                let files = teams_core::files(latest);
                if files
                    .iter()
                    .any(|file| file.kind == teams_core::FileKind::Image)
                {
                    Some(teams_core::IMAGE_PREVIEW.to_owned())
                } else if !files.is_empty() {
                    Some(teams_core::FILE_PREVIEW.to_owned())
                } else {
                    None
                }
            })
            .or_else(|| {
                latest
                    .attachments_json
                    .contains("application/vnd.microsoft.card.audio")
                    .then(|| teams_core::AUDIO_PREVIEW.to_owned())
            });
        if let Some(preview) = preview {
            chat.last_message_preview = Some(preview);
            chat.last_message_sender_id = latest.sender_id.clone();
            chat.last_message_sender_name = latest.sender_name.clone();
            chat.preview_at = Some(latest.created_at);
            updated.push(chat);
        }
    }
    !updated.is_empty() && store.upsert_chats(&updated).is_ok()
}

/// Keeps the delta token returned by CSA so the next pass asks only for changes.
fn remember_sync_token(store: &Store, updates: &Value) {
    if let Some(token) = sync_token_from_updates(updates) {
        let _ = store.set_meta(META_CSA_SYNC_TOKEN, &token);
    }
}

/// Records which Microsoft account this personal cache belongs to. A different account signing
/// into the same local slot leaves the previous owner in place, so its queued sends are not
/// replayed under the new session.
async fn remember_personal_cache_account(store: &Store, session: &Session, expected: Option<&str>) {
    let live = session
        .personal_sign_in()
        .await
        .ok()
        .and_then(|sign_in| session::ready_personal_account(&sign_in));
    let live_account = live
        .as_deref()
        .or(expected)
        .map(str::trim)
        .filter(|account| !account.is_empty());
    let live_user = probe_personal_user_id(session).await;
    if live_user.is_none() {
        // Clear any previous connection's live user id so a failed probe cannot authorize
        // later writes using stale identity metadata.
        let _ = store.set_meta(PERSONAL_CACHE_USER_LIVE, "");
    }
    remember_login_hint(store, live_account, live_user.as_deref());
    bind_personal_cache_identity(store, live_account, live_user.as_deref());
}

/// Learns the signed-in Teams user before sync can overwrite the cache's previous `me_user_id`.
async fn probe_personal_user_id(session: &Session) -> Option<String> {
    let transport = PersonalCookieTransport::new(session);
    let updates = fetch_updates(&transport, None).await.ok()?;
    user_id_from_updates(&updates)
}

fn user_id_from_updates(updates: &Value) -> Option<String> {
    if let Some(users) = updates.get("users").and_then(Value::as_array) {
        let me = users.iter().find(|user| {
            user.get("isMe").and_then(Value::as_bool) == Some(true)
                || user.get("isCurrentUser").and_then(Value::as_bool) == Some(true)
        });
        if let Some(mri) = me
            .and_then(|user| user.get("mri").or_else(|| user.get("id")))
            .and_then(Value::as_str)
        {
            let id = chatsvc::graph_events::user_id(mri);
            if !id.is_empty() {
                return Some(id.to_owned());
            }
        }
    }
    let chats = updates.get("chats").and_then(Value::as_array)?;
    for chat in chats {
        if chat.get("isLastMessageFromMe").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let from = chat
            .pointer("/lastMessage/from")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|from| !from.is_empty())?;
        let id = mri_user_id(from);
        if !id.is_empty() {
            return Some(id);
        }
    }
    None
}

fn meta_text(store: &Store, key: &str) -> Option<String> {
    store
        .meta(key)
        .ok()
        .flatten()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// Whether the personal sign-in kept beside this cache is known to be `typed`. `None` when nobody
/// has signed in there: the owner alone can be an email that was only typed.
pub(crate) fn kept_sign_in_is(store: &Store, typed: &str) -> Option<bool> {
    let live = meta_text(store, PERSONAL_CACHE_ACCOUNT_LIVE);
    if live.is_none() && meta_text(store, META_USER_ID).is_none() {
        return None;
    }
    let account = live.or_else(|| meta_text(store, PERSONAL_CACHE_ACCOUNT));
    Some(account.is_some_and(|account| session::personal_accounts_match(&account, typed)))
}

/// The account a personal start signs in: the handoff name, else the one the profile was last
/// signed in with. The typed email counts only until somebody has signed in: that sign-in may have
/// ended in another account. `None` for a work start.
pub fn login_hint(store: &Store, context: &AccountContext) -> Option<String> {
    if context.context != TeamsContext::Personal {
        return None;
    }
    let handoff = context.personal_account.as_deref().map(str::trim);
    if let Some(account) = handoff.filter(|account| account.contains('@')) {
        return Some(account.to_owned());
    }
    if let Some(kept) = kept_login_hint(store) {
        return kept.account.filter(|account| account.contains('@'));
    }
    let signed_in_before = [
        PERSONAL_CACHE_ACCOUNT_LIVE,
        PERSONAL_CACHE_USER_LIVE,
        META_USER_ID,
    ]
    .iter()
    .any(|key| meta_text(store, key).is_some());
    (!signed_in_before)
        .then(|| context.typed_email().map(str::to_owned))
        .flatten()
}

/// The account the next start names to Microsoft and the Teams user it was seen with, in one
/// entry so that a failed write cannot give the name to another user.
#[derive(Default, Serialize, Deserialize)]
struct KeptLoginHint {
    account: Option<String>,
    user: Option<String>,
}

/// A cache from before the name had its own entry counts while its last account and user are the
/// ones that own it.
fn kept_login_hint(store: &Store) -> Option<KeptLoginHint> {
    if let Some(kept) = meta_text(store, PERSONAL_LOGIN_HINT) {
        return Some(serde_json::from_str(&kept).unwrap_or_default());
    }
    let account = meta_text(store, PERSONAL_CACHE_ACCOUNT_LIVE)?;
    let user = meta_text(store, PERSONAL_CACHE_USER_LIVE)?;
    let owner = meta_text(store, PERSONAL_CACHE_ACCOUNT)?;
    let owned = session::personal_accounts_match(&owner, &account)
        && meta_text(store, PERSONAL_CACHE_USER)? == user;
    owned.then_some(KeptLoginHint {
        account: Some(account),
        user: Some(user),
    })
}

/// Keeps the name for the next start. A page that names nobody keeps the earlier name only for
/// the same Teams user, and a page where nobody is signed in changes nothing.
fn remember_login_hint(store: &Store, live_account: Option<&str>, live_user: Option<&str>) {
    let kept = kept_login_hint(store).unwrap_or_default();
    let user = match (live_account, live_user) {
        (None, None) => return,
        (None, Some(user)) if kept.user.as_deref() == Some(user) => return,
        (_, Some(user)) => Some(user.to_owned()),
        (Some(account), None) => kept.user.filter(|_| {
            kept.account
                .is_some_and(|kept| session::personal_accounts_match(&kept, account))
        }),
    };
    let account = live_account.map(str::to_owned);
    if let Ok(entry) = serde_json::to_string(&KeptLoginHint { account, user }) {
        let _ = store.set_meta(PERSONAL_LOGIN_HINT, &entry);
    }
}

/// Binds the cache to the session that owns it. A cache that already names another user keeps
/// that owner, even when the previous account name was never saved.
pub(crate) fn bind_personal_cache_identity(
    store: &Store,
    live_account: Option<&str>,
    live_user: Option<&str>,
) {
    if let Some(account) = live_account {
        let _ = store.set_meta(PERSONAL_CACHE_ACCOUNT_LIVE, account);
    }
    if let Some(user) = live_user {
        let _ = store.set_meta(PERSONAL_CACHE_USER_LIVE, user);
    }
    if meta_text(store, PERSONAL_CACHE_USER).is_none()
        && let Some(cached) = meta_text(store, META_USER_ID)
    {
        let _ = store.set_meta(PERSONAL_CACHE_USER, &cached);
    }
    let stored_user = meta_text(store, PERSONAL_CACHE_USER);
    let stored_account = meta_text(store, PERSONAL_CACHE_ACCOUNT);
    if stored_user
        .as_deref()
        .zip(live_user)
        .is_some_and(|(stored, live)| stored != live)
    {
        return;
    }
    if stored_account.as_deref().is_some_and(|stored| {
        live_account.is_some_and(|live| !session::personal_accounts_match(stored, live))
    }) {
        return;
    }
    if stored_user.is_none()
        && let Some(user) = live_user
    {
        let _ = store.set_meta(PERSONAL_CACHE_USER, user);
    }
    if stored_account.is_none()
        && let Some(account) = live_account
    {
        let _ = store.set_meta(PERSONAL_CACHE_ACCOUNT, account);
    }
}

/// Whether queued personal sends belong to the session that is about to replay them.
pub(crate) fn personal_cache_belongs_to_session(
    stored_account: Option<&str>,
    stored_user: Option<&str>,
    cached_user: Option<&str>,
    expected_account: Option<&str>,
    live_account: Option<&str>,
    live_user: Option<&str>,
) -> bool {
    let nonempty = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let stored_account = nonempty(stored_account);
    let stored_user = nonempty(stored_user).or_else(|| nonempty(cached_user));
    let expected_account = nonempty(expected_account);
    let live_account = nonempty(live_account);
    let live_user = nonempty(live_user);
    if let Some(stored) = stored_account.as_deref() {
        let current = expected_account.as_deref().or(live_account.as_deref());
        if current.is_some_and(|current| !session::personal_accounts_match(stored, current)) {
            return false;
        }
    }
    match (stored_user.as_deref(), live_user.as_deref()) {
        (Some(stored), Some(live)) => stored == live,
        (Some(_), None) => false,
        (None, _) => true,
    }
}

/// Keeps the previous owner on a cache that has not recorded one yet, before a handoff saves a
/// different account name.
pub(crate) fn remember_cache_account_if_missing(store: &Store, account: &str) {
    let account = account.trim();
    if account.is_empty() {
        return;
    }
    let missing = store
        .meta(PERSONAL_CACHE_ACCOUNT)
        .ok()
        .flatten()
        .is_none_or(|stored| stored.trim().is_empty());
    if missing {
        let _ = store.set_meta(PERSONAL_CACHE_ACCOUNT, account);
    }
}

fn remember_me(store: &Store, updates: &Value) {
    if let Some(tenant) = updates
        .pointer("/metadata/tenantId")
        .or_else(|| updates.get("tenantId"))
        .and_then(Value::as_str)
    {
        let _ = store.set_meta(META_TENANT_ID, tenant);
    }
    let Some(users) = updates.get("users").and_then(Value::as_array) else {
        return;
    };
    let me = users
        .iter()
        .find(|user| {
            user.get("isMe").and_then(Value::as_bool) == Some(true)
                || user.get("isCurrentUser").and_then(Value::as_bool) == Some(true)
        })
        .or_else(|| users.first());
    let Some(me) = me else {
        return;
    };
    if let Some(mri) = me
        .get("mri")
        .or_else(|| me.get("id"))
        .and_then(Value::as_str)
    {
        let id = chatsvc::graph_events::user_id(mri);
        if !id.is_empty() {
            let _ = store.set_meta(META_USER_ID, id);
        }
    }
    if let Some(name) = me
        .get("displayName")
        .or_else(|| me.get("friendlyName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        let _ = store.set_meta(META_DISPLAY_NAME, name);
    }
}

/// Personal CSA often omits `users[]`. A chat flagged `isLastMessageFromMe` still names us.
fn infer_me_from_chats(store: &Store, updates: &Value) {
    if store
        .meta(META_USER_ID)
        .ok()
        .flatten()
        .is_some_and(|id| !id.is_empty())
    {
        return;
    }
    let Some(chats) = updates.get("chats").and_then(Value::as_array) else {
        return;
    };
    for chat in chats {
        if chat.get("isLastMessageFromMe").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let Some(from) = chat
            .pointer("/lastMessage/from")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|from| !from.is_empty())
        else {
            continue;
        };
        let id = mri_user_id(from);
        if id.is_empty() {
            continue;
        }
        let _ = store.set_meta(META_USER_ID, &id);
        if let Some(name) = chat
            .pointer("/lastMessage/imDisplayName")
            .or_else(|| chat.pointer("/lastMessage/imdisplayname"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            let _ = store.set_meta(META_DISPLAY_NAME, name);
        }
        return;
    }
}

/// CSA members usually have no friendlyName; lastMessage and users still name people.
fn name_hints_from_updates(updates: &Value) -> HashMap<String, String> {
    let mut names = HashMap::new();
    if let Some(users) = updates.get("users").and_then(Value::as_array) {
        for user in users {
            let Some(id) = user
                .get("mri")
                .or_else(|| user.get("id"))
                .and_then(Value::as_str)
                .map(member_id)
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            if let Some(name) = user
                .get("displayName")
                .or_else(|| user.get("friendlyName"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                names.insert(id, name.to_owned());
            }
        }
    }
    if let Some(chats) = updates.get("chats").and_then(Value::as_array) {
        for chat in chats {
            let Some(from) = chat
                .pointer("/lastMessage/from")
                .and_then(Value::as_str)
                .map(member_id)
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            if let Some(name) = chat
                .pointer("/lastMessage/imDisplayName")
                .or_else(|| chat.pointer("/lastMessage/imdisplayname"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                names.entry(from).or_insert_with(|| name.to_owned());
            }
        }
    }
    names
}

/// The id a member of a chat has: a bot keeps its `28:`.
fn member_id(mri_or_url: &str) -> String {
    let mri = mri_or_url.rsplit('/').next().unwrap_or(mri_or_url);
    if store::is_bot_id(mri) {
        mri.to_owned()
    } else {
        mri_user_id(mri)
    }
}

fn mri_user_id(mri_or_url: &str) -> String {
    let mri = mri_or_url.rsplit('/').next().unwrap_or(mri_or_url);
    chatsvc::graph_events::user_id(mri).to_owned()
}

/// The listing names only a few people. Without the names known already, every pass would put
/// "Unknown User" back over them.
fn add_known_names(
    store: &Store,
    profile_names: &HashMap<String, Option<String>>,
    names: &mut HashMap<String, String>,
) {
    for member in store
        .recent_chats(TRACKED_CHATS)
        .unwrap_or_default()
        .into_iter()
        .flat_map(|chat| chat.members)
        .filter(|member| !is_placeholder_name(&member.display_name))
    {
        if let Some(id) = member.user_id {
            names.entry(id).or_insert(member.display_name);
        }
    }
    for (id, name) in profile_names {
        if let Some(name) = name {
            names.entry(id.clone()).or_insert_with(|| name.clone());
        }
    }
}

/// Collects non-bot member IDs whose stored display name is still a placeholder and that
/// neither message history, `cached`, nor an active retry cooldown currently covers.
fn unresolved_member_ids(
    store: &Store,
    cached: &HashMap<String, Option<String>>,
    retry_after: &HashMap<String, Instant>,
    now: Instant,
    limit: usize,
) -> Vec<String> {
    let Ok(chats) = store.recent_chats(TRACKED_CHATS) else {
        return Vec::new();
    };
    let mut wanted: Vec<String> = chats
        .iter()
        .flat_map(|chat| chat.members.iter())
        .filter(|member| is_placeholder_name(&member.display_name))
        .filter_map(|member| member.user_id.as_deref())
        .filter(|id| !id.is_empty() && !store::is_bot_id(id))
        .flat_map(|id| [id.to_owned(), mri_user_id(id)])
        .collect();
    wanted.sort();
    wanted.dedup();
    let message_names = store.display_names(&wanted).unwrap_or_default();
    let mut ids: Vec<String> = chats
        .iter()
        .flat_map(|chat| chat.members.iter())
        .filter(|member| is_placeholder_name(&member.display_name))
        .filter_map(|member| member.user_id.as_deref())
        .filter(|id| !id.is_empty() && !store::is_bot_id(id))
        .map(mri_user_id)
        .collect();
    ids.sort();
    ids.dedup();
    ids.into_iter()
        .filter(|id| {
            !message_names.contains_key(id)
                && !cached.contains_key(id)
                && retry_after.get(id).is_none_or(|until| now >= *until)
        })
        .take(limit)
        .collect()
}

/// Runs profile lookups off the `sync_once` critical path (at most one batch in flight).
/// Stores only resolved names into `profile_cache` and marks `dirty`; `sync_once` owns all
/// `upsert_chats` writes so background lookups can never overwrite newer chat state.
/// `session` has a page queue of its own, see [`Beside`].
fn spawn_profile_name_resolution(
    session: &Session,
    store: &Arc<Store>,
    profile_cache: Arc<Mutex<ProfileNameCache>>,
) {
    let missing = {
        let mut cache = profile_cache.lock().expect("profile cache lock");
        if cache.in_flight {
            return;
        }
        let missing = unresolved_member_ids(
            store,
            &cache.names,
            &cache.retry_after,
            Instant::now(),
            MAX_PROFILE_NAME_LOOKUPS,
        );
        if missing.is_empty() {
            return;
        }
        cache.in_flight = true;
        missing
    };
    let profile_session = session.clone();
    tokio::spawn(async move {
        let _guard = InFlightGuard(profile_cache.clone());
        for user_id in missing {
            let key = mri_user_id(&user_id);
            match chatsvc::personal::fetch_display_name(&profile_session, &user_id).await {
                Ok(Some(name)) if !is_placeholder_name(&name) => {
                    let mut cache = profile_cache.lock().expect("profile cache lock");
                    cache.retry_after.remove(&key);
                    cache.names.insert(key, Some(name));
                    cache.dirty = true;
                }
                Ok(_) => {
                    let mut cache = profile_cache.lock().expect("profile cache lock");
                    cache.retry_after.remove(&key);
                    cache.names.insert(key, None);
                }
                Err(error) => {
                    log::debug!("personal profile name lookup failed: {error}");
                    let mut cache = profile_cache.lock().expect("profile cache lock");
                    cache
                        .retry_after
                        .insert(key, Instant::now() + PROFILE_RETRY_COOLDOWN);
                }
            }
        }
    });
}

/// CSA members ship without names; message `imdisplayname` fills them after the first fetch.
#[cfg(test)]
fn enrich_titles_from_messages(store: &Store, my_user_id: &str) -> bool {
    enrich_titles_from_messages_with_profiles(store, my_user_id, &HashMap::new())
}

/// Fills placeholder member names from stored message `imdisplayname` values, falling back to
/// `profile_names` fetched from the middle-tier profile endpoint.
fn enrich_titles_from_messages_with_profiles(
    store: &Store,
    my_user_id: &str,
    profile_names: &HashMap<String, Option<String>>,
) -> bool {
    let Ok(chats) = store.recent_chats(TRACKED_CHATS) else {
        return false;
    };
    // One lookup for every member instead of one query per chat.
    let mut wanted: Vec<String> = chats
        .iter()
        .flat_map(|chat| {
            (chat.members.iter().chain(&chat.bots))
                .filter_map(|member| member.user_id.as_deref())
                .flat_map(|id| [id.to_owned(), mri_user_id(id)])
        })
        .collect();
    wanted.sort();
    wanted.dedup();
    let names = store.display_names(&wanted).unwrap_or_default();
    let mut updated = Vec::new();
    for mut chat in chats {
        let mut members_changed = false;
        for member in chat.members.iter_mut().chain(&mut chat.bots) {
            let Some(id) = member.user_id.as_deref() else {
                continue;
            };
            if !is_placeholder_name(&member.display_name) {
                continue;
            }
            let bare_id = mri_user_id(id);
            let resolved = names
                .get(id)
                .or_else(|| names.get(&bare_id))
                .or_else(|| profile_names.get(id).and_then(Option::as_ref))
                .or_else(|| profile_names.get(&bare_id).and_then(Option::as_ref));
            if let Some(name) = resolved {
                member.display_name = name.clone();
                members_changed = true;
            }
        }
        // If a 1:1 chat already has a real title (for example from CSA), copy it onto the
        // single unnamed peer so Suggested people and profile cards stop showing «Unknown User».
        let trimmed_title = chat.title.trim();
        if chat.kind.eq_ignore_ascii_case("oneOnOne")
            && !is_placeholder_name(trimmed_title)
            && trimmed_title != "(only you)"
        {
            let other_indices: Vec<usize> = chat
                .members
                .iter()
                .enumerate()
                .filter(|(_, member)| member.user_id.as_deref() != Some(my_user_id))
                .map(|(index, _)| index)
                .collect();
            if let [only] = other_indices.as_slice()
                && is_placeholder_name(&chat.members[*only].display_name)
            {
                chat.members[*only].display_name = trimmed_title.to_owned();
                members_changed = true;
            }
        }
        let others: Vec<&MemberRecord> = chat
            .members
            .iter()
            .filter(|member| member.user_id.as_deref() != Some(my_user_id))
            .collect();
        let member_summary = others
            .iter()
            .map(|member| member.display_name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let retitle = needs_member_title(&chat.title, &chat.kind);
        let title = if retitle {
            if others.is_empty() {
                if chat.id == chatsvc::personal::NOTES_CONVERSATION_ID {
                    let me = my_display_name(store);
                    let me = me.trim();
                    if !is_placeholder_name(me) {
                        format!("{me} (You)")
                    } else {
                        "(only you)".to_owned()
                    }
                } else {
                    "(only you)".to_owned()
                }
            } else if others
                .iter()
                .all(|member| is_placeholder_name(&member.display_name))
            {
                // upsert_chats keeps a prior title when the new one is exactly «Unknown User»;
                // clear so display_title falls back to member_summary after filtering «me».
                String::new()
            } else {
                member_summary.clone()
            }
        } else {
            chat.title.clone()
        };
        if !members_changed && title == chat.title && member_summary == chat.member_summary {
            continue;
        }
        chat.title = title;
        chat.member_summary = member_summary;
        updated.push(chat);
    }
    if updated.is_empty() {
        return false;
    }
    store.upsert_chats(&updated).is_ok()
}

fn same_millis(left: Option<chrono::DateTime<Utc>>, right: Option<chrono::DateTime<Utc>>) -> bool {
    left.map(|time| time.timestamp_millis()) == right.map(|time| time.timestamp_millis())
}

/// One read of the chat table per pass. The sync asks about every chat it receives, and a
/// query per chat every eight seconds is wasted work on a laptop. Chats outside the
/// snapshot (a long history) still fall back to a single indexed read.
struct StoredChats(HashMap<String, store::ChatRecord>);

impl StoredChats {
    fn load(store: &Store) -> Self {
        let chats = store.recent_chats(TRACKED_CHATS).unwrap_or_default();
        StoredChats(
            chats
                .into_iter()
                .map(|chat| (chat.id.clone(), chat))
                .collect(),
        )
    }

    fn get(&self, store: &Store, chat_id: &str) -> Option<store::ChatRecord> {
        match self.0.get(chat_id) {
            Some(chat) => Some(chat.clone()),
            None => store.chat(chat_id).ok().flatten(),
        }
    }
}

/// Personal CSA carries no read viewpoint, so [`chat_record`] falls back to «unread when the
/// last message is not mine» and every viewed chat would flip back on the next pass. A local
/// read marker that already covers the last message keeps the chat read; a newer message
/// moves `last_message_at` past the marker, so the chat goes unread again.
fn keep_local_read(stored: Option<&store::ChatRecord>, chat: &mut store::ChatRecord) {
    // An explicit server bookmark ("Mark as unread") overrides the local read fallback.
    if chat.marked_unread {
        return;
    }
    let Some(local_read) = stored.and_then(|stored| stored.last_read_at) else {
        return;
    };
    if chat.last_message_at.is_some_and(|at| at > local_read) {
        return;
    }
    chat.unread = false;
    chat.last_read_at = Some(
        chat.last_read_at
            .map_or(local_read, |server| server.max(local_read)),
    );
}

/// True when this chat has no stored copy, its last-message fingerprint changed, or the
/// store has the chat row but no messages yet.
fn chat_needs_messages(
    stored: Option<&store::ChatRecord>,
    store: &Store,
    incoming: &store::ChatRecord,
) -> bool {
    let Some(stored) = stored else {
        return true;
    };
    if stored.last_message_preview != incoming.last_message_preview
        || stored.last_message_deleted != incoming.last_message_deleted
        || !same_millis(stored.last_message_at, incoming.last_message_at)
    {
        return true;
    }
    store
        .messages(&incoming.id, None, 1)
        .map(|rows| rows.is_empty())
        .unwrap_or(true)
}

fn is_placeholder_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.is_empty() || trimmed == "?" || trimmed == UNKNOWN_USER_NAME
}

fn needs_member_title(title: &str, kind: &str) -> bool {
    kind.eq_ignore_ascii_case("oneOnOne")
        || title == UNKNOWN_USER_NAME
        || title == "(only you)"
        || title.split(", ").any(|part| part == UNKNOWN_USER_NAME)
}

fn folder_records_from_folders(folders: &Folders) -> Vec<FolderRecord> {
    folders.folders.iter().map(folder_record).collect()
}

fn folder_record(folder: &Folder) -> FolderRecord {
    let kind = match folder.kind {
        FolderKind::Favorites => "Favorites",
        FolderKind::UserCreated => "UserCreated",
        FolderKind::Recent => "RecentChats",
        FolderKind::Meeting => "MeetingChats",
        FolderKind::Muted => "MutedChats",
    };
    FolderRecord {
        id: folder.id.clone(),
        name: folder.name.clone(),
        kind: kind.to_owned(),
        expanded: folder.expanded,
        sort_type: folder.sort_type.clone(),
        unread_only: folder.unread_only,
        conversation_ids: folder.conversation_ids.clone(),
        emoji: folder.emoji.clone(),
    }
}

fn store_personal_folders(store: &Store, folders: &Folders) -> bool {
    let previous = store.folders().ok();
    let expanded_by_id: HashMap<&str, bool> = previous
        .iter()
        .flatten()
        .map(|folder| (folder.id.as_str(), folder.expanded))
        .collect();
    let mut records = folder_records_from_folders(folders);
    // Match existing local toggles before comparing so unchanged folders skip the write.
    for record in &mut records {
        if let Some(&expanded) = expanded_by_id.get(record.id.as_str()) {
            record.expanded = expanded;
        }
    }
    if previous.as_ref() == Some(&records) {
        return false;
    }
    if let Err(error) = store.replace_folders_preserving_expanded(&records) {
        log::warn!("personal folders: store update failed: {error}");
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use store::{ChatRecord, MemberRecord, MessageRecord};

    use super::*;

    #[test]
    fn the_typed_email_names_the_personal_sign_in_until_somebody_has_signed_in() {
        let store = Store::open_in_memory().unwrap();
        let mut context = AccountContext {
            context: TeamsContext::Personal,
            account_key: "grace@example.test".to_owned(),
            personal_account: None,
        };
        let hint = |context: &AccountContext| login_hint(&store, context);
        assert_eq!(hint(&context).as_deref(), Some("grace@example.test"));

        remember_login_hint(&store, None, None);
        assert_eq!(hint(&context).as_deref(), Some("grace@example.test"));

        store.set_meta(META_USER_ID, "user-ada").unwrap();
        assert_eq!(hint(&context), None);
        remember_login_hint(&store, Some("ada@example.test"), Some("user-ada"));
        assert_eq!(hint(&context).as_deref(), Some("ada@example.test"));

        context.personal_account = Some(" joan@example.test ".to_owned());
        assert_eq!(hint(&context).as_deref(), Some("joan@example.test"));

        context.context = TeamsContext::Work;
        assert_eq!(hint(&context), None);
    }

    #[test]
    fn a_page_that_names_nobody_keeps_the_name_only_for_the_same_user() {
        let store = Store::open_in_memory().unwrap();
        let context = AccountContext {
            context: TeamsContext::Personal,
            account_key: "grace@example.test".to_owned(),
            personal_account: None,
        };
        remember_login_hint(&store, Some("ada@example.test"), Some("user-ada"));
        remember_login_hint(&store, Some("ada@example.test"), None);
        remember_login_hint(&store, None, Some("user-ada"));
        remember_login_hint(&store, None, None);
        assert_eq!(
            login_hint(&store, &context).as_deref(),
            Some("ada@example.test")
        );

        remember_login_hint(&store, None, Some("user-grace"));
        assert_eq!(login_hint(&store, &context), None);
        remember_login_hint(&store, None, None);
        assert_eq!(login_hint(&store, &context), None);

        // A new account whose user is unknown does not take over the user of the one before.
        remember_login_hint(&store, Some("ada@example.test"), Some("user-ada"));
        remember_login_hint(&store, Some("joan@example.test"), None);
        remember_login_hint(&store, None, Some("user-ada"));
        assert_eq!(login_hint(&store, &context), None);
    }

    #[test]
    fn an_older_cache_names_its_account_while_the_same_user_is_signed_in() {
        let store = Store::open_in_memory().unwrap();
        let context = AccountContext {
            context: TeamsContext::Personal,
            account_key: "grace@example.test".to_owned(),
            personal_account: None,
        };
        let hint = || login_hint(&store, &context);
        store.set_meta(META_USER_ID, "user-ada").unwrap();
        bind_personal_cache_identity(&store, Some("ada@example.test"), Some("user-ada"));
        assert_eq!(hint().as_deref(), Some("ada@example.test"));
        remember_login_hint(&store, None, Some("user-ada"));
        assert_eq!(hint().as_deref(), Some("ada@example.test"));

        bind_personal_cache_identity(&store, None, Some("user-grace"));
        assert_eq!(hint(), None);
        bind_personal_cache_identity(&store, None, Some("user-ada"));
        remember_login_hint(&store, None, Some("user-grace"));
        assert_eq!(hint(), None);
    }

    #[test]
    fn a_personal_start_without_an_email_names_nobody() {
        let store = Store::open_in_memory().unwrap();
        for account_key in ["", "not-a-mail"] {
            let context = AccountContext {
                context: TeamsContext::Personal,
                account_key: account_key.to_owned(),
                personal_account: None,
            };
            assert_eq!(login_hint(&store, &context), None);
        }
    }

    #[test]
    fn a_kept_sign_in_is_known_by_the_account_seen_last() {
        let store = Store::open_in_memory().unwrap();
        let is = |typed| kept_sign_in_is(&store, typed);
        assert_eq!(is("ada@example.test"), None);
        remember_cache_account_if_missing(&store, "adda@example.test");
        assert_eq!(is("adda@example.test"), None, "typed, never signed in");
        // A cache from before the account name was saved, with the owner added on the switch.
        store.set_meta(META_USER_ID, "live:ada").unwrap();
        assert_eq!(is("Adda@example.test"), Some(true));
        assert_eq!(is("ada@example.test"), Some(false));
        store
            .set_meta(PERSONAL_CACHE_ACCOUNT_LIVE, "ada@example.test")
            .unwrap();
        assert_eq!(is("ada@example.test"), Some(true));
        assert_eq!(is("adda@example.test"), Some(false));
    }

    #[test]
    fn a_personal_cache_keeps_the_account_that_already_owns_it() {
        let store = Store::open_in_memory().unwrap();
        remember_cache_account_if_missing(&store, "ada@example.test");
        remember_cache_account_if_missing(&store, "other@example.test");
        assert_eq!(
            store.meta(PERSONAL_CACHE_ACCOUNT).unwrap().as_deref(),
            Some("ada@example.test")
        );
    }

    #[test]
    fn a_foreign_personal_cache_does_not_take_the_new_account() {
        let store = Store::open_in_memory().unwrap();
        store.set_meta(META_USER_ID, "user-ada").unwrap();
        bind_personal_cache_identity(&store, Some("other@example.test"), Some("user-other"));
        assert_eq!(
            store.meta(PERSONAL_CACHE_USER).unwrap().as_deref(),
            Some("user-ada")
        );
        assert_eq!(store.meta(PERSONAL_CACHE_ACCOUNT).unwrap(), None);
        assert!(!personal_cache_belongs_to_session(
            None,
            store.meta(PERSONAL_CACHE_USER).unwrap().as_deref(),
            store.meta(META_USER_ID).unwrap().as_deref(),
            Some("other@example.test"),
            Some("other@example.test"),
            Some("user-other"),
        ));
    }

    #[test]
    fn a_matching_personal_cache_records_the_live_account() {
        let store = Store::open_in_memory().unwrap();
        store.set_meta(META_USER_ID, "user-ada").unwrap();
        bind_personal_cache_identity(&store, Some("ada@example.test"), Some("user-ada"));
        assert_eq!(
            store.meta(PERSONAL_CACHE_ACCOUNT).unwrap().as_deref(),
            Some("ada@example.test")
        );
        assert!(personal_cache_belongs_to_session(
            store.meta(PERSONAL_CACHE_ACCOUNT).unwrap().as_deref(),
            store.meta(PERSONAL_CACHE_USER).unwrap().as_deref(),
            store.meta(META_USER_ID).unwrap().as_deref(),
            Some("ada@example.test"),
            Some("ada@example.test"),
            Some("user-ada"),
        ));
    }

    #[test]
    fn a_listed_departure_still_moves_a_teams_free_chat() {
        let store = Store::open_in_memory().unwrap();
        let at = |hour: u32| format!("2026-12-01T{hour:02}:00:00Z").parse().ok();
        store
            .upsert_chats(&[ChatRecord {
                id: "19:g".to_owned(),
                last_message_at: at(10),
                ..ChatRecord::default()
            }])
            .unwrap();
        let mut chats = vec![ChatRecord {
            id: "19:g".to_owned(),
            last_message_at: at(11),
            keeps_stored_time: true,
            ..ChatRecord::default()
        }];
        listed_departures_move_the_chat(&mut chats);
        store.upsert_chats(&chats).unwrap();
        let chat = store.chat("19:g").unwrap().unwrap();
        assert_eq!(chat.last_message_at, at(11));
        assert_eq!(store.newest_listed_at("19:g").unwrap(), at(11));
    }

    #[test]
    fn members_in_the_chat_list_keep_their_exact_account() {
        remember_listed_mris(&json!({
            "chats": [{"id": "19:a", "members": [{"mri": "8:listed.skype.name"}]}, {"id": "19:b"}]
        }));
        assert_eq!(
            chatsvc::personal::mri_for_user_id("listed.skype.name"),
            "8:listed.skype.name"
        );
    }

    #[test]
    fn only_a_longer_sync_shows_its_progress_and_it_always_ends() {
        let shown = |started: Duration, total: usize| {
            let (events, mut receiver) = EventSender::test_channel();
            let mut report = ProgressReport::new(events, total);
            report.started = Instant::now() - started;
            report.read_one();
            drop(report);
            std::iter::from_fn(|| receiver.try_recv().ok())
                .map(|event| match event {
                    BackendEvent::SyncProgress(progress) => {
                        progress.map(|progress| (progress.done, progress.total))
                    }
                    _ => panic!("another event"),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(shown(Duration::ZERO, 8), []);
        assert_eq!(shown(PROGRESS_AFTER, 1), []);
        assert_eq!(shown(PROGRESS_AFTER, 8), [Some((1, 8)), None]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_wake_from_sleep_starts_the_next_pass_at_once() {
        let (events, mut receiver) = EventSender::test_channel();
        let (sender, mut wakes) = tokio::sync::broadcast::channel(4);
        let sync_wake = tokio::sync::Notify::new();
        let started = tokio::time::Instant::now();
        next_pass_due(&mut wakes, &sync_wake, &events).await;
        assert_eq!(started.elapsed(), SYNC_INTERVAL);
        assert!(receiver.try_recv().is_err());

        sender
            .send(crate::wake::WakeEvent {
                source: crate::wake::WakeSource::Clock,
                gap: None,
            })
            .unwrap();
        next_pass_due(&mut wakes, &sync_wake, &events).await;
        assert_eq!(started.elapsed(), SYNC_INTERVAL);
        assert!(matches!(
            receiver.try_recv(),
            Ok(BackendEvent::MayHaveMissed)
        ));

        // Without a sender it still waits.
        drop(sender);
        next_pass_due(&mut wakes, &sync_wake, &events).await;
        assert_eq!(started.elapsed(), SYNC_INTERVAL * 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_chat_does_not_keep_the_progress_away() {
        let (events, mut receiver) = EventSender::test_channel();
        let mut report = ProgressReport::new(events, 8);
        report.started = Instant::now() - PROGRESS_AFTER;
        report
            .during(tokio::time::sleep(Duration::from_millis(5)))
            .await;
        assert!(matches!(
            receiver.try_recv(),
            Ok(BackendEvent::SyncProgress(Some(SyncProgress {
                done: 0,
                total: 8
            })))
        ));
        report.during(std::future::ready(())).await;
        assert!(receiver.try_recv().is_err());
    }

    #[tokio::test]
    async fn lanes_run_side_by_side_in_order_and_never_more() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (open, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let started = Mutex::new(Vec::new());
        let ids: Vec<String> = (0..10).map(|id| id.to_string()).collect();
        let (open, most, started) = (&open, &most, &started);
        let done: HashSet<String> =
            on_lanes(&[(); LANES], ids.clone(), async move |_, id: String| {
                started.lock().unwrap().push(id.clone());
                most.fetch_max(open.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(5)).await;
                open.fetch_sub(1, Ordering::SeqCst);
                id
            })
            .collect()
            .await;
        assert_eq!(most.load(Ordering::SeqCst), LANES);
        assert_eq!(*started.lock().unwrap(), ids);
        assert_eq!(done.len(), ids.len());
    }

    #[test]
    fn read_rosters_survive_a_restart_and_refused_ones_are_asked_again() {
        let store = Store::open_in_memory().unwrap();
        assert!(saved_rosters(&store).is_empty());
        chatsvc::personal::remember_mri("8:old.skype.ana");
        let member = NativeMember {
            user_id: "old.skype.ana".into(),
            owner: true,
            guest: false,
            name: Some("Ana".into()),
        };
        let thread = json!({"topic": "Trip", "creator": "8:live:ana"});
        let members = [member];
        let read = Roster::new("1".into(), &members, Some(&used_properties(&thread)));
        let rosters = Rosters::from([
            ("19:read".into(), read.clone()),
            (
                "19:refused".into(),
                Roster {
                    refused: true,
                    ..read.clone()
                },
            ),
            ("19:unread".into(), Roster::new("1".into(), &members, None)),
            (
                "19:unversioned".into(),
                Roster::new(String::new(), &members, Some(&json!({}))),
            ),
        ]);
        save_rosters(&store, &rosters);
        let text = store.meta(META_ROSTERS).unwrap().unwrap();
        assert!(text.contains(r#""accounts":["8:old.skype.ana"]"#), "{text}");
        // A new run knows the account from the saved roster alone.
        let other = text.replace("old.skype.ana", "old.skype.bo");
        store.set_meta(META_ROSTERS, &other).unwrap();
        saved_rosters(&store);
        assert_eq!(
            chatsvc::personal::mri_for_user_id("old.skype.bo"),
            "8:old.skype.bo"
        );
        store.set_meta(META_ROSTERS, &text).unwrap();
        let saved = saved_rosters(&store);
        assert_eq!(saved, Rosters::from([("19:read".into(), read)]));
        assert_eq!(saved["19:read"].properties, Some(json!({"topic": "Trip"})));
        store.set_meta(META_ROSTERS, "not json").unwrap();
        assert!(saved_rosters(&store).is_empty());
    }

    #[test]
    fn the_oldest_rosters_are_read_again_a_few_at_a_time() {
        let mut rosters = Rosters::new();
        let mut listed = Vec::new();
        for days in 0..8 {
            let chat_id = format!("19:{days}");
            let mut roster = Roster::new("1".into(), &[], Some(&json!({})));
            roster.read_at = Utc::now() - chrono::Duration::days(days);
            rosters.insert(chat_id.clone(), roster);
            listed.push(json!({ "id": chat_id }));
        }
        let none = HashSet::new();
        let old = old_rosters(&rosters, &listed, &none);
        assert_eq!(
            old,
            HashSet::from(["19:4", "19:5", "19:6", "19:7"].map(str::to_owned))
        );
        assert_eq!(old_rosters(&rosters, &listed[..3], &none).len(), 2);
        assert!(old_rosters(&rosters, &listed[..1], &none).is_empty());
        let from_csa = HashSet::from(["19:7".to_owned()]);
        assert!(!old_rosters(&rosters, &listed, &from_csa).contains("19:7"));
    }

    #[test]
    fn a_chat_that_cannot_be_read_waits_longer_each_time_until_it_changes() {
        let seen: LastMessage = (Some(1), None, false);
        let waits = |times, seconds, newest: &LastMessage| {
            let failure = ReadFailure {
                last_message: seen.clone(),
                times,
                at: Instant::now(),
            };
            failure.waits(newest, Duration::from_secs(seconds))
        };
        assert!(waits(0, 1, &seen));
        assert!(!waits(0, 9, &seen));
        assert!(waits(3, 60, &seen));
        assert!(!waits(40, 60 * 60 + 1, &seen));
        assert!(!waits(3, 1, &(Some(2), None, false)));
    }

    #[test]
    fn a_roster_is_read_again_when_members_name_or_picture_change() {
        let chat = |roster: u64, topic: &str, picture: Option<&str>| json!({"threadProperties": {"rosterVersion": roster, "topic": topic, "picture": picture, "lastSequenceId": roster * 7}});
        let version = roster_version(&chat(1, "Trip", Some("URL@a")));
        assert_eq!(version, roster_version(&chat(1, "Trip", Some("URL@a"))));
        for changed in [
            chat(2, "Trip", Some("URL@a")),
            chat(1, "Trips", Some("URL@a")),
            chat(1, "Trip", None),
        ] {
            assert_ne!(version, roster_version(&changed));
        }
        assert_eq!(
            roster_version(&json!({"threadProperties": {"topic": "x"}})),
            ""
        );
    }

    #[test]
    fn chats_still_to_read_survive_a_restart() {
        let store = Store::open_in_memory().unwrap();
        assert!(chats_to_read(&store).is_empty());
        let waiting = HashSet::from(["19:a".to_owned(), "19:b".to_owned()]);
        set_chats_to_read(&store, &waiting);
        assert_eq!(chats_to_read(&store), waiting);
        set_chats_to_read(&store, &HashSet::new());
        assert!(chats_to_read(&store).is_empty());
    }

    fn at_ms(ms: i64) -> Option<DateTime<Utc>> {
        DateTime::from_timestamp_millis(ms)
    }

    fn page(covered_from_ms: i64, next_url: Option<&str>) -> MessagesPage {
        MessagesPage {
            messages: Vec::new(),
            next_url: next_url.map(str::to_owned),
            covered_from_ms: Some(covered_from_ms),
        }
    }

    #[test]
    fn a_message_sent_from_here_does_not_hide_the_ones_missed_before_it() {
        let mut state = SyncState::default();
        note_newest_page(&mut state, &page(101, Some("below 101")), at_ms(150), None);
        assert_eq!(state.oldest_loaded, at_ms(101));

        // 151 to 201 arrived, 202 was sent from here and stored; the page starts at 153.
        note_newest_page(
            &mut state,
            &page(153, Some("below 153")),
            at_ms(202),
            at_ms(202),
        );
        assert_eq!(state.older_cursor.as_deref(), Some("below 153"));
        assert_eq!(state.oldest_loaded, at_ms(153));
        assert_eq!(state.newest_seen, at_ms(202));

        // The next page reaches what was read before.
        note_older_page(
            &mut state,
            &page(103, Some("below 103")),
            Some("below 153"),
            at_ms(101),
        );
        assert_eq!(state.oldest_loaded, at_ms(103));
        // A page read for a cursor that a sync replaced changes nothing.
        let before = state.clone();
        note_older_page(&mut state, &page(51, None), Some("below 153"), at_ms(1));
        assert_eq!(state, before);
        note_older_page(&mut state, &page(3, None), Some("below 103"), at_ms(1));
        assert_eq!((state.has_more, state.oldest_loaded), (false, at_ms(1)));
    }

    #[test]
    fn a_page_with_the_whole_chat_hides_none_of_its_messages() {
        // Created at 100 and 200; a reaction moved the first one's last change to 300.
        let mut state = SyncState::default();
        note_newest_page(&mut state, &page(200, None), at_ms(200), None);
        assert_eq!((state.oldest_loaded, state.has_more), (None, false));

        // The chat grew past one page: older messages can be read, and none are hidden.
        note_newest_page(
            &mut state,
            &page(150, Some("below 150")),
            at_ms(400),
            at_ms(200),
        );
        assert_eq!((state.oldest_loaded, state.has_more), (None, true));
        assert_eq!(state.older_cursor.as_deref(), Some("below 150"));
    }

    #[test]
    fn a_page_that_reaches_the_known_messages_keeps_the_older_cursor() {
        let mut state = SyncState::default();
        note_newest_page(&mut state, &page(101, Some("below 101")), at_ms(150), None);
        note_newest_page(
            &mut state,
            &page(120, Some("below 120")),
            at_ms(170),
            at_ms(150),
        );
        assert_eq!(state.older_cursor.as_deref(), Some("below 101"));
        assert_eq!(state.oldest_loaded, at_ms(101));

        // A cache from before paging keeps showing its messages.
        let mut upgraded = SyncState::default();
        note_newest_page(
            &mut upgraded,
            &page(120, Some("below 120")),
            at_ms(170),
            at_ms(150),
        );
        assert_eq!(upgraded.oldest_loaded, None);
        assert_eq!(upgraded.older_cursor.as_deref(), Some("below 120"));
    }

    #[tokio::test]
    async fn a_slow_request_holds_up_only_its_own_lane() {
        let lanes = [0, 1, 2, 3];
        let ids: Vec<String> = (0..12).map(|id| id.to_string()).collect();
        let used: Vec<(String, i32)> = on_lanes(&lanes, ids, async |lane, id: String| {
            let wait = if id == "0" { 200 } else { 1 };
            tokio::time::sleep(Duration::from_millis(wait)).await;
            (id, *lane)
        })
        .collect()
        .await;
        let (slow, lane) = used.last().unwrap();
        assert_eq!(slow, "0");
        assert_eq!(used.iter().filter(|(_, used)| used == lane).count(), 1);
    }

    #[test]
    fn a_chat_counts_as_read_until_its_newest_message_changes() {
        let chat = ChatRecord {
            id: "19:a".into(),
            last_message_preview: Some("hi".into()),
            ..Default::default()
        };
        let read = last_message_of(&chat);
        assert_eq!(read, last_message_of(&chat.clone()));
        let edited = ChatRecord {
            last_message_preview: Some("hi!".into()),
            ..chat.clone()
        };
        let newer = ChatRecord {
            last_message_at: Some(Utc::now()),
            ..chat.clone()
        };
        let deleted = ChatRecord {
            last_message_deleted: true,
            ..chat
        };
        for other in [edited, newer, deleted] {
            assert_ne!(read, last_message_of(&other));
        }
    }

    #[test]
    fn remember_me_reads_users_array() {
        let store = Store::open_in_memory().unwrap();
        remember_me(
            &store,
            &json!({
                "users": [{
                    "mri": "8:live:example",
                    "displayName": "Example",
                    "isMe": true
                }],
                "metadata": { "tenantId": "9188040d-6c67-4c5b-b112-36a304b66dad" }
            }),
        );
        assert_eq!(
            store.meta(META_USER_ID).unwrap().as_deref(),
            Some("example")
        );
        assert_eq!(
            store.meta(META_DISPLAY_NAME).unwrap().as_deref(),
            Some("Example")
        );
    }

    #[test]
    fn a_returned_csa_token_is_remembered_and_missing_one_keeps_it() {
        let store = Store::open_in_memory().unwrap();
        remember_sync_token(&store, &json!({"metadata": {"syncToken": "a+b/c="}}));
        assert_eq!(
            store.meta(META_CSA_SYNC_TOKEN).unwrap().as_deref(),
            Some("a+b/c=")
        );
        remember_sync_token(&store, &json!({"metadata": {}}));
        assert_eq!(
            store.meta(META_CSA_SYNC_TOKEN).unwrap().as_deref(),
            Some("a+b/c=")
        );
    }

    #[test]
    fn infer_me_from_last_message_from_me() {
        let store = Store::open_in_memory().unwrap();
        infer_me_from_chats(
            &store,
            &json!({
                "chats": [{
                    "isLastMessageFromMe": true,
                    "lastMessage": {
                        "from": "8:live:joe_10690",
                        "imDisplayName": "Joe Mild"
                    }
                }]
            }),
        );
        assert_eq!(
            store.meta(META_USER_ID).unwrap().as_deref(),
            Some("joe_10690")
        );
        assert_eq!(
            store.meta(META_DISPLAY_NAME).unwrap().as_deref(),
            Some("Joe Mild")
        );
    }

    #[test]
    fn enrich_retitles_one_on_one_from_message_names() {
        let store = Store::open_in_memory().unwrap();
        let _ = store.set_meta(META_USER_ID, "joe_10690");
        store
            .upsert_chats(&[ChatRecord {
                id: "19:uni01_example@thread.v2".into(),
                kind: "oneOnOne".into(),
                title: "Unknown User, Unknown User".into(),
                member_summary: "Unknown User, Unknown User".into(),
                members: vec![
                    MemberRecord {
                        user_id: Some("joe_10690".into()),
                        display_name: UNKNOWN_USER_NAME.into(),
                    },
                    MemberRecord {
                        user_id: Some("peer".into()),
                        display_name: UNKNOWN_USER_NAME.into(),
                    },
                ],
                ..ChatRecord::default()
            }])
            .unwrap();
        store
            .upsert_messages(&[MessageRecord {
                conversation_id: "19:uni01_example@thread.v2".into(),
                message_id: "1".into(),
                sender_id: Some("peer".into()),
                sender_name: Some("Ada Example".into()),
                body_html: "<p>hi</p>".into(),
                created_at: Utc::now(),
                ..MessageRecord::default()
            }])
            .unwrap();
        assert!(enrich_titles_from_messages(&store, "joe_10690"));
        let chat = store.chat("19:uni01_example@thread.v2").unwrap().unwrap();
        assert_eq!(chat.title, "Ada Example");
        assert_eq!(chat.member_summary, "Ada Example");
    }

    #[test]
    fn a_viewed_chat_stays_read_until_a_newer_message_arrives() {
        let store = Store::open_in_memory().unwrap();
        let last_message_at = Utc::now();
        let chat = ChatRecord {
            id: "19:viewed@thread.v2".into(),
            last_message_at: Some(last_message_at),
            ..ChatRecord::default()
        };
        store.upsert_chats(&[chat.clone()]).unwrap();

        // CSA has no viewpoint, so the mapper calls a chat with an incoming last message unread.
        let mut incoming = ChatRecord {
            id: chat.id.clone(),
            last_message_at: Some(last_message_at),
            unread: true,
            ..ChatRecord::default()
        };
        keep_local_read(Some(&chat), &mut incoming);
        assert!(incoming.unread, "nothing read yet");

        store
            .mark_chat_read(&chat.id, last_message_at + chrono::Duration::seconds(5))
            .unwrap();
        let read = store.chat(&chat.id).unwrap().unwrap();
        keep_local_read(Some(&read), &mut incoming);
        assert!(!incoming.unread, "a local read covers the last message");

        let mut newer = incoming.clone();
        newer.last_message_at = Some(last_message_at + chrono::Duration::seconds(30));
        newer.unread = true;
        keep_local_read(Some(&read), &mut newer);
        assert!(newer.unread, "a newer message is unread again");
    }

    #[test]
    fn a_mark_as_unread_from_the_server_is_kept() {
        let conversation = json!({
            "id": "19:marked@thread.v2",
            "properties": {
                "consumptionhorizon": "1734000000000;1734000000000;1",
                "consumptionHorizonBookmark": "1733999999999;1734000005000;1734000000000"
            },
            "threadProperties": {"productThreadType": "Chat", "topic": "Trip"},
            "lastMessage": {
                "id": "1734000000000",
                "messagetype": "Text",
                "content": "hello",
                "from": "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/contacts/8:live:.cid.peer",
                "imdisplayname": "Ada Peer",
                "originalarrivaltime": "2024-12-12T10:40:00.000Z"
            }
        });
        let hints = HashMap::new();
        let record =
            chat_record_from_conversation(&conversation, None, Vec::new(), &hints, "me", None)
                .unwrap();
        assert!(record.marked_unread);
        assert!(record.unread);

        let store = Store::open_in_memory().unwrap();
        let last_message_at = record.last_message_at.unwrap();
        let mut read = record.clone();
        read.unread = false;
        read.marked_unread = false;
        store.upsert_chats(&[read]).unwrap();
        store
            .mark_chat_read(&record.id, last_message_at + chrono::Duration::seconds(5))
            .unwrap();
        let stored_read = store.chat(&record.id).unwrap().unwrap();
        let mut kept = record.clone();
        keep_local_read(Some(&stored_read), &mut kept);
        assert!(kept.marked_unread);
        assert!(kept.unread);

        let csa = ChatRecord {
            id: record.id.clone(),
            last_message_at: record.last_message_at,
            last_read_at: Some(last_message_at),
            unread: false,
            marked_unread: false,
            ..ChatRecord::default()
        };
        let merged = merge_chats(vec![csa], vec![record.clone()]);
        assert_eq!(merged.len(), 1);
        assert!(merged[0].marked_unread);
        assert!(merged[0].unread);
        assert_eq!(merged[0].last_read_at, record.last_read_at);
    }

    #[test]
    fn the_chat_snapshot_answers_known_chats_and_reads_unknown_ones() {
        let store = Store::open_in_memory().unwrap();
        let chat = ChatRecord {
            id: "19:snapshot@thread.v2".into(),
            last_message_at: Some(Utc::now()),
            ..ChatRecord::default()
        };
        store.upsert_chats(&[chat.clone()]).unwrap();
        let snapshot = StoredChats::load(&store);
        assert!(snapshot.get(&store, &chat.id).is_some());
        assert!(snapshot.get(&store, "19:absent@thread.v2").is_none());
    }

    #[test]
    fn unchanged_chat_with_messages_skips_a_refetch() {
        let store = Store::open_in_memory().unwrap();
        let chat = ChatRecord {
            id: "19:steady@thread.v2".into(),
            last_message_at: Some(Utc::now()),
            last_message_preview: Some("hi".into()),
            ..ChatRecord::default()
        };
        store.upsert_chats(&[chat.clone()]).unwrap();
        assert!(chat_needs_messages(None, &store, &chat));
        let known = store.chat(&chat.id).unwrap().unwrap();
        assert!(chat_needs_messages(Some(&known), &store, &chat));
        store
            .upsert_messages(&[MessageRecord {
                conversation_id: chat.id.clone(),
                message_id: "1".into(),
                body_html: "<p>hi</p>".into(),
                created_at: Utc::now(),
                ..MessageRecord::default()
            }])
            .unwrap();
        assert!(!chat_needs_messages(Some(&known), &store, &chat));
        let mut newer = chat.clone();
        newer.last_message_preview = Some("later".into());
        assert!(chat_needs_messages(Some(&known), &store, &newer));
    }

    #[test]
    fn personal_chat_type_keeps_consumer_chats_and_skips_streams_and_channels() {
        assert_eq!(
            personal_chat_type(&json!({"id": "48:notes"}), None),
            Some("oneOnOne")
        );
        assert_eq!(
            personal_chat_type(&json!({"id": "48:notifications"}), None),
            None
        );
        assert_eq!(
            personal_chat_type(&json!({"id": "19:chan@thread.tacv2"}), None),
            None
        );
        assert_eq!(
            personal_chat_type(
                &json!({"id": "19:c@thread.v2", "threadProperties": {"threadType": "topic"}}),
                None,
            ),
            None
        );
        assert_eq!(
            personal_chat_type(
                &json!({"id": "19:uni01_a@thread.v2", "threadProperties": {"productThreadType": "OneToOneChat"}}),
                None,
            ),
            Some("oneOnOne")
        );
        assert_eq!(
            personal_chat_type(
                &json!({"id": "19:uni01_b@thread.v2", "threadProperties": {"memberCount": "2"}}),
                None,
            ),
            Some("oneOnOne")
        );
        assert_eq!(
            personal_chat_type(
                &json!({"id": "19:uni01_c@thread.v2", "threadProperties": {"topic": "Trip", "memberCount": "4"}}),
                None,
            ),
            Some("group")
        );
        assert_eq!(
            personal_chat_type(&json!({"id": "8:live:peer_1"}), None),
            Some("oneOnOne")
        );
    }

    #[test]
    fn personal_thread_members_reads_legacy_skype_and_live_mris() {
        let thread = json!({
            "members": [
                {"id": "8:legacy_handle", "role": "Admin", "friendlyName": "Legacy Me"},
                {"id": "8:live:.cid.abcd1234", "role": "User", "friendlyName": "Ada Peer"},
                {"id": "28:bot-id", "role": "User", "friendlyName": "Helper"}
            ]
        });
        let members = personal_thread_members(&thread);
        assert_eq!(members.len(), 3);
        assert_eq!(members[0].user_id, "legacy_handle");
        assert!(members[0].owner);
        assert_eq!(members[0].name.as_deref(), Some("Legacy Me"));
        assert_eq!(members[1].user_id, ".cid.abcd1234");
        assert_eq!(members[1].name.as_deref(), Some("Ada Peer"));
        assert_eq!(members[2].user_id, "28:bot-id");
        assert!(members[2].is_bot());
        assert_eq!(members[2].name.as_deref(), Some("Helper"));
    }

    #[test]
    fn a_bot_gets_its_name_from_the_latest_message() {
        let hints = name_hints_from_updates(&json!({
            "users": [{"mri": "8:live:ann", "displayName": "Ann"}],
            "chats": [{"lastMessage": {
                "from": "https://x.example/v1/users/ME/contacts/28:helper",
                "imDisplayName": "Helper",
            }}],
        }));
        assert_eq!(hints.get("28:helper").map(String::as_str), Some("Helper"));
        assert!(hints.values().any(|name| name == "Ann"));
    }

    #[test]
    fn a_bot_only_change_counts_as_changed() {
        let stored = ChatRecord {
            id: "19:g@thread.v2".to_owned(),
            kind: "group".to_owned(),
            ..ChatRecord::default()
        };
        assert!(!chat_changed(Some(&stored), &stored.clone()));
        let with_bot = ChatRecord {
            bots: vec![MemberRecord {
                user_id: Some("28:helper".to_owned()),
                display_name: "Helper".to_owned(),
            }],
            ..stored.clone()
        };
        assert!(chat_changed(Some(&stored), &with_bot));
        assert!(chat_changed(Some(&with_bot), &stored));
    }

    #[test]
    fn consumer_chatsvc_conversation_maps_and_merges_with_csa() {
        let conversation = json!({
            "id": "19:uni01_example@thread.v2",
            "properties": {"consumptionhorizon": "1734000000000;1734000000000;1"},
            "threadProperties": {"productThreadType": "OneToOneChat", "rosterVersion": "3"},
            "lastMessage": {
                "id": "1734000005000",
                "messagetype": "RichText/Html",
                "content": "<p>hello</p>",
                "from": "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/contacts/8:live:.cid.peer",
                "imdisplayname": "Ada Peer",
                "originalarrivaltime": "2026-12-10T10:00:00.000Z"
            }
        });
        let members = vec![
            NativeMember {
                user_id: "legacy_handle".into(),
                owner: false,
                guest: false,
                name: Some("Legacy Me".into()),
            },
            NativeMember {
                user_id: ".cid.peer".into(),
                owner: false,
                guest: false,
                name: None,
            },
        ];
        let mut hints = HashMap::new();
        collect_name_hints_from_conversations(std::slice::from_ref(&conversation), &mut hints);
        let chatsvc_chat = chat_record_from_conversation(
            &conversation,
            None,
            members,
            &hints,
            "legacy_handle",
            None,
        )
        .unwrap();
        assert_eq!(chatsvc_chat.kind, "oneOnOne");
        assert_eq!(chatsvc_chat.title, "Ada Peer");
        assert_eq!(chatsvc_chat.last_message_preview.as_deref(), Some("hello"));

        let csa_notes = ChatRecord {
            id: "48:notes".into(),
            kind: "oneOnOne".into(),
            title: "Notes".into(),
            ..ChatRecord::default()
        };
        let merged = merge_chats(vec![csa_notes], vec![chatsvc_chat]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].id, "48:notes");
        assert_eq!(merged[1].id, "19:uni01_example@thread.v2");
    }

    #[test]
    fn store_personal_folders_persists_favorites_and_custom_sections() {
        let store = Store::open_in_memory().unwrap();
        let folders = Folders {
            hierarchy_version: 3,
            order: vec!["fav".into(), "custom".into(), "recent".into()],
            folders: vec![
                Folder {
                    id: "fav".into(),
                    name: "Favorites".into(),
                    kind: FolderKind::Favorites,
                    expanded: true,
                    conversation_ids: vec!["19:fav-a@thread.v2".into(), "48:notes".into()],
                    sort_type: Some("MostRecent".into()),
                    unread_only: false,
                    emoji: None,
                },
                Folder {
                    id: "custom".into(),
                    name: "Projects".into(),
                    kind: FolderKind::UserCreated,
                    expanded: false,
                    conversation_ids: vec!["19:proj-a@thread.v2".into()],
                    sort_type: None,
                    unread_only: false,
                    emoji: None,
                },
                Folder {
                    id: "recent".into(),
                    name: "Recent".into(),
                    kind: FolderKind::Recent,
                    expanded: true,
                    conversation_ids: Vec::new(),
                    sort_type: None,
                    unread_only: false,
                    emoji: None,
                },
            ],
        };
        assert!(store_personal_folders(&store, &folders));
        assert!(!store_personal_folders(&store, &folders));
        let sort_types: Vec<_> = store
            .folders()
            .unwrap()
            .into_iter()
            .map(|f| f.sort_type)
            .collect();
        assert_eq!(sort_types, [Some("MostRecent".to_owned()), None, None]);
        store.set_folder_expanded("fav", false).unwrap();
        assert!(!store_personal_folders(&store, &folders));
        let stored = store.folders().unwrap();
        assert_eq!(stored.len(), 3);
        assert_eq!(stored[0].kind, "Favorites");
        assert!(!stored[0].expanded);
        assert_eq!(
            stored[0].conversation_ids,
            vec!["19:fav-a@thread.v2".to_owned(), "48:notes".to_owned()]
        );
        assert_eq!(stored[1].kind, "UserCreated");
        assert!(!stored[1].expanded);
        assert_eq!(stored[2].kind, "RecentChats");
    }

    #[test]
    fn connect_waits_on_unverified_and_stops_on_mismatch() {
        assert_eq!(
            connect_personal_check(PersonalAccountCheck::Match, None),
            ConnectPersonalCheck::Ready
        );
        assert_eq!(
            connect_personal_check(PersonalAccountCheck::Mismatch, None),
            ConnectPersonalCheck::LoginRequired
        );
        assert_eq!(
            connect_personal_check(PersonalAccountCheck::Unverified, None),
            ConnectPersonalCheck::Wait
        );
        assert_eq!(
            connect_personal_check(
                PersonalAccountCheck::Unverified,
                Some(PERSONAL_UNVERIFIED_WAIT - Duration::from_millis(1))
            ),
            ConnectPersonalCheck::Wait
        );
        assert_eq!(
            connect_personal_check(
                PersonalAccountCheck::Unverified,
                Some(PERSONAL_UNVERIFIED_WAIT)
            ),
            ConnectPersonalCheck::LoginRequired
        );
    }

    #[test]
    fn a_running_sync_skips_unverified_without_asking_to_sign_in() {
        assert_eq!(
            sync_personal_check(PersonalAccountCheck::Match),
            SyncPersonalCheck::Continue
        );
        assert_eq!(
            sync_personal_check(PersonalAccountCheck::Unverified),
            SyncPersonalCheck::Skip
        );
        assert_eq!(
            sync_personal_check(PersonalAccountCheck::Mismatch),
            SyncPersonalCheck::LoginRequired
        );
    }

    #[test]
    fn enrich_titles_backfills_unnamed_one_on_one_peer_from_chat_title() {
        let store = Store::open_in_memory().unwrap();
        let chat = ChatRecord {
            id: "19:peer-a@thread.v2".into(),
            kind: "oneOnOne".into(),
            title: "Ada Example".into(),
            members: vec![
                MemberRecord {
                    user_id: Some("me-1".into()),
                    display_name: "Me".into(),
                },
                MemberRecord {
                    user_id: Some("peer-1".into()),
                    display_name: UNKNOWN_USER_NAME.into(),
                },
            ],
            ..ChatRecord::default()
        };
        store.upsert_chats(&[chat]).unwrap();
        assert!(enrich_titles_from_messages(&store, "me-1"));
        let updated = store.chat("19:peer-a@thread.v2").unwrap().unwrap();
        assert_eq!(updated.members[1].display_name, "Ada Example");
    }

    #[test]
    fn enrich_titles_names_notes_chat_with_display_name_and_you() {
        let store = Store::open_in_memory().unwrap();
        store.set_meta(META_DISPLAY_NAME, "Ada Example").unwrap();
        let notes = ChatRecord {
            id: chatsvc::personal::NOTES_CONVERSATION_ID.into(),
            kind: "oneOnOne".into(),
            title: "(only you)".into(),
            members: vec![MemberRecord {
                user_id: Some("me-1".into()),
                display_name: "Ada Example".into(),
            }],
            ..ChatRecord::default()
        };
        store.upsert_chats(&[notes]).unwrap();
        assert!(enrich_titles_from_messages(&store, "me-1"));
        let updated = store
            .chat(chatsvc::personal::NOTES_CONVERSATION_ID)
            .unwrap()
            .unwrap();
        assert_eq!(updated.title, "Ada Example (You)");
    }

    #[test]
    fn collect_hidden_until_reads_history_hidden_and_clear_history_times() {
        let updates = json!({
            "chats": [
                {
                    "id": "19:hidden@thread.v2",
                    "historyHiddenTime": "1700000005000"
                },
                {
                    "id": "19:visible@thread.v2"
                }
            ]
        });
        let conversations = vec![
            json!({
                "id": "19:cleared@thread.v2",
                "properties": {
                    "clearHistoryTime": "1700000009000"
                }
            }),
            json!({
                "id": "19:hidden@thread.v2",
                "properties": {
                    "historyHiddenTime": 1_700_000_004_000_i64,
                    "clearHistoryTime": 0
                }
            }),
        ];
        let hidden = collect_hidden_until(Some(&updates), &conversations);
        assert_eq!(hidden.get("19:hidden@thread.v2"), Some(&1_700_000_005_000));
        assert_eq!(hidden.get("19:cleared@thread.v2"), Some(&1_700_000_009_000));
        assert!(!hidden.contains_key("19:visible@thread.v2"));
        // Only a removed history deletes messages here, not a hidden chat.
        let cleared = collect_until(Some(&updates), &conversations, &["clearHistoryTime"]);
        assert_eq!(cleared.len(), 1);
        assert_eq!(
            cleared.get("19:cleared@thread.v2"),
            Some(&1_700_000_009_000)
        );
    }

    #[test]
    fn a_merged_chat_takes_the_whole_newer_last_message() {
        let at = |time: &str| format!("2026-12-01T{time}:00Z").parse().ok();
        let text = ChatRecord {
            id: "19:g@thread.v2".to_owned(),
            last_message_at: at("10:00"),
            preview_at: at("10:00"),
            last_message_preview: Some("hello".to_owned()),
            last_message_sender_id: Some("u".to_owned()),
            ..ChatRecord::default()
        };
        let call = ChatRecord {
            id: text.id.clone(),
            last_message_at: at("11:00"),
            last_event_system: true,
            keeps_stored_preview: true,
            ..ChatRecord::default()
        };

        // The message list names the newer call: its flags come along with its time.
        let merged = merge_chats(vec![text.clone()], vec![call.clone()]).remove(0);
        assert!(merged.keeps_stored_preview && merged.last_event_system);
        assert_eq!(merged.last_message_sender_id, None);
        let store = store::Store::open_in_memory().unwrap();
        store.upsert_chats(&[text.clone()]).unwrap();
        store.upsert_chats(&[merged.clone()]).unwrap();
        let stored = store.chat(&text.id).unwrap();
        assert_eq!(
            stored.as_ref().unwrap().last_message_preview.as_deref(),
            Some("hello")
        );
        assert!(!chat_changed(stored.as_ref(), &merged));

        // The other way round, a newer text does not keep the call's flags.
        let later = ChatRecord {
            last_message_at: at("12:00"),
            preview_at: at("12:00"),
            last_message_preview: Some("later".to_owned()),
            ..text
        };
        let merged = merge_chats(
            vec![ChatRecord {
                without_last_message: true,
                ..call
            }],
            vec![later.clone()],
        )
        .remove(0);
        assert!(!merged.keeps_stored_preview && !merged.last_event_system);
        assert!(!merged.without_last_message);
        assert_eq!(merged.last_message_preview.as_deref(), Some("later"));
        assert_eq!(merged.last_message_sender_id.as_deref(), Some("u"));

        // A newer time without a message (a property change) leaves the line, and the store
        // keeps the chat at its newest message, as when one list names it alone.
        let without_message = ChatRecord {
            id: later.id.clone(),
            last_message_at: at("13:00"),
            without_last_message: true,
            ..ChatRecord::default()
        };
        let merged = merge_chats(vec![later.clone()], vec![without_message]).remove(0);
        assert_eq!(
            merged,
            ChatRecord {
                last_message_at: at("13:00"),
                without_last_message: true,
                ..later.clone()
            }
        );
        let store = store::Store::open_in_memory().unwrap();
        store.upsert_chats(&[later.clone()]).unwrap();
        store
            .upsert_messages(&[MessageRecord {
                conversation_id: later.id.clone(),
                message_id: "later".into(),
                sender_id: Some("u".into()),
                body_html: "<p>later</p>".into(),
                created_at: at("12:00").unwrap(),
                ..MessageRecord::default()
            }])
            .unwrap();
        store.upsert_chats(&[merged]).unwrap();
        let stored = store.chat(&later.id).unwrap().unwrap();
        assert_eq!(stored.last_message_at, at("12:00"));
        assert_eq!(stored.last_message_preview.as_deref(), Some("later"));
    }

    #[test]
    fn a_listed_call_after_the_line_is_no_change_on_the_next_pass() {
        let store = store::Store::open_in_memory().unwrap();
        let listed = |preview: serde_json::Value| -> ChatRecord {
            let chat: graph::Chat = serde_json::from_value(json!({
                "id": "19:g@thread.v2",
                "chatType": "group",
                "topic": "Planning",
                "lastMessagePreview": preview,
            }))
            .unwrap();
            teams_core::chat_record(&chat, "me")
        };
        let message = listed(json!({
            "id": "1", "messageType": "message", "createdDateTime": "2026-12-01T10:00:00Z",
            "body": {"contentType": "text", "content": "hello"}, "from": {"user": {"id": "u"}},
        }));
        store.upsert_chats(&[message]).unwrap();
        let call = listed(json!({
            "id": "2", "messageType": "systemEventMessage", "createdDateTime": "2026-12-01T11:00:00Z",
            "eventDetail": {
                "@odata.type": "#microsoft.graph.callEndedEventMessageDetail",
                "callId": "c",
                "callDuration": "PT1M",
            },
        }));
        let stored = store.chat("19:g@thread.v2").unwrap();
        assert!(chat_changed(stored.as_ref(), &call));
        store.upsert_chats(&[call.clone()]).unwrap();
        let stored = store.chat("19:g@thread.v2").unwrap();
        assert_eq!(
            stored.as_ref().unwrap().last_message_preview.as_deref(),
            Some("hello")
        );
        assert!(!chat_changed(stored.as_ref(), &call));
    }

    #[test]
    fn a_listed_group_picture_is_no_change_on_the_next_pass() {
        let store = store::Store::open_in_memory().unwrap();
        let listed = |picture: Option<&str>| -> ChatRecord {
            let chat: graph::Chat = serde_json::from_value(json!({
                "id": "19:g@thread.v2",
                "chatType": "group",
                "topic": "Planning",
                "pictureUrl": picture,
                "pictureKnown": true,
            }))
            .unwrap();
            teams_core::chat_record(&chat, "me")
        };
        for picture in [None, Some("https://example.invalid/picture")] {
            let chat = listed(picture);
            store.upsert_chats(&[chat.clone()]).unwrap();
            let stored = store.chat(&chat.id).unwrap();
            assert!(!chat_changed(stored.as_ref(), &chat), "{picture:?}");
        }
        let stored = store.chat("19:g@thread.v2").unwrap();
        assert!(chat_changed(stored.as_ref(), &listed(None)));
    }

    #[test]
    fn a_chat_the_store_keeps_as_it_was_does_not_reload_the_chat_list() {
        let store = store::Store::open_in_memory().unwrap();
        let at = |time: &str| format!("2026-12-01T{time}:00Z").parse().ok();
        let chat = ChatRecord {
            id: "19:g@thread.v2".to_owned(),
            kind: "group".to_owned(),
            last_message_at: at("10:00"),
            preview_at: at("10:00"),
            last_message_preview: Some("Sent a file".to_owned()),
            ..ChatRecord::default()
        };
        assert!(store_changed_chats(&store, &[chat.clone()]));
        // A listing that names the same message but cannot read its line.
        let unreadable = ChatRecord {
            preview_at: None,
            last_message_preview: None,
            ..chat.clone()
        };
        let stored = store.chat(&chat.id).unwrap();
        assert!(chat_changed(stored.as_ref(), &unreadable));
        assert!(!store_changed_chats(&store, &[unreadable]));
        let newer = ChatRecord {
            last_message_at: at("11:00"),
            preview_at: at("11:00"),
            last_message_preview: Some("later".to_owned()),
            ..chat
        };
        assert!(store_changed_chats(&store, &[newer]));
    }

    #[test]
    fn enrich_titles_fills_unnamed_group_member_from_profile_names() {
        let store = Store::open_in_memory().unwrap();
        let chat = ChatRecord {
            id: "19:group-silent-member".into(),
            kind: "group".into(),
            title: "Training Group".into(),
            member_summary: "Known Peer, Unknown User".into(),
            members: vec![
                MemberRecord {
                    user_id: Some("me-1".into()),
                    display_name: "Me".into(),
                    ..Default::default()
                },
                MemberRecord {
                    user_id: Some("peer-1".into()),
                    display_name: "Known Peer".into(),
                    ..Default::default()
                },
                MemberRecord {
                    user_id: Some("silent-1".into()),
                    display_name: "Unknown User".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        store.upsert_chats(&[chat]).unwrap();
        let mut profiles = HashMap::new();
        profiles.insert("silent-1".into(), Some("Silent Peer".into()));

        assert!(enrich_titles_from_messages_with_profiles(
            &store, "me-1", &profiles
        ));
        let reloaded = store.chat("19:group-silent-member").unwrap().unwrap();
        assert_eq!(reloaded.title, "Training Group");
        assert_eq!(reloaded.member_summary, "Known Peer, Silent Peer");
        let silent = reloaded
            .members
            .iter()
            .find(|member| member.user_id.as_deref() == Some("silent-1"))
            .unwrap();
        assert_eq!(silent.display_name, "Silent Peer");

        // The next listing does not name them again.
        let mut names = HashMap::from([("peer-1".to_owned(), "New Name".to_owned())]);
        add_known_names(&store, &HashMap::new(), &mut names);
        assert_eq!(names["silent-1"], "Silent Peer");
        assert_eq!(names["peer-1"], "New Name");

        // A name the chat learned later is newer than the one from the profile.
        let profiles = HashMap::from([("silent-1".to_owned(), Some("Old Name".to_owned()))]);
        let mut names = HashMap::new();
        add_known_names(&store, &profiles, &mut names);
        assert_eq!(names["silent-1"], "Silent Peer");
    }

    #[test]
    fn unresolved_member_ids_skips_cached_and_cooldown_entries() {
        let store = Store::open_in_memory().unwrap();
        let chat = ChatRecord {
            id: "19:group-cooldown".into(),
            kind: "group".into(),
            title: "Training".into(),
            members: vec![
                MemberRecord {
                    user_id: Some("8:live:failing-1".into()),
                    display_name: "Unknown User".into(),
                    ..Default::default()
                },
                MemberRecord {
                    user_id: Some("8:live:cached-1".into()),
                    display_name: "Unknown User".into(),
                    ..Default::default()
                },
                MemberRecord {
                    user_id: Some("8:live:pending-1".into()),
                    display_name: "Unknown User".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        store.upsert_chats(&[chat]).unwrap();
        let now = Instant::now();
        let mut cached = HashMap::new();
        cached.insert("cached-1".into(), None);
        let mut retry_after = HashMap::new();
        retry_after.insert("failing-1".into(), now + PROFILE_RETRY_COOLDOWN);

        let result = unresolved_member_ids(&store, &cached, &retry_after, now, 1);
        assert_eq!(result, vec!["pending-1".to_owned()]);
    }

    /// Each new connection keeps the page from getting light for another minute.
    #[tokio::test]
    async fn what_runs_beside_the_passes_opens_the_page_once_each() {
        use session::{App, BoxFuture, Diagnosis, OpenedTab, TabChannel};
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountedTab(Arc<AtomicUsize>);

        impl Transport for CountedTab {
            fn check(&self) -> BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }

            fn open(
                &self,
                _: App,
                events: bool,
            ) -> BoxFuture<'_, session::Result<Option<OpenedTab>>> {
                self.0.fetch_add(1, Ordering::SeqCst);
                let mut tab = TabChannel::new(events);
                Box::pin(async move {
                    tokio::spawn(async move {
                        while let Some(call) = tab.commands.recv().await {
                            let answer = json!({"status": 200, "body": {}});
                            call.respond(Ok(json!({"result": {"value": answer}})));
                        }
                    });
                    Ok(Some((tab.control, tab.events)))
                })
            }

            fn wake(&self, _: App) -> BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }

            fn diagnose(&self, _: &'static [App]) -> BoxFuture<'_, session::Result<Diagnosis>> {
                Box::pin(async { Ok(Diagnosis::default()) })
            }
        }

        let opened = Arc::new(AtomicUsize::new(0));
        let tab = Arc::new(CountedTab(opened.clone()));
        let session = Session::with_transport(tab, SessionConfig::for_personal())
            .await
            .unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (events, _receiver) = EventSender::test_channel();
        let beside = Beside::new(&session);
        opened.store(0, Ordering::SeqCst);
        for pass in 0..3 {
            let chat = ChatRecord {
                id: format!("19:{pass}"),
                members: vec![MemberRecord {
                    user_id: Some(format!("live:person{pass}")),
                    ..MemberRecord::default()
                }],
                ..ChatRecord::default()
            };
            store.upsert_chats(&[chat]).unwrap();
            let activity = Arc::new(Mutex::new(ActivitySyncState::default()));
            let names = Arc::new(Mutex::new(ProfileNameCache::default()));
            spawn_personal_activity_sync(&beside.activity, &store, &events, activity.clone());
            spawn_profile_name_resolution(&beside.names, &store, names.clone());
            assert!(names.lock().unwrap().in_flight, "a name to look up");
            while activity.lock().unwrap().in_flight || names.lock().unwrap().in_flight {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        assert_eq!(opened.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn persist_activity_snapshot_and_throttle_interval() {
        let now = Instant::now();
        assert!(activity_sync_due(None, now));
        assert!(!activity_sync_due(Some(now), now + Duration::from_secs(10)));
        assert!(activity_sync_due(Some(now), now + ACTIVITY_SYNC_INTERVAL));

        let marks = ActivityMarks::default();
        let store = Store::open_in_memory().unwrap();
        let mut snapshot = chatsvc::ActivitySnapshot {
            items: Vec::new(),
            horizons: chatsvc::ActivityHorizons {
                seen_ms: 100,
                bookmark_ms: 50,
            },
        };
        assert!(persist_activity_snapshot(&marks, &store, &mut snapshot));
        assert!(!persist_activity_snapshot(&marks, &store, &mut snapshot));

        let mut updated = chatsvc::ActivitySnapshot {
            items: Vec::new(),
            horizons: chatsvc::ActivityHorizons {
                seen_ms: 200,
                bookmark_ms: 50,
            },
        };
        assert!(persist_activity_snapshot(&marks, &store, &mut updated));
        assert!(store.meta(META_ACTIVITY_FEED).unwrap().is_some());
    }

    #[test]
    fn cold_start_token_miss_retries_quickly_before_reporting_failure() {
        let missing = r#"HTTP 0: "no auth.fl.teams access token on the personal page" (chatsvc)"#;
        assert_eq!(
            sync_error_delay(true, missing, 0),
            (Duration::from_secs(1), true)
        );
        assert_eq!(
            sync_error_delay(true, missing, 1),
            (Duration::from_secs(2), true)
        );
        assert_eq!(
            sync_error_delay(true, missing, 2),
            (Duration::from_secs(4), true)
        );
        assert_eq!(sync_error_delay(true, missing, 3), (SYNC_INTERVAL, false));
        assert_eq!(sync_error_delay(false, missing, 0), (SYNC_INTERVAL, false));
        assert_eq!(
            sync_error_delay(true, "HTTP 500: server error", 0),
            (SYNC_INTERVAL, false)
        );
    }
}
