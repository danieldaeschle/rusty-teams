use std::collections::HashMap;

use gpui_kit::*;

pub fn endpoint(cx: &App) -> Option<agents::McpEndpoint> {
    crate::agent_api::mcp_endpoint(cx).map(|endpoint| agents::McpEndpoint {
        url: endpoint.url,
        token: endpoint.token,
    })
}

pub fn session_endpoint(session_id: &str, cx: &App) -> Option<agents::McpEndpoint> {
    crate::agent_api::session_mcp_endpoint(session_id, cx).map(|endpoint| agents::McpEndpoint {
        url: endpoint.url,
        token: endpoint.token,
    })
}

pub fn chat_allowed(conversation_id: &str, cx: &App) -> bool {
    crate::agent_api::chat_allowed(conversation_id, cx)
}

pub fn me_id(cx: &App) -> Option<String> {
    crate::agent_api::me_id(cx)
}

pub fn fetch_newest(conversation_id: &str, cx: &App) -> Option<Task<bool>> {
    crate::agent_api::fetch_newest(conversation_id, cx)
}

pub fn conversation_readable(conversation_id: &str, cx: &App) -> bool {
    crate::agent_api::conversation_readable(conversation_id, cx)
}

pub fn allow_chat(conversation_id: &str, cx: &mut App) {
    crate::agent_api::allow_chat(conversation_id, cx);
}

pub fn rename_session_tokens(from: &str, to: &str, cx: &App) {
    crate::agent_api::rename_session_tokens(from, to, cx);
}

pub fn revoke_session_token(session_id: &str, cx: &App) {
    crate::agent_api::revoke_session_token(session_id, cx);
}

pub fn set_app_sessions(sessions: HashMap<String, mcp::AppSession>, cx: &App) {
    crate::agent_api::set_app_sessions(sessions, cx);
}
