use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStdout};
use tokio::sync::mpsc;

use crate::invocation::{Invocation, expand_home};
use crate::panel_session::claude::wrap_environment;
use crate::panel_session::jsonrpc::{IncomingMessage, JsonRpcWriter, parse_incoming};
use crate::panel_session::policy::friendly_tool_step;
use crate::panel_session::{
    PanelSessionConfig, PanelSessionEvent, PanelTurnOutcome, SessionCommand, kill_child_process,
};
use crate::profile::Environment;
use crate::runner::command_for;
use crate::template::split_command;

const STDERR_TAIL_LINES: usize = 20;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const INTERRUPT_GRACE: Duration = Duration::from_secs(5);
const MCP_TOKEN_ENV: &str = "RUSTY_TEAMS_MCP_TOKEN";

struct CodexProcess {
    child: Child,
    writer: JsonRpcWriter,
    stdout: tokio::io::Lines<BufReader<ChildStdout>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_task: tokio::task::JoinHandle<()>,
    thread_id: String,
}

impl CodexProcess {
    async fn shutdown(mut self) {
        drop(self.writer);
        if tokio::time::timeout(Duration::from_secs(2), self.child.wait())
            .await
            .is_err()
        {
            kill_child_process(&mut self.child).await;
        }
        self.stderr_task.abort();
    }
}

fn toml_string_literal(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned())
}

pub(crate) fn build_codex_app_server_invocation(
    config: &PanelSessionConfig,
) -> (Invocation, Option<(String, String)>) {
    let raw_tokens = split_command(&config.profile.command);
    let program = raw_tokens
        .first()
        .cloned()
        .filter(|token| !token.is_empty())
        .unwrap_or_else(|| "codex".to_owned());

    let mut args = vec![
        "app-server".to_owned(),
        "--stdio".to_owned(),
        "-c".to_owned(),
        "thread_unload_delay_secs=0".to_owned(),
    ];

    let mut mcp_env: Option<(String, String)> = None;
    if let Some(endpoint) = &config.mcp {
        args.push("-c".to_owned());
        args.push(format!(
            "mcp_servers.teams.url={}",
            toml_string_literal(&endpoint.url)
        ));
        args.push("-c".to_owned());
        args.push(format!(
            "mcp_servers.teams.bearer_token_env_var={}",
            toml_string_literal(MCP_TOKEN_ENV)
        ));
        mcp_env = Some((MCP_TOKEN_ENV.to_owned(), endpoint.token.clone()));
    }

    // Preserve user -c / --config / --enable / --disable / --profile flags if configured.
    let mut index = 1;
    while index < raw_tokens.len() {
        let token = &raw_tokens[index];
        match token.as_str() {
            "exec"
            | "app-server"
            | "--skip-git-repo-check"
            | "--stdio"
            | "{prompt}"
            | "{session_id}" => {
                index += 1;
            }
            "-c" | "--config" | "--enable" | "--disable" | "-p" | "--profile" => {
                if let Some(value) = raw_tokens.get(index + 1) {
                    args.push(token.clone());
                    args.push(value.clone());
                    index += 2;
                } else {
                    index += 1;
                }
            }
            _ if token.starts_with("-c=")
                || token.starts_with("--config=")
                || token.starts_with("--enable=")
                || token.starts_with("--disable=")
                || token.starts_with("--profile=") =>
            {
                args.push(token.clone());
                index += 1;
            }
            _ => {
                index += 1;
            }
        }
    }

    let invocation = wrap_environment(
        &config.profile.environment,
        &config.working_dir,
        program,
        args,
    );
    (invocation, mcp_env)
}

fn thread_cwd(config: &PanelSessionConfig) -> String {
    match config.profile.environment {
        Environment::Host => expand_home(&config.working_dir),
        Environment::Wsl { .. } => config.working_dir.clone(),
    }
}

async fn spawn_and_initialize(
    config: &PanelSessionConfig,
    resume_thread_id: Option<&str>,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
) -> Result<CodexProcess, String> {
    let (invocation, mcp_env) = build_codex_app_server_invocation(config);
    let mut command = command_for(&invocation);
    if let Some((key, value)) = mcp_env {
        command.env(&key, &value);
        if matches!(config.profile.environment, Environment::Wsl { .. }) && cfg!(windows) {
            let wslenv = match std::env::var("WSLENV") {
                Ok(existing) if !existing.is_empty() => format!("{existing}:{key}/u"),
                _ => format!("{key}/u"),
            };
            command.env("WSLENV", wslenv);
        }
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot start {}: {error}", invocation.program))?;

    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err("cannot attach to Codex app-server pipes".to_owned());
    };

    let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
    let stderr_task = {
        let stderr_tail = Arc::clone(&stderr_tail);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Ok(mut tail) = stderr_tail.lock() {
                    if tail.len() == STDERR_TAIL_LINES {
                        tail.pop_front();
                    }
                    tail.push_back(line);
                }
            }
        })
    };

    let mut writer = JsonRpcWriter::new(stdin);
    let mut stdout_lines = BufReader::new(stdout).lines();

    let init_id = writer
        .send_request(
            "initialize",
            json!({
                "clientInfo": {
                    "name": "rusty-teams",
                    "title": "Rusty Teams",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "capabilities": null,
            }),
        )
        .await?;
    wait_for_response(&mut writer, &mut stdout_lines, &init_id, &stderr_tail).await?;
    writer.send_notification("initialized", Value::Null).await?;

    let cwd = thread_cwd(config);
    let developer_instructions =
        (!config.system_prompt.is_empty()).then_some(&config.system_prompt);

    let thread_response = if let Some(existing_id) = resume_thread_id {
        let resume_id = writer
            .send_request(
                "thread/resume",
                json!({
                    "threadId": existing_id,
                    "cwd": cwd,
                    "approvalPolicy": "on-request",
                    "sandbox": "read-only",
                    "developerInstructions": developer_instructions,
                }),
            )
            .await?;
        match wait_for_response(&mut writer, &mut stdout_lines, &resume_id, &stderr_tail).await {
            Ok(result) => result,
            Err(_) => {
                let start_id = writer
                    .send_request(
                        "thread/start",
                        json!({
                            "cwd": cwd,
                            "approvalPolicy": "on-request",
                            "sandbox": "read-only",
                            "developerInstructions": developer_instructions,
                        }),
                    )
                    .await?;
                wait_for_response(&mut writer, &mut stdout_lines, &start_id, &stderr_tail).await?
            }
        }
    } else {
        let start_id = writer
            .send_request(
                "thread/start",
                json!({
                    "cwd": cwd,
                    "approvalPolicy": "on-request",
                    "sandbox": "read-only",
                    "developerInstructions": developer_instructions,
                }),
            )
            .await?;
        wait_for_response(&mut writer, &mut stdout_lines, &start_id, &stderr_tail).await?
    };

    let thread_id = thread_response
        .pointer("/thread/id")
        .or_else(|| thread_response.get("threadId"))
        .and_then(Value::as_str)
        .ok_or_else(|| "Codex app-server returned no thread id".to_owned())?
        .to_owned();
    let _ = events.send(PanelSessionEvent::SessionReady(thread_id.clone()));

    Ok(CodexProcess {
        child,
        writer,
        stdout: stdout_lines,
        stderr_tail,
        stderr_task,
        thread_id,
    })
}

async fn wait_for_response(
    writer: &mut JsonRpcWriter,
    stdout: &mut tokio::io::Lines<BufReader<ChildStdout>>,
    expected_id: &Value,
    stderr_tail: &Arc<Mutex<VecDeque<String>>>,
) -> Result<Value, String> {
    let deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;
    loop {
        let line = tokio::time::timeout_at(deadline, stdout.next_line())
            .await
            .map_err(|_| "Codex app-server timed out during startup".to_owned())?
            .map_err(|error| format!("failed reading from Codex app-server: {error}"))?;
        let Some(line) = line else {
            let tail = stderr_tail
                .lock()
                .ok()
                .and_then(|lines| lines.back().cloned());
            return Err(tail.unwrap_or_else(|| "Codex app-server exited during startup".to_owned()));
        };
        match parse_incoming(&line) {
            Some(IncomingMessage::Response { id, result, error }) if &id == expected_id => {
                if let Some(error) = error {
                    return Err(error.message);
                }
                return Ok(result.unwrap_or(Value::Null));
            }
            Some(IncomingMessage::Request { id, method, params }) => {
                handle_server_request(writer, id, &method, &params).await?;
            }
            _ => {}
        }
    }
}

pub(crate) async fn run_actor(
    config: PanelSessionConfig,
    mut commands: mpsc::UnboundedReceiver<SessionCommand>,
) {
    let mut active_thread_id = config
        .resume_session_id
        .clone()
        .filter(|id| !id.trim().is_empty());
    let mut process: Option<CodexProcess> = None;

    while let Some(command) = commands.recv().await {
        match command {
            SessionCommand::Ask {
                prompt,
                events,
                done,
            } => {
                if process.is_none() {
                    match spawn_and_initialize(&config, active_thread_id.as_deref(), &events).await
                    {
                        Ok(spawned) => {
                            active_thread_id = Some(spawned.thread_id.clone());
                            process = Some(spawned);
                        }
                        Err(message) => {
                            let _ = done.send(PanelTurnOutcome::Failed {
                                message,
                                session_id: active_thread_id.clone(),
                            });
                            continue;
                        }
                    }
                }

                let proc = process.as_mut().expect("process initialized above");
                let (outcome, keep_process) =
                    run_single_turn(proc, &prompt, &events, &mut commands).await;
                if let Some(id) = outcome.session_id() {
                    active_thread_id = Some(id.to_owned());
                }
                let _ = done.send(outcome);
                if !keep_process && let Some(dead) = process.take() {
                    dead.shutdown().await;
                }
            }
            SessionCommand::Interrupt => {}
            SessionCommand::Shutdown => {
                if let Some(proc) = process.take() {
                    proc.shutdown().await;
                }
                break;
            }
        }
    }

    if let Some(proc) = process.take() {
        proc.shutdown().await;
    }
}

async fn run_single_turn(
    proc: &mut CodexProcess,
    prompt: &str,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
) -> (PanelTurnOutcome, bool) {
    let start_id = match proc
        .writer
        .send_request(
            "turn/start",
            json!({
                "threadId": proc.thread_id,
                "input": [{
                    "type": "text",
                    "text": prompt,
                    "text_elements": [],
                }],
                "approvalPolicy": "on-request",
                "sandboxPolicy": {
                    "type": "readOnly",
                },
            }),
        )
        .await
    {
        Ok(id) => id,
        Err(message) => {
            return (
                PanelTurnOutcome::Failed {
                    message,
                    session_id: Some(proc.thread_id.clone()),
                },
                false,
            );
        }
    };

    let mut turn_id: Option<String> = None;
    let mut streamed_text = String::new();
    let mut completed_item_text = String::new();
    let mut interrupt_requested = false;
    let mut interrupt_sent = false;
    let mut interrupt_deadline: Option<tokio::time::Instant> = None;

    loop {
        let sleep_until = async {
            match interrupt_deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            biased;
            _ = sleep_until => {
                let partial = if !streamed_text.is_empty() { streamed_text } else { completed_item_text };
                let _ = events.send(PanelSessionEvent::TurnInterrupted);
                return (
                    PanelTurnOutcome::Interrupted {
                        partial_text: partial,
                        session_id: Some(proc.thread_id.clone()),
                    },
                    false,
                );
            }
            command = commands.recv() => {
                match command {
                    Some(SessionCommand::Interrupt) => {
                        interrupt_requested = true;
                        if let Some(active_turn) = turn_id.as_deref()
                            && !interrupt_sent
                        {
                            interrupt_sent = true;
                            let _ = proc
                                .writer
                                .send_request(
                                    "turn/interrupt",
                                    json!({
                                        "threadId": proc.thread_id,
                                        "turnId": active_turn,
                                    }),
                                )
                                .await;
                        }
                        if interrupt_deadline.is_none() {
                            interrupt_deadline = Some(tokio::time::Instant::now() + INTERRUPT_GRACE);
                        }
                    }
                    Some(SessionCommand::Shutdown) | None => {
                        let partial = if !streamed_text.is_empty() { streamed_text } else { completed_item_text };
                        return (
                            PanelTurnOutcome::Interrupted {
                                partial_text: partial,
                                session_id: Some(proc.thread_id.clone()),
                            },
                            false,
                        );
                    }
                    Some(SessionCommand::Ask { done, .. }) => {
                        let _ = done.send(PanelTurnOutcome::Failed {
                            message: "another question is already running".to_owned(),
                            session_id: Some(proc.thread_id.clone()),
                        });
                    }
                }
            }
            line = proc.stdout.next_line() => {
                match line {
                    Ok(Some(line)) => {
                        let Some(message) = parse_incoming(&line) else {
                            continue;
                        };
                        match message {
                            IncomingMessage::Response { id, result, error } => {
                                if id == start_id {
                                    if let Some(error) = error {
                                        let _ = events.send(PanelSessionEvent::TurnFailed(error.message.clone()));
                                        return (
                                            PanelTurnOutcome::Failed {
                                                message: error.message,
                                                session_id: Some(proc.thread_id.clone()),
                                            },
                                            true,
                                        );
                                    }
                                    if let Some(id) = result
                                        .as_ref()
                                        .and_then(|val| val.pointer("/turn/id"))
                                        .and_then(Value::as_str)
                                    {
                                        turn_id = Some(id.to_owned());
                                        if interrupt_requested && !interrupt_sent {
                                            interrupt_sent = true;
                                            let _ = proc
                                                .writer
                                                .send_request(
                                                    "turn/interrupt",
                                                    json!({
                                                        "threadId": proc.thread_id,
                                                        "turnId": id,
                                                    }),
                                                )
                                                .await;
                                        }
                                    }
                                }
                            }
                            IncomingMessage::Request { id, method, params } => {
                                if let Err(message) =
                                    handle_server_request(&mut proc.writer, id, &method, &params).await
                                {
                                    return (
                                        PanelTurnOutcome::Failed {
                                            message,
                                            session_id: Some(proc.thread_id.clone()),
                                        },
                                        false,
                                    );
                                }
                            }
                            IncomingMessage::Notification { method, params } => {
                                match method.as_str() {
                                    "turn/started" => {
                                        if turn_id.is_none()
                                            && let Some(id) = params.pointer("/turn/id").and_then(Value::as_str)
                                        {
                                            turn_id = Some(id.to_owned());
                                        }
                                    }
                                    "item/agentMessage/delta" => {
                                        if let Some(delta) = params.get("delta").and_then(Value::as_str)
                                            && !delta.is_empty()
                                        {
                                            streamed_text.push_str(delta);
                                            let _ = events.send(PanelSessionEvent::TextDelta(delta.to_owned()));
                                        }
                                    }
                                    "item/started" => {
                                        if let Some(step) = codex_item_step(&params["item"]) {
                                            let _ = events.send(PanelSessionEvent::Step(step));
                                        }
                                    }
                                    "item/completed" => {
                                        if params.pointer("/item/type").and_then(Value::as_str)
                                            == Some("agentMessage")
                                            && let Some(text) = params.pointer("/item/text").and_then(Value::as_str)
                                            && !text.is_empty()
                                        {
                                            completed_item_text = text.to_owned();
                                        }
                                    }
                                    "turn/completed" => {
                                        let status = params
                                            .pointer("/turn/status")
                                            .and_then(Value::as_str)
                                            .unwrap_or("completed");
                                        if interrupt_requested || status == "interrupted" {
                                            let partial = if !streamed_text.is_empty() {
                                                streamed_text
                                            } else {
                                                completed_item_text
                                            };
                                            let _ = events.send(PanelSessionEvent::TurnInterrupted);
                                            return (
                                                PanelTurnOutcome::Interrupted {
                                                    partial_text: partial,
                                                    session_id: Some(proc.thread_id.clone()),
                                                },
                                                true,
                                            );
                                        }
                                        if status == "failed" {
                                            let message = params
                                                .pointer("/turn/error/message")
                                                .and_then(Value::as_str)
                                                .unwrap_or("Codex turn failed")
                                                .to_owned();
                                            let _ = events.send(PanelSessionEvent::TurnFailed(message.clone()));
                                            return (
                                                PanelTurnOutcome::Failed {
                                                    message,
                                                    session_id: Some(proc.thread_id.clone()),
                                                },
                                                true,
                                            );
                                        }
                                        let final_text = if !streamed_text.is_empty() {
                                            streamed_text
                                        } else {
                                            completed_item_text
                                        };
                                        let _ = events.send(PanelSessionEvent::TurnCompleted {
                                            final_text: final_text.clone(),
                                        });
                                        return (
                                            PanelTurnOutcome::Completed {
                                                final_text,
                                                session_id: Some(proc.thread_id.clone()),
                                            },
                                            true,
                                        );
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::InvalidData => continue,
                    _ => {
                        let tail = proc
                            .stderr_tail
                            .lock()
                            .ok()
                            .and_then(|lines| lines.back().cloned());
                        if interrupt_requested {
                            let partial = if !streamed_text.is_empty() {
                                streamed_text
                            } else {
                                completed_item_text
                            };
                            let _ = events.send(PanelSessionEvent::TurnInterrupted);
                            return (
                                PanelTurnOutcome::Interrupted {
                                    partial_text: partial,
                                    session_id: Some(proc.thread_id.clone()),
                                },
                                false,
                            );
                        }
                        let message = tail.unwrap_or_else(|| {
                            "Codex app-server exited before answering".to_owned()
                        });
                        return (
                            PanelTurnOutcome::Failed {
                                message,
                                session_id: Some(proc.thread_id.clone()),
                            },
                            false,
                        );
                    }
                }
            }
        }
    }
}

pub(crate) fn codex_approval_response(method: &str) -> Option<Value> {
    match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            Some(json!({ "decision": "decline" }))
        }
        "item/permissions/requestApproval" => Some(json!({
            "permissions": {},
            "scope": "turn",
        })),
        "execCommandApproval" | "applyPatchApproval" => Some(json!({ "decision": "denied" })),
        "mcpServer/elicitation/request" => Some(json!({ "action": "decline" })),
        "item/tool/requestUserInput" => Some(json!({ "answers": {} })),
        _ => None,
    }
}

async fn handle_server_request(
    writer: &mut JsonRpcWriter,
    id: Value,
    method: &str,
    _params: &Value,
) -> Result<(), String> {
    if let Some(response) = codex_approval_response(method) {
        writer.send_response(id, response).await
    } else {
        writer
            .send_error(id, -32601, "Method not supported in read-only Agents panel")
            .await
    }
}

fn codex_item_step(item: &Value) -> Option<String> {
    match item.get("type").and_then(Value::as_str)? {
        "mcpToolCall" => {
            let server = item.get("server").and_then(Value::as_str).unwrap_or("");
            let tool = item.get("tool").and_then(Value::as_str).unwrap_or("tool");
            let qualified = if server.is_empty() {
                tool.to_owned()
            } else {
                format!("{server}:{tool}")
            };
            Some(friendly_tool_step(&qualified))
        }
        "reasoning" => Some("Thinking...".to_owned()),
        "webSearch" => Some("Searching...".to_owned()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invocation::McpEndpoint;
    use crate::profile::AgentProfile;

    #[test]
    fn codex_invocation_uses_app_server_and_keeps_token_out_of_argv() {
        let config = PanelSessionConfig {
            profile: AgentProfile::codex_host(),
            working_dir: "~/.rusty-teams/answer".to_owned(),
            system_prompt: "Stay read-only.".to_owned(),
            resume_session_id: None,
            mcp: Some(McpEndpoint {
                url: "http://127.0.0.1:41234/mcp-readonly".to_owned(),
                token: "super-secret-token".to_owned(),
            }),
            mcp_config_directory: None,
        };
        let (invocation, env) = build_codex_app_server_invocation(&config);
        assert_eq!(invocation.program, "codex");
        assert!(invocation.args.starts_with(&[
            "app-server".to_owned(),
            "--stdio".to_owned(),
            "-c".to_owned(),
            "thread_unload_delay_secs=0".to_owned(),
        ]));
        assert!(
            !invocation
                .args
                .iter()
                .any(|arg| arg.contains("super-secret-token"))
        );
        assert!(
            invocation
                .args
                .iter()
                .any(|arg| arg == r#"mcp_servers.teams.url="http://127.0.0.1:41234/mcp-readonly""#)
        );
        assert!(
            invocation
                .args
                .iter()
                .any(|arg| arg
                    == r#"mcp_servers.teams.bearer_token_env_var="RUSTY_TEAMS_MCP_TOKEN""#)
        );
        assert_eq!(
            env,
            Some((
                "RUSTY_TEAMS_MCP_TOKEN".to_owned(),
                "super-secret-token".to_owned()
            ))
        );
    }

    #[test]
    fn codex_server_requests_are_all_declined() {
        assert_eq!(
            codex_approval_response("item/commandExecution/requestApproval"),
            Some(json!({ "decision": "decline" }))
        );
        assert_eq!(
            codex_approval_response("item/fileChange/requestApproval"),
            Some(json!({ "decision": "decline" }))
        );
        assert_eq!(
            codex_approval_response("item/permissions/requestApproval"),
            Some(json!({ "permissions": {}, "scope": "turn" }))
        );
        assert_eq!(
            codex_approval_response("mcpServer/elicitation/request"),
            Some(json!({ "action": "decline" }))
        );
        assert_eq!(codex_approval_response("unknown/method"), None);
    }
}
