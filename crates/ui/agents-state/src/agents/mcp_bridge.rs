use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::*;
use store::Store;

pub fn endpoint(cx: &App) -> Option<agents::McpEndpoint> {
    crate::agent_api::mcp_endpoint(cx).map(|endpoint| agents::McpEndpoint {
        url: endpoint.url,
        token: endpoint.token,
    })
}

/// For a run of `profile` in the session.
pub fn session_endpoint(
    session_id: &str,
    profile: &agents::AgentProfile,
    cx: &App,
) -> Option<agents::McpEndpoint> {
    let asks_for_files = profile.output == agents::OutputFormat::Acp;
    crate::agent_api::session_mcp_endpoint(session_id, asks_for_files, cx).map(|endpoint| {
        agents::McpEndpoint {
            url: endpoint.url,
            token: endpoint.token,
        }
    })
}

pub fn read_only_endpoint_for(
    agent_id: &str,
    store: &Arc<Store>,
    cx: &App,
) -> Option<agents::McpEndpoint> {
    crate::agent_api::read_only_mcp_endpoint_for(agent_id, store, cx).map(|endpoint| {
        agents::McpEndpoint {
            url: endpoint.url,
            token: endpoint.token,
        }
    })
}

/// A token of its own for one run; see [`crate::agent_api::run_mcp_endpoint`].
pub fn run_endpoint(
    agent_id: &str,
    session_id: &str,
    store: &Arc<Store>,
    cx: &App,
) -> Option<agents::McpEndpoint> {
    crate::agent_api::run_mcp_endpoint(agent_id, session_id, store, cx).map(|endpoint| {
        agents::McpEndpoint {
            url: endpoint.url,
            token: endpoint.token,
        }
    })
}

pub fn revoke_token(token: &str, cx: &App) {
    crate::agent_api::revoke_token(token, cx);
}

pub fn chat_allowed(conversation_id: &str, cx: &App) -> bool {
    crate::agent_api::chat_allowed(conversation_id, cx)
}

pub fn allow_chat(conversation_id: &str, cx: &mut App) {
    crate::agent_api::allow_chat(conversation_id, cx);
}

pub fn rename_session(from: &str, to: &str, saved: bool, cx: &App) {
    crate::agent_api::rename_session(from, to, saved, cx);
}

pub fn session_in_use(session_id: &str, cx: &App) -> bool {
    crate::agent_api::session_in_use(session_id, cx)
}

pub fn runs_saved(cx: &App) {
    crate::agent_api::runs_saved(cx);
}

pub fn can_store_sessions(cx: &App) -> bool {
    crate::agent_api::can_store_sessions(cx)
}

pub fn store_session(session_id: &str, cx: &App) -> bool {
    crate::agent_api::store_session(session_id, cx)
}

pub fn revoke_session_token(session_id: &str, cx: &App) {
    crate::agent_api::revoke_session_token(session_id, cx);
}

pub fn end_run(
    credentials: Vec<String>,
    session_ids: Vec<String>,
    cx: &App,
) -> (bool, impl Future<Output = ()> + use<>) {
    crate::agent_api::end_run(credentials, session_ids, cx)
}

pub fn set_app_sessions(sessions: HashMap<String, Option<String>>, cx: &App) {
    crate::agent_api::set_app_sessions(sessions, cx);
}
