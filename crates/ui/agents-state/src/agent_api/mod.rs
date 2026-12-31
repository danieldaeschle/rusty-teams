mod agent_runs;
mod app_requests;
mod app_settings;
pub mod body;
pub mod bridge;
pub mod changes;
mod connection;
mod demo;
pub mod files;
pub mod image_scale;
mod meeting_options;
pub mod meetings;
mod new_chat;
pub mod pending;
pub mod source;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use app_base::ui_locale::tr_with;
use chrono::{DateTime, Local, Utc};
use gpui_kit::*;
use mcp::install::{Homes, Location};
use mcp::{
    Access, AgentHub, AgentPolicy, LiveConnection, McpEndpoint, Outcome, Proposal, ReactionOutcome,
    ReactionProposal, ServerHandle,
};
use store::Store;

use crate::app_state::{AppEvent, AppState, CaptionLine};
use crate::backend::LiveState;
use crate::runtime;
pub use app_requests::AppControl;
use pending::PendingProposal;
use source::AppSource;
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

pub struct AgentApi {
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
    demo: bool,
    announced_meetings: HashSet<String>,
    announced_changes: HashSet<String>,
    revision_watchers: HashMap<String, Task<()>>,
    personal_messages: bridge::MessageReporter,
    connection: connection::ConnectionWatch,
    last_live: LiveState,
    reading_missed: Option<tokio::task::AbortHandle>,
}

/// The command wrote or removed a draft in the store of the home org.
pub struct TypedDraftChanged;

impl EventEmitter<TypedDraftChanged> for AgentApi {}

struct AgentApiHandle(Entity<AgentApi>);

impl Global for AgentApiHandle {}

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
    handle(cx).is_some_and(|api| api.read(cx).demo)
}

pub fn agent_homes(demo: bool) -> Homes {
    if demo {
        Homes {
            entries: vec![(
                Location::Native,
                std::env::temp_dir().join("rusty-teams-demo-home"),
            )],
        }
    } else {
        Homes::detect()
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
pub fn follow_state(state: &Entity<AppState>, cx: &mut App) {
    let Some(hub) = cx
        .try_global::<AgentApiHandle>()
        .map(|api| api.0.read(cx).hub.clone())
    else {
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

pub fn init(store: Arc<Store>, demo: bool, cx: &mut App) {
    if demo {
        demo::seed(&store);
    } else if let Err(error) = store.recover_agent_uploads() {
        eprintln!(
            "mcp: could not recover interrupted uploads: {}",
            error.without_path()
        );
    }
    let (ui, receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut policy = mcp::load_policy(&store);
    if demo {
        policy.port = demo_port(std::env::var(DEMO_PORT_ENV).ok());
    }
    let hub = AgentHub::new(store.clone(), policy, ui);
    let token = mcp::load_or_create_token(&store).unwrap_or_default();
    let source = Arc::new(AppSource::new(store.clone()));
    let seen_proposals = pending::decode_seen(store.meta(SEEN_PROPOSALS_KEY).ok().flatten());
    let api = cx.new(|_| AgentApi {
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
        policy_save_failed: false,
        running_host: None,
        generation: 0,
        reinstall_note: None,
        demo,
        announced_meetings: HashSet::new(),
        announced_changes: HashSet::new(),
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
        if demo && api.hub.pending_meetings().is_empty() {
            let _ = api
                .hub
                .propose_meeting(demo::meeting_draft(), Some("claude".to_owned()), None);
        }
        api.reconcile(cx);
    });
    cx.set_global(AgentApiHandle(api));
}

/// Follows one org: its session and the captions of its calls.
pub fn watch(app: &Entity<AppState>, cx: &mut App) {
    session_ready(app, cx);
    cx.subscribe(app, |app, event: &AppEvent, cx| match event {
        AppEvent::EngineReady | AppEvent::PersonalSessionChanged => session_ready(&app, cx),
        AppEvent::Call => expire_call_changes(&app, cx),
        AppEvent::Status => {
            live_changed(&app, cx);
            note_sync(&app, cx);
        }
        AppEvent::MissedUpdates { since, quiet } => read_missed(&app, *since, *quiet, cx),
        AppEvent::Messages(chat_id) => personal_chat_changed(&app, chat_id, cx),
        AppEvent::Outbox {
            posted: Some(sent), ..
        } if owns_store(&app.read(cx).store, cx) => {
            settle_delivery(&sent.outbox_id, Ok(sent.message_id.clone()), cx);
        }
        AppEvent::Caption(line) => note_caption(line, cx),
        AppEvent::CaptionsEnded { thread, call_id } => clear_captions(thread, *call_id, cx),
        _ => {}
    })
    .detach();
    let Some(api) = handle(cx) else {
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
    let Some(api) = handle(cx) else {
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
    handle(cx).filter(|api| Arc::ptr_eq(&api.read(cx).store, &app.read(cx).store))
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
    let Some(api) = handle(cx) else {
        return;
    };
    // The hub belongs to the home org; a guest org has calls of its own.
    if !Arc::ptr_eq(&api.read(cx).store, &app.read(cx).store) {
        return;
    }
    let active_call_id = app.read(cx).active_call_id();
    api.read(cx).hub.expire_stale_call_changes(active_call_id);
}

/// Only after a sync the app knows what was written while it was closed or had no connection.
fn note_sync(app: &Entity<AppState>, cx: &mut App) {
    let Some(api) = handle(cx) else {
        return;
    };
    let (api, state) = (api.read(cx), app.read(cx));
    if Arc::ptr_eq(&api.store, &state.store) {
        api.hub.set_chat_list_read(state.knows_what_is_new());
    }
}

fn session_ready(app: &Entity<AppState>, cx: &mut App) {
    note_sync(app, cx);
    let Some(api) = handle(cx) else {
        return;
    };
    let api = api.read(cx);
    let state = app.read(cx);
    if state.mode.context == TeamsContext::Personal {
        if Arc::ptr_eq(&state.store, &api.store) {
            api.source
                .set_personal_session(state.personal_session.clone());
        }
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

/// Lets a test propose as an agent does.
#[cfg(any(test, feature = "test-support"))]
pub fn hub(cx: &App) -> Option<Arc<AgentHub>> {
    Some(handle(cx)?.read(cx).hub.clone())
}

pub fn handle(cx: &App) -> Option<Entity<AgentApi>> {
    cx.try_global::<AgentApiHandle>()
        .map(|handle| handle.0.clone())
}

pub fn mcp_endpoint(cx: &App) -> Option<McpEndpoint> {
    let api = handle(cx)?.read(cx);
    match api.status {
        ServerStatus::Running(port) => Some(McpEndpoint {
            url: endpoint_url(port),
            token: api.token.clone(),
        }),
        _ => None,
    }
}

pub fn session_mcp_endpoint(session_id: &str, cx: &App) -> Option<McpEndpoint> {
    let mut endpoint = mcp_endpoint(cx)?;
    endpoint.token = handle(cx)?.read(cx).hub.session_token(session_id);
    Some(endpoint)
}

pub fn configured_endpoint(cx: &App) -> Option<McpEndpoint> {
    let api = handle(cx)?.read(cx);
    Some(McpEndpoint {
        url: endpoint_url(api.hub.policy().port),
        token: api.token.clone(),
    })
}

pub fn rename_session_tokens(from: &str, to: &str, cx: &App) {
    if let Some(api) = handle(cx) {
        api.read(cx).hub.rename_session_tokens(from, to);
    }
}

pub fn revoke_session_token(session_id: &str, cx: &App) {
    if let Some(api) = handle(cx) {
        api.read(cx).hub.revoke_session_token(session_id);
    }
}

pub fn set_app_sessions(sessions: HashMap<String, mcp::AppSession>, cx: &App) {
    if let Some(api) = handle(cx) {
        api.read(cx).hub.set_app_sessions(sessions);
    }
}

pub fn policy(cx: &App) -> AgentPolicy {
    handle(cx)
        .map(|api| api.read(cx).hub.saved_policy())
        .unwrap_or_default()
}

pub fn policy_save_failed(cx: &App) -> bool {
    handle(cx).is_some_and(|api| api.read(cx).policy_save_failed)
}

pub fn chat_allowed(conversation_id: &str, cx: &App) -> bool {
    let Some(api) = handle(cx) else {
        return false;
    };
    let api = api.read(cx);
    let policy = api.hub.policy();
    policy.can_read_any_kind(conversation_id)
        && (policy.write || policy.granted.contains(conversation_id))
}

pub fn me_id(cx: &App) -> Option<String> {
    let api = handle(cx)?;
    mcp::TeamsSource::me_id(api.read(cx).source.as_ref())
}

/// Gets what was written there meanwhile, for example while the app was closed. None in the demo.
pub fn fetch_newest(conversation_id: &str, cx: &App) -> Option<Task<bool>> {
    let api = handle(cx)?.read(cx);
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
    let Some(api) = handle(cx) else {
        return false;
    };
    api.read(cx).hub.conversation_authorized(conversation_id)
}

pub fn allow_chat(conversation_id: &str, cx: &mut App) {
    let Some(api) = handle(cx) else {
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

pub fn update_policy(cx: &mut App, change: impl FnOnce(&mut AgentPolicy)) {
    if let Some(api) = handle(cx) {
        api.update(cx, |api, cx| api.update_policy(change, cx));
    }
}

pub fn proposal(conversation_id: &str, cx: &App) -> Option<ProposalEntry> {
    handle(cx)?
        .read(cx)
        .proposals
        .get(conversation_id)
        .filter(|entry| !entry.proposal.direct)
        .cloned()
}

pub fn free_writing(conversation_id: &str, cx: &App) -> Option<mcp::FreeWriting> {
    handle(cx)?.read(cx).hub.free_writing(conversation_id)
}

pub fn grant_holder(proposal: &Proposal, cx: &App) -> Option<String> {
    handle(cx)?.read(cx).hub.grant_holder(proposal)
}

pub fn allow_free_writing(conversation_id: &str, minutes: u32, proposal: &Proposal, cx: &mut App) {
    let Some(writer) = grant_holder(proposal, cx) else {
        return;
    };
    let until = chrono::Utc::now() + chrono::Duration::minutes(i64::from(minutes));
    grant_free_writing_until(
        conversation_id,
        until,
        Some(writer),
        proposal.agent.clone(),
        false,
        cx,
    );
}

/// A write window the user opens from the chat menu: any agent, also in a chat not allowed in Settings > MCP and CLI.
pub fn let_agents_write(conversation_id: &str, until: DateTime<chrono::Utc>, cx: &mut App) {
    grant_free_writing_until(conversation_id, until, None, None, true, cx);
}

fn grant_free_writing_until(
    conversation_id: &str,
    until: DateTime<chrono::Utc>,
    holder: Option<String>,
    agent: Option<String>,
    from_user: bool,
    cx: &mut App,
) {
    let Some(api) = handle(cx) else {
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

pub fn stop_free_writing(conversation_id: &str, cx: &mut App) {
    if let Some(api) = handle(cx) {
        api.update(cx, |api, cx| {
            api.hub.stop_free_writing(conversation_id);
            api.reconcile(cx);
            cx.notify();
        });
    }
}

pub fn direct_messages(cx: &App) -> Vec<ProposalEntry> {
    let Some(api) = handle(cx) else {
        return Vec::new();
    };
    api.read(cx)
        .proposals
        .values()
        .filter(|entry| entry.proposal.direct && entry.status == ProposalStatus::Pending)
        .cloned()
        .collect()
}

pub fn direct_reactions(cx: &App) -> Vec<ReactionProposal> {
    let Some(api) = handle(cx) else {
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
    handle(cx).is_some_and(|api| Arc::ptr_eq(&api.read(cx).store, store))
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

pub fn take_for_edit(proposal: &Proposal, cx: &mut App) -> bool {
    handle(cx).is_some_and(|api| {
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
pub fn take_sent(proposal: &Proposal, cx: &mut App) -> bool {
    handle(cx).is_some_and(|api| {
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
pub fn take_for_sending(proposal: &Proposal, target: store::OutboxTarget, cx: &mut App) -> bool {
    if !proposal.direct {
        resolve_proposal(&proposal.conversation_id, Outcome::Sent, cx);
        return true;
    }
    handle(cx).is_some_and(|api| {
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

pub fn begin_upload(proposal: &Proposal, cx: &mut App) -> Option<Arc<AgentHub>> {
    handle(cx)?.update(cx, |api, cx| {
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

pub fn upload_failed(proposal: &Proposal, reason: String, cx: &mut App) {
    if let Some(api) = handle(cx) {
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

pub fn hold_for_review(conversation_id: &str, cx: &mut App) {
    if let Some(api) = handle(cx) {
        api.update(cx, |api, cx| {
            if let Some(entry) = api.proposals.get_mut(conversation_id) {
                entry.proposal.direct = false;
                api.hub.hold(&entry.proposal.id);
                cx.notify();
            }
        });
    }
}

pub fn hold_reaction_for_review(conversation_id: &str, message_id: &str, cx: &mut App) {
    if let Some(api) = handle(cx) {
        api.update(cx, |api, cx| {
            let key = (conversation_id.to_owned(), message_id.to_owned());
            if let Some(reaction) = api.reactions.get_mut(&key) {
                reaction.direct = false;
                cx.notify();
            }
        });
    }
}

pub fn reaction_proposals(conversation_id: &str, cx: &App) -> HashMap<String, ReactionProposal> {
    let Some(api) = handle(cx) else {
        return HashMap::new();
    };
    api.read(cx)
        .reactions
        .values()
        .filter(|reaction| reaction.conversation_id == conversation_id && !reaction.direct)
        .map(|reaction| (reaction.message_id.clone(), reaction.clone()))
        .collect()
}

pub fn begin_reaction_execution(proposal_id: &str, cx: &App) -> bool {
    handle(cx).is_some_and(|api| api.read(cx).hub.begin_reaction_execution(proposal_id))
}

pub fn begin_direct_reaction_execution(proposal_id: &str, cx: &App) -> bool {
    handle(cx).is_some_and(|api| {
        api.read(cx)
            .hub
            .begin_direct_reaction_execution(proposal_id)
    })
}

pub fn release_reaction_execution(proposal_id: &str, cx: &App) {
    if let Some(api) = handle(cx) {
        api.read(cx).hub.release_reaction_execution(proposal_id);
    }
}

pub fn resolve_reaction_proposal(
    conversation_id: &str,
    message_id: &str,
    proposal_id: &str,
    outcome: ReactionOutcome,
    cx: &mut App,
) {
    if let Some(api) = handle(cx) {
        api.update(cx, |api, cx| {
            api.resolve_reaction(conversation_id, message_id, proposal_id, outcome, cx)
        });
    }
}

pub fn pending_agents(cx: &App) -> HashMap<String, &'static str> {
    let Some(api) = handle(cx) else {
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

pub fn pending_proposals(cx: &App) -> Vec<PendingProposal> {
    handle(cx).map_or_else(Vec::new, |api| api.read(cx).pending_proposals())
}

pub fn unseen_proposal_count(cx: &App) -> usize {
    pending_proposals(cx)
        .iter()
        .filter(|pending| !pending.seen)
        .count()
}

pub fn mark_proposal_seen(proposal_id: &str, cx: &mut App) {
    mark_proposals_seen(cx, |pending| pending.id == proposal_id);
}

pub fn mark_conversation_proposals_seen(conversation_id: &str, cx: &mut App) {
    mark_proposals_seen(cx, |pending| pending.conversation_id == conversation_id);
}

pub fn mark_all_proposals_seen(cx: &mut App) {
    mark_proposals_seen(cx, |_| true);
}

fn mark_proposals_seen(cx: &mut App, matches: impl Fn(&PendingProposal) -> bool) {
    let Some(api) = handle(cx) else {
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
pub fn expect_delivery(proposal_id: &str, outbox_id: &str, cx: &App) {
    if let Some(api) = handle(cx) {
        api.read(cx).hub.expect_delivery(proposal_id, outbox_id);
    }
}

pub fn recent_attachment_sends(cx: &App) -> Vec<(String, Vec<String>)> {
    handle(cx)
        .map(|api| api.read(cx).hub.recent_attachment_sends())
        .unwrap_or_default()
}

pub fn settle_delivery(outbox_id: &str, result: mcp::DeliveryResult, cx: &mut App) {
    if let Some(api) = handle(cx) {
        api.update(cx, |api, cx| {
            api.hub.settle_delivery(outbox_id, result);
            cx.notify();
        });
    }
}

pub fn report_message_batch(
    proposal_id: &str,
    conversation_id: &str,
    sent: Vec<String>,
    held: Vec<String>,
    reason: Option<String>,
    cx: &App,
) {
    if let Some(api) = handle(cx) {
        api.read(cx)
            .hub
            .report_message_batch(proposal_id, conversation_id, sent, held, reason);
    }
}

pub fn may_continue_direct(proposal: &Proposal, target: store::OutboxTarget, cx: &App) -> bool {
    handle(cx).is_some_and(|api| api.read(cx).hub.may_continue_direct(proposal, target))
}

pub fn resolve_proposal(conversation_id: &str, outcome: Outcome, cx: &mut App) {
    if let Some(api) = handle(cx) {
        api.update(cx, |api, cx| api.resolve(conversation_id, outcome, cx));
    }
}

pub fn request_revision(conversation_id: &str, proposal_id: &str, feedback: &str, cx: &mut App) {
    let Some(api) = handle(cx) else {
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

pub fn revision(conversation_id: &str, cx: &App) -> Option<mcp::Revision> {
    handle(cx)?.read(cx).hub.revision(conversation_id)
}

pub fn revision_reaches_agent(revision: &mcp::Revision, cx: &App) -> bool {
    handle(cx).is_none_or(|api| api.read(cx).hub.revision_reaches_agent(revision))
}

pub fn mark_revision_delivered(conversation_id: &str, proposal_id: &str, cx: &App) {
    if let Some(api) = handle(cx) {
        api.read(cx)
            .hub
            .mark_revision_delivered(conversation_id, proposal_id);
    }
}

pub fn forget_unseen_outcomes(proposal_ids: &[&str], writers: &[String], cx: &App) {
    if let Some(api) = handle(cx) {
        api.read(cx)
            .hub
            .forget_unseen_outcomes(proposal_ids, writers);
    }
}

pub fn dismiss_revision(conversation_id: &str, cx: &mut App) {
    if let Some(api) = handle(cx) {
        api.update(cx, |api, cx| {
            api.hub.dismiss_revision(conversation_id);
            api.revision_watchers.remove(conversation_id);
            cx.notify();
        });
    }
}

pub fn fail_proposal(conversation_id: &str, reason: String, cx: &mut App) {
    if let Some(api) = handle(cx) {
        api.update(cx, |api, cx| {
            if let Some(entry) = api.proposals.get_mut(conversation_id) {
                entry.status = ProposalStatus::Failed { reason };
                cx.notify();
            }
        });
    }
}

pub fn user_typing(conversation_id: &str, cx: &App) {
    if let Some(api) = handle(cx) {
        api.read(cx).hub.user_typing(conversation_id);
    }
}

pub fn user_sent(conversation_id: &str, cx: &App) {
    if let Some(api) = handle(cx) {
        api.read(cx).hub.user_sent(conversation_id);
    }
}

fn note_caption(line: &CaptionLine, cx: &App) {
    let Some(api) = handle(cx) else {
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

fn clear_captions(meeting_chat_id: &str, call_id: u64, cx: &App) {
    if let Some(api) = handle(cx) {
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

    pub fn status(&self) -> &ServerStatus {
        &self.status
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn regenerate_token(&mut self, cx: &mut Context<Self>) {
        if let Ok(token) = mcp::regenerate_token(&self.store) {
            self.hub.clear_session_tokens();
            self.token = token;
            self.reinstall_agent_configs(cx);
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

    fn reinstall_agent_configs(&mut self, cx: &mut Context<Self>) {
        let endpoint = McpEndpoint {
            url: endpoint_url(self.hub.policy().port),
            token: self.token.clone(),
        };
        let demo = self.demo;
        let task = cx.background_spawn(async move {
            mcp::install::reinstall_all(&endpoint, &agent_homes(demo))
        });
        cx.spawn(async move |this, cx| {
            let results = task.await;
            this.update(cx, |this, cx| {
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
            self.reinstall_agent_configs(cx);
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
                new_chat::offer(draft, cx).map_err(|refused| new_chat::refusal(refused, &policy))
            } else {
                Err("writing is turned off".to_owned())
            };
            self.hub.new_chat_answered(&id, answer);
            return;
        }
        if let mcp::UiEvent::AppAsked { id, request } = event {
            // The answer reads the app state, which can be reading this entity.
            let hub = self.hub.clone();
            if matches!(request, mcp::AppRequest::Devices) {
                let listed = app_requests::list_devices(cx);
                cx.background_spawn(async move { hub.app_answered(id, listed.await) })
                    .detach();
                return;
            }
            cx.defer(move |cx| hub.app_answered(id, app_requests::answer(request, cx)));
            return;
        }
        if matches!(event, mcp::UiEvent::TypedDraftChanged) {
            cx.emit(TypedDraftChanged);
            return;
        }
        if matches!(event, mcp::UiEvent::ChangeProposalsChanged) {
            // The notice reads this entity.
            cx.defer(|cx| {
                let Some(api) = handle(cx) else {
                    return;
                };
                let (pending, mut announced) = api.update(cx, |api, _| {
                    let announced = std::mem::take(&mut api.announced_changes);
                    (api.hub.pending_changes(), announced)
                });
                changes::announce(&mut announced, pending, cx);
                api.update(cx, |api, _| api.announced_changes = announced);
            });
            cx.notify();
            return;
        }
        if matches!(event, mcp::UiEvent::MeetingProposalsChanged) {
            let pending = self.hub.pending_meetings();
            for proposal in meetings::unannounced(&self.announced_meetings, &pending) {
                meetings::announce(proposal, cx);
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
                    println!("mcp: {} token={}", endpoint_url(port), self.token);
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

    use gpui_kit::{AppContext as _, TestAppContext};
    use mcp::{NewProposal, Proposal, ProposalFile};
    use store::Store;

    use super::{
        ProposalStatus, agent_label, begin_upload, demo_port, handle, init, proposal,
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
            update_policy(cx, |policy| policy.attachment_folders.clear());
            assert!(super::policy(cx).attachment_folders.is_empty());
            assert!(super::policy_save_failed(cx));
            assert_eq!(mcp::load_policy(&store), original);

            read_only.take_app_settings_from(store.clone());
            handle(cx)
                .unwrap()
                .update(cx, |api, cx| api.save_policy(cx));
            assert!(!super::policy_save_failed(cx));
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
            (app, handle(cx).unwrap().read(cx).hub.clone())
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

    fn propose_file(cx: &mut TestAppContext) -> Proposal {
        start_demo(Arc::new(Store::open_in_memory().unwrap()), cx);
        let draft = cx.update(|cx| {
            handle(cx)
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
        cx.update(|cx| super::user_sent("c1", cx));
        cx.run_until_parked();
        cx.update(|cx| {
            let entry = proposal("c1", cx).unwrap();
            assert!(matches!(entry.status, ProposalStatus::Stale { .. }));
            assert_eq!(entry.proposal.files, draft.files);
            assert!(take_for_edit(&draft, cx));
            assert!(proposal("c1", cx).is_none());
            assert!(!take_for_edit(&draft, cx));
        });
    }

    /// The demo starts without write access, as after the user took it back.
    #[gpui_kit::test]
    fn a_failed_upload_keeps_the_draft_for_a_retry_or_an_edit(cx: &mut TestAppContext) {
        let draft = propose_file(cx);
        cx.update(|cx| {
            assert!(begin_upload(&draft, cx).is_some());
            assert!(begin_upload(&draft, cx).is_none(), "one upload at a time");
            super::user_sent("c1", cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let status = |cx: &gpui_kit::App| proposal("c1", cx).unwrap().status;
            assert_eq!(status(cx), ProposalStatus::Uploading);
            upload_failed(&draft, "offline".into(), cx);
            assert!(matches!(status(cx), ProposalStatus::Failed { .. }));
            assert!(begin_upload(&draft, cx).is_some());
            upload_failed(&draft, "offline".into(), cx);
            assert!(take_for_edit(&draft, cx));
        });
    }

    #[gpui_kit::test]
    fn a_scheduled_draft_stays_until_teams_took_it(cx: &mut TestAppContext) {
        let draft = propose_file(cx);
        cx.update(|cx| {
            assert!(begin_upload(&draft, cx).is_some());
            super::user_sent("c1", cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            upload_failed(&draft, "offline".into(), cx);
            assert!(proposal("c1", cx).is_some());
            assert!(begin_upload(&draft, cx).is_some());
            assert!(super::take_sent(&draft, cx));
            assert!(proposal("c1", cx).is_none());
            assert!(!super::take_sent(&draft, cx), "discarded meanwhile");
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
                let hub = handle(cx).unwrap().read(cx).hub.clone();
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
            update_policy(cx, |policy| policy.transcripts = true);
            let app = cx.new(|_| AppState::new(store, Mode::default()));
            watch(&app, cx);
            app
        });
        let captions = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            cx.update(|cx| handle(cx).unwrap().read(cx).hub.live_captions("meeting"))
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
}
