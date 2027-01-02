mod agent_runs;
mod app_parts;
mod app_requests;
mod app_settings;
pub mod body;
pub mod bridge;
pub mod changes;
mod connection;
mod demo;
pub mod files;
mod meeting_options;
pub mod meetings;
mod new_chat;
pub mod notices;
pub mod pending;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use agent_source::AppSource;
use app_base::ui_locale::tr_with;
use chrono::{DateTime, Local, Utc};
use gpui_kit::*;
use mcp::install::{Homes, Location};
use mcp::{
    Access, AgentHub, AgentPolicy, LiveConnection, McpEndpoint, Outcome, Proposal, ReactionOutcome,
    ReactionProposal, ServerHandle,
};
use store::Store;
use store::account::Account;

use crate::app_state::{AppEvent, AppState, CaptionLine};
use crate::backend::LiveState;
use crate::runtime;
pub use app_requests::AppControl;
use pending::PendingProposal;
use state::account_context::TeamsContext;

#[derive(Debug, Clone, PartialEq)]
pub enum ProposalStatus {
    Pending,
    Uploading,
    Stale { answered_at: DateTime<Local> },
    Failed { reason: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Thumbnail {
    pub image: Arc<Image>,
    pub dimensions: (u32, u32),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProposalPicture {
    pub name: String,
    /// Where the app read it. None when the agent sent the bytes itself.
    pub path: Option<String>,
    pub bytes: Arc<Vec<u8>>,
    pub thumbnail: Option<Thumbnail>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProposalEntry {
    pub proposal: Proposal,
    pub body: Arc<Vec<crate::render::Block>>,
    pub message_bodies: Vec<Arc<Vec<crate::render::Block>>>,
    pub mention_labels: Vec<String>,
    pub images: Vec<ProposalPicture>,
    pub status: ProposalStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerStatus {
    Off,
    Starting,
    Running(u16),
    PortInUse(u16),
    Failed(String),
}

/// What agents may do in one account: its own server, key, permissions and drafts.
pub struct AgentApi {
    account: Account,
    /// The home org of the account, once it is watched.
    app: Option<WeakEntity<AppState>>,
    /// The agents that the app starts itself work with the first account only.
    is_first: bool,
    /// In the configs of agents.
    server_name: String,
    hub: Arc<AgentHub>,
    source: Arc<AppSource>,
    store: Arc<Store>,
    token: String,
    proposals: HashMap<String, ProposalEntry>,
    reactions: HashMap<(String, String), ReactionProposal>,
    reaction_excerpts: HashMap<String, String>,
    seen_proposals: HashSet<String>,
    server: Option<ServerHandle>,
    status: ServerStatus,
    policy_save_failed: bool,
    running_host: Option<String>,
    generation: u64,
    reinstall_note: Option<String>,
    /// Keys that configs of agents may still hold, because no write since then reached them all.
    replaced_tokens: Vec<String>,
    reinstalling: bool,
    reinstall_again: bool,
    demo: bool,
    announced_meetings: HashSet<String>,
    /// With the id of the notice, if there was one.
    announced_changes: HashMap<String, Option<u64>>,
    revision_watchers: HashMap<String, Task<()>>,
    personal_messages: bridge::MessageReporter,
    connection: connection::ConnectionWatch,
    last_live: LiveState,
    reading_missed: Option<tokio::task::AbortHandle>,
}

/// The command wrote or removed a draft in the store of the home org.
pub struct TypedDraftChanged;

impl EventEmitter<TypedDraftChanged> for AgentApi {}

/// One for every loaded account, the first account's first.
#[derive(Default)]
struct AgentApis(Vec<Entity<AgentApi>>);

impl Global for AgentApis {}

const DEMO_PORT_ENV: &str = "RUSTY_TEAMS_MCP_PORT";
const SEEN_PROPOSALS_KEY: &str = "activity_seen_proposals";

pub fn endpoint_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

fn demo_port(configured: Option<String>) -> u16 {
    configured
        .and_then(|value| value.parse().ok())
        .or_else(|| {
            std::net::TcpListener::bind(("127.0.0.1", 0))
                .and_then(|listener| listener.local_addr())
                .map(|addr| addr.port())
                .ok()
        })
        .unwrap_or_default()
}

pub fn is_demo(cx: &App) -> bool {
    first(cx).is_some_and(|api| api.read(cx).demo)
}

pub fn agent_homes(demo: bool) -> Homes {
    if demo {
        Homes {
            entries: vec![(
                Location::Native,
                std::env::temp_dir().join("rusty-teams-demo-home"),
            )],
            incomplete: false,
        }
    } else {
        Homes::detect()
    }
}

#[cfg(test)]
struct TestHomes(Homes);

#[cfg(test)]
impl Global for TestHomes {}

/// Looks for them only when it is called: that reads the disk.
#[allow(unused_variables)]
fn config_homes(demo: bool, cx: &App) -> impl FnOnce() -> Homes + Send + 'static {
    #[cfg(test)]
    let test_homes = cx.try_global::<TestHomes>().map(|homes| homes.0.clone());
    move || {
        #[cfg(test)]
        return test_homes.unwrap_or_default();
        #[cfg(not(test))]
        agent_homes(demo)
    }
}

pub fn describe_install_error(error: &mcp::install::InstallError) -> String {
    use mcp::install::InstallError;
    match error {
        InstallError::NotAvailable(target) => {
            tr_with("agent_api.not_installed", &[("target", target.label())])
        }
        InstallError::Io { path, source } => tr_with(
            "agent_api.cannot_access",
            &[
                ("path", &path.display().to_string()),
                ("error", &source.to_string()),
            ],
        ),
        InstallError::Malformed { path, message } => tr_with(
            "agent_api.not_valid",
            &[("path", &path.display().to_string()), ("message", message)],
        ),
    }
}

pub fn describe_server_error(error: &mcp::ServerError) -> String {
    match error {
        mcp::ServerError::PortInUse { port } => {
            tr_with("settings.mcp.port_in_use", &[("port", &port.to_string())])
        }
        mcp::ServerError::Bind { port, source } => tr_with(
            "agent_api.cannot_start_server",
            &[("port", &port.to_string()), ("error", &source.to_string())],
        ),
        mcp::ServerError::NoToken => error.to_string(),
    }
}

pub fn agent_label(agent: Option<&str>) -> &'static str {
    // "Agent" is spelled the same in every shipped language.
    match agent.map(str::to_ascii_lowercase).as_deref() {
        Some("claude") => "Claude",
        Some("copilot") => "Copilot",
        Some("codex") => "Codex",
        // `mcp::command` writes under this name.
        Some("command-line") => "CLI",
        _ => "Agent",
    }
}

pub use mcp::normalize_allowed_host;

/// Tells the hub what this start can do and whether Teams wants a new sign-in.
fn follow_state(state: &Entity<AppState>, cx: &mut App) {
    let Some(hub) = home_api(state, cx).map(|api| api.read(cx).hub.clone()) else {
        return;
    };
    hub.set_headless(state.read(cx).mode.no_window);
    let tell = move |state: &AppState| {
        let needed = state.connection == crate::backend::ConnectionState::LoginRequired;
        hub.set_sign_in_needed(needed);
    };
    tell(state.read(cx));
    cx.observe(state, move |state, cx| tell(state.read(cx)))
        .detach();
}

/// Gives an account its agent service, by its home org. The first account asked for is the one the
/// app's own agents work with.
pub fn install(state: &Entity<AppState>, cx: &mut App) {
    let (store, account, demo) = {
        let state = state.read(cx);
        (state.store.clone(), state.account.clone(), state.mode.demo)
    };
    start(store, account, demo, cx);
    follow_state(state, cx);
}

/// The service of a store without its `AppState`.
pub fn init(store: Arc<Store>, demo: bool, cx: &mut App) {
    start(store, Account::default(), demo, cx);
}

/// The ports of accounts that are about to start. One that has to move takes none of them.
#[derive(Default)]
struct KeptPorts(HashSet<u16>);

impl Global for KeptPorts {}

/// Before the first of these accounts gets its service.
pub fn keep_ports<'a>(homes: impl Iterator<Item = &'a Entity<AppState>>, cx: &mut App) {
    let ports = homes.map(|home| mcp::load_policy(&home.read(cx).store).port);
    let ports = ports.collect();
    cx.set_global(KeptPorts(ports));
}

/// A port no other account has. Its agents' configs name the port, so it is kept.
fn free_port(wanted: u16, cx: &App) -> u16 {
    let taken: HashSet<u16> = apis(cx)
        .iter()
        .map(|api| api.read(cx).hub.saved_policy().port)
        .collect();
    if !taken.contains(&wanted) {
        return wanted;
    }
    let kept = cx.try_global::<KeptPorts>();
    (mcp::DEFAULT_PORT..=u16::MAX)
        .filter(|port| !taken.contains(port))
        .find(|port| kept.is_none_or(|kept| !kept.0.contains(port)))
        .unwrap_or(wanted)
}

/// The first account gets the plain name, so that configs written before there were more accounts
/// stay right. A name is kept once it is given. Also tells whether the account got a name of its own
/// just now: its agents may know it by the plain one.
fn own_server_name(store: &Store, account: &Account, is_first: bool, cx: &App) -> (String, bool) {
    let free = |name: &String| apis(cx).iter().all(|api| api.read(cx).server_name != *name);
    // Runs of the app use the plain name for the first account, also when it has another one.
    let fits = |name: &String| (is_first || name != mcp::install::SERVER_NAME) && free(name);
    if let Some(name) = mcp::server_name(store).filter(fits) {
        return (name, false);
    }
    let name = if is_first {
        mcp::install::SERVER_NAME.to_owned()
    } else {
        let account = account.name().unwrap_or("default");
        format!("{}-{account}", mcp::install::SERVER_NAME)
    };
    let _ = mcp::save_server_name(store, &name);
    (name, !is_first)
}

fn start(store: Arc<Store>, account: Account, demo: bool, cx: &mut App) {
    let is_first = apis(cx).is_empty();
    if demo && is_first {
        demo::seed(&store);
    } else if let Err(error) = store.recover_agent_uploads() {
        eprintln!(
            "mcp: could not recover interrupted uploads: {}",
            error.without_path()
        );
    }
    let (ui, receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut policy = mcp::load_policy(&store);
    let saved_port = policy.port;
    let mut policy_save_failed = false;
    if demo {
        let configured = std::env::var(DEMO_PORT_ENV).ok().filter(|_| is_first);
        policy.port = demo_port(configured);
    } else {
        let port = free_port(policy.port, cx);
        if port != policy.port {
            policy.port = port;
            policy_save_failed = mcp::save_policy(&store, &policy).is_err();
        }
    }
    let moved = !demo && policy.port != saved_port;
    let (server_name, renamed) = own_server_name(&store, &account, is_first, cx);
    let hub = AgentHub::new(store.clone(), policy, ui);
    let token = mcp::load_or_create_token(&store).unwrap_or_default();
    let source = Arc::new(AppSource::new(
        store.clone(),
        Arc::new(app_parts::WindowParts),
    ));
    let replaced_tokens = mcp::replaced_tokens(&store);
    let outdated_configs = !replaced_tokens.is_empty();
    let seen_proposals = pending::decode_seen(store.meta(SEEN_PROPOSALS_KEY).ok().flatten());
    let api = cx.new(|_| AgentApi {
        account,
        app: None,
        is_first,
        server_name,
        hub,
        source,
        store,
        token,
        proposals: HashMap::new(),
        reactions: HashMap::new(),
        reaction_excerpts: HashMap::new(),
        seen_proposals,
        server: None,
        status: ServerStatus::Off,
        policy_save_failed,
        running_host: None,
        generation: 0,
        reinstall_note: None,
        replaced_tokens,
        reinstalling: false,
        reinstall_again: false,
        demo,
        announced_meetings: HashSet::new(),
        announced_changes: HashMap::new(),
        revision_watchers: HashMap::new(),
        personal_messages: bridge::MessageReporter::from_now(),
        connection: connection::ConnectionWatch::default(),
        last_live: LiveState::Off,
        reading_missed: None,
    });
    bridge::drain_ui_events(receiver, api.downgrade(), cx);
    api.update(cx, |api, cx| {
        let _ = api.hub.restore_pending();
        for (conversation_id, grant) in api.hub.free_writing_grants() {
            api.end_free_writing_at(conversation_id, grant.until, cx);
        }
        if demo && is_first && api.hub.pending_meetings().is_empty() {
            let _ = api
                .hub
                .propose_meeting(demo::meeting_draft(), Some("claude".to_owned()), None);
        }
        api.reconcile(cx);
        if moved || ((renamed || outdated_configs) && !demo) {
            api.reinstall_agent_configs(&api.token.clone(), cx);
        }
    });
    cx.default_global::<AgentApis>().0.push(api);
}

/// Follows one org: its session and the captions of its calls.
pub fn watch(app: &Entity<AppState>, cx: &mut App) {
    if let Some(api) = home_api(app, cx) {
        api.update(cx, |api, _| api.app = Some(app.downgrade()));
    }
    session_ready(app, cx);
    cx.subscribe(app, |app, event: &AppEvent, cx| match event {
        AppEvent::EngineReady | AppEvent::PersonalSessionChanged => session_ready(&app, cx),
        AppEvent::Call | AppEvent::Ring => expire_call_changes(&app, cx),
        AppEvent::Status => {
            live_changed(&app, cx);
            note_sync(&app, cx);
        }
        AppEvent::MissedUpdates { since, quiet } => read_missed(&app, *since, *quiet, cx),
        AppEvent::Messages(chat_id) => personal_chat_changed(&app, chat_id, cx),
        AppEvent::Outbox {
            posted: Some(sent), ..
        } => {
            let store = app.read(cx).store.clone();
            settle_delivery(&store, &sent.outbox_id, Ok(sent.message_id.clone()), cx);
        }
        AppEvent::Caption(line) => note_caption(&app, line, cx),
        AppEvent::CaptionsEnded { thread, call_id } => clear_captions(&app, thread, *call_id, cx),
        _ => {}
    })
    .detach();
    let Some(api) = home_api(app, cx) else {
        return;
    };
    let app = app.downgrade();
    cx.subscribe(&api, move |api, _: &TypedDraftChanged, cx| {
        let store = api.read(cx).store.clone();
        app.update(cx, |state, cx| {
            if Arc::ptr_eq(&state.store, &store) {
                state.stored_drafts_changed(cx);
            }
        })
        .ok();
    })
    .detach();
}

fn personal_chat_changed(app: &Entity<AppState>, chat_id: &str, cx: &mut App) {
    if app.read(cx).mode.context != TeamsContext::Personal {
        return;
    }
    let Some(api) = home_api(app, cx) else {
        return;
    };
    api.update(cx, |api, _| {
        let my_id = mcp::TeamsSource::me_id(api.source.as_ref());
        api.personal_messages.conversation_changed(
            &api.store,
            &api.hub,
            chat_id,
            &HashSet::new(),
            my_id.as_deref(),
        );
    });
}

/// The hub belongs to the home org; a guest org has a connection of its own.
fn home_api(app: &Entity<AppState>, cx: &App) -> Option<Entity<AgentApi>> {
    of(&app.read(cx).store, cx)
}

fn live_changed(app: &Entity<AppState>, cx: &mut App) {
    let live = app.read(cx).live;
    let Some(api) = home_api(app, cx) else {
        return;
    };
    api.update(cx, |api, _| {
        // Other changes of the status come here too.
        if std::mem::replace(&mut api.last_live, live) != live && api.connection.live_changed(live)
        {
            api.hub.connection_changed(LiveConnection::Lost);
        }
    });
}

/// Whether the messages missed in this org are read for the agents.
pub fn catches_up(app: &Entity<AppState>, cx: &App) -> bool {
    home_api(app, cx).is_some_and(|api| api.read(cx).hub.policy().enabled)
}

/// Reads the messages that no live update told about, then tells the agents.
fn read_missed(app: &Entity<AppState>, since: DateTime<Utc>, quiet: bool, cx: &mut App) {
    let Some(api) = home_api(app, cx) else {
        return;
    };
    api.update(cx, |api, cx| {
        let (read, since) = api.connection.read_started(since, quiet);
        let failed_before = api.connection.failed();
        let (source, hub, store) = (api.source.clone(), api.hub.clone(), api.store.clone());
        let (reading, stop) = runtime::spawn_abortable(async move {
            let load = |ids: Vec<String>| {
                let source = source.clone();
                async move {
                    let mut failed = Vec::new();
                    for id in ids {
                        let asked = vec![id.clone()];
                        let read = mcp::TeamsSource::refresh_recent(source.as_ref(), asked);
                        if read.await.is_err() {
                            failed.push(id);
                        }
                    }
                    failed
                }
            };
            let changed = |since| {
                let mut changed = source.chats_changed_since(since);
                changed.extend(failed_before.iter().cloned());
                changed
            };
            let retries = &connection::RETRIES;
            connection::read_missed(hub, store, since, retries, changed, load).await
        });
        // The new read looks for all that the one before it did.
        if let Some(outdated) = api.reading_missed.replace(stop) {
            outdated.abort();
        }
        cx.spawn(async move |api, cx| {
            let failed = reading.await.ok().flatten();
            api.update(cx, |api, _| {
                if let Some(state) = api.connection.read_ended(read, failed) {
                    api.hub.connection_changed(state);
                }
            })
            .ok();
        })
        .detach();
    });
}

fn expire_call_changes(app: &Entity<AppState>, cx: &mut App) {
    // A guest org has calls of its own.
    let Some(api) = home_api(app, cx) else {
        return;
    };
    let state = app.read(cx);
    let (active_call_id, ringing_id) = (state.active_call_id(), state.ringing_call_id());
    api.read(cx)
        .hub
        .expire_stale_call_changes(active_call_id, ringing_id);
}

/// Only after a sync the app knows what was written while it was closed or had no connection.
fn note_sync(app: &Entity<AppState>, cx: &mut App) {
    if let Some(api) = home_api(app, cx) {
        let known = app.read(cx).knows_what_is_new();
        api.read(cx).hub.set_chat_list_read(known);
    }
}

fn session_ready(app: &Entity<AppState>, cx: &mut App) {
    note_sync(app, cx);
    // The source keeps the first engine it gets, so it must be the one of this very org.
    let Some(api) = home_api(app, cx) else {
        return;
    };
    let api = api.read(cx);
    let state = app.read(cx);
    if state.mode.context == TeamsContext::Personal {
        api.source
            .set_personal_session(state.personal_session.clone());
        return;
    }
    let Some(engine) = state.engine.clone() else {
        return;
    };
    let files_folder = files::folder(&state.account, state.database.as_deref());
    if api.source.set_engine(engine.clone(), files_folder) {
        bridge::spawn_message_bridge(engine, api.hub.clone(), api.source.clone());
    }
}

/// Lets a test propose as an agent of the first account does.
#[cfg(any(test, feature = "test-support"))]
pub fn hub(cx: &App) -> Option<Arc<AgentHub>> {
    Some(first(cx)?.read(cx).hub.clone())
}

fn apis(cx: &App) -> &[Entity<AgentApi>] {
    cx.try_global::<AgentApis>().map_or(&[], |apis| &apis.0)
}

/// The first account's service, which the app's own agents use.
fn first(cx: &App) -> Option<Entity<AgentApi>> {
    apis(cx).first().cloned()
}

/// The service of the account with this home org. `None` for a guest org: an agent works with home
/// orgs only. Every read and every write goes through here, so that what an agent of one account
/// asked for never happens in another one.
pub fn of(store: &Arc<Store>, cx: &App) -> Option<Entity<AgentApi>> {
    let mut apis = apis(cx).iter();
    apis.find(|api| Arc::ptr_eq(&api.read(cx).store, store))
        .cloned()
}

/// The service of the account that `state` is an org of, also while that is a guest org.
pub fn of_account(state: &AppState, cx: &App) -> Option<Entity<AgentApi>> {
    of(&state.store, cx).or_else(|| {
        let mut apis = apis(cx).iter();
        apis.find(|api| api.read(cx).account == state.account)
            .cloned()
    })
}

/// The home org's store of the account that `state` is an org of: what asks for the drafts and the
/// permissions of the account, not of the org in the window, starts here.
pub fn account_store(state: &AppState, cx: &App) -> Arc<Store> {
    of_account(state, cx).map_or_else(|| state.store.clone(), |api| api.read(cx).store.clone())
}

/// The name of the account's server in the config of an agent. The first account keeps the plain
/// one, so that configs written before there were more accounts stay right.
pub fn server_name(store: &Arc<Store>, cx: &App) -> String {
    of(store, cx).map_or_else(
        || mcp::install::SERVER_NAME.to_owned(),
        |api| api.read(cx).server_name.clone(),
    )
}

/// How the `teams` command reaches this account. `None` for the one that it asks without a flag: the
/// first of the accounts list, which an app that was started for a named account does not load.
pub fn command_account(store: &Arc<Store>, cx: &App) -> Option<String> {
    let api = of(store, cx)?;
    let api = api.read(cx);
    let asked_without_flag = api.is_first && store::account::process().name().is_none();
    let name = api.account.name().filter(|_| !asked_without_flag)?;
    Some(format!("teams {} {name}", store::account::ACCOUNT_FLAG))
}

/// Whether another account's server has this port.
pub fn port_is_taken(store: &Arc<Store>, port: u16, cx: &App) -> bool {
    (apis(cx).iter().map(|api| api.read(cx)))
        .any(|api| !Arc::ptr_eq(&api.store, store) && api.hub.saved_policy().port == port)
}

/// The home org an agent of this account acts in.
fn app_of(store: &Arc<Store>, cx: &App) -> Option<Entity<AppState>> {
    of(store, cx)?.read(cx).app.as_ref()?.upgrade()
}

pub fn mcp_endpoint(cx: &App) -> Option<McpEndpoint> {
    let api = first(cx)?.read(cx);
    match api.status {
        ServerStatus::Running(port) => Some(McpEndpoint {
            url: endpoint_url(port),
            token: api.token.clone(),
        }),
        _ => None,
    }
}

/// The servers of the accounts that the app's own agents do not work with. A run reaches Teams as
/// `teams`, also when the first account has another name in the configs.
pub fn servers_beside_own_agents(cx: &App) -> Vec<String> {
    let names = apis(cx).iter().map(|api| api.read(cx).server_name.clone());
    names
        .filter(|name| name != mcp::install::SERVER_NAME)
        .collect()
}

pub fn session_mcp_endpoint(session_id: &str, cx: &App) -> Option<McpEndpoint> {
    let mut endpoint = mcp_endpoint(cx)?;
    endpoint.token = first(cx)?.read(cx).hub.session_token(session_id);
    Some(endpoint)
}

pub fn configured_endpoint(store: &Arc<Store>, cx: &App) -> Option<McpEndpoint> {
    let api = of(store, cx)?.read(cx);
    Some(McpEndpoint {
        url: endpoint_url(api.hub.policy().port),
        token: api.token.clone(),
    })
}

pub fn rename_session_tokens(from: &str, to: &str, cx: &App) {
    if let Some(api) = first(cx) {
        api.read(cx).hub.rename_session_tokens(from, to);
    }
}

pub fn revoke_session_token(session_id: &str, cx: &App) {
    if let Some(api) = first(cx) {
        api.read(cx).hub.revoke_session_token(session_id);
    }
}

pub fn set_app_sessions(sessions: HashMap<String, mcp::AppSession>, cx: &App) {
    if let Some(api) = first(cx) {
        api.read(cx).hub.set_app_sessions(sessions);
    }
}

pub fn policy(store: &Arc<Store>, cx: &App) -> AgentPolicy {
    of(store, cx)
        .map(|api| api.read(cx).hub.saved_policy())
        .unwrap_or_default()
}

pub fn policy_save_failed(store: &Arc<Store>, cx: &App) -> bool {
    of(store, cx).is_some_and(|api| api.read(cx).policy_save_failed)
}

pub fn chat_allowed(conversation_id: &str, cx: &App) -> bool {
    let Some(api) = first(cx) else {
        return false;
    };
    let api = api.read(cx);
    let policy = api.hub.policy();
    policy.can_read_any_kind(conversation_id)
        && (policy.write || policy.granted.contains(conversation_id))
}

pub fn me_id(cx: &App) -> Option<String> {
    let api = first(cx)?;
    mcp::TeamsSource::me_id(api.read(cx).source.as_ref())
}

/// Gets what was written there meanwhile, for example while the app was closed. None in the demo.
pub fn fetch_newest(conversation_id: &str, cx: &App) -> Option<Task<bool>> {
    let api = first(cx)?.read(cx);
    if api.demo {
        return None;
    }
    let source = api.source.clone();
    let ids = vec![conversation_id.to_owned()];
    let receiver = runtime::spawn(async move {
        mcp::TeamsSource::refresh_recent(source.as_ref(), ids)
            .await
            .is_ok()
    });
    Some(cx.background_spawn(async move { receiver.await.unwrap_or(false) }))
}

pub fn conversation_readable(conversation_id: &str, cx: &App) -> bool {
    let Some(api) = first(cx) else {
        return false;
    };
    api.read(cx).hub.conversation_authorized(conversation_id)
}

pub fn allow_chat(conversation_id: &str, cx: &mut App) {
    let Some(api) = first(cx) else {
        return;
    };
    let conversation_id = conversation_id.to_owned();
    api.update(cx, |api, cx| {
        let is_channel = api.store.channel(&conversation_id).ok().flatten().is_some();
        api.update_policy(
            move |policy| {
                policy.enabled = true;
                policy.write = true;
                let access = if is_channel {
                    &mut policy.channels
                } else {
                    &mut policy.chats
                };
                match access {
                    Access::All => {}
                    Access::Selected(ids) => {
                        ids.insert(conversation_id);
                    }
                    Access::None => *access = Access::Selected(BTreeSet::from([conversation_id])),
                }
            },
            cx,
        );
    });
}

pub fn update_policy(store: &Arc<Store>, cx: &mut App, change: impl FnOnce(&mut AgentPolicy)) {
    if let Some(api) = of(store, cx) {
        api.update(cx, |api, cx| api.update_policy(change, cx));
    }
}

pub fn proposal(store: &Arc<Store>, conversation_id: &str, cx: &App) -> Option<ProposalEntry> {
    of(store, cx)?
        .read(cx)
        .proposals
        .get(conversation_id)
        .filter(|entry| !entry.proposal.direct)
        .cloned()
}

pub fn free_writing(
    store: &Arc<Store>,
    conversation_id: &str,
    cx: &App,
) -> Option<mcp::FreeWriting> {
    of(store, cx)?.read(cx).hub.free_writing(conversation_id)
}

pub fn grant_holder(store: &Arc<Store>, proposal: &Proposal, cx: &App) -> Option<String> {
    of(store, cx)?.read(cx).hub.grant_holder(proposal)
}

pub fn allow_free_writing(
    store: &Arc<Store>,
    conversation_id: &str,
    minutes: u32,
    proposal: &Proposal,
    cx: &mut App,
) {
    let Some(writer) = grant_holder(store, proposal, cx) else {
        return;
    };
    let until = chrono::Utc::now() + chrono::Duration::minutes(i64::from(minutes));
    grant_free_writing_until(
        store,
        conversation_id,
        until,
        Some(writer),
        proposal.agent.clone(),
        false,
        cx,
    );
}

/// A write window the user opens from the chat menu: any agent, also in a chat not allowed in Settings > MCP and CLI.
pub fn let_agents_write(
    store: &Arc<Store>,
    conversation_id: &str,
    until: DateTime<chrono::Utc>,
    cx: &mut App,
) {
    grant_free_writing_until(store, conversation_id, until, None, None, true, cx);
}

fn grant_free_writing_until(
    store: &Arc<Store>,
    conversation_id: &str,
    until: DateTime<chrono::Utc>,
    holder: Option<String>,
    agent: Option<String>,
    from_user: bool,
    cx: &mut App,
) {
    let Some(api) = of(store, cx) else {
        return;
    };
    api.update(cx, |api, cx| {
        api.hub
            .grant_free_writing(conversation_id, until, holder, agent, from_user);
        api.end_free_writing_at(conversation_id.to_owned(), until, cx);
        api.reconcile(cx);
        cx.notify();
    });
}

pub fn stop_free_writing(store: &Arc<Store>, conversation_id: &str, cx: &mut App) {
    if let Some(api) = of(store, cx) {
        api.update(cx, |api, cx| {
            api.hub.stop_free_writing(conversation_id);
            api.reconcile(cx);
            cx.notify();
        });
    }
}

pub fn direct_messages(store: &Arc<Store>, cx: &App) -> Vec<ProposalEntry> {
    let Some(api) = of(store, cx) else {
        return Vec::new();
    };
    api.read(cx)
        .proposals
        .values()
        .filter(|entry| entry.proposal.direct && entry.status == ProposalStatus::Pending)
        .cloned()
        .collect()
}

pub fn direct_reactions(store: &Arc<Store>, cx: &App) -> Vec<ReactionProposal> {
    let Some(api) = of(store, cx) else {
        return Vec::new();
    };
    api.read(cx)
        .reactions
        .values()
        .filter(|reaction| reaction.direct)
        .cloned()
        .collect()
}

pub fn owns_store(store: &Arc<Store>, cx: &App) -> bool {
    of(store, cx).is_some()
}

/// Opens the message of a draft or an agent run in the home org while `app` shows a guest org. `false` when `app` is
/// the home org itself, or does not know it.
pub fn open_in_home_org(
    app: &Entity<AppState>,
    conversation_id: &str,
    message_id: &str,
    cx: &mut App,
) -> bool {
    let state = app.read(cx);
    if owns_store(&state.store, cx) {
        return false;
    }
    let Some(home) = state.orgs.list.iter().find(|org| !org.guest).cloned() else {
        return false;
    };
    app.update(cx, |state, cx| {
        state.switch_org_to_message(&home, conversation_id.into(), message_id.into(), cx)
    });
    true
}

pub fn take_for_edit(store: &Arc<Store>, proposal: &Proposal, cx: &mut App) -> bool {
    of(store, cx).is_some_and(|api| {
        api.update(cx, |api, cx| {
            // The hub let go of an outdated draft already, only its card still holds the files.
            let outdated = api
                .proposals
                .get(&proposal.conversation_id)
                .is_some_and(|entry| {
                    entry.proposal.id == proposal.id
                        && matches!(entry.status, ProposalStatus::Stale { .. })
                });
            if !outdated && !api.hub.resolve(&proposal.id, Outcome::Edited) {
                return false;
            }
            api.proposals.remove(&proposal.conversation_id);
            cx.notify();
            true
        })
    })
}

/// Teams has taken the message of this draft. False when the draft is gone meanwhile.
pub fn take_sent(store: &Arc<Store>, proposal: &Proposal, cx: &mut App) -> bool {
    of(store, cx).is_some_and(|api| {
        api.update(cx, |api, cx| {
            if !api.hub.resolve(&proposal.id, Outcome::Sent) {
                return false;
            }
            api.proposals.remove(&proposal.conversation_id);
            cx.notify();
            true
        })
    })
}

/// Right before a draft goes out: resolves it as sent. False when the user took the right to
/// write without a review away meanwhile; then it stays as a draft that waits for them.
pub fn take_for_sending(
    store: &Arc<Store>,
    proposal: &Proposal,
    target: store::OutboxTarget,
    cx: &mut App,
) -> bool {
    if !proposal.direct {
        resolve_proposal(store, &proposal.conversation_id, Outcome::Sent, cx);
        return true;
    }
    of(store, cx).is_some_and(|api| {
        api.update(cx, |api, cx| {
            let taken = api.hub.take_direct(proposal, target);
            let conversation_id = &proposal.conversation_id;
            let current = (api.proposals.get_mut(conversation_id))
                .filter(|entry| entry.proposal.id == proposal.id);
            if let Some(entry) = current {
                entry.proposal.direct = false;
                if taken {
                    api.proposals.remove(conversation_id);
                }
            }
            cx.notify();
            taken
        })
    })
}

pub fn begin_upload(
    store: &Arc<Store>,
    proposal: &Proposal,
    cx: &mut App,
) -> Option<Arc<AgentHub>> {
    of(store, cx)?.update(cx, |api, cx| {
        let entry = api.proposals.get_mut(&proposal.conversation_id)?;
        if entry.proposal.id != proposal.id
            || !matches!(
                entry.status,
                ProposalStatus::Pending | ProposalStatus::Failed { .. }
            )
            || !api.hub.begin_upload(proposal)
        {
            return None;
        }
        entry.status = ProposalStatus::Uploading;
        cx.notify();
        Some(api.hub.clone())
    })
}

pub fn upload_failed(store: &Arc<Store>, proposal: &Proposal, reason: String, cx: &mut App) {
    if let Some(api) = of(store, cx) {
        api.update(cx, |api, cx| {
            api.hub.hold(&proposal.id);
            if let Some(entry) = api.proposals.get_mut(&proposal.conversation_id)
                && entry.proposal.id == proposal.id
                && entry.status == ProposalStatus::Uploading
            {
                entry.proposal.direct = false;
                entry.status = ProposalStatus::Failed { reason };
                cx.notify();
            }
        });
    }
}

pub fn hold_for_review(store: &Arc<Store>, conversation_id: &str, cx: &mut App) {
    if let Some(api) = of(store, cx) {
        api.update(cx, |api, cx| {
            if let Some(entry) = api.proposals.get_mut(conversation_id) {
                entry.proposal.direct = false;
                api.hub.hold(&entry.proposal.id);
                cx.notify();
            }
        });
    }
}

pub fn hold_reaction_for_review(
    store: &Arc<Store>,
    conversation_id: &str,
    message_id: &str,
    cx: &mut App,
) {
    if let Some(api) = of(store, cx) {
        api.update(cx, |api, cx| {
            let key = (conversation_id.to_owned(), message_id.to_owned());
            if let Some(reaction) = api.reactions.get_mut(&key) {
                reaction.direct = false;
                cx.notify();
            }
        });
    }
}

pub fn reaction_proposals(
    store: &Arc<Store>,
    conversation_id: &str,
    cx: &App,
) -> HashMap<String, ReactionProposal> {
    let Some(api) = of(store, cx) else {
        return HashMap::new();
    };
    api.read(cx)
        .reactions
        .values()
        .filter(|reaction| reaction.conversation_id == conversation_id && !reaction.direct)
        .map(|reaction| (reaction.message_id.clone(), reaction.clone()))
        .collect()
}

pub fn begin_reaction_execution(store: &Arc<Store>, proposal_id: &str, cx: &App) -> bool {
    of(store, cx).is_some_and(|api| api.read(cx).hub.begin_reaction_execution(proposal_id))
}

pub fn begin_direct_reaction_execution(store: &Arc<Store>, proposal_id: &str, cx: &App) -> bool {
    of(store, cx).is_some_and(|api| {
        api.read(cx)
            .hub
            .begin_direct_reaction_execution(proposal_id)
    })
}

pub fn release_reaction_execution(store: &Arc<Store>, proposal_id: &str, cx: &App) {
    if let Some(api) = of(store, cx) {
        api.read(cx).hub.release_reaction_execution(proposal_id);
    }
}

pub fn resolve_reaction_proposal(
    store: &Arc<Store>,
    conversation_id: &str,
    message_id: &str,
    proposal_id: &str,
    outcome: ReactionOutcome,
    cx: &mut App,
) {
    if let Some(api) = of(store, cx) {
        api.update(cx, |api, cx| {
            api.resolve_reaction(conversation_id, message_id, proposal_id, outcome, cx)
        });
    }
}

pub fn pending_agents(store: &Arc<Store>, cx: &App) -> HashMap<String, &'static str> {
    let Some(api) = of(store, cx) else {
        return HashMap::new();
    };
    api.read(cx)
        .proposals
        .iter()
        .filter(|(_, entry)| {
            !entry.proposal.direct && !matches!(entry.status, ProposalStatus::Stale { .. })
        })
        .map(|(conversation_id, entry)| {
            (
                conversation_id.clone(),
                agent_label(entry.proposal.agent.as_deref()),
            )
        })
        .collect()
}

pub fn pending_proposals(store: &Arc<Store>, cx: &App) -> Vec<PendingProposal> {
    of(store, cx).map_or_else(Vec::new, |api| api.read(cx).pending_proposals())
}

pub fn unseen_proposal_count(store: &Arc<Store>, cx: &App) -> usize {
    pending_proposals(store, cx)
        .iter()
        .filter(|pending| !pending.seen)
        .count()
}

/// For the badge of the app, which counts what waits in any account.
pub fn unseen_in_every_account(cx: &App) -> usize {
    let stores = apis(cx).iter().map(|api| &api.read(cx).store);
    stores.map(|store| unseen_proposal_count(store, cx)).sum()
}

pub fn mark_proposal_seen(store: &Arc<Store>, proposal_id: &str, cx: &mut App) {
    mark_proposals_seen(store, cx, |pending| pending.id == proposal_id);
}

pub fn mark_conversation_proposals_seen(store: &Arc<Store>, conversation_id: &str, cx: &mut App) {
    mark_proposals_seen(store, cx, |pending| {
        pending.conversation_id == conversation_id
    });
}

pub fn mark_all_proposals_seen(store: &Arc<Store>, cx: &mut App) {
    mark_proposals_seen(store, cx, |_| true);
}

fn mark_proposals_seen(
    store: &Arc<Store>,
    cx: &mut App,
    matches: impl Fn(&PendingProposal) -> bool,
) {
    let Some(api) = of(store, cx) else {
        return;
    };
    let fresh: Vec<String> = api
        .read(cx)
        .pending_proposals()
        .into_iter()
        .filter(|pending| !pending.seen && matches(pending))
        .map(|pending| pending.id)
        .collect();
    if fresh.is_empty() {
        return;
    }
    api.update(cx, |api, cx| api.mark_seen(fresh, cx));
}

/// The pending draft of a conversation goes out as this outbox row.
pub fn expect_delivery(store: &Arc<Store>, proposal_id: &str, outbox_id: &str, cx: &App) {
    if let Some(api) = of(store, cx) {
        api.read(cx).hub.expect_delivery(proposal_id, outbox_id);
    }
}

pub fn recent_attachment_sends(store: &Arc<Store>, cx: &App) -> Vec<(String, Vec<String>)> {
    of(store, cx)
        .map(|api| api.read(cx).hub.recent_attachment_sends())
        .unwrap_or_default()
}

pub fn settle_delivery(
    store: &Arc<Store>,
    outbox_id: &str,
    result: mcp::DeliveryResult,
    cx: &mut App,
) {
    if let Some(api) = of(store, cx) {
        api.update(cx, |api, cx| {
            api.hub.settle_delivery(outbox_id, result);
            cx.notify();
        });
    }
}

pub fn report_message_batch(
    store: &Arc<Store>,
    proposal_id: &str,
    conversation_id: &str,
    sent: Vec<String>,
    held: Vec<String>,
    reason: Option<String>,
    cx: &App,
) {
    if let Some(api) = of(store, cx) {
        api.read(cx)
            .hub
            .report_message_batch(proposal_id, conversation_id, sent, held, reason);
    }
}

pub fn may_continue_direct(
    store: &Arc<Store>,
    proposal: &Proposal,
    target: store::OutboxTarget,
    cx: &App,
) -> bool {
    of(store, cx).is_some_and(|api| api.read(cx).hub.may_continue_direct(proposal, target))
}

pub fn resolve_proposal(store: &Arc<Store>, conversation_id: &str, outcome: Outcome, cx: &mut App) {
    if let Some(api) = of(store, cx) {
        api.update(cx, |api, cx| api.resolve(conversation_id, outcome, cx));
    }
}

pub fn request_revision(
    store: &Arc<Store>,
    conversation_id: &str,
    proposal_id: &str,
    feedback: &str,
    cx: &mut App,
) {
    let Some(api) = of(store, cx) else {
        return;
    };
    api.update(cx, |api, cx| {
        let Some(entry) = api.proposals.get(conversation_id) else {
            return;
        };
        if entry.proposal.id != proposal_id
            || matches!(
                entry.status,
                ProposalStatus::Stale { .. } | ProposalStatus::Uploading
            )
        {
            return;
        }
        if api
            .hub
            .request_revision(&entry.proposal.id, feedback)
            .is_some()
        {
            api.proposals.remove(conversation_id);
            cx.notify();
        }
    });
}

pub fn revision(store: &Arc<Store>, conversation_id: &str, cx: &App) -> Option<mcp::Revision> {
    of(store, cx)?.read(cx).hub.revision(conversation_id)
}

pub fn revision_reaches_agent(store: &Arc<Store>, revision: &mcp::Revision, cx: &App) -> bool {
    of(store, cx).is_none_or(|api| api.read(cx).hub.revision_reaches_agent(revision))
}

pub fn mark_revision_delivered(conversation_id: &str, proposal_id: &str, cx: &App) {
    if let Some(api) = first(cx) {
        api.read(cx)
            .hub
            .mark_revision_delivered(conversation_id, proposal_id);
    }
}

pub fn forget_unseen_outcomes(proposal_ids: &[&str], writers: &[String], cx: &App) {
    if let Some(api) = first(cx) {
        api.read(cx)
            .hub
            .forget_unseen_outcomes(proposal_ids, writers);
    }
}

pub fn dismiss_revision(store: &Arc<Store>, conversation_id: &str, cx: &mut App) {
    if let Some(api) = of(store, cx) {
        api.update(cx, |api, cx| {
            api.hub.dismiss_revision(conversation_id);
            api.revision_watchers.remove(conversation_id);
            cx.notify();
        });
    }
}

pub fn fail_proposal(store: &Arc<Store>, conversation_id: &str, reason: String, cx: &mut App) {
    if let Some(api) = of(store, cx) {
        api.update(cx, |api, cx| {
            if let Some(entry) = api.proposals.get_mut(conversation_id) {
                entry.status = ProposalStatus::Failed { reason };
                cx.notify();
            }
        });
    }
}

pub fn user_typing(store: &Arc<Store>, conversation_id: &str, cx: &App) {
    if let Some(api) = of(store, cx) {
        api.read(cx).hub.user_typing(conversation_id);
    }
}

pub fn user_sent(store: &Arc<Store>, conversation_id: &str, cx: &App) {
    if let Some(api) = of(store, cx) {
        api.read(cx).hub.user_sent(conversation_id);
    }
}

fn note_caption(app: &Entity<AppState>, line: &CaptionLine, cx: &App) {
    let Some(api) = of_account(app.read(cx), cx) else {
        return;
    };
    let hub = &api.read(cx).hub;
    let policy = hub.policy();
    if policy.enabled && policy.transcripts {
        hub.push_call_caption(
            &line.thread,
            line.call_id,
            &line.caption_id,
            &line.speaker,
            &line.text,
        );
    }
}

fn clear_captions(app: &Entity<AppState>, meeting_chat_id: &str, call_id: u64, cx: &App) {
    if let Some(api) = of_account(app.read(cx), cx) {
        api.read(cx)
            .hub
            .clear_call_captions(meeting_chat_id, call_id);
    }
}

fn forward_revision(hub: &AgentHub, revision: &mcp::Revision, cx: &mut Context<AgentApi>) {
    let (Some(session_id), Some(runs)) =
        (revision.session_id.clone(), crate::agents::runs_handle(cx))
    else {
        return;
    };
    let writer = hub.revision_writer(revision);
    if writer.as_deref() != Some(format!("session:{session_id}").as_str()) {
        return;
    }
    let keep_send_at = revision.send_at.map_or_else(String::new, |send_at| {
        format!(
            " Keep send_at {} unless the feedback says otherwise.",
            send_at.to_rfc3339()
        )
    });
    let prompt = format!(
        "The user asked for changes to your draft in conversation {} (proposal {}): {}\nWrite the message again with write_message.{keep_send_at}",
        revision.conversation_id, revision.proposal_id, revision.feedback
    );
    let step = tr_with(
        "agent_run.revision_requested",
        &[("feedback", revision.feedback.as_str())],
    );
    let held = crate::agents::HeldRevision {
        conversation_id: revision.conversation_id.clone(),
        proposal_id: revision.proposal_id.clone(),
        prompt,
        step,
    };
    cx.defer(move |cx| runs.update(cx, |runs, cx| runs.resume_when_idle(&session_id, held, cx)));
}

impl AgentApi {
    /// One timer per conversation, using the writer's actual last call.
    fn watch_listening(&mut self, conversation_id: String, cx: &mut Context<Self>) {
        let Some(deadline) = self
            .hub
            .revision(&conversation_id)
            .and_then(|revision| self.hub.revision_deadline(&revision))
        else {
            self.revision_watchers.remove(&conversation_id);
            return;
        };
        if self.revision_watchers.contains_key(&conversation_id) {
            return;
        }
        let watch = conversation_id.clone();
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(deadline.saturating_duration_since(std::time::Instant::now()))
                .await;
            this.update(cx, |api, cx| {
                api.revision_watchers.remove(&watch);
                api.watch_listening(watch, cx);
                cx.notify();
            })
            .ok();
        });
        self.revision_watchers.insert(conversation_id, task);
    }

    fn end_free_writing_at(
        &self,
        conversation_id: String,
        until: DateTime<chrono::Utc>,
        cx: &mut Context<Self>,
    ) {
        let lasting = (until - chrono::Utc::now()).to_std().unwrap_or_default();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(lasting).await;
            this.update(cx, |api, cx| {
                if api.hub.free_writing(&conversation_id).is_none() {
                    api.hub.stop_free_writing(&conversation_id);
                    api.reconcile(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Lets a test propose as an agent of this account does.
    #[cfg(any(test, feature = "test-support"))]
    pub fn hub(&self) -> &Arc<AgentHub> {
        &self.hub
    }

    pub fn status(&self) -> &ServerStatus {
        &self.status
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn regenerate_token(&mut self, cx: &mut Context<Self>) {
        if let Ok(token) = mcp::regenerate_token(&self.store) {
            self.hub.clear_session_tokens();
            let previous = std::mem::replace(&mut self.token, token);
            self.reinstall_agent_configs(&previous, cx);
            if self.hub.policy().enabled {
                self.start_server(cx);
            }
            cx.notify();
        }
    }

    pub fn pending_proposals(&self) -> Vec<PendingProposal> {
        pending::collect(
            &self.proposals,
            &self.reactions,
            &self.reaction_excerpts,
            &self.seen_proposals,
        )
    }

    fn mark_seen(&mut self, proposal_ids: Vec<String>, cx: &mut Context<Self>) {
        self.seen_proposals.extend(proposal_ids);
        let pending: HashSet<String> = self
            .pending_proposals()
            .into_iter()
            .map(|pending| pending.id)
            .collect();
        self.seen_proposals.retain(|id| pending.contains(id));
        let _ = self.store.set_meta(
            SEEN_PROPOSALS_KEY,
            &pending::encode_seen(&self.seen_proposals),
        );
        cx.notify();
    }

    pub fn reinstall_note(&self) -> Option<&str> {
        self.reinstall_note.as_deref()
    }

    /// Gives the agents that hold `previous_token`, or a key that an earlier write did not replace
    /// everywhere, the present address and key.
    fn reinstall_agent_configs(&mut self, previous_token: &str, cx: &mut Context<Self>) {
        if !(self.replaced_tokens.iter()).any(|token| token == previous_token) {
            self.replaced_tokens.push(previous_token.to_owned());
            // The next start goes on when the app closes before every config is written.
            let _ = mcp::save_replaced_tokens(&self.store, &self.replaced_tokens);
        }
        // One write after the other, or an older address or key could be written last.
        if self.reinstalling {
            self.reinstall_again = true;
            return;
        }
        self.write_agent_configs(cx);
    }

    fn write_agent_configs(&mut self, cx: &mut Context<Self>) {
        self.reinstalling = true;
        let endpoint = McpEndpoint {
            url: endpoint_url(self.hub.saved_policy().port),
            token: self.token.clone(),
        };
        let (name, own_tokens) = (self.server_name.clone(), self.replaced_tokens.clone());
        let homes = config_homes(self.demo, cx);
        let task = cx.background_spawn(async move {
            let homes = homes();
            let results = mcp::install::reinstall_all(&name, &own_tokens, &endpoint, &homes);
            (results, homes.incomplete)
        });
        cx.spawn(async move |this, cx| {
            let (results, incomplete) = task.await;
            this.update(cx, |this, cx| {
                this.reinstalling = false;
                if std::mem::take(&mut this.reinstall_again) {
                    this.write_agent_configs(cx);
                    return;
                }
                if !incomplete && results.iter().all(|(_, result)| result.is_ok()) {
                    this.replaced_tokens.clear();
                    let _ = mcp::save_replaced_tokens(&this.store, &[]);
                }
                this.reinstall_note = results.into_iter().find_map(|(target, result)| {
                    result.err().map(|error| {
                        tr_with(
                            "agent_api.could_not_update",
                            &[
                                ("target", target.label()),
                                ("error", &describe_install_error(&error)),
                            ],
                        )
                    })
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn update_policy(&mut self, change: impl FnOnce(&mut AgentPolicy), cx: &mut Context<Self>) {
        let mut policy = self.hub.saved_policy();
        let previous_port = policy.port;
        change(&mut policy);
        let port_changed = policy.port != previous_port;
        // Revocations must take effect even when the database cannot be written.
        self.hub.set_policy(policy);
        self.save_policy(cx);
        self.reconcile(cx);
        if port_changed {
            self.reinstall_agent_configs(&self.token.clone(), cx);
        }
    }

    pub fn save_policy(&mut self, cx: &mut Context<Self>) {
        self.policy_save_failed = mcp::save_policy(&self.store, &self.hub.saved_policy()).is_err();
        cx.notify();
    }

    fn apply_ui_event(
        &mut self,
        event: mcp::UiEvent,
        pictures: Vec<ProposalPicture>,
        cx: &mut Context<Self>,
    ) {
        if let mcp::UiEvent::RevisionRequested(revision) = &event {
            self.revision_watchers.remove(&revision.conversation_id);
            forward_revision(&self.hub, revision, cx);
            self.watch_listening(revision.conversation_id.clone(), cx);
        }
        if let mcp::UiEvent::AgentListening { conversation_id } = &event {
            self.watch_listening(conversation_id.clone(), cx);
        }
        let of_own_agents = matches!(
            event,
            mcp::UiEvent::WakeupScheduled(_)
                | mcp::UiEvent::FollowUpScheduled(_)
                | mcp::UiEvent::MessageArrived { .. }
        );
        if of_own_agents && !self.is_first {
            return;
        }
        if let mcp::UiEvent::WakeupScheduled(wakeup) = event {
            if let Some(runs) = crate::agents::runs_handle(cx) {
                cx.defer(move |cx| runs.update(cx, |runs, cx| runs.schedule_wakeup(wakeup, cx)));
            }
            return;
        }
        if let mcp::UiEvent::FollowUpScheduled(follow_up) = event {
            if let Some(runs) = crate::agents::runs_handle(cx) {
                cx.defer(move |cx| {
                    runs.update(cx, |runs, cx| runs.schedule_follow_up(follow_up, cx))
                });
            }
            return;
        }
        if let mcp::UiEvent::MessageArrived {
            conversation_id,
            sender_is_me,
            created_at,
        } = event
        {
            if let Some(runs) = crate::agents::runs_handle(cx) {
                cx.defer(move |cx| {
                    runs.update(cx, |runs, cx| {
                        runs.message_arrived(&conversation_id, sender_is_me, created_at, cx)
                    })
                });
            }
            return;
        }
        if let mcp::UiEvent::NewChatDrafted(draft) = event {
            let id = draft.id.clone();
            if !self.hub.new_chat_waits(&id) {
                return;
            }
            let policy = self.hub.policy();
            // The addresses were looked up since the first check.
            let answer = if policy.enabled && policy.write {
                let app = self.app.as_ref().and_then(WeakEntity::upgrade);
                new_chat::offer(draft, app, cx)
                    .map_err(|refused| new_chat::refusal(refused, &policy))
            } else {
                Err("writing is turned off".to_owned())
            };
            self.hub.new_chat_answered(&id, answer);
            return;
        }
        if let mcp::UiEvent::AppAsked { id, request } = event {
            // The answer reads the app state, which can be reading this entity.
            let (hub, store) = (self.hub.clone(), self.store.clone());
            if matches!(request, mcp::AppRequest::Devices) {
                let listed = app_requests::list_devices(store, cx);
                cx.background_spawn(async move { hub.app_answered(id, listed.await) })
                    .detach();
                return;
            }
            cx.defer(move |cx| hub.app_answered(id, app_requests::answer(request, &store, cx)));
            return;
        }
        if matches!(event, mcp::UiEvent::TypedDraftChanged) {
            cx.emit(TypedDraftChanged);
            return;
        }
        if matches!(event, mcp::UiEvent::ChangeProposalsChanged) {
            // The notice reads this entity.
            let api = cx.entity();
            cx.defer(move |cx| {
                let (pending, mut announced) = api.update(cx, |api, _| {
                    let announced = std::mem::take(&mut api.announced_changes);
                    (api.hub.pending_changes(), announced)
                });
                let app = api.read(cx).app.as_ref().and_then(WeakEntity::upgrade);
                changes::announce(&mut announced, pending, app, cx);
                api.update(cx, |api, _| api.announced_changes = announced);
            });
            cx.notify();
            return;
        }
        if matches!(event, mcp::UiEvent::MeetingProposalsChanged) {
            let pending = self.hub.pending_meetings();
            for proposal in meetings::unannounced(&self.announced_meetings, &pending) {
                if let Some(app) = self.app.as_ref().and_then(WeakEntity::upgrade) {
                    meetings::announce(proposal, &app, cx);
                }
            }
            self.announced_meetings = pending.into_iter().map(|proposal| proposal.id).collect();
        }
        if let mcp::UiEvent::ReactionProposalChanged(reaction) = &event
            && let Some(excerpt) = pending::reacted_excerpt(
                &self.store,
                &reaction.conversation_id,
                &reaction.message_id,
            )
        {
            self.reaction_excerpts.insert(reaction.id.clone(), excerpt);
        }
        bridge::apply(
            &mut self.proposals,
            &mut self.reactions,
            event,
            pictures,
            &self.store,
        );
        let reactions = &self.reactions;
        self.reaction_excerpts
            .retain(|id, _| reactions.values().any(|reaction| &reaction.id == id));
        cx.notify();
    }

    fn resolve(&mut self, conversation_id: &str, outcome: Outcome, cx: &mut Context<Self>) {
        let Some(entry) = self.proposals.remove(conversation_id) else {
            return;
        };
        if !matches!(entry.status, ProposalStatus::Stale { .. }) {
            self.hub.resolve(&entry.proposal.id, outcome);
        }
        cx.notify();
    }

    fn resolve_reaction(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        proposal_id: &str,
        outcome: ReactionOutcome,
        cx: &mut Context<Self>,
    ) {
        let key = (conversation_id.to_owned(), message_id.to_owned());
        if self
            .reactions
            .get(&key)
            .is_none_or(|reaction| reaction.id != proposal_id)
        {
            return;
        }
        if self.hub.resolve_reaction(proposal_id, outcome) {
            self.reactions.remove(&key);
            cx.notify();
        }
    }

    fn reconcile(&mut self, cx: &mut Context<Self>) {
        let policy = self.hub.policy();
        let wanted = policy.enabled;
        match (wanted, &self.status) {
            (false, ServerStatus::Off) => {}
            (false, _) => self.stop_server(cx),
            (true, ServerStatus::Running(port))
                if *port == policy.port && self.running_host == policy.allowed_host => {}
            (true, _) => self.start_server(cx),
        }
    }

    fn stop_server(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        if let Some(server) = self.server.take() {
            drop(runtime::spawn(server.shutdown()));
        }
        self.running_host = None;
        self.status = ServerStatus::Off;
        cx.notify();
    }

    fn start_server(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let previous = self.server.take();
        if self.token.is_empty() {
            // It could not be read or saved when the app started.
            self.token = mcp::load_or_create_token(&self.store).unwrap_or_default();
        }
        let (hub, source, token) = (self.hub.clone(), self.source.clone(), self.token.clone());
        let policy = self.hub.policy();
        let port = policy.port;
        let host = policy.allowed_host;
        self.status = ServerStatus::Starting;
        let receiver = runtime::spawn(async move {
            if let Some(previous) = previous {
                previous.shutdown().await;
            }
            mcp::start(hub, source, port, token).await
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = receiver.await else {
                return;
            };
            this.update(cx, |this, cx| {
                this.finish_start(generation, port, host, result, cx)
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn finish_start(
        &mut self,
        generation: u64,
        port: u16,
        host: Option<String>,
        result: Result<ServerHandle, mcp::ServerError>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            if let Ok(server) = result {
                drop(runtime::spawn(server.shutdown()));
            }
            return;
        }
        match result {
            Ok(server) => {
                if self.demo {
                    let (name, url) = (self.server_name.clone(), endpoint_url(port));
                    let name = if self.is_first {
                        "mcp".to_owned()
                    } else {
                        name
                    };
                    println!("{name}: {url} token={}", self.token);
                }
                self.server = Some(server);
                self.running_host = host;
                self.status = ServerStatus::Running(port);
            }
            Err(mcp::ServerError::PortInUse { port }) => {
                self.status = ServerStatus::PortInUse(port)
            }
            Err(error) => self.status = ServerStatus::Failed(describe_server_error(&error)),
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use mcp::{NewProposal, Proposal, ProposalFile};
    use store::Store;
    use store::account::Account;

    use super::{
        ProposalStatus, agent_label, begin_upload, demo_port, first, init, of, proposal,
        take_for_edit, update_policy, upload_failed, watch,
    };
    use crate::app_state::{AppEvent, AppState, CaptionLine, Mode};

    /// The demo's agent server answers from the network thread.
    fn start_demo(store: Arc<Store>, cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| init(store, true, cx));
    }

    #[gpui_kit::test]
    fn a_folder_stays_revoked_while_saving_fails_and_after_retry(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("teams.db");
        let store = Arc::new(Store::open(&path).unwrap());
        let original = mcp::AgentPolicy {
            send_local_attachments: true,
            attachment_folders: ["reports".to_owned()].into(),
            ..Default::default()
        };
        mcp::save_policy(&store, &original).unwrap();
        let read_only = Arc::new(Store::open_read_only(&path).unwrap().unwrap());
        cx.update(|cx| {
            init(read_only.clone(), false, cx);
            update_policy(&home(cx), cx, |policy| policy.attachment_folders.clear());
            assert!(super::policy(&home(cx), cx).attachment_folders.is_empty());
            assert!(super::policy_save_failed(&home(cx), cx));
            assert_eq!(mcp::load_policy(&store), original);

            read_only.take_app_settings_from(store.clone());
            first(cx).unwrap().update(cx, |api, cx| api.save_policy(cx));
            assert!(!super::policy_save_failed(&home(cx), cx));
            assert!(mcp::load_policy(&store).attachment_folders.is_empty());
        });
    }

    #[gpui_kit::test]
    async fn a_recovered_post_confirms_the_original_delivery(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (app, hub) = cx.update(|cx| {
            let store = Arc::new(Store::open_in_memory().unwrap());
            init(store.clone(), false, cx);
            let app = cx.new(|_| AppState::new(store, Mode::default()));
            watch(&app, cx);
            (app, first(cx).unwrap().read(cx).hub.clone())
        });
        hub.expect_delivery("proposal", "out");
        hub.settle_delivery("out", Err("interrupted".into()));
        app.update(cx, |_, cx| {
            cx.emit(AppEvent::Outbox {
                conversation_id: "rekeyed".into(),
                posted: Some(state::outbox::ResentMessage {
                    outbox_id: "out".into(),
                    message_id: Some("message".into()),
                }),
            });
        });
        cx.run_until_parked();
        assert_eq!(
            hub.delivery("proposal", Duration::ZERO).await,
            Some(Ok(Some("message".into())))
        );
    }

    #[gpui_kit::test]
    async fn a_restore_card_does_nothing_once_the_message_cannot_come_back(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let chat = "demo-chat-mara";
        let store = Arc::new(Store::open_in_memory().unwrap());
        let message = |id: &str, deleted| store::MessageRecord {
            conversation_id: chat.to_owned(),
            message_id: id.to_owned(),
            deleted,
            attachments_json: "[]".to_owned(),
            ..store::MessageRecord::default()
        };
        store
            .upsert_messages(&[
                message("gone", true),
                message("back", false),
                message("late", true),
            ])
            .unwrap();
        start_demo(store.clone(), cx);
        let (app, hub) = cx.update(|cx| {
            let mode = Mode {
                demo: true,
                ..Mode::default()
            };
            let app = cx.new(|_| AppState::new(store.clone(), mode));
            watch(&app, cx);
            (app, first(cx).unwrap().read(cx).hub.clone())
        });
        app.update(cx, |state, _| {
            for id in ["gone", "back"] {
                let now = chrono::Utc::now();
                (state.restorable_deletes).remember(&state.store, chat, id, now);
            }
        });
        for (id, expected) in [
            ("gone", mcp::ChangeOutcome::Done),
            ("back", mcp::ChangeOutcome::Stale),
            ("late", mcp::ChangeOutcome::Stale),
        ] {
            let change = mcp::ReviewedChange::RestoreMessage {
                conversation_id: chat.to_owned(),
                message_id: id.to_owned(),
                sent_at: chrono::Utc::now(),
                channel: None,
            };
            let proposal = hub.propose_change(chat.to_owned(), change, None).unwrap();
            let since = hub.last_seq();
            cx.update(|cx| super::changes::accept(&store, &proposal.id, cx));
            let (events, _) = hub.wait_events(Some(since), Duration::ZERO).await;
            let outcome = events.iter().find_map(|event| match &event.kind {
                mcp::EventKind::ChangeResolved { outcome, .. } => Some(*outcome),
                _ => None,
            });
            assert_eq!(outcome, Some(expected), "{id}");
        }
    }

    /// A personal account has calls, but no engine for its chats.
    #[gpui_kit::test]
    async fn a_call_card_works_without_the_engine_of_the_chats(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        start_demo(store.clone(), cx);
        let (_app, hub) = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
            watch(&app, cx);
            (app, first(cx).unwrap().read(cx).hub.clone())
        });
        hub.set_policy(mcp::AgentPolicy {
            enabled: true,
            calls: true,
            ..hub.saved_policy()
        });
        let accept = mcp::ReviewedChange::CallAccept {
            ring_id: 5,
            call_title: "Ada".to_owned(),
            video: false,
        };
        let proposal = hub.propose_change(String::new(), accept, None).unwrap();
        let since = hub.last_seq();
        cx.update(|cx| super::changes::accept(&store, &proposal.id, cx));
        let (events, _) = hub.wait_events(Some(since), Duration::ZERO).await;
        let answered = events.iter().any(|event| {
            let stale = mcp::ChangeOutcome::Stale;
            matches!(&event.kind, mcp::EventKind::ChangeResolved { outcome, .. } if *outcome == stale)
        });
        assert!(answered, "nothing rings here");
    }

    fn propose_file(cx: &mut TestAppContext) -> Proposal {
        start_demo(Arc::new(Store::open_in_memory().unwrap()), cx);
        let draft = cx.update(|cx| {
            first(cx)
                .unwrap()
                .read(cx)
                .hub
                .add_proposal(NewProposal {
                    conversation_id: "c1".into(),
                    files: vec![ProposalFile {
                        name: "notes.md".into(),
                        path: None,
                        bytes: Arc::new(b"# Notes".to_vec()),
                    }],
                    ..Default::default()
                })
                .unwrap()
        });
        cx.run_until_parked();
        draft
    }

    #[gpui_kit::test]
    fn an_outdated_draft_can_still_be_edited_once(cx: &mut TestAppContext) {
        let draft = propose_file(cx);
        cx.update(|cx| super::user_sent(&home(cx), "c1", cx));
        cx.run_until_parked();
        cx.update(|cx| {
            let entry = proposal(&home(cx), "c1", cx).unwrap();
            assert!(matches!(entry.status, ProposalStatus::Stale { .. }));
            assert_eq!(entry.proposal.files, draft.files);
            assert!(take_for_edit(&home(cx), &draft, cx));
            assert!(proposal(&home(cx), "c1", cx).is_none());
            assert!(!take_for_edit(&home(cx), &draft, cx));
        });
    }

    /// The demo starts without write access, as after the user took it back.
    #[gpui_kit::test]
    fn a_failed_upload_keeps_the_draft_for_a_retry_or_an_edit(cx: &mut TestAppContext) {
        let draft = propose_file(cx);
        cx.update(|cx| {
            assert!(begin_upload(&home(cx), &draft, cx).is_some());
            assert!(
                begin_upload(&home(cx), &draft, cx).is_none(),
                "one upload at a time"
            );
            super::user_sent(&home(cx), "c1", cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let status = |cx: &gpui_kit::App| proposal(&home(cx), "c1", cx).unwrap().status;
            assert_eq!(status(cx), ProposalStatus::Uploading);
            upload_failed(&home(cx), &draft, "offline".into(), cx);
            assert!(matches!(status(cx), ProposalStatus::Failed { .. }));
            assert!(begin_upload(&home(cx), &draft, cx).is_some());
            upload_failed(&home(cx), &draft, "offline".into(), cx);
            assert!(take_for_edit(&home(cx), &draft, cx));
        });
    }

    #[gpui_kit::test]
    fn a_scheduled_draft_stays_until_teams_took_it(cx: &mut TestAppContext) {
        let draft = propose_file(cx);
        cx.update(|cx| {
            assert!(begin_upload(&home(cx), &draft, cx).is_some());
            super::user_sent(&home(cx), "c1", cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            upload_failed(&home(cx), &draft, "offline".into(), cx);
            assert!(proposal(&home(cx), "c1", cx).is_some());
            assert!(begin_upload(&home(cx), &draft, cx).is_some());
            assert!(super::take_sent(&home(cx), &draft, cx));
            assert!(proposal(&home(cx), "c1", cx).is_none());
            assert!(
                !super::take_sent(&home(cx), &draft, cx),
                "discarded meanwhile"
            );
        });
    }

    #[test]
    fn demo_port_is_free_unless_configured() {
        let picked = demo_port(None);
        assert_ne!(picked, 0);
        assert!(std::net::TcpListener::bind(("127.0.0.1", picked)).is_ok());
        assert_ne!(demo_port(Some("not a port".into())), 0);
        assert_eq!(demo_port(Some("48000".into())), 48000);
    }

    #[test]
    fn agent_labels_know_the_common_agents() {
        assert_eq!(agent_label(Some("claude")), "Claude");
        assert_eq!(agent_label(Some("Copilot")), "Copilot");
        assert_eq!(agent_label(Some("codex")), "Codex");
        assert_eq!(agent_label(Some("other")), "Agent");
        assert_eq!(agent_label(None), "Agent");
    }

    #[gpui_kit::test]
    fn an_edited_command_decides_at_once_whether_its_session_can_be_woken(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let run = crate::agents::fixtures::finished_run(1);
        crate::agents::store::save_runs(&store, std::slice::from_ref(&run));
        start_demo(store.clone(), cx);
        cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store, Mode::default()));
            crate::agents::install(app, cx);
        });
        let schedule_with = |command: &str| {
            cx.update(|cx| {
                let runs = crate::agents::runs_handle(cx).unwrap();
                runs.update(cx, |runs, cx| {
                    runs.update_settings(|settings| settings.agents[0].command = command.into(), cx)
                });
                let hub = first(cx).unwrap().read(cx).hub.clone();
                hub.schedule_wakeup(&run.session_id, Duration::from_secs(600), "check", "PR")
            })
        };
        assert!(schedule_with("claude -p --session-id {session_id}").is_ok());
        let refusal = schedule_with("codex exec {prompt}").unwrap_err();
        assert!(refusal.contains("can't be woken"), "{refusal}");
        assert!(schedule_with("claude -p --session-id {session_id}").is_ok());
    }

    #[gpui_kit::test]
    fn captions_of_a_watched_org_reach_the_hub_and_end_with_the_call(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        start_demo(store.clone(), cx);
        let app = cx.update(|cx| {
            update_policy(&home(cx), cx, |policy| policy.transcripts = true);
            let app = cx.new(|_| AppState::new(store, Mode::default()));
            watch(&app, cx);
            app
        });
        let captions = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            cx.update(|cx| first(cx).unwrap().read(cx).hub.live_captions("meeting"))
        };
        app.update(cx, |_, cx| {
            cx.emit(AppEvent::Caption(CaptionLine {
                thread: "meeting".into(),
                call_id: 7,
                caption_id: "c1".into(),
                speaker: "Mara".into(),
                text: "Hello".into(),
            }))
        });
        assert_eq!(captions(cx).len(), 1);
        app.update(cx, |_, cx| {
            cx.emit(AppEvent::CaptionsEnded {
                thread: "meeting".into(),
                call_id: 7,
            })
        });
        assert!(captions(cx).is_empty());
    }

    fn home(cx: &gpui_kit::App) -> Arc<Store> {
        first(cx).unwrap().read(cx).store.clone()
    }

    /// Two accounts with an agent service, as the window loads them.
    fn two_accounts(cx: &mut TestAppContext) -> [Entity<AppState>; 2] {
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            let first_store = Arc::new(Store::open_in_memory().unwrap());
            let second_store = Arc::new(Store::open_in_memory().unwrap());
            second_store.share_app_settings_with(first_store.clone());
            [("first", first_store), ("second", second_store)].map(|(name, store)| {
                let state = cx.new(|_| {
                    let mut state = AppState::new(store, Mode::default());
                    state.account = Account::named(name).unwrap();
                    state
                });
                super::install(&state, cx);
                watch(&state, cx);
                state
            })
        })
    }

    fn store_of(state: &Entity<AppState>, cx: &TestAppContext) -> Arc<Store> {
        state.read_with(cx, |state, _| state.store.clone())
    }

    fn hub_of(store: &Arc<Store>, cx: &mut TestAppContext) -> Arc<mcp::AgentHub> {
        cx.update(|cx| of(store, cx).unwrap().read(cx).hub.clone())
    }

    #[gpui_kit::test]
    fn access_to_one_account_opens_no_other_one(cx: &mut TestAppContext) {
        let [first, second] = two_accounts(cx).map(|state| store_of(&state, cx));
        cx.update(|cx| {
            update_policy(&first, cx, |policy| {
                policy.enabled = true;
                policy.write = true;
                policy.review = false;
                policy.chats = mcp::Access::All;
            });
            let other = super::policy(&second, cx);
            assert!(!other.enabled && other.chats == mcp::Access::None);
            assert_ne!(other.port, super::policy(&first, cx).port);
            let token = |store| of(store, cx).unwrap().read(cx).token.clone();
            assert!(!token(&second).is_empty());
            assert_ne!(token(&first), token(&second));
            assert_ne!(
                super::server_name(&first, cx),
                super::server_name(&second, cx)
            );
        });
        assert!(!mcp::load_policy(&second).enabled);
        assert!(mcp::load_policy(&first).enabled);
    }

    /// The pre-join screen belongs to the account, so the window has to show that one.
    #[gpui_kit::test]
    fn joining_for_an_account_behind_the_window_brings_it_there(cx: &mut TestAppContext) {
        let [first, second] = two_accounts(cx);
        let brought = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        for (name, state) in [("first", &first), ("second", &second)] {
            state.update(cx, |state, _| state.shown = name == "first");
            let brought = brought.clone();
            cx.update(|cx| {
                cx.subscribe(state, move |_, event: &AppEvent, _| {
                    if matches!(event, AppEvent::ShowConversation) {
                        brought.borrow_mut().push(name);
                    }
                })
                .detach()
            });
        }
        for state in [&first, &second] {
            let store = store_of(state, cx);
            let join = mcp::AppRequest::Join("19:sync@thread.v2".into());
            cx.update(|cx| super::app_requests::answer(join, &store, cx))
                .unwrap();
        }
        cx.run_until_parked();
        assert_eq!(*brought.borrow(), ["second"]);
    }

    fn entry_of(name: &str, port: u16, token: &str, homes: &mcp::install::Homes) -> bool {
        let endpoint = mcp::McpEndpoint {
            url: super::endpoint_url(port),
            token: token.to_owned(),
        };
        let state = mcp::install::status(mcp::install::Target::Codex, name, &endpoint, homes);
        !state.installed_at.is_empty() && !state.stale
    }

    fn write_entry(name: &str, port: u16, token: &str, homes: &mcp::install::Homes) {
        let endpoint = mcp::McpEndpoint {
            url: super::endpoint_url(port),
            token: token.to_owned(),
        };
        mcp::install::install(mcp::install::Target::Codex, name, &endpoint, homes).unwrap();
    }

    fn homes_in(folder: &std::path::Path) -> mcp::install::Homes {
        std::fs::create_dir_all(folder.join(".codex")).unwrap();
        mcp::install::Homes {
            entries: vec![(mcp::install::Location::Native, folder.to_owned())],
            incomplete: false,
        }
    }

    #[gpui_kit::test]
    fn the_first_account_keeps_its_port_key_name_and_permissions(cx: &mut TestAppContext) {
        let stores = [(); 2].map(|()| Arc::new(Store::open_in_memory().unwrap()));
        let policy = mcp::AgentPolicy {
            enabled: true,
            write: true,
            chats: mcp::Access::All,
            port: demo_port(None),
            ..Default::default()
        };
        let [first, second] = &stores;
        mcp::save_policy(first, &policy).unwrap();
        let token = mcp::load_or_create_token(first).unwrap();
        assert_eq!(mcp::server_name(first), None, "from before it was saved");
        let folder = tempfile::tempdir().unwrap();
        let homes = homes_in(folder.path());
        write_entry("teams", policy.port, &token, &homes);
        cx.executor().allow_parking();
        cx.update(|cx| {
            cx.set_global(super::TestHomes(homes.clone()));
            init(first.clone(), false, cx);
            init(second.clone(), false, cx);
            assert_eq!(super::policy(first, cx), policy);
            assert_eq!(of(first, cx).unwrap().read(cx).token(), token);
            assert_eq!(super::server_name(first, cx), "teams");
        });
        assert_eq!(mcp::load_policy(first), policy);
        assert_eq!(mcp::server_name(first).as_deref(), Some("teams"));
        cx.run_until_parked();
        assert!(entry_of("teams", policy.port, &token, &homes));

        let api = cx.update(|cx| of(first, cx).unwrap());
        api.update(cx, |api, cx| api.regenerate_token(cx));
        cx.run_until_parked();
        let new = api.read_with(cx, |api, _| api.token.clone());
        assert_ne!(new, token);
        assert!(
            entry_of("teams", policy.port, &new, &homes),
            "its own entry"
        );
    }

    /// An account that signed out leaves its entry in the configs. The next one does not take it.
    #[gpui_kit::test]
    fn the_next_first_account_leaves_the_entry_of_the_one_before_alone(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let homes = homes_in(folder.path());
        let next = Arc::new(Store::open_in_memory().unwrap());
        mcp::save_server_name(&next, "teams-account-2").unwrap();
        let token = mcp::load_or_create_token(&next).unwrap();
        let port = mcp::load_policy(&next).port;
        write_entry("teams", port, "of the one before", &homes);
        write_entry("teams-account-2", port, &token, &homes);
        cx.executor().allow_parking();
        cx.update(|cx| {
            cx.set_global(super::TestHomes(homes.clone()));
            init(next.clone(), false, cx);
            assert_eq!(super::server_name(&next, cx), "teams-account-2");
            let api = of(&next, cx).unwrap();
            api.update(cx, |api, cx| api.regenerate_token(cx));
        });
        cx.run_until_parked();
        let new = cx.update(|cx| of(&next, cx).unwrap().read(cx).token.clone());
        assert_ne!(new, token);
        assert!(entry_of("teams", port, "of the one before", &homes));
        assert!(entry_of("teams-account-2", port, &new, &homes));
    }

    #[gpui_kit::test]
    fn a_port_that_moves_at_start_is_passed_on_to_the_agents(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let homes = homes_in(folder.path());
        let [first, second] = [(); 2].map(|()| Arc::new(Store::open_in_memory().unwrap()));
        mcp::save_server_name(&second, "teams-second").unwrap();
        let token = mcp::load_or_create_token(&second).unwrap();
        let port = mcp::load_policy(&second).port;
        write_entry("teams-second", port, &token, &homes);
        cx.executor().allow_parking();
        cx.update(|cx| {
            cx.set_global(super::TestHomes(homes.clone()));
            init(first.clone(), false, cx);
            init(second.clone(), false, cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let moved = super::policy(&second, cx).port;
            assert_ne!(moved, port);
            assert!(entry_of("teams-second", moved, &token, &homes));
            assert!(super::port_is_taken(&second, port, cx));
            assert!(!super::port_is_taken(&first, port, cx));
        });
    }

    /// It ran as a process of its own, where it had the plain name.
    #[gpui_kit::test]
    fn the_agents_of_an_account_follow_it_into_the_window_of_another(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let homes = homes_in(folder.path());
        let [first, second] = [(); 2].map(|()| Arc::new(Store::open_in_memory().unwrap()));
        mcp::save_server_name(&second, "teams").unwrap();
        let token = mcp::load_or_create_token(&second).unwrap();
        write_entry("teams", mcp::load_policy(&second).port, &token, &homes);
        cx.executor().allow_parking();
        cx.update(|cx| {
            cx.set_global(super::TestHomes(homes.clone()));
            init(first.clone(), false, cx);
            init(second.clone(), false, cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let (name, port) = (
                super::server_name(&second, cx),
                super::policy(&second, cx).port,
            );
            assert_ne!(name, "teams");
            assert!(entry_of(&name, port, &token, &homes));
            assert!(!entry_of("teams", port, &token, &homes));
        });
    }

    /// Each iteration runs the writes in another order.
    #[gpui_kit::test(iterations = 20)]
    fn keys_made_in_quick_succession_leave_the_last_one_in_the_configs(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let homes = homes_in(folder.path());
        let store = Arc::new(Store::open_in_memory().unwrap());
        let token = mcp::load_or_create_token(&store).unwrap();
        let port = mcp::load_policy(&store).port;
        write_entry("teams", port, &token, &homes);
        cx.executor().allow_parking();
        let api = cx.update(|cx| {
            cx.set_global(super::TestHomes(homes.clone()));
            init(store.clone(), false, cx);
            of(&store, cx).unwrap()
        });
        api.update(cx, |api, cx| {
            for _ in 0..3 {
                api.regenerate_token(cx);
            }
        });
        cx.run_until_parked();
        let last = api.read_with(cx, |api, _| api.token.clone());
        assert!(entry_of("teams", port, &last, &homes));
        assert!(api.read_with(cx, |api, _| api.replaced_tokens.is_empty()));
    }

    #[gpui_kit::test]
    fn a_config_that_could_not_be_written_gets_the_next_key(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let homes = homes_in(folder.path());
        let store = Arc::new(Store::open_in_memory().unwrap());
        let token = mcp::load_or_create_token(&store).unwrap();
        let port = mcp::load_policy(&store).port;
        write_entry("teams", port, &token, &homes);
        let file = folder.path().join(".codex").join("config.toml");
        let good = std::fs::read(&file).unwrap();
        std::fs::write(&file, format!("not [ valid {token}")).unwrap();
        cx.executor().allow_parking();
        let api = cx.update(|cx| {
            cx.set_global(super::TestHomes(homes.clone()));
            init(store.clone(), false, cx);
            of(&store, cx).unwrap()
        });
        api.update(cx, |api, cx| api.regenerate_token(cx));
        cx.run_until_parked();
        assert!(api.read_with(cx, |api, _| api.reinstall_note().is_some()));

        std::fs::write(&file, good).unwrap();
        api.update(cx, |api, cx| api.regenerate_token(cx));
        cx.run_until_parked();
        let last = api.read_with(cx, |api, _| api.token.clone());
        assert!(entry_of("teams", port, &last, &homes));
        assert!(api.read_with(cx, |api, _| api.reinstall_note().is_none()));
    }

    #[gpui_kit::test]
    fn a_config_that_could_not_be_written_is_written_at_the_next_start(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let homes = homes_in(folder.path());
        let store = Arc::new(Store::open_in_memory().unwrap());
        let token = mcp::load_or_create_token(&store).unwrap();
        let port = mcp::load_policy(&store).port;
        write_entry("teams", port, &token, &homes);
        let file = folder.path().join(".codex").join("config.toml");
        let good = std::fs::read(&file).unwrap();
        std::fs::write(&file, format!("not [ valid {token}")).unwrap();
        cx.executor().allow_parking();
        let start = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                cx.set_global(super::AgentApis::default());
                cx.set_global(super::TestHomes(homes.clone()));
                init(store.clone(), false, cx);
                of(&store, cx).unwrap()
            })
        };
        let api = start(cx);
        api.update(cx, |api, cx| api.regenerate_token(cx));
        cx.run_until_parked();
        let last = api.read_with(cx, |api, _| api.token.clone());
        std::fs::write(&file, good).unwrap();
        assert!(!entry_of("teams", port, &last, &homes));

        start(cx);
        cx.run_until_parked();
        assert!(entry_of("teams", port, &last, &homes));
        assert!(mcp::replaced_tokens(&store).is_empty());
    }

    #[gpui_kit::test]
    fn a_port_that_moves_takes_none_of_an_account_that_starts_later(cx: &mut TestAppContext) {
        let ports = [0, 0, 1].map(|offset| mcp::DEFAULT_PORT + offset);
        let states = ports.map(|port| {
            let store = Arc::new(Store::open_in_memory().unwrap());
            let mut policy = mcp::load_policy(&store);
            policy.port = port;
            mcp::save_policy(&store, &policy).unwrap();
            cx.new(|_| AppState::new(store, Mode::default()))
        });
        cx.executor().allow_parking();
        cx.update(|cx| {
            super::keep_ports(states.iter(), cx);
            for state in &states {
                super::install(state, cx);
            }
        });
        let now = states.map(|state| {
            let store = store_of(&state, cx);
            cx.update(|cx| super::policy(&store, cx).port)
        });
        assert_eq!(now, [0, 2, 1].map(|offset| mcp::DEFAULT_PORT + offset));
    }

    #[gpui_kit::test]
    fn a_notice_that_goes_takes_its_copy_along(cx: &mut TestAppContext) {
        let [window, home] = two_accounts(cx);
        let texts = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            [&window, &home].map(|state| state.read_with(cx, |state, _| state.notice.is_some()))
        };
        let raise = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                cx.set_global(crate::app_state::AppHandle(window.clone()));
                home.update(cx, |state, _| state.shown = false);
                let action = crate::notice::NoticeAction::new("Open", |_, _| {});
                let time = std::time::Duration::from_secs(120);
                super::notices::raise(&home, "Draft".into(), Some(action), Some(time), cx);
            });
        };
        for closed in [&window, &home] {
            raise(cx);
            assert_eq!(texts(cx), [true, true]);
            closed.update(cx, |state, cx| state.dismiss_notice(cx));
            assert_eq!(texts(cx), [false, false]);
        }
    }

    #[gpui_kit::test]
    fn the_notice_of_a_decided_change_goes(cx: &mut TestAppContext) {
        let [_, home] = two_accounts(cx);
        let change = |id: &str| mcp::ChangeProposal {
            id: id.into(),
            conversation_id: "19:sync@thread.v2".into(),
            change: mcp::ReviewedChange::Rename(id.into()),
            agent: None,
            created_at: chrono::Utc::now(),
        };
        let mut announced = Default::default();
        cx.update(|cx| {
            for pending in [vec!["1"], vec!["1", "2"], vec!["2"]] {
                let pending = pending.into_iter().map(change).collect();
                super::changes::announce(&mut announced, pending, Some(home.clone()), cx);
                assert!(home.read(cx).notice.is_some());
            }
            super::changes::announce(&mut announced, Vec::new(), Some(home.clone()), cx);
            assert!(home.read(cx).notice.is_none());
        });
    }

    #[gpui_kit::test]
    fn one_regional_setting_keeps_the_others_the_user_chose(cx: &mut TestAppContext) {
        let [window, home] = two_accounts(cx);
        let store = store_of(&home, cx);
        cx.update(|cx| {
            cx.set_global(crate::app_state::AppHandle(window.clone()));
            let swiss = app_base::regional::Region::from_code("ch");
            assert!(swiss.is_some());
            window.update(cx, |state, cx| {
                let mut prefs = state.regional_prefs;
                prefs.region = swiss;
                state.set_regional_prefs(prefs, cx);
            });
            let request = mcp::AppRequest::SetSetting {
                key: "clock".into(),
                value: "24h".into(),
            };
            super::app_requests::answer(request, &store, cx).unwrap();
            for state in [&window, &home] {
                assert_eq!(state.read(cx).regional_prefs.region, swiss);
            }
        });
    }

    #[gpui_kit::test]
    fn an_agent_of_another_account_leaves_the_date_style_of_the_window(cx: &mut TestAppContext) {
        let [window, home] = two_accounts(cx);
        let store = store_of(&home, cx);
        cx.update(|cx| {
            cx.set_global(crate::app_state::AppHandle(window.clone()));
            for (state, locale) in [(&home, "en-US"), (&window, "de-DE")] {
                state.update(cx, |state, cx| {
                    state.set_mailbox_locale(Some(locale.into()), cx)
                });
            }
            let style = app_base::format::current_date_style();
            for value in ["12h", "auto"] {
                let request = mcp::AppRequest::SetSetting {
                    key: "clock".into(),
                    value: value.into(),
                };
                super::app_requests::answer(request, &store, cx).unwrap();
            }
            assert_eq!(app_base::format::current_date_style(), style);
        });
    }

    #[gpui_kit::test]
    fn only_the_first_account_keeps_the_plain_name(cx: &mut TestAppContext) {
        let [first, second] = [(); 2].map(|()| Arc::new(Store::open_in_memory().unwrap()));
        mcp::save_server_name(&first, "teams-account-2").unwrap();
        mcp::save_server_name(&second, "teams").unwrap();
        cx.executor().allow_parking();
        cx.update(|cx| {
            init(first.clone(), false, cx);
            init(second.clone(), false, cx);
            assert_eq!(super::server_name(&first, cx), "teams-account-2");
            assert_eq!(super::server_name(&second, cx), "teams-default");
            assert_eq!(super::servers_beside_own_agents(cx).len(), 2);
        });
    }

    #[gpui_kit::test]
    fn a_replaced_key_is_kept_while_wsl_does_not_answer(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let mut homes = homes_in(folder.path());
        homes.incomplete = true;
        let store = Arc::new(Store::open_in_memory().unwrap());
        let token = mcp::load_or_create_token(&store).unwrap();
        cx.executor().allow_parking();
        let api = cx.update(|cx| {
            cx.set_global(super::TestHomes(homes.clone()));
            init(store.clone(), false, cx);
            of(&store, cx).unwrap()
        });
        api.update(cx, |api, cx| api.regenerate_token(cx));
        cx.run_until_parked();
        assert_eq!(mcp::replaced_tokens(&store), [token]);
        homes.incomplete = false;
        cx.update(|cx| cx.set_global(super::TestHomes(homes)));
        api.update(cx, |api, cx| api.regenerate_token(cx));
        cx.run_until_parked();
        assert!(mcp::replaced_tokens(&store).is_empty());
    }

    #[gpui_kit::test]
    fn runs_of_the_app_do_not_use_the_servers_of_other_accounts(cx: &mut TestAppContext) {
        two_accounts(cx);
        cx.update(|cx| {
            assert_eq!(super::servers_beside_own_agents(cx), ["teams-second"]);
        });
    }

    #[gpui_kit::test]
    fn a_run_is_not_offered_in_the_window_of_another_account(cx: &mut TestAppContext) {
        let [first, _] = two_accounts(cx);
        let store = store_of(&first, cx);
        let ask = |cx: &mut gpui_kit::App| {
            let request = mcp::AppRequest::AskToRun {
                action_id: "review".into(),
                conversation_id: "19:sync@thread.v2".into(),
                message_id: "1".into(),
            };
            super::app_requests::answer(request, &store, cx)
        };
        cx.update(|cx| {
            first.update(cx, |state, _| state.shown = true);
            assert!(ask(cx).is_ok());
            first.update(cx, |state, _| state.shown = false);
            assert!(ask(cx).is_err());
        });
    }

    #[gpui_kit::test]
    fn a_shared_setting_changes_in_the_window_too(cx: &mut TestAppContext) {
        let [first, second] = two_accounts(cx);
        let store = store_of(&second, cx);
        cx.update(|cx| {
            cx.set_global(crate::app_state::AppHandle(first.clone()));
            let before = first.read(cx).markdown_mode;
            let set = |on: bool, cx: &mut gpui_kit::App| {
                let request = mcp::AppRequest::SetSetting {
                    key: "markdown".into(),
                    value: if on { "on" } else { "off" }.into(),
                };
                super::app_requests::answer(request, &store, cx).unwrap()
            };
            set(!before, cx);
            assert_eq!(first.read(cx).markdown_mode, !before);
            assert_eq!(second.read(cx).markdown_mode, !before);
            // The user changes it back in the window, which the account behind it does not see.
            first.update(cx, |state, cx| state.set_markdown_mode(before, cx));
            set(!before, cx);
            assert_eq!(first.read(cx).markdown_mode, !before);
        });
    }

    /// Before 0.6.2 the permissions were saved under the key of the agents' settings.
    #[gpui_kit::test]
    fn an_old_policy_of_the_first_account_gives_no_access_to_another(cx: &mut TestAppContext) {
        let first = Arc::new(Store::open_in_memory().unwrap());
        first
            .set_meta("agents.settings", "enabled=true\nchats=all")
            .unwrap();
        let second = Arc::new(Store::open_in_memory().unwrap());
        second.share_app_settings_with(first.clone());
        cx.executor().allow_parking();
        cx.update(|cx| {
            init(first.clone(), false, cx);
            init(second.clone(), false, cx);
            assert!(super::policy(&first, cx).enabled);
            assert!(!super::policy(&second, cx).enabled);
        });
    }

    #[gpui_kit::test]
    async fn the_key_of_one_account_is_refused_by_the_server_of_another(cx: &mut TestAppContext) {
        let stores = two_accounts(cx).map(|state| store_of(&state, cx));
        cx.update(|cx| {
            for store in &stores {
                let port = demo_port(None);
                update_policy(store, cx, |policy| {
                    policy.port = port;
                    policy.enabled = true;
                });
            }
        });
        let running = |cx: &gpui_kit::App| {
            stores.iter().all(|store| {
                let api = of(store, cx).unwrap();
                matches!(api.read(cx).status(), super::ServerStatus::Running(_))
            })
        };
        for _ in 0..200 {
            cx.run_until_parked();
            if cx.update(|cx| running(cx)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(cx.update(|cx| running(cx)));
        let endpoints = stores
            .clone()
            .map(|store| cx.update(|cx| super::configured_endpoint(&store, cx).unwrap()));
        for (server, endpoint) in endpoints.iter().enumerate() {
            for (key, other) in endpoints.iter().enumerate() {
                let status = status_line(&endpoint.url, &other.token);
                assert_eq!(status.contains("401"), server != key, "{status}");
            }
        }
    }

    /// What the server answers to a client with this key. The request has no body: the server
    /// refuses a key without reading it, and Windows then drops the answer with the connection.
    fn status_line(url: &str, token: &str) -> String {
        use std::io::{BufRead as _, Write as _};
        let address = url.trim_start_matches("http://").trim_end_matches("/mcp");
        let mut stream = std::net::TcpStream::connect(address).unwrap();
        write!(
            stream,
            "POST /mcp HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\n\
             Accept: application/json, text/event-stream\r\nContent-Type: application/json\r\n\
             Content-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(stream)
            .read_line(&mut line)
            .unwrap();
        line
    }

    /// The notes chat has the same id in every account.
    #[gpui_kit::test]
    fn a_draft_waits_only_in_the_account_of_its_agent(cx: &mut TestAppContext) {
        const NOTES: &str = "48:notes";
        let [first, second] = two_accounts(cx).map(|state| store_of(&state, cx));
        let draft = hub_of(&second, cx)
            .add_proposal(NewProposal {
                conversation_id: NOTES.into(),
                text: "For the second account".into(),
                ..Default::default()
            })
            .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(proposal(&first, NOTES, cx).is_none());
            assert_eq!(super::unseen_proposal_count(&first, cx), 0);
            assert_eq!(super::unseen_proposal_count(&second, cx), 1);
            assert_eq!(super::unseen_in_every_account(cx), 1);
            // What happens in the first account leaves it alone.
            super::user_sent(&first, NOTES, cx);
            super::resolve_proposal(&first, NOTES, mcp::Outcome::Sent, cx);
            super::mark_all_proposals_seen(&first, cx);
            assert!(!take_for_edit(&first, &draft, cx));
            assert!(begin_upload(&first, &draft, cx).is_none());
            assert!(!super::take_sent(&first, &draft, cx));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let waiting = proposal(&second, NOTES, cx).unwrap();
            assert_eq!(waiting.status, ProposalStatus::Pending);
            assert_eq!(super::unseen_proposal_count(&second, cx), 1);
        });
    }

    /// The first engine stays, so one of another account would answer for it from then on.
    #[gpui_kit::test]
    fn an_account_that_connects_first_does_not_answer_for_another(cx: &mut TestAppContext) {
        let states = two_accounts(cx);
        let connected = |state: &Entity<AppState>, cx: &TestAppContext| {
            let store = store_of(state, cx);
            cx.read(|cx| {
                let api = of(&store, cx).unwrap().read(cx);
                mcp::TeamsSource::connected(api.source.as_ref())
            })
        };
        let [first, second] = &states;
        second.update(cx, |state, cx| {
            state.engine = Some(state::app_state::test_engine(state.store.clone()));
            cx.emit(AppEvent::EngineReady);
        });
        cx.run_until_parked();
        assert!(!connected(first, cx));
        assert!(connected(second, cx));

        first.update(cx, |state, cx| {
            state.engine = Some(state::app_state::test_engine(state.store.clone()));
            cx.emit(AppEvent::EngineReady);
        });
        cx.run_until_parked();
        assert!(connected(first, cx), "the later one gets its own");
    }

    #[gpui_kit::test]
    fn a_guest_org_belongs_to_its_account_but_agents_do_not_work_there(cx: &mut TestAppContext) {
        let [_, second] = two_accounts(cx).map(|state| store_of(&state, cx));
        cx.update(|cx| {
            let mut guest =
                AppState::new(Arc::new(Store::open_in_memory().unwrap()), Mode::default());
            guest.account = Account::named("second").unwrap();
            assert!(!super::owns_store(&guest.store, cx));
            assert!(Arc::ptr_eq(&super::account_store(&guest, cx), &second));
        });
    }
}
