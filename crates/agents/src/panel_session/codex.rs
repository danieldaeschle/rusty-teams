use std::collections::{HashSet, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::process::{Child, ChildStdout};
use tokio::sync::mpsc;

use crate::invocation::{Invocation, wsl_tracked_stop};
use crate::panel_session::jsonrpc::{
    INTERRUPT_WRITE_TIMEOUT, IncomingMessage, JsonRpcWriter, WaitError, WriteInterrupt,
    parse_incoming,
};
use crate::panel_session::policy::friendly_tool_step;
use crate::panel_session::{
    CallbackWrite, PanelModelOption, PanelSessionConfig, PanelSessionEvent, PanelTurnOutcome,
    PendingCancel, SessionCommand, drain_queued_cancel, kill_child_process,
    normalized_model_override, race_callback_write, read_bounded_line, resolve_session_cwd,
    spawn_stderr_collector, stop_in_distro, wrap_environment,
};
use crate::profile::{AgentProfile, Environment};
use crate::runner::command_for;
use crate::template::split_command;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const MODEL_LIST_TIMEOUT: Duration = Duration::from_secs(15);
const MODEL_LIST_MAX_PAGES: usize = 5;
const INTERRUPT_GRACE: Duration = Duration::from_secs(5);
const MCP_TOKEN_ENV: &str = "RUSTY_TEAMS_MCP_TOKEN";
/// Codex features disabled inside the read-only chat Agents panel so prompt-injected messages
/// cannot execute shell commands, access local apps, or fetch arbitrary URLs.
const DISABLED_PANEL_FEATURES: [&str; 5] = [
    "shell_tool",
    "unified_exec",
    "apps",
    "browser_use",
    "computer_use",
];

struct CodexProcess {
    child: Child,
    writer: JsonRpcWriter,
    stdout: BufReader<ChildStdout>,
    line_buf: Vec<u8>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_task: tokio::task::JoinHandle<()>,
    thread_id: String,
    started_fresh: bool,
    /// Ends the app-server inside its distro (WSL only): it can outlive the `wsl.exe` launcher.
    wsl_stop: Option<Invocation>,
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
        stop_in_distro(self.wsl_stop.as_ref(), Some(&self.thread_id)).await;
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

    let model_override = normalized_model_override(config.model_override.as_deref());

    // Codex accepts `-m`/`--model` BEFORE `app-server`, while `-p`/`--profile` is rejected by
    // Codex's `app-server` subcommand validator (only runtime commands like `exec` accept it).
    let mut args = Vec::new();
    let mut index = 1;
    while index < raw_tokens.len() {
        let token = &raw_tokens[index];
        match token.as_str() {
            "-m" | "--model" => {
                if let Some(value) = raw_tokens.get(index + 1) {
                    if model_override.is_none() && !value.starts_with('-') {
                        args.push(token.clone());
                        args.push(value.clone());
                    }
                    index += 2;
                } else {
                    index += 1;
                }
            }
            "-p" | "--profile" => {
                if raw_tokens.get(index + 1).is_some() {
                    index += 2;
                } else {
                    index += 1;
                }
            }
            _ if token.starts_with("--model=") => {
                if model_override.is_none()
                    && token
                        .split_once('=')
                        .is_some_and(|(_, value)| !value.is_empty() && !value.starts_with('-'))
                {
                    args.push(token.clone());
                }
                index += 1;
            }
            _ => {
                index += 1;
            }
        }
    }

    if let Some(model) = model_override {
        args.push("-m".to_owned());
        args.push(model.to_owned());
    }

    args.extend([
        "app-server".to_owned(),
        "--stdio".to_owned(),
        // Release thread locks promptly when the panel shuts down so a reopened session can resume immediately.
        "-c".to_owned(),
        "thread_unload_delay_secs=0".to_owned(),
        "-c".to_owned(),
        "web_search=\"disabled\"".to_owned(),
    ]);

    for feature in DISABLED_PANEL_FEATURES {
        args.push("--disable".to_owned());
        args.push(feature.to_owned());
    }

    // Replace the entire `mcp_servers` table so user `~/.codex/config.toml` servers are not loaded.
    let mut mcp_env: Option<(String, String)> = None;
    if let Some(endpoint) = &config.mcp {
        args.push("-c".to_owned());
        args.push(format!(
            "mcp_servers={{teams={{url={},bearer_token_env_var={}}}}}",
            toml_string_literal(&endpoint.url),
            toml_string_literal(MCP_TOKEN_ENV),
        ));
        mcp_env = Some((MCP_TOKEN_ENV.to_owned(), endpoint.token.clone()));
    } else {
        args.push("-c".to_owned());
        args.push("mcp_servers={}".to_owned());
    }

    let invocation = wrap_environment(
        &config.profile.environment,
        &config.working_dir,
        program,
        args,
    );
    (invocation, mcp_env)
}

/// Queries Codex's `app-server` `model/list` RPC for the live list of supported models.
pub(crate) async fn list_models(profile: &AgentProfile) -> Result<Vec<PanelModelOption>, String> {
    let config = PanelSessionConfig {
        profile: profile.clone(),
        working_dir: "~".to_owned(),
        system_prompt: String::new(),
        resume_session_id: None,
        model_override: None,
        mcp: None,
        mcp_config_directory: None,
    };
    let (invocation, _) = build_codex_app_server_invocation(&config);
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
        kill_child_process(&mut child).await;
        return Err("cannot attach to Codex app-server pipes".to_owned());
    };
    let (stderr_tail, stderr_task) = spawn_stderr_collector(stderr);
    let mut writer = JsonRpcWriter::new(stdin);
    let mut stdout_reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();

    let result = tokio::time::timeout(MODEL_LIST_TIMEOUT, async {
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
        wait_for_response(
            &mut writer,
            &mut stdout_reader,
            &mut line_buf,
            &init_id,
            &stderr_tail,
        )
        .await?;
        writer.send_notification("initialized", Value::Null).await?;

        let mut options = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MODEL_LIST_MAX_PAGES {
            let params = match &cursor {
                Some(next) => json!({ "cursor": next }),
                None => json!({}),
            };
            let req_id = writer.send_request("model/list", params).await?;
            let page = wait_for_response(
                &mut writer,
                &mut stdout_reader,
                &mut line_buf,
                &req_id,
                &stderr_tail,
            )
            .await?;
            append_codex_models(&page, &mut options);
            let next = page
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            if next.is_none() || next == cursor {
                break;
            }
            cursor = next;
        }
        Ok(options)
    })
    .await
    .unwrap_or_else(|_| Err("Codex app-server timed out listing models".to_owned()));

    drop(writer);
    kill_child_process(&mut child).await;
    stderr_task.abort();
    result
}

fn append_codex_models(page: &Value, out: &mut Vec<PanelModelOption>) {
    let Some(items) = page.get("data").and_then(Value::as_array) else {
        return;
    };
    for entry in items {
        if entry.get("hidden").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(id) = entry
            .get("model")
            .or_else(|| entry.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        let label = entry
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .unwrap_or(id)
            .to_owned();
        let is_default = entry
            .get("isDefault")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !out.iter().any(|existing| existing.id == id) {
            out.push(PanelModelOption {
                id: id.to_owned(),
                label,
                is_default,
            });
        }
    }
}

enum StartupResult {
    Ready(CodexProcess),
    Interrupted {
        should_exit: bool,
        /// The agent rejected the saved thread, so it is not reported back as resumable.
        forget_session: bool,
    },
    Failed(String),
    /// The saved thread can no longer be used: the transport failed while reopening it, or the
    /// agent rejected it and starting the fresh replacement then failed. The process is gone;
    /// the next question starts a fresh thread.
    ResumeFailed(String),
}

async fn spawn_and_initialize(
    config: &PanelSessionConfig,
    resume_thread_id: Option<&str>,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
) -> StartupResult {
    let cwd = resolve_session_cwd(&config.profile.environment, &config.working_dir).await;
    let (invocation, mcp_env) = build_codex_app_server_invocation(config);
    let wsl_stop = wsl_tracked_stop(&invocation);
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
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return StartupResult::Failed(format!("cannot start {}: {error}", invocation.program));
        }
    };

    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        kill_child_process(&mut child).await;
        return StartupResult::Failed("cannot attach to Codex app-server pipes".to_owned());
    };

    let (stderr_tail, stderr_task) = spawn_stderr_collector(stderr);
    let mut writer = JsonRpcWriter::new(stdin);
    let mut stdout_reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();
    let resume_transport_failed = AtomicBool::new(false);
    // Set once the agent rejected the saved thread and startup committed to a fresh one: from
    // then on the old id is never reported back, whatever happens to the fresh setup.
    let resume_rejected = AtomicBool::new(false);

    let handshake_result = {
        let handshake = async {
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
            wait_for_response(
                &mut writer,
                &mut stdout_reader,
                &mut line_buf,
                &init_id,
                &stderr_tail,
            )
            .await?;
            writer.send_notification("initialized", Value::Null).await?;

            let developer_instructions =
                (!config.system_prompt.is_empty()).then_some(&config.system_prompt);
            let model_override = normalized_model_override(config.model_override.as_deref());

            let (thread_response, started_fresh) = if let Some(existing_id) = resume_thread_id {
                let mut resume_params = json!({
                    "threadId": existing_id,
                    "cwd": cwd,
                    "approvalPolicy": "untrusted",
                    "sandbox": "read-only",
                    "developerInstructions": developer_instructions,
                });
                if let Some(model) = model_override {
                    resume_params["model"] = json!(model);
                }
                // A failed write is a transport failure like a failed read: the process is
                // unusable and the saved thread is not retried on the next question.
                let resume_id = writer
                    .send_request("thread/resume", resume_params)
                    .await
                    .inspect_err(|_| resume_transport_failed.store(true, Ordering::SeqCst))?;
                match wait_for_response(
                    &mut writer,
                    &mut stdout_reader,
                    &mut line_buf,
                    &resume_id,
                    &stderr_tail,
                )
                .await
                {
                    Ok(result) => (result, false),
                    // Only a rejected resume falls back to a fresh thread. A transport failure
                    // means this process is unusable, so it is reported instead of reused.
                    Err(error) if !error.is_rejection() || writer.is_poisoned() => {
                        resume_transport_failed.store(true, Ordering::SeqCst);
                        return Err(String::from(error));
                    }
                    Err(_) => {
                        resume_rejected.store(true, Ordering::SeqCst);
                        let _ = events.send(PanelSessionEvent::SessionReset);
                        let mut start_params = json!({
                            "cwd": cwd,
                            "approvalPolicy": "untrusted",
                            "sandbox": "read-only",
                            "developerInstructions": developer_instructions,
                        });
                        if let Some(model) = model_override {
                            start_params["model"] = json!(model);
                        }
                        let start_id = writer.send_request("thread/start", start_params).await?;
                        let result = wait_for_response(
                            &mut writer,
                            &mut stdout_reader,
                            &mut line_buf,
                            &start_id,
                            &stderr_tail,
                        )
                        .await?;
                        (result, true)
                    }
                }
            } else {
                let mut start_params = json!({
                    "cwd": cwd,
                    "approvalPolicy": "untrusted",
                    "sandbox": "read-only",
                    "developerInstructions": developer_instructions,
                });
                if let Some(model) = model_override {
                    start_params["model"] = json!(model);
                }
                let start_id = writer.send_request("thread/start", start_params).await?;
                let result = wait_for_response(
                    &mut writer,
                    &mut stdout_reader,
                    &mut line_buf,
                    &start_id,
                    &stderr_tail,
                )
                .await?;
                (result, true)
            };

            let thread_id = thread_response
                .pointer("/thread/id")
                .or_else(|| thread_response.get("threadId"))
                .and_then(Value::as_str)
                .ok_or_else(|| "Codex app-server returned no thread id".to_owned())?
                .to_owned();
            Ok::<(String, bool), String>((thread_id, started_fresh))
        };

        tokio::pin!(handshake);
        loop {
            tokio::select! {
                biased;
                command = commands.recv() => match command {
                    Some(SessionCommand::Interrupt) => break Err((true, false, String::new())),
                    Some(SessionCommand::Shutdown) | None => break Err((true, true, String::new())),
                    Some(SessionCommand::Ask { done, .. }) => {
                        let _ = done.send(PanelTurnOutcome::Failed {
                            message: "another question is already running".to_owned(),
                            session_id: resume_thread_id
                                .filter(|_| !resume_rejected.load(Ordering::SeqCst))
                                .map(str::to_owned),
                        });
                    }
                },
                result = &mut handshake => match result {
                    Ok(pair) => break Ok(pair),
                    Err(message) => break Err((false, false, message)),
                }
            }
        }
    };

    let (thread_id, started_fresh) = match handshake_result {
        Ok(pair) => pair,
        Err((cancelled, should_exit, message)) => {
            drop(writer);
            kill_child_process(&mut child).await;
            stop_in_distro(wsl_stop.as_ref(), resume_thread_id).await;
            stderr_task.abort();
            let forget_session = resume_rejected.load(Ordering::SeqCst);
            if cancelled {
                let _ = events.send(PanelSessionEvent::TurnInterrupted);
                return StartupResult::Interrupted {
                    should_exit,
                    forget_session,
                };
            }
            if forget_session || resume_transport_failed.load(Ordering::SeqCst) {
                return StartupResult::ResumeFailed(message);
            }
            return StartupResult::Failed(message);
        }
    };

    let _ = events.send(PanelSessionEvent::SessionReady(thread_id.clone()));

    StartupResult::Ready(CodexProcess {
        child,
        writer,
        stdout: stdout_reader,
        line_buf,
        stderr_tail,
        stderr_task,
        thread_id,
        started_fresh,
        wsl_stop,
    })
}

async fn wait_for_response(
    writer: &mut JsonRpcWriter,
    stdout: &mut BufReader<ChildStdout>,
    line_buf: &mut Vec<u8>,
    expected_id: &Value,
    stderr_tail: &Arc<Mutex<VecDeque<String>>>,
) -> Result<Value, WaitError> {
    let deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;
    loop {
        let line = tokio::time::timeout_at(deadline, read_bounded_line(stdout, line_buf))
            .await
            .map_err(|_| {
                WaitError::Transport("Codex app-server timed out during startup".to_owned())
            })?
            .map_err(|error| {
                WaitError::Transport(format!("failed reading from Codex app-server: {error}"))
            })?;
        let Some(line) = line else {
            let tail = stderr_tail
                .lock()
                .ok()
                .and_then(|lines| lines.back().cloned());
            return Err(WaitError::Transport(tail.unwrap_or_else(|| {
                "Codex app-server exited during startup".to_owned()
            })));
        };
        match parse_incoming(&line) {
            Some(IncomingMessage::Response { id, result, error }) if &id == expected_id => {
                if let Some(error) = error {
                    return Err(WaitError::Rejected(error.message));
                }
                return Ok(result.unwrap_or(Value::Null));
            }
            Some(IncomingMessage::MalformedResponse { id }) if &id == expected_id => {
                return Err(WaitError::Transport(
                    "Codex app-server sent a malformed response".to_owned(),
                ));
            }
            Some(IncomingMessage::Request { id, method, params }) => {
                handle_server_request(writer, id, &method, &params)
                    .await
                    .map_err(WaitError::Transport)?;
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
                fresh_prompt,
                events,
                done,
                cancel,
            } => {
                let pending = if cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    PendingCancel::Interrupt
                } else {
                    drain_queued_cancel(&mut commands, active_thread_id.as_deref())
                };
                match pending {
                    PendingCancel::None => {}
                    PendingCancel::Interrupt => {
                        let _ = events.send(PanelSessionEvent::TurnInterrupted);
                        let _ = done.send(PanelTurnOutcome::Interrupted {
                            partial_text: String::new(),
                            session_id: active_thread_id.clone(),
                        });
                        continue;
                    }
                    PendingCancel::Shutdown => {
                        let _ = events.send(PanelSessionEvent::TurnInterrupted);
                        let _ = done.send(PanelTurnOutcome::Interrupted {
                            partial_text: String::new(),
                            session_id: active_thread_id.clone(),
                        });
                        if let Some(proc) = process.take() {
                            proc.shutdown().await;
                        }
                        break;
                    }
                }

                if process.is_none() {
                    match spawn_and_initialize(
                        &config,
                        active_thread_id.as_deref(),
                        &events,
                        &mut commands,
                    )
                    .await
                    {
                        StartupResult::Ready(spawned) => {
                            active_thread_id = Some(spawned.thread_id.clone());
                            process = Some(spawned);
                        }
                        StartupResult::Interrupted {
                            should_exit,
                            forget_session,
                        } => {
                            if forget_session {
                                active_thread_id = None;
                            }
                            let _ = done.send(PanelTurnOutcome::Interrupted {
                                partial_text: String::new(),
                                session_id: active_thread_id.clone(),
                            });
                            if should_exit {
                                break;
                            }
                            continue;
                        }
                        StartupResult::Failed(message) => {
                            let _ = done.send(PanelTurnOutcome::Failed {
                                message,
                                session_id: active_thread_id.clone(),
                            });
                            continue;
                        }
                        StartupResult::ResumeFailed(message) => {
                            // Retrying the same resume would fail the same way on every question:
                            // forget it, so the next question starts a fresh session.
                            active_thread_id = None;
                            let _ = events.send(PanelSessionEvent::SessionReset);
                            let _ = done.send(PanelTurnOutcome::Failed {
                                message,
                                session_id: None,
                            });
                            continue;
                        }
                    }
                }

                match drain_queued_cancel(&mut commands, active_thread_id.as_deref()) {
                    PendingCancel::None => {}
                    PendingCancel::Interrupt => {
                        let _ = events.send(PanelSessionEvent::TurnInterrupted);
                        let _ = done.send(PanelTurnOutcome::Interrupted {
                            partial_text: String::new(),
                            session_id: active_thread_id.clone(),
                        });
                        continue;
                    }
                    PendingCancel::Shutdown => {
                        let _ = events.send(PanelSessionEvent::TurnInterrupted);
                        let _ = done.send(PanelTurnOutcome::Interrupted {
                            partial_text: String::new(),
                            session_id: active_thread_id.clone(),
                        });
                        if let Some(proc) = process.take() {
                            proc.shutdown().await;
                        }
                        break;
                    }
                }

                let proc = process.as_mut().expect("process initialized above");
                let turn_prompt = if proc.started_fresh {
                    &fresh_prompt
                } else {
                    &prompt
                };
                let (outcome, keep_process, should_exit) = run_single_turn(
                    proc,
                    turn_prompt,
                    normalized_model_override(config.model_override.as_deref()),
                    &events,
                    &mut commands,
                )
                .await;
                let turn_accepted = matches!(outcome, PanelTurnOutcome::Completed { .. })
                    || matches!(
                        outcome,
                        PanelTurnOutcome::Interrupted {
                            ref partial_text,
                            ..
                        } if !partial_text.is_empty()
                    );
                if turn_accepted {
                    proc.started_fresh = false;
                }
                if let Some(id) = outcome.session_id() {
                    active_thread_id = Some(id.to_owned());
                }
                let _ = done.send(outcome);
                // A poisoned writer may have left a partial frame on stdin: never reuse it.
                let keep_process = keep_process && !proc.writer.is_poisoned();
                if !keep_process && let Some(dead) = process.take() {
                    dead.shutdown().await;
                }
                if should_exit {
                    break;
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

/// The answer text a Codex turn has produced so far.
#[derive(Default)]
struct AnswerText {
    /// Answer deltas as they streamed (commentary left out).
    streamed: String,
    /// Completed agent messages without a phase, joined as paragraphs.
    completed_items: String,
    /// The completed `final_answer` message.
    final_answer: Option<String>,
}

impl AnswerText {
    /// What a completed turn answers: the final answer, else the completed messages, else what
    /// streamed.
    fn completed(self) -> String {
        if let Some(answer) = self.final_answer {
            answer
        } else if !self.completed_items.is_empty() {
            self.completed_items
        } else {
            self.streamed
        }
    }

    /// What the user keeps of a stopped or broken turn: the final answer if it completed, else
    /// what streamed, else the completed messages.
    fn partial(self) -> String {
        if let Some(answer) = self.final_answer {
            answer
        } else if !self.streamed.is_empty() {
            self.streamed
        } else {
            self.completed_items
        }
    }
}

/// The outcome of a turn the user stopped, with `TurnInterrupted` sent to the panel.
fn stopped_turn(
    text: AnswerText,
    thread_id: &str,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    keep_process: bool,
) -> (PanelTurnOutcome, bool, bool) {
    let _ = events.send(PanelSessionEvent::TurnInterrupted);
    (
        PanelTurnOutcome::Interrupted {
            partial_text: text.partial(),
            session_id: Some(thread_id.to_owned()),
        },
        keep_process,
        false,
    )
}

async fn run_single_turn(
    proc: &mut CodexProcess,
    prompt: &str,
    model_override: Option<&str>,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
) -> (PanelTurnOutcome, bool, bool) {
    let mut turn_params = json!({
        "threadId": proc.thread_id,
        "input": [{
            "type": "text",
            "text": prompt,
            "text_elements": [],
        }],
        "approvalPolicy": "untrusted",
        "sandboxPolicy": {
            "type": "readOnly",
        },
    });
    if let Some(model) = model_override {
        turn_params["model"] = json!(model);
    }
    let start_id = match proc
        .writer
        .send_request_cancellable("turn/start", turn_params, commands, Some(&proc.thread_id))
        .await
    {
        Ok(id) => id,
        Err(WriteInterrupt::Interrupted { should_exit }) => {
            let _ = events.send(PanelSessionEvent::TurnInterrupted);
            return (
                PanelTurnOutcome::Interrupted {
                    partial_text: String::new(),
                    session_id: Some(proc.thread_id.clone()),
                },
                false,
                should_exit,
            );
        }
        Err(WriteInterrupt::Failed(message)) => {
            return (
                PanelTurnOutcome::Failed {
                    message,
                    session_id: Some(proc.thread_id.clone()),
                },
                false,
                false,
            );
        }
    };

    let mut turn_id: Option<String> = None;
    let mut text = AnswerText::default();
    let mut commentary_items: HashSet<String> = HashSet::new();
    let mut active_answer_item_id: Option<String> = None;
    let mut interrupt_requested = false;
    let mut interrupt_sent = false;
    let mut interrupt_deadline: Option<tokio::time::Instant> = None;

    loop {
        // Stop was asked (now, or while a reply was being written) and the turn is known: tell
        // the agent once.
        if interrupt_requested
            && !interrupt_sent
            && let Some(active_turn) = turn_id.as_deref()
        {
            interrupt_sent = true;
            if proc
                .writer
                .send_request_with_timeout(
                    "turn/interrupt",
                    json!({
                        "threadId": proc.thread_id,
                        "turnId": active_turn,
                    }),
                    INTERRUPT_WRITE_TIMEOUT,
                )
                .await
                .is_err()
            {
                return stopped_turn(text, &proc.thread_id, events, false);
            }
        }

        let sleep_until = async {
            match interrupt_deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            _ = sleep_until => {
                return stopped_turn(text, &proc.thread_id, events, false);
            }
            command = commands.recv() => {
                match command {
                    Some(SessionCommand::Interrupt) => {
                        interrupt_requested = true;
                        if interrupt_deadline.is_none() {
                            interrupt_deadline = Some(tokio::time::Instant::now() + INTERRUPT_GRACE);
                        }
                    }
                    Some(SessionCommand::Shutdown) | None => {
                        return (
                            PanelTurnOutcome::Interrupted {
                                partial_text: text.partial(),
                                session_id: Some(proc.thread_id.clone()),
                            },
                            false,
                            true,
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
            line = read_bounded_line(&mut proc.stdout, &mut proc.line_buf) => {
                match line {
                    Ok(Some(line)) => {
                        let Some(message) = parse_incoming(&line) else {
                            continue;
                        };
                        match message {
                            IncomingMessage::MalformedResponse { id } => {
                                if id == start_id {
                                    if interrupt_requested {
                                        return stopped_turn(text, &proc.thread_id, events, false);
                                    }
                                    let message =
                                        "Codex app-server sent a malformed answer to the question.".to_owned();
                                    let _ = events.send(PanelSessionEvent::TurnFailed(message.clone()));
                                    return (
                                        PanelTurnOutcome::Failed {
                                            message,
                                            session_id: Some(proc.thread_id.clone()),
                                        },
                                        false,
                                        false,
                                    );
                                }
                            }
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
                                            false,
                                        );
                                    }
                                    if let Some(id) = result
                                        .as_ref()
                                        .and_then(|val| val.pointer("/turn/id"))
                                        .and_then(Value::as_str)
                                    {
                                        turn_id = Some(id.to_owned());
                                    }
                                }
                            }
                            IncomingMessage::Request { id, method, params } => {
                                let reply = handle_server_request(&mut proc.writer, id, &method, &params);
                                match race_callback_write(
                                    reply,
                                    commands,
                                    &proc.thread_id,
                                    &mut interrupt_requested,
                                    &mut interrupt_deadline,
                                    INTERRUPT_GRACE,
                                )
                                .await
                                {
                                    CallbackWrite::Written => {}
                                    CallbackWrite::Failed(_) if interrupt_requested => {
                                        return stopped_turn(text, &proc.thread_id, events, false);
                                    }
                                    CallbackWrite::Failed(message) => {
                                        return (
                                            PanelTurnOutcome::Failed {
                                                message,
                                                session_id: Some(proc.thread_id.clone()),
                                            },
                                            false,
                                            false,
                                        );
                                    }
                                    CallbackWrite::Abandoned { should_exit } => {
                                        proc.writer.mark_abandoned();
                                        if should_exit {
                                            return (
                                                PanelTurnOutcome::Interrupted {
                                                    partial_text: text.partial(),
                                                    session_id: Some(proc.thread_id.clone()),
                                                },
                                                false,
                                                true,
                                            );
                                        }
                                        return stopped_turn(text, &proc.thread_id, events, false);
                                    }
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
                                        let item_id = params
                                            .get("itemId")
                                            .or_else(|| params.pointer("/item/id"))
                                            .and_then(Value::as_str);
                                        if item_id.is_some_and(|id| commentary_items.contains(id)) {
                                            continue;
                                        }
                                        if let Some(delta) = params.get("delta").and_then(Value::as_str)
                                            && !delta.is_empty()
                                        {
                                            if let Some(id) = item_id {
                                                let changed_item = active_answer_item_id
                                                    .as_deref()
                                                    .is_some_and(|prev| prev != id);
                                                if changed_item
                                                    && !text.streamed.is_empty()
                                                    && !text.streamed.ends_with('\n')
                                                    && !delta.starts_with('\n')
                                                {
                                                    text.streamed.push_str("\n\n");
                                                    let _ = events.send(PanelSessionEvent::TextDelta(
                                                        "\n\n".to_owned(),
                                                    ));
                                                }
                                                active_answer_item_id = Some(id.to_owned());
                                            }
                                            text.streamed.push_str(delta);
                                            let _ = events.send(PanelSessionEvent::TextDelta(delta.to_owned()));
                                        }
                                    }
                                    "item/started" => {
                                        let item = &params["item"];
                                        if item.get("type").and_then(Value::as_str) == Some("agentMessage")
                                            && item.get("phase").and_then(Value::as_str) == Some("commentary")
                                        {
                                            if let Some(id) = item.get("id").and_then(Value::as_str) {
                                                commentary_items.insert(id.to_owned());
                                            }
                                            let _ = events.send(PanelSessionEvent::Step("Thinking...".to_owned()));
                                        } else if let Some(step) = codex_item_step(item) {
                                            let _ = events.send(PanelSessionEvent::Step(step));
                                        }
                                    }
                                    "item/completed" => {
                                        let item = &params["item"];
                                        if item.get("type").and_then(Value::as_str)
                                            == Some("agentMessage")
                                            && let Some(item_text) = item.get("text").and_then(Value::as_str)
                                            && !item_text.is_empty()
                                        {
                                            let is_commentary = item
                                                .get("phase")
                                                .and_then(Value::as_str)
                                                == Some("commentary")
                                                || item
                                                    .get("id")
                                                    .and_then(Value::as_str)
                                                    .is_some_and(|id| commentary_items.contains(id));
                                            if !is_commentary {
                                                if item.get("phase").and_then(Value::as_str)
                                                    == Some("final_answer")
                                                {
                                                    text.final_answer = Some(item_text.to_owned());
                                                } else if text.final_answer.is_none() {
                                                    let completed = &mut text.completed_items;
                                                    if !completed.is_empty()
                                                        && !completed.ends_with("\n\n")
                                                        && !item_text.starts_with('\n')
                                                    {
                                                        completed.push_str("\n\n");
                                                    }
                                                    completed.push_str(item_text);
                                                }
                                            }
                                        }
                                    }
                                    "turn/completed" => {
                                        let status = params
                                            .pointer("/turn/status")
                                            .and_then(Value::as_str)
                                            .unwrap_or("completed");
                                        if status == "interrupted" || (interrupt_requested && status != "completed") {
                                            return stopped_turn(text, &proc.thread_id, events, true);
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
                                                false,
                                            );
                                        }
                                        let final_text = text.completed();
                                        let _ = events.send(PanelSessionEvent::TurnCompleted {
                                            final_text: final_text.clone(),
                                        });
                                        return (
                                            PanelTurnOutcome::Completed {
                                                final_text,
                                                session_id: Some(proc.thread_id.clone()),
                                            },
                                            true,
                                            false,
                                        );
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    _ => {
                        let tail = proc
                            .stderr_tail
                            .lock()
                            .ok()
                            .and_then(|lines| lines.back().cloned());
                        if interrupt_requested {
                            return stopped_turn(text, &proc.thread_id, events, false);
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
    fn codex_invocation_hardens_tools_replaces_mcp_table_and_preserves_model() {
        let mut profile = AgentProfile::codex_host();
        profile.command =
            "codex exec --skip-git-repo-check -m gpt-5 --profile work --dangerously-bypass-approvals-and-sandbox {prompt}"
                .to_owned();
        let config = PanelSessionConfig {
            profile,
            working_dir: "~/.rusty-teams/answer".to_owned(),
            system_prompt: "Stay read-only.".to_owned(),
            resume_session_id: None,
            model_override: None,
            mcp: Some(McpEndpoint {
                url: "http://127.0.0.1:41234/mcp-readonly".to_owned(),
                token: "super-secret-token".to_owned(),
            }),
            mcp_config_directory: None,
        };
        let (invocation, env) = build_codex_app_server_invocation(&config);
        assert_eq!(invocation.program, "codex");
        // Global flags (-m, --profile) must precede `app-server`.
        assert!(invocation.args.starts_with(&[
            "-m".to_owned(),
            "gpt-5".to_owned(),
            "app-server".to_owned(),
            "--stdio".to_owned(),
            "-c".to_owned(),
            "thread_unload_delay_secs=0".to_owned(),
        ]));
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair == ["--disable", "shell_tool"])
        );
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair == ["--disable", "unified_exec"])
        );
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair == ["-c", "web_search=\"disabled\""])
        );
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair == ["-m", "gpt-5"])
        );
        assert!(
            !invocation
                .args
                .iter()
                .any(|arg| arg == "--profile" || arg == "-p" || arg == "work")
        );
        assert!(
            !invocation
                .args
                .iter()
                .any(|arg| arg.contains("dangerously-bypass"))
        );
        assert!(
            !invocation
                .args
                .iter()
                .any(|arg| arg.contains("super-secret-token"))
        );
        assert!(invocation.args.iter().any(|arg| {
            arg == r#"mcp_servers={teams={url="http://127.0.0.1:41234/mcp-readonly",bearer_token_env_var="RUSTY_TEAMS_MCP_TOKEN"}}"#
        }));
        assert_eq!(
            env,
            Some((
                "RUSTY_TEAMS_MCP_TOKEN".to_owned(),
                "super-secret-token".to_owned()
            ))
        );
    }

    #[test]
    fn codex_without_mcp_clears_user_mcp_servers_and_wraps_wsl() {
        let mut profile = AgentProfile::codex_host();
        profile.environment = Environment::Wsl {
            distro: Some("Ubuntu".to_owned()),
        };
        let config = PanelSessionConfig {
            profile,
            working_dir: "~/.rusty-teams/answer".to_owned(),
            system_prompt: String::new(),
            resume_session_id: None,
            model_override: None,
            mcp: None,
            mcp_config_directory: None,
        };
        let (invocation, env) = build_codex_app_server_invocation(&config);
        assert_eq!(invocation.program, "wsl.exe");
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair == ["-d", "Ubuntu"])
        );
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair == ["-c", "mcp_servers={}"])
        );
        assert!(env.is_none());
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

    #[test]
    fn codex_model_override_replaces_flag_and_model_list_skips_hidden() {
        let mut profile = AgentProfile::codex_host();
        profile.command = "codex exec -m old-model --profile work {prompt}".to_owned();
        let config = PanelSessionConfig {
            profile,
            working_dir: "~/.rusty-teams/answer".to_owned(),
            system_prompt: String::new(),
            resume_session_id: None,
            model_override: Some("gpt-6.3-astra".to_owned()),
            mcp: None,
            mcp_config_directory: None,
        };
        let (invocation, _) = build_codex_app_server_invocation(&config);
        assert!(invocation.args.starts_with(&[
            "-m".to_owned(),
            "gpt-6.3-astra".to_owned(),
            "app-server".to_owned(),
        ]));
        assert!(
            !invocation
                .args
                .iter()
                .any(|arg| arg == "--profile" || arg == "work")
        );
        assert!(!invocation.args.iter().any(|arg| arg == "old-model"));

        let mut models = Vec::new();
        append_codex_models(
            &json!({
                "data": [
                    { "id": "gpt-6.3-astra", "displayName": "GPT-6.3-Astra", "hidden": false, "isDefault": true },
                    { "id": "internal-hidden", "displayName": "Hidden", "hidden": true, "isDefault": false }
                ]
            }),
            &mut models,
        );
        assert_eq!(
            models,
            vec![PanelModelOption {
                id: "gpt-6.3-astra".to_owned(),
                label: "GPT-6.3-Astra".to_owned(),
                is_default: true,
            }]
        );
    }
}
