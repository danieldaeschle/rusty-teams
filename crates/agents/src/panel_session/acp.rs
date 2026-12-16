use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStdout};
use tokio::sync::{mpsc, oneshot};

use crate::invocation::{Invocation, McpEndpoint, RunPlan, expand_home};
use crate::panel_session::claude::wrap_environment;
use crate::panel_session::jsonrpc::{IncomingMessage, JsonRpcWriter, parse_incoming};
use crate::panel_session::policy::{friendly_tool_step, is_allowed_acp_tool_call};
use crate::panel_session::{
    PanelSessionConfig, PanelSessionEvent, PanelTurnOutcome, SessionCommand, kill_child_process,
};
use crate::parse::RunEvent;
use crate::profile::Environment;
use crate::runner::{RunOutcome, RunStatus, RunUpdate, command_for};
use crate::template::split_command;

const STDERR_TAIL_LINES: usize = 20;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const INTERRUPT_GRACE: Duration = Duration::from_secs(5);

struct AcpProcess {
    child: Child,
    writer: JsonRpcWriter,
    stdout: tokio::io::Lines<BufReader<ChildStdout>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_task: tokio::task::JoinHandle<()>,
    session_id: String,
    system_prompt_sent: bool,
}

impl AcpProcess {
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

pub(crate) fn build_acp_invocation(config: &PanelSessionConfig) -> Result<Invocation, String> {
    let raw_tokens = split_command(&config.profile.command);
    let Some(program) = raw_tokens
        .first()
        .cloned()
        .filter(|token| !token.is_empty())
    else {
        return Err("the agent command is empty".to_owned());
    };

    let normalized_program = normalized_program_name(&program);
    let mut args: Vec<String> = raw_tokens[1..]
        .iter()
        .filter(|token| *token != "{prompt}" && *token != "{session_id}")
        .cloned()
        .collect();

    // Upgrade legacy `agy -p` command forms in-flight to the official `agy acp` interface.
    if normalized_program == "agy" && !args.iter().any(|token| token == "acp") {
        args.retain(|token| token != "-p" && token != "--print");
        args.insert(0, "acp".to_owned());
    }

    Ok(wrap_environment(
        &config.profile.environment,
        &config.working_dir,
        program,
        args,
    ))
}

fn normalized_program_name(program: &str) -> String {
    let lower = program.to_ascii_lowercase();
    let base = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
    [".exe", ".cmd", ".bat"]
        .iter()
        .find_map(|suffix| base.strip_suffix(suffix))
        .unwrap_or(base)
        .to_owned()
}

fn session_cwd(config: &PanelSessionConfig) -> String {
    match config.profile.environment {
        Environment::Host => expand_home(&config.working_dir),
        Environment::Wsl { .. } => config.working_dir.clone(),
    }
}

fn build_mcp_servers(init_result: &Value, mcp: Option<&McpEndpoint>) -> Value {
    let supports_http = init_result
        .pointer("/agentCapabilities/mcpCapabilities/http")
        .and_then(Value::as_bool)
        == Some(true);
    // Only pass HTTP MCP servers when the agent advertises HTTP MCP support; strict ACP agents
    // reject the entire session when given an unsupported transport.
    if !supports_http {
        return json!([]);
    }
    match mcp {
        Some(endpoint) => json!([{
            "type": "http",
            "name": "teams",
            "url": endpoint.url,
            "headers": [{
                "name": "Authorization",
                "value": format!("Bearer {}", endpoint.token),
            }],
        }]),
        None => json!([]),
    }
}

async fn spawn_and_initialize(
    config: &PanelSessionConfig,
    resume_session_id: Option<&str>,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    read_only_panel: bool,
) -> Result<AcpProcess, String> {
    let invocation = build_acp_invocation(config)?;
    let mut command = command_for(&invocation);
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
        return Err("cannot attach to ACP agent pipes".to_owned());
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

    // Advertise no fs/terminal client capabilities so the agent cannot use the host filesystem.
    let init_id = writer
        .send_request(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {},
                "clientInfo": {
                    "name": "rusty-teams",
                    "version": env!("CARGO_PKG_VERSION"),
                },
            }),
        )
        .await?;
    let init_result = wait_for_handshake_response(
        &mut writer,
        &mut stdout_lines,
        &init_id,
        &stderr_tail,
        read_only_panel,
    )
    .await?;

    let supports_load = init_result
        .pointer("/agentCapabilities/loadSession")
        .and_then(Value::as_bool)
        == Some(true);
    let mcp_servers = build_mcp_servers(&init_result, config.mcp.as_ref());
    let cwd = session_cwd(config);

    let (session_id, resumed) = if let Some(existing_id) = resume_session_id
        && supports_load
    {
        let load_id = writer
            .send_request(
                "session/load",
                json!({
                    "sessionId": existing_id,
                    "cwd": cwd,
                    "mcpServers": mcp_servers,
                }),
            )
            .await?;
        match wait_for_handshake_response(
            &mut writer,
            &mut stdout_lines,
            &load_id,
            &stderr_tail,
            read_only_panel,
        )
        .await
        {
            Ok(result) => {
                let loaded_id = result
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or(existing_id)
                    .to_owned();
                (loaded_id, true)
            }
            Err(_) => {
                let created_id = create_new_session(
                    &mut writer,
                    &mut stdout_lines,
                    &cwd,
                    &mcp_servers,
                    &stderr_tail,
                    read_only_panel,
                )
                .await?;
                (created_id, false)
            }
        }
    } else {
        let created_id = create_new_session(
            &mut writer,
            &mut stdout_lines,
            &cwd,
            &mcp_servers,
            &stderr_tail,
            read_only_panel,
        )
        .await?;
        (created_id, false)
    };

    let _ = events.send(PanelSessionEvent::SessionReady(session_id.clone()));

    Ok(AcpProcess {
        child,
        writer,
        stdout: stdout_lines,
        stderr_tail,
        stderr_task,
        session_id,
        system_prompt_sent: resumed,
    })
}

async fn create_new_session(
    writer: &mut JsonRpcWriter,
    stdout: &mut tokio::io::Lines<BufReader<ChildStdout>>,
    cwd: &str,
    mcp_servers: &Value,
    stderr_tail: &Arc<Mutex<VecDeque<String>>>,
    read_only_panel: bool,
) -> Result<String, String> {
    let new_id = writer
        .send_request(
            "session/new",
            json!({
                "cwd": cwd,
                "mcpServers": mcp_servers,
            }),
        )
        .await?;
    let result =
        wait_for_handshake_response(writer, stdout, &new_id, stderr_tail, read_only_panel).await?;
    result
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "ACP agent returned no sessionId".to_owned())
}

async fn wait_for_handshake_response(
    writer: &mut JsonRpcWriter,
    stdout: &mut tokio::io::Lines<BufReader<ChildStdout>>,
    expected_id: &Value,
    stderr_tail: &Arc<Mutex<VecDeque<String>>>,
    read_only_panel: bool,
) -> Result<Value, String> {
    let deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;
    loop {
        let line = tokio::time::timeout_at(deadline, stdout.next_line())
            .await
            .map_err(|_| "ACP agent timed out during startup".to_owned())?
            .map_err(|error| format!("failed reading from ACP agent: {error}"))?;
        let Some(line) = line else {
            let tail = stderr_tail
                .lock()
                .ok()
                .and_then(|lines| lines.back().cloned());
            return Err(tail.unwrap_or_else(|| "ACP agent exited during startup".to_owned()));
        };
        match parse_incoming(&line) {
            Some(IncomingMessage::Response { id, result, error }) if &id == expected_id => {
                if let Some(error) = error {
                    return Err(error.message);
                }
                return Ok(result.unwrap_or(Value::Null));
            }
            Some(IncomingMessage::Request { id, method, params }) => {
                handle_agent_request(writer, id, &method, &params, read_only_panel).await?;
            }
            _ => {}
        }
    }
}

pub(crate) async fn run_actor(
    config: PanelSessionConfig,
    mut commands: mpsc::UnboundedReceiver<SessionCommand>,
) {
    let mut active_session_id = config
        .resume_session_id
        .clone()
        .filter(|id| !id.trim().is_empty());
    let mut process: Option<AcpProcess> = None;

    while let Some(command) = commands.recv().await {
        match command {
            SessionCommand::Ask {
                prompt,
                events,
                done,
            } => {
                if process.is_none() {
                    match spawn_and_initialize(&config, active_session_id.as_deref(), &events, true)
                        .await
                    {
                        Ok(spawned) => {
                            active_session_id = Some(spawned.session_id.clone());
                            process = Some(spawned);
                        }
                        Err(message) => {
                            let _ = done.send(PanelTurnOutcome::Failed {
                                message,
                                session_id: active_session_id.clone(),
                            });
                            continue;
                        }
                    }
                }

                let proc = process.as_mut().expect("process initialized above");
                let turn_prompt = if !proc.system_prompt_sent && !config.system_prompt.is_empty() {
                    proc.system_prompt_sent = true;
                    format!("{}\n\n{prompt}", config.system_prompt)
                } else {
                    prompt
                };
                let (outcome, keep_process) =
                    run_single_turn(proc, &turn_prompt, &events, &mut commands, true).await;
                if let Some(id) = outcome.session_id() {
                    active_session_id = Some(id.to_owned());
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
    proc: &mut AcpProcess,
    prompt: &str,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
    read_only_panel: bool,
) -> (PanelTurnOutcome, bool) {
    let prompt_id = match proc
        .writer
        .send_request(
            "session/prompt",
            json!({
                "sessionId": proc.session_id,
                "prompt": [{
                    "type": "text",
                    "text": prompt,
                }],
            }),
        )
        .await
    {
        Ok(id) => id,
        Err(message) => {
            return (
                PanelTurnOutcome::Failed {
                    message,
                    session_id: Some(proc.session_id.clone()),
                },
                false,
            );
        }
    };

    let mut streamed_text = String::new();
    let mut emitted_thinking = false;
    let mut interrupt_requested = false;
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
                let _ = events.send(PanelSessionEvent::TurnInterrupted);
                return (
                    PanelTurnOutcome::Interrupted {
                        partial_text: streamed_text,
                        session_id: Some(proc.session_id.clone()),
                    },
                    false,
                );
            }
            command = commands.recv() => {
                match command {
                    Some(SessionCommand::Interrupt) => {
                        if !interrupt_requested {
                            interrupt_requested = true;
                            let _ = proc
                                .writer
                                .send_notification(
                                    "session/cancel",
                                    json!({ "sessionId": proc.session_id }),
                                )
                                .await;
                            interrupt_deadline = Some(tokio::time::Instant::now() + INTERRUPT_GRACE);
                        }
                    }
                    Some(SessionCommand::Shutdown) | None => {
                        return (
                            PanelTurnOutcome::Interrupted {
                                partial_text: streamed_text,
                                session_id: Some(proc.session_id.clone()),
                            },
                            false,
                        );
                    }
                    Some(SessionCommand::Ask { done, .. }) => {
                        let _ = done.send(PanelTurnOutcome::Failed {
                            message: "another question is already running".to_owned(),
                            session_id: Some(proc.session_id.clone()),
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
                            IncomingMessage::Response { id, result, error } if id == prompt_id => {
                                if let Some(error) = error {
                                    if interrupt_requested {
                                        let _ = events.send(PanelSessionEvent::TurnInterrupted);
                                        return (
                                            PanelTurnOutcome::Interrupted {
                                                partial_text: streamed_text,
                                                session_id: Some(proc.session_id.clone()),
                                            },
                                            true,
                                        );
                                    }
                                    let _ = events.send(PanelSessionEvent::TurnFailed(error.message.clone()));
                                    return (
                                        PanelTurnOutcome::Failed {
                                            message: error.message,
                                            session_id: Some(proc.session_id.clone()),
                                        },
                                        true,
                                    );
                                }
                                let stop_reason = result
                                    .as_ref()
                                    .and_then(|val| val.get("stopReason"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("end_turn");
                                if interrupt_requested || stop_reason == "cancelled" {
                                    let _ = events.send(PanelSessionEvent::TurnInterrupted);
                                    return (
                                        PanelTurnOutcome::Interrupted {
                                            partial_text: streamed_text,
                                            session_id: Some(proc.session_id.clone()),
                                        },
                                        true,
                                    );
                                }
                                let _ = events.send(PanelSessionEvent::TurnCompleted {
                                    final_text: streamed_text.clone(),
                                });
                                return (
                                    PanelTurnOutcome::Completed {
                                        final_text: streamed_text,
                                        session_id: Some(proc.session_id.clone()),
                                    },
                                    true,
                                );
                            }
                            IncomingMessage::Request { id, method, params } => {
                                if let Err(message) = handle_agent_request(
                                    &mut proc.writer,
                                    id,
                                    &method,
                                    &params,
                                    read_only_panel,
                                )
                                .await
                                {
                                    return (
                                        PanelTurnOutcome::Failed {
                                            message,
                                            session_id: Some(proc.session_id.clone()),
                                        },
                                        false,
                                    );
                                }
                            }
                            IncomingMessage::Notification { method, params } => {
                                if method == "session/update" {
                                    handle_session_update(
                                        &params,
                                        &mut streamed_text,
                                        &mut emitted_thinking,
                                        events,
                                    );
                                }
                            }
                            IncomingMessage::Response { .. } => {}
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
                            let _ = events.send(PanelSessionEvent::TurnInterrupted);
                            return (
                                PanelTurnOutcome::Interrupted {
                                    partial_text: streamed_text,
                                    session_id: Some(proc.session_id.clone()),
                                },
                                false,
                            );
                        }
                        let message = tail.unwrap_or_else(|| {
                            "ACP agent exited before answering".to_owned()
                        });
                        return (
                            PanelTurnOutcome::Failed {
                                message,
                                session_id: Some(proc.session_id.clone()),
                            },
                            false,
                        );
                    }
                }
            }
        }
    }
}

pub(crate) fn permission_response(params: &Value, read_only_panel: bool) -> Value {
    let options = params
        .get("options")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let allowed = if read_only_panel {
        params.get("toolCall").is_some_and(is_allowed_acp_tool_call)
    } else {
        true
    };
    let preferred_kinds: &[&str] = if allowed {
        &["allow_once", "allow_always"]
    } else {
        &["reject_once", "reject_always"]
    };
    for wanted in preferred_kinds {
        if let Some(option_id) = options.iter().find_map(|option| {
            (option.get("kind").and_then(Value::as_str) == Some(*wanted))
                .then(|| option.get("optionId").and_then(Value::as_str))
                .flatten()
        }) {
            return json!({
                "outcome": {
                    "outcome": "selected",
                    "optionId": option_id,
                }
            });
        }
    }
    json!({
        "outcome": {
            "outcome": "cancelled",
        }
    })
}

async fn handle_agent_request(
    writer: &mut JsonRpcWriter,
    id: Value,
    method: &str,
    params: &Value,
    read_only_panel: bool,
) -> Result<(), String> {
    if method == "session/request_permission" {
        writer
            .send_response(id, permission_response(params, read_only_panel))
            .await
    } else {
        writer
            .send_error(id, -32601, "Method not supported by rusty-teams ACP client")
            .await
    }
}

fn handle_session_update(
    params: &Value,
    streamed_text: &mut String,
    emitted_thinking: &mut bool,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
) {
    let Some(update) = params.get("update") else {
        return;
    };
    match update.get("sessionUpdate").and_then(Value::as_str) {
        Some("agent_message_chunk") => {
            *emitted_thinking = false;
            if let Some(text) = update.pointer("/content/text").and_then(Value::as_str)
                && !text.is_empty()
            {
                streamed_text.push_str(text);
                let _ = events.send(PanelSessionEvent::TextDelta(text.to_owned()));
            }
        }
        Some("agent_thought_chunk") => {
            if !*emitted_thinking {
                *emitted_thinking = true;
                let _ = events.send(PanelSessionEvent::Step("Thinking...".to_owned()));
            }
        }
        Some("tool_call" | "tool_call_update") => {
            *emitted_thinking = false;
            let raw_title = update
                .get("title")
                .and_then(Value::as_str)
                .filter(|title| !title.trim().is_empty());
            if let Some(title) = raw_title {
                let _ = events.send(PanelSessionEvent::Step(friendly_tool_step(title)));
            }
        }
        _ => {}
    }
}

/// Runs a single ACP turn for message actions (`runner::run` when `OutputFormat::Acp`).
pub(crate) async fn run_oneshot_action(
    plan: RunPlan,
    events: mpsc::UnboundedSender<RunUpdate>,
    mut stop: oneshot::Receiver<()>,
) -> RunOutcome {
    let prompt = plan.run.stdin.clone().unwrap_or_default();
    let mut command = command_for(&plan.run);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return RunOutcome {
                status: RunStatus::Failed {
                    message: format!("cannot start {}: {error}", plan.run.program),
                    stderr_tail: Vec::new(),
                },
                exit_code: None,
            };
        }
    };
    if let Some(pid) = child.id() {
        let _ = events.send(RunUpdate::Started(pid));
    }
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return RunOutcome {
            status: RunStatus::Failed {
                message: "cannot attach to ACP agent pipes".to_owned(),
                stderr_tail: Vec::new(),
            },
            exit_code: None,
        };
    };

    let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
    let stderr_task = {
        let stderr_tail = Arc::clone(&stderr_tail);
        let events = events.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Ok(mut tail) = stderr_tail.lock() {
                    if tail.len() == STDERR_TAIL_LINES {
                        tail.pop_front();
                    }
                    tail.push_back(line.clone());
                }
                let _ = events.send(RunUpdate::Stderr(line));
            }
        })
    };

    let mut writer = JsonRpcWriter::new(stdin);
    let mut stdout_lines = BufReader::new(stdout).lines();

    let cwd = plan
        .run
        .cwd
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| ".".to_owned());

    let init_result = async {
        let init_id = writer
            .send_request(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {},
                    "clientInfo": {
                        "name": "rusty-teams",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                }),
            )
            .await?;
        let _ = wait_for_handshake_response(
            &mut writer,
            &mut stdout_lines,
            &init_id,
            &stderr_tail,
            false,
        )
        .await?;
        create_new_session(
            &mut writer,
            &mut stdout_lines,
            &cwd,
            &json!([]),
            &stderr_tail,
            false,
        )
        .await
    }
    .await;

    let session_id = match init_result {
        Ok(id) => id,
        Err(message) => {
            kill_child_process(&mut child).await;
            stderr_task.abort();
            let tail = stderr_tail
                .lock()
                .map(|lines| lines.iter().cloned().collect())
                .unwrap_or_default();
            return RunOutcome {
                status: RunStatus::Failed {
                    message,
                    stderr_tail: tail,
                },
                exit_code: None,
            };
        }
    };
    let _ = events.send(RunUpdate::Event(RunEvent::SessionId(session_id.clone())));

    let mut proc = AcpProcess {
        child,
        writer,
        stdout: stdout_lines,
        stderr_tail: Arc::clone(&stderr_tail),
        stderr_task,
        session_id,
        system_prompt_sent: true,
    };

    let (panel_tx, mut panel_rx) = mpsc::unbounded_channel();
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    let forward = tokio::spawn(async move {
        while let Some(event) = panel_rx.recv().await {
            match event {
                PanelSessionEvent::Step(step) => {
                    let _ = events.send(RunUpdate::Event(RunEvent::Step(step)));
                }
                PanelSessionEvent::TextDelta(text) => {
                    let _ = events.send(RunUpdate::Event(RunEvent::Text(text)));
                }
                PanelSessionEvent::TurnCompleted { final_text } => {
                    let _ = events.send(RunUpdate::Event(RunEvent::Final(final_text)));
                }
                PanelSessionEvent::TurnFailed(message) => {
                    let _ = events.send(RunUpdate::Event(RunEvent::Failed(message)));
                }
                _ => {}
            }
        }
    });
    let stop_bridge = tokio::spawn(async move {
        if (&mut stop).await.is_ok() {
            let _ = cmd_tx.send(SessionCommand::Interrupt);
        }
    });

    let (outcome, _) = run_single_turn(&mut proc, &prompt, &panel_tx, &mut cmd_rx, false).await;
    drop(panel_tx);
    stop_bridge.abort();
    let _ = forward.await;
    let tail = stderr_tail
        .lock()
        .map(|lines| lines.iter().cloned().collect())
        .unwrap_or_default();
    proc.shutdown().await;

    match outcome {
        PanelTurnOutcome::Completed { final_text, .. } => RunOutcome {
            status: RunStatus::Completed { final_text },
            exit_code: Some(0),
        },
        PanelTurnOutcome::Interrupted { .. } => RunOutcome {
            status: RunStatus::Stopped,
            exit_code: None,
        },
        PanelTurnOutcome::Failed { message, .. } => RunOutcome {
            status: RunStatus::Failed {
                message,
                stderr_tail: tail,
            },
            exit_code: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::AgentProfile;

    #[test]
    fn legacy_agy_command_is_upgraded_to_agy_acp() {
        let mut profile = AgentProfile::agy_host();
        profile.command = "agy -p {prompt}".to_owned();
        let config = PanelSessionConfig {
            profile,
            working_dir: "~/.rusty-teams/answer".to_owned(),
            system_prompt: String::new(),
            resume_session_id: None,
            mcp: None,
            mcp_config_directory: None,
        };
        let invocation = build_acp_invocation(&config).unwrap();
        assert_eq!(invocation.program, "agy");
        assert_eq!(invocation.args, vec!["acp"]);
    }

    #[test]
    fn http_mcp_server_is_sent_only_when_agent_advertises_http_capability() {
        let endpoint = McpEndpoint {
            url: "http://127.0.0.1:41234/mcp-readonly".to_owned(),
            token: "tok".to_owned(),
        };
        assert_eq!(build_mcp_servers(&json!({}), Some(&endpoint)), json!([]));
        assert_eq!(
            build_mcp_servers(
                &json!({"agentCapabilities": {"mcpCapabilities": {"http": false}}}),
                Some(&endpoint),
            ),
            json!([])
        );
        let enabled = build_mcp_servers(
            &json!({"agentCapabilities": {"mcpCapabilities": {"http": true}}}),
            Some(&endpoint),
        );
        assert_eq!(enabled[0]["type"], "http");
        assert_eq!(enabled[0]["name"], "teams");
        assert_eq!(enabled[0]["url"], "http://127.0.0.1:41234/mcp-readonly");
        assert_eq!(enabled[0]["headers"][0]["name"], "Authorization");
        assert_eq!(enabled[0]["headers"][0]["value"], "Bearer tok");
    }

    #[test]
    fn acp_permission_response_allows_read_only_teams_and_rejects_shell() {
        let options = json!([
            { "optionId": "opt-allow", "kind": "allow_once", "name": "Allow once" },
            { "optionId": "opt-deny", "kind": "reject_once", "name": "Deny" }
        ]);
        let allow = permission_response(
            &json!({
                "toolCall": {
                    "kind": "read",
                    "_meta": { "mcp": { "serverName": "teams", "toolName": "read_messages" } }
                },
                "options": options
            }),
            true,
        );
        assert_eq!(
            allow,
            json!({ "outcome": { "outcome": "selected", "optionId": "opt-allow" } })
        );

        let deny = permission_response(
            &json!({
                "toolCall": {
                    "kind": "execute",
                    "title": "bash rm -rf /"
                },
                "options": options
            }),
            true,
        );
        assert_eq!(
            deny,
            json!({ "outcome": { "outcome": "selected", "optionId": "opt-deny" } })
        );

        let cancel_when_no_reject = permission_response(
            &json!({
                "toolCall": { "kind": "edit", "title": "Write file" },
                "options": [{ "optionId": "opt-allow", "kind": "allow_once" }]
            }),
            true,
        );
        assert_eq!(
            cancel_when_no_reject,
            json!({ "outcome": { "outcome": "cancelled" } })
        );
    }
}
