pub mod body;
pub mod bridge;
mod demo;
pub mod extras;
pub mod files;
pub mod image_scale;
pub mod meetings;
pub mod pending;
pub mod source;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use app_base::ui_locale::tr_with;
use chrono::{DateTime, Local};
use gpui_kit::*;
use mcp::install::{Homes, Location};
use mcp::{
    Access, AgentHub, AgentPolicy, McpEndpoint, Outcome, Proposal, ReactionOutcome,
    ReactionProposal, ServerHandle,
};
use store::Store;

use crate::app_state::{AppEvent, AppState, CaptionLine};
use crate::runtime;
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
    generation: u64,
    reinstall_note: Option<String>,
    demo: bool,
    announced_meetings: HashSet<String>,
    revision_watchers: HashMap<String, Task<()>>,
    personal_messages: bridge::PersonalMessages,
}

struct AgentApiHandle(Entity<AgentApi>);

impl Global for AgentApiHandle {}

const DEMO_PORT_ENV: &str = "RUSTY_TEAMS_MCP_PORT";
const SEEN_PROPOSALS_KEY: &str = "activity_seen_proposals";

pub fn endpoint_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

fn agent_endpoint_url(port: u16, path: &str) -> String {
    format!("http://127.0.0.1:{port}{path}")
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

pub fn init(store: Arc<Store>, demo: bool, cx: &mut App) {
    if demo {
        demo::seed(&store);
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
        generation: 0,
        reinstall_note: None,
        demo,
        announced_meetings: HashSet::new(),
        revision_watchers: HashMap::new(),
        personal_messages: bridge::PersonalMessages::from_now(),
    });
    bridge::drain_ui_events(receiver, api.downgrade(), cx);
    api.update(cx, |api, cx| {
        let _ = api.hub.restore_pending();
        for (conversation_id, grant) in api.hub.free_writing_grants() {
            api.end_free_writing_at(conversation_id, grant.until, cx);
        }
        if demo && api.hub.pending_meetings().is_empty() {
            let _ = api.hub.propose_meeting(
                demo::meeting_draft(),
                Some("claude".to_owned()),
                None,
                None,
            );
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
        AppEvent::Messages(chat_id) => personal_chat_changed(&app, chat_id, cx),
        AppEvent::Caption(line) => note_caption(line, cx),
        AppEvent::CaptionsEnded { thread, call_id } => clear_captions(thread, *call_id, cx),
        _ => {}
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
        api.personal_messages
            .chat_changed(&api.store, &api.hub, chat_id, my_id.as_deref());
    });
}

fn session_ready(app: &Entity<AppState>, cx: &mut App) {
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

/// The read-only endpoint for the Agents panel sessions of `agent_id`, with a token of its own.
/// `None` unless the running MCP server is backed by `store`: a guest organization uses its own
/// `Store`, and must not read the chats of the home organization.
pub fn read_only_mcp_endpoint_for(
    agent_id: &str,
    store: &Arc<Store>,
    cx: &App,
) -> Option<McpEndpoint> {
    let api = handle(cx)?.read(cx);
    if !Arc::ptr_eq(&api.store, store) {
        return None;
    }
    match api.status {
        ServerStatus::Running(port) => Some(McpEndpoint {
            url: agent_endpoint_url(port, mcp::READ_ONLY_PATH),
            token: api.hub.tokens().read_only(agent_id),
        }),
        _ => None,
    }
}

/// An endpoint with a new token for one run of `agent_id`. Whatever session id the agent sends,
/// the server treats its calls as those of the app session `session_id`. Give the token back with
/// [`revoke_token`] when the run ends. Its calls wait for [`prompt_taken`]. `None` when the MCP server is not backed by `store`, as in
/// [`read_only_mcp_endpoint_for`].
pub fn run_mcp_endpoint(
    agent_id: &str,
    session_id: &str,
    store: &Arc<Store>,
    cx: &App,
) -> Option<McpEndpoint> {
    let api = handle(cx)?.read(cx);
    if !Arc::ptr_eq(&api.store, store) {
        return None;
    }
    match api.status {
        ServerStatus::Running(port) => {
            let token = api.hub.tokens().for_run(agent_id, session_id);
            api.hub.tokens().hold(&token);
            Some(McpEndpoint {
                url: agent_endpoint_url(port, mcp::RUN_PATH),
                token,
            })
        }
        _ => None,
    }
}

/// The run with the token `token` took up its prompt: the server handles its calls from now on.
pub fn prompt_taken(token: &str, cx: &App) {
    if let Some(api) = handle(cx) {
        api.read(cx).hub.prompt_taken(token);
    }
}

/// Takes back a run token or a session token.
pub fn revoke_token(token: &str, cx: &App) {
    if let Some(api) = handle(cx) {
        api.read(cx).hub.take_back(&[token.to_owned()]);
    }
}

/// Called when an agent is deleted: every token issued to it, its read-only token and those of
/// its ACP runs, stops working at once. The session token of a command or an API run names no
/// agent: `AgentRuns::update_settings` takes back those of the agent's runs in progress.
pub fn revoke_agent_tokens(agent_id: &str, cx: &App) {
    if let Some(api) = handle(cx) {
        api.read(cx).hub.tokens().revoke_agent(agent_id);
    }
}

pub fn configured_endpoint(cx: &App) -> Option<McpEndpoint> {
    let api = handle(cx)?.read(cx);
    Some(McpEndpoint {
        url: endpoint_url(api.hub.policy().port),
        token: api.token.clone(),
    })
}

pub fn rename_session(from: &str, to: &str, saved: bool, cx: &App) {
    if let Some(api) = handle(cx) {
        api.read(cx).hub.rename_session(from, to, saved);
    }
}

pub fn session_in_use(session_id: &str, cx: &App) -> bool {
    handle(cx).is_some_and(|api| api.read(cx).hub.session_in_use(session_id))
}

pub fn runs_saved(cx: &App) {
    if let Some(api) = handle(cx) {
        api.read(cx).hub.runs_saved();
    }
}

pub fn can_store_sessions(cx: &App) -> bool {
    handle(cx).is_none_or(|api| api.read(cx).hub.can_store_sessions())
}

/// False when not all of what the renamed session wrote could be stored under its new id.
pub fn store_session(session_id: &str, cx: &App) -> bool {
    handle(cx).is_none_or(|api| api.read(cx).hub.store_session(session_id))
}

pub fn revoke_session_token(session_id: &str, cx: &App) {
    if let Some(api) = handle(cx) {
        api.read(cx).hub.revoke_session_token(session_id);
    }
}

/// Takes back `credentials`, the tokens a run's agent was given, at once, and resolves once the
/// Teams MCP server has handled the calls that may write from these app sessions and that it
/// counted before; a call that comes later is refused. See [`AgentHub::take_back`]. The bool
/// tells whether such a call was still being handled then.
pub fn end_run(
    credentials: Vec<String>,
    session_ids: Vec<String>,
    cx: &App,
) -> (bool, impl Future<Output = ()> + use<>) {
    let hub = handle(cx).map(|api| api.read(cx).hub.clone());
    // Now, not when the wait is first polled: a call the server takes up in between must be
    // refused or counted.
    let mark = hub.as_ref().map(|hub| hub.take_back(&credentials));
    let pending = hub.as_ref().zip(mark).is_some_and(|(hub, mark)| {
        session_ids
            .iter()
            .any(|session_id| hub.writes_pending(session_id, mark))
    });
    let settled = async move {
        let (Some(hub), Some(mark)) = (hub, mark) else {
            return;
        };
        for session_id in session_ids {
            hub.writes_settled(&session_id, mark).await;
        }
    };
    (pending, settled)
}

/// A call that may write from `session_id`, as the server counts it while it handles one, made
/// with the session's token.
#[cfg(test)]
pub(crate) fn begin_write(session_id: &str, cx: &App) -> mcp::WriteInFlight {
    let hub = &handle(cx).expect("agent_api::init").read(cx).hub;
    hub.begin_write(&hub.session_token(session_id))
        .expect("a token just handed out")
}

/// Asks for a wakeup as the tool does in the call `write` counts, which ends with the answer.
#[cfg(test)]
pub(crate) fn schedule_wakeup(
    write: mcp::WriteInFlight,
    cx: &App,
) -> tokio::sync::oneshot::Receiver<Result<mcp::Wakeup, String>> {
    let hub = handle(cx).expect("agent_api::init").read(cx).hub.clone();
    let delay = std::time::Duration::from_secs(3600);
    runtime::spawn(async move {
        hub.schedule_wakeup(&write, delay, "check CI", "PR 31")
            .await
    })
}

/// Hands out endpoints and tokens as if the server ran, on a port nothing serves.
#[cfg(test)]
pub(crate) fn pretend_server_runs(cx: &mut App) {
    handle(cx)
        .expect("agent_api::init")
        .update(cx, |api, _| api.status = ServerStatus::Running(43210));
}

/// Whether the server would let in a call that may write with `token`.
#[cfg(test)]
pub(crate) fn lets_writes_in(token: &str, cx: &App) -> bool {
    let hub = &handle(cx).expect("agent_api::init").read(cx).hub;
    hub.begin_write(token).is_some()
}

/// The drafts whose results a Teams tool call from `session_id` brings its agent.
#[cfg(test)]
pub(crate) fn call_brings(session_id: &str, cx: &App) -> Vec<String> {
    let hub = &handle(cx).expect("agent_api::init").read(cx).hub;
    hub.take_outcomes(&[format!("session:{session_id}")])
        .into_iter()
        .map(|outcome| outcome.proposal_id)
        .collect()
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

pub fn chat_allowed(conversation_id: &str, cx: &App) -> bool {
    let Some(api) = handle(cx) else {
        return false;
    };
    let api = api.read(cx);
    let policy = api.hub.policy();
    policy.can_read_any_kind(conversation_id)
        && (policy.write || policy.granted.contains(conversation_id))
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

pub fn settle_delivery(outbox_id: &str, result: mcp::DeliveryResult, cx: &App) {
    if let Some(api) = handle(cx) {
        api.read(cx).hub.settle_delivery(outbox_id, result);
    }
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
        if entry.proposal.id != proposal_id || matches!(entry.status, ProposalStatus::Stale { .. })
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

/// See [`mcp::AgentHub::withhold_carried`].
pub fn withhold_carried(run: u64, carried: Vec<String>, cx: &App) {
    if let Some(api) = handle(cx) {
        api.read(cx).hub.withhold_carried(run, carried);
    }
}

/// See [`mcp::AgentHub::release_carried`].
pub fn release_carried(run: u64, cx: &App) {
    if let Some(api) = handle(cx) {
        api.read(cx).hub.release_carried(run);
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
    // As its session is called now: it may have got another id since this was sent.
    let current = hub
        .revision(&revision.conversation_id)
        .filter(|now| now.proposal_id == revision.proposal_id);
    let revision = current.as_ref().unwrap_or(revision);
    let (Some(session_id), Some(runs)) =
        (revision.session_id.clone(), crate::agents::runs_handle(cx))
    else {
        return;
    };
    let writer = hub.revision_writer(revision);
    if writer.as_deref() != Some(format!("session:{session_id}").as_str()) {
        return;
    }
    // Delivered since it was sent: its agent has it. So is the feedback the server sends again
    // at a start of the app that a run had answered before (`AgentRuns::end_waiting_runs`).
    if revision.delivered {
        return;
    }
    let prompt = format!(
        "The user asked for changes to your draft in conversation {} (proposal {}): {}\nWrite the message again with write_message.",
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
        mcp::save_policy(&self.store, &policy);
        self.hub.set_policy(policy);
        self.reconcile(cx);
        if port_changed {
            self.reinstall_agent_configs(cx);
        }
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
        // The agent waits for the answer; a request dropped here ends that wait with an error.
        if let mcp::UiEvent::WakeupRequested(request) = event {
            if let Some(runs) = crate::agents::runs_handle(cx) {
                cx.defer(move |cx| runs.update(cx, |runs, cx| runs.wakeup_requested(request, cx)));
            }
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
            (true, ServerStatus::Running(port)) if *port == policy.port => {}
            (true, _) => self.start_server(cx),
        }
    }

    fn stop_server(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        if let Some(server) = self.server.take() {
            drop(runtime::spawn(server.shutdown()));
        }
        self.status = ServerStatus::Off;
        cx.notify();
    }

    fn start_server(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let previous = self.server.take();
        let (hub, source, token) = (self.hub.clone(), self.source.clone(), self.token.clone());
        let port = self.hub.policy().port;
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
                this.finish_start(generation, port, result, cx)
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

    use futures_util::FutureExt as _;
    use gpui_kit::{AppContext as _, TestAppContext};
    use mcp::{NewProposal, Proposal, ProposalFile};
    use store::Store;

    use super::{
        ProposalStatus, agent_label, begin_upload, begin_write, demo_port, handle, init, proposal,
        take_for_edit, update_policy, upload_failed, watch,
    };
    use crate::app_state::{AppEvent, AppState, CaptionLine, Mode};

    /// The demo's agent server answers from the network thread.
    fn start_demo(store: Arc<Store>, cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| init(store, true, cx));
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
    fn read_only_endpoint_is_omitted_for_a_different_organization_store(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let home_store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        let guest_store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        cx.update(|cx| {
            super::init(home_store.clone(), false, cx);
            if let Some(api) = super::handle(cx) {
                api.update(cx, |api, _| {
                    api.status = super::ServerStatus::Running(43210);
                });
            }
            assert!(super::read_only_mcp_endpoint_for("claude", &home_store, cx).is_some());
            assert!(super::read_only_mcp_endpoint_for("claude", &guest_store, cx).is_none());
            assert!(super::run_mcp_endpoint("claude", "s1", &home_store, cx).is_some());
            assert!(super::run_mcp_endpoint("claude", "s1", &guest_store, cx).is_none());
        });
    }

    #[gpui_kit::test]
    fn deleting_an_agent_takes_back_its_tokens_and_no_others(cx: &mut gpui_kit::TestAppContext) {
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        cx.update(|cx| {
            super::init(store.clone(), false, cx);
            super::handle(cx).unwrap().update(cx, |api, _| {
                api.status = super::ServerStatus::Running(43210);
            });
            let read_only = |agent: &str, cx: &gpui_kit::App| {
                super::read_only_mcp_endpoint_for(agent, &store, cx)
                    .unwrap()
                    .token
            };
            let (claude, codex) = (read_only("claude", cx), read_only("codex", cx));
            assert_ne!(claude, codex);
            let run = super::run_mcp_endpoint("claude", "s1", &store, cx).unwrap();
            assert!(run.url.ends_with("/mcp-run"));
            assert_ne!(run.token, claude);

            super::revoke_agent_tokens("claude", cx);
            assert_ne!(read_only("claude", cx), claude);
            assert_eq!(read_only("codex", cx), codex);
        });
    }

    #[gpui_kit::test]
    fn an_edited_command_decides_at_once_whether_its_session_can_be_woken(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let run = crate::agents::fixtures::finished_run(1);
        crate::agents::store::save_runs(&store, std::slice::from_ref(&run), &Default::default());
        start_demo(store.clone(), cx);
        cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store, Mode::default()));
            crate::agents::install(app, cx);
        });
        let session_id = &run.session_id;
        // What the server refuses, or nothing when it asks the app to save the wakeup.
        let refusal_with = |command: &str| {
            cx.update(|cx| {
                let runs = crate::agents::runs_handle(cx).unwrap();
                runs.update(cx, |runs, cx| {
                    runs.update_settings(|settings| settings.agents[0].command = command.into(), cx)
                });
                let write = begin_write(session_id, cx);
                let hub = handle(cx).unwrap().read(cx).hub.clone();
                let asked = hub.schedule_wakeup(&write, Duration::from_secs(600), "check", "PR");
                asked.now_or_never().map(Result::unwrap_err)
            })
        };
        assert_eq!(refusal_with("claude -p --session-id {session_id}"), None);
        let refusal = refusal_with("codex exec {prompt}").unwrap();
        assert!(refusal.contains("can't be woken"), "{refusal}");
        assert_eq!(refusal_with("claude -p --session-id {session_id}"), None);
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
