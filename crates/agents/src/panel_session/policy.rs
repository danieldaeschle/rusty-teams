use serde_json::Value;

pub const READ_ONLY_TEAMS_TOOLS: [&str; 9] = [
    "list_chats",
    "list_channels",
    "read_messages",
    "recent_messages",
    "get_image",
    "search_messages",
    "find_availability",
    "list_meetings",
    "get_transcript",
];

const DISALLOWED_CLAUDE_TOOLS: [&str; 21] = [
    "Write",
    "Edit",
    "MultiEdit",
    "NotebookEdit",
    "Bash",
    "BashOutput",
    "KillShell",
    "Read",
    "Grep",
    "Glob",
    "WebFetch",
    "WebSearch",
    "Task",
    "Agent",
    "TodoWrite",
    "Skill",
    "mcp__teams__write_message",
    "mcp__teams__add_reaction",
    "mcp__teams__create_meeting",
    "mcp__teams__wait_for_event",
    "mcp__teams__schedule_wakeup",
];

const DENIED_ACP_KINDS: [&str; 4] = ["edit", "delete", "execute", "move"];

pub fn is_read_only_teams_tool(name: &str) -> bool {
    READ_ONLY_TEAMS_TOOLS.contains(&name)
}

pub fn allowed_claude_tools_csv() -> String {
    READ_ONLY_TEAMS_TOOLS
        .iter()
        .map(|name| format!("mcp__teams__{name}"))
        .collect::<Vec<_>>()
        .join(",")
}

pub fn disallowed_claude_tools_csv() -> String {
    DISALLOWED_CLAUDE_TOOLS.join(",")
}

/// Only the read-only `teams` MCP tools may run inside the chat Agents panel.
pub fn is_allowed_claude_tool(tool_name: &str) -> bool {
    tool_name
        .strip_prefix("mcp__teams__")
        .is_some_and(is_read_only_teams_tool)
}

/// Evaluates an ACP `session/request_permission` toolCall object.
/// Default-deny: only explicitly identified read-only `teams` MCP tool calls are allowed.
pub fn is_allowed_acp_tool_call(tool_call: &Value) -> bool {
    if let Some(kind) = tool_call.get("kind").and_then(Value::as_str)
        && DENIED_ACP_KINDS.contains(&kind)
    {
        return false;
    }

    if let Some(mcp_meta) = tool_call
        .pointer("/_meta/mcp")
        .or_else(|| tool_call.pointer("/meta/mcp"))
    {
        let server = mcp_meta
            .get("serverName")
            .or_else(|| mcp_meta.get("server_name"))
            .or_else(|| mcp_meta.get("server"))
            .and_then(Value::as_str);
        let tool = mcp_meta
            .get("toolName")
            .or_else(|| mcp_meta.get("tool_name"))
            .or_else(|| mcp_meta.get("tool"))
            .and_then(Value::as_str);
        if let (Some(server), Some(tool)) = (server, tool) {
            return server == "teams" && is_read_only_teams_tool(tool);
        }
    }

    for candidate in [
        tool_call.get("toolName").and_then(Value::as_str),
        tool_call.get("name").and_then(Value::as_str),
        tool_call.get("title").and_then(Value::as_str),
    ]
    .into_iter()
    .flatten()
    {
        if is_qualified_teams_read_tool(candidate.trim()) {
            return true;
        }
    }

    false
}

fn is_qualified_teams_read_tool(name: &str) -> bool {
    for prefix in ["mcp__teams__", "teams__", "teams:", "teams/"] {
        if let Some(tool) = name.strip_prefix(prefix) {
            return is_read_only_teams_tool(tool);
        }
    }
    false
}

pub fn friendly_tool_step(tool_name: &str) -> String {
    let bare = ["mcp__teams__", "teams__", "teams:", "teams/"]
        .iter()
        .find_map(|prefix| tool_name.strip_prefix(prefix))
        .unwrap_or(tool_name);
    match bare {
        "list_chats" => "Listing Teams chats".to_owned(),
        "list_channels" => "Listing Teams channels".to_owned(),
        "read_messages" | "recent_messages" => "Reading Teams messages".to_owned(),
        "search_messages" => "Searching Teams messages".to_owned(),
        "get_image" => "Inspecting message image".to_owned(),
        "find_availability" => "Checking availability".to_owned(),
        "list_meetings" => "Checking meetings".to_owned(),
        "get_transcript" => "Reading meeting transcript".to_owned(),
        _ if tool_name.starts_with("mcp__teams__")
            || tool_name.starts_with("teams:")
            || tool_name.starts_with("teams/") =>
        {
            "Reading Teams".to_owned()
        }
        other => format!("Using {}", crate::parse::truncate(other, 40)),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn claude_policy_allows_only_read_only_teams_mcp_tools() {
        for tool in READ_ONLY_TEAMS_TOOLS {
            assert!(
                is_allowed_claude_tool(&format!("mcp__teams__{tool}")),
                "{tool}"
            );
        }
        for denied in [
            "Write",
            "Edit",
            "Bash",
            "Read",
            "Grep",
            "Glob",
            "WebFetch",
            "WebSearch",
            "Task",
            "Agent",
            "mcp__teams__write_message",
            "mcp__teams__add_reaction",
            "mcp__teams__create_meeting",
            "mcp__teams__wait_for_event",
            "mcp__teams__schedule_wakeup",
            "mcp__other__read_messages",
            "read_messages",
        ] {
            assert!(!is_allowed_claude_tool(denied), "{denied}");
        }
    }

    #[test]
    fn acp_policy_allows_only_explicit_teams_read_calls_and_denies_mutations() {
        assert!(is_allowed_acp_tool_call(&json!({
            "toolCallId": "tc-1",
            "kind": "read",
            "_meta": { "mcp": { "serverName": "teams", "toolName": "read_messages" } }
        })));
        assert!(is_allowed_acp_tool_call(&json!({
            "toolCallId": "tc-2",
            "title": "mcp__teams__search_messages"
        })));
        assert!(is_allowed_acp_tool_call(&json!({
            "toolCallId": "tc-3",
            "title": "teams:list_chats"
        })));

        // Write tools, mutating kinds, other MCP servers, and spoofed titles are all denied.
        for denied in [
            json!({
                "toolCallId": "tc-4",
                "kind": "read",
                "_meta": { "mcp": { "serverName": "teams", "toolName": "write_message" } }
            }),
            json!({
                "toolCallId": "tc-5",
                "kind": "execute",
                "title": "mcp__teams__read_messages"
            }),
            json!({
                "toolCallId": "tc-6",
                "kind": "edit",
                "title": "Edit Cargo.toml"
            }),
            json!({
                "toolCallId": "tc-7",
                "title": "Run read_messages && rm -rf /"
            }),
            json!({
                "toolCallId": "tc-8",
                "_meta": { "mcp": { "serverName": "filesystem", "toolName": "read_messages" } }
            }),
            json!({
                "toolCallId": "tc-9",
                "title": "read_messages"
            }),
        ] {
            assert!(!is_allowed_acp_tool_call(&denied), "{denied}");
        }
    }

    #[test]
    fn friendly_step_names_cover_teams_tools() {
        assert_eq!(
            friendly_tool_step("mcp__teams__read_messages"),
            "Reading Teams messages"
        );
        assert_eq!(
            friendly_tool_step("teams:search_messages"),
            "Searching Teams messages"
        );
        assert_eq!(
            friendly_tool_step("mcp__teams__get_transcript"),
            "Reading meeting transcript"
        );
    }
}
