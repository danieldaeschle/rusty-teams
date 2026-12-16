use agents::{
    ChatMessage, ChatReply, McpEndpoint, RunEvent, RunOutcome, RunStatus, RunUpdate, ToolSpec,
    next_turn,
};
use app_base::ui_locale::tr_with;
use tokio::sync::{mpsc, oneshot};

use mcp::{ListedTool, ToolSession};

const SYSTEM: &str = "You help with one Teams message. Use the tools to read what you need and to propose a reply or a reaction. You never send anything yourself.";
const ROUNDS: usize = 8;
const ASK_ROUNDS: usize = 8;
const READ_ONLY_TOOLS: [&str; 9] = [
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

fn is_read_only_tool(name: &str) -> bool {
    READ_ONLY_TOOLS.contains(&name)
}

/// Answers a question about a chat for an API agent, reporting tool steps live as they run.
/// When MCP is running the agent may call read-only MCP tools within the user's existing
/// permissions; it can never send or propose.
pub async fn ask_chat(
    profile: agents::AgentProfile,
    prompt: String,
    endpoint: Option<McpEndpoint>,
    steps: Option<mpsc::UnboundedSender<String>>,
) -> Result<String, String> {
    let mut warning: Option<String> = None;
    let session = match endpoint {
        Some(endpoint) => match ToolSession::connect(&mcp::McpEndpoint {
            url: endpoint.url,
            token: endpoint.token,
        })
        .await
        {
            Ok(session) => Some(session),
            Err(error) => {
                warning = Some(mcp_warning(&error));
                None
            }
        },
        None => None,
    };
    let specs = match &session {
        Some(session) => match session.tools().await {
            Ok(tools) => tools
                .into_iter()
                .filter(|tool| is_read_only_tool(&tool.name))
                .map(spec)
                .collect(),
            Err(error) => {
                warning = Some(mcp_warning(&error));
                Vec::new()
            }
        },
        None => Vec::new(),
    };
    let mut messages = vec![ChatMessage::user(prompt)];
    for _ in 0..ASK_ROUNDS {
        match next_turn(&profile, agents::CHAT_ASK_SYSTEM, &messages, &specs).await? {
            ChatReply::Text(text) => return Ok(with_warning(text, warning)),
            ChatReply::Tools { text, calls } => {
                messages.push(ChatMessage::assistant(text, calls.clone()));
                for call in calls {
                    if let Some(steps) = &steps {
                        let _ = steps.send(call.name.clone());
                    }
                    let result = match &session {
                        Some(session) if is_read_only_tool(&call.name) => session
                            .call(&call.name, &call.arguments)
                            .await
                            .unwrap_or_else(|error| error),
                        Some(_) => {
                            "that tool is not available in the Agents panel; use read-only tools"
                                .to_owned()
                        }
                        None => "tools are not available".to_owned(),
                    };
                    messages.push(ChatMessage::tool(call.id, result));
                }
            }
        }
    }
    Err("stopped after too many tool calls".to_owned())
}

pub async fn run_chat(
    profile: agents::AgentProfile,
    prompt: String,
    endpoint: Option<McpEndpoint>,
    events: mpsc::UnboundedSender<RunUpdate>,
    mut stop: oneshot::Receiver<()>,
) -> RunOutcome {
    let session = match endpoint {
        Some(endpoint) => {
            match ToolSession::connect(&mcp::McpEndpoint {
                url: endpoint.url,
                token: endpoint.token,
            })
            .await
            {
                Ok(session) => Some(session),
                Err(error) => {
                    let _ = events.send(RunUpdate::Event(RunEvent::Step(tr_with(
                        "agent_run.mcp_tools_unavailable",
                        &[("error", &error.to_string())],
                    ))));
                    None
                }
            }
        }
        None => None,
    };
    let specs = match &session {
        Some(session) => session
            .tools()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(spec)
            .collect(),
        None => Vec::new(),
    };
    let mut messages = vec![ChatMessage::user(prompt)];
    let mut stop_armed = true;
    for _ in 0..ROUNDS {
        let turn = tokio::select! {
            biased;
            result = &mut stop, if stop_armed => {
                if result.is_ok() {
                    return RunOutcome { status: RunStatus::Stopped, exit_code: None };
                }
                stop_armed = false;
                continue;
            }
            turn = next_turn(&profile, SYSTEM, &messages, &specs) => turn,
        };
        match turn {
            Err(message) => return failed(message),
            Ok(ChatReply::Text(text)) => {
                let _ = events.send(RunUpdate::Event(RunEvent::Text(text.clone())));
                return RunOutcome {
                    status: RunStatus::Completed { final_text: text },
                    exit_code: None,
                };
            }
            Ok(ChatReply::Tools { text, calls }) => {
                messages.push(ChatMessage::assistant(text, calls.clone()));
                for call in calls {
                    let _ = events.send(RunUpdate::Event(RunEvent::Step(call.name.clone())));
                    let result = match &session {
                        Some(session) => session
                            .call(&call.name, &call.arguments)
                            .await
                            .unwrap_or_else(|error| error),
                        None => "tools are not available".to_owned(),
                    };
                    messages.push(ChatMessage::tool(call.id, result));
                }
            }
        }
    }
    failed("stopped after too many tool calls".to_owned())
}

fn mcp_warning(error: &str) -> String {
    tr_with("conversation.agents.mcp_unavailable", &[("error", error)])
}

fn with_warning(text: String, warning: Option<String>) -> String {
    match warning {
        Some(warning) => format!("{warning}\n\n{text}"),
        None => text,
    }
}

fn spec(tool: ListedTool) -> ToolSpec {
    ToolSpec {
        name: tool.name,
        description: tool.description,
        parameters: tool.parameters,
    }
}

fn failed(message: String) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Failed {
            message,
            stderr_tail: Vec::new(),
        },
        exit_code: None,
    }
}

#[cfg(test)]
mod tests {
    use super::{is_read_only_tool, with_warning};

    #[test]
    fn mcp_warning_sits_above_the_answer() {
        assert_eq!(
            with_warning("answer".to_owned(), Some("warning".to_owned())),
            "warning\n\nanswer"
        );
        assert_eq!(with_warning("answer".to_owned(), None), "answer");
    }

    #[test]
    fn the_agents_panel_exposes_only_read_tools() {
        for name in [
            "list_chats",
            "list_channels",
            "read_messages",
            "recent_messages",
            "search_messages",
            "get_image",
            "get_transcript",
            "list_meetings",
            "find_availability",
        ] {
            assert!(is_read_only_tool(name), "{name}");
        }
        for name in ["write_message", "add_reaction", "create_meeting"] {
            assert!(!is_read_only_tool(name), "{name}");
        }
    }
}
