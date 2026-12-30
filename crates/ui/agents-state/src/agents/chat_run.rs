use agents::{
    ChatMessage, ChatReply, McpEndpoint, RunEvent, RunOutcome, RunStatus, RunUpdate, ToolSpec,
    next_turn,
};
use app_base::ui_locale::tr_with;
use tokio::sync::{mpsc, oneshot};

use mcp::{ListedTool, ToolSession};

use super::provider_keys::with_api_key;

const SYSTEM: &str = "You help with one Teams message. Use the tools to read what you need and to propose a reply or a reaction. You never send anything yourself.";
const ROUNDS: usize = 8;

pub async fn run_chat(
    profile: agents::AgentProfile,
    session_id: String,
    prompt: String,
    endpoint: Option<McpEndpoint>,
    events: mpsc::UnboundedSender<RunUpdate>,
    mut stop: oneshot::Receiver<()>,
) -> RunOutcome {
    let mut stop_armed = true;
    // The keyring may wait for its password.
    let mut key = std::pin::pin!(with_api_key(profile));
    let found = loop {
        tokio::select! {
            biased;
            result = &mut stop, if stop_armed => {
                if result.is_ok() {
                    return RunOutcome { status: RunStatus::Stopped, exit_code: None };
                }
                stop_armed = false;
            }
            found = &mut key => break found,
        }
    };
    let profile = match found {
        Ok(profile) => profile,
        Err(message) => {
            return RunOutcome {
                status: RunStatus::Failed {
                    message,
                    stderr_tail: Vec::new(),
                },
                exit_code: None,
            };
        }
    };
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
            turn = next_turn(&profile, SYSTEM, &messages, &specs, Some(&session_id)) => turn,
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
