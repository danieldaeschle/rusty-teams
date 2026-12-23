use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::process::ChildStdout;
use tokio::sync::mpsc;

use crate::invocation::{Invocation, McpEndpoint};
use crate::panel_session::jsonrpc::{
    IncomingMessage, JsonRpcWriter, WaitError, WriteInterrupt, interrupt_write_limit,
    parse_incoming,
};
use crate::panel_session::lifecycle::{
    AgentChild, ResumeProgress, Startup, resumable_session, run_handshake, settle_turn,
};
use crate::panel_session::policy::friendly_tool_step;
use crate::panel_session::{
    CallbackWrite, PanelModelOption, PanelSessionConfig, PanelSessionEvent, PanelTurnOutcome,
    PendingCancel, ProbeOutcome, SessionCommand, TurnReader, drain_queued_cancel, launcher_prefix,
    normalized_model_override, race_callback_write, read_bounded_line, resolve_session_cwd,
    unwrap_launcher_command, wrap_environment,
};
use crate::profile::{AgentProfile, Environment};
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

/// Switched off with the thread's own settings, which a Codex version that does not know one of
/// them ignores (an unknown `--disable` would stop it from starting). Plugins bring their own MCP
/// servers; sub-agents and goals run turns beside or after the question's.
const DISABLED_THREAD_FEATURES: [&str; 5] = [
    "plugins",
    "multi_agent",
    "multi_agent_v2",
    "goals",
    "view_image",
];
/// What the panel calls the Teams server in Codex. Its own name, because Codex merges a server's
/// settings with those of a server of the same name in the user's configuration.
const TEAMS_SERVER: &str = "rusty_teams_panel";

struct CodexProcess {
    agent: AgentChild,
    writer: JsonRpcWriter,
    stdout: BufReader<ChildStdout>,
    line_buf: Vec<u8>,
    thread_id: String,
    /// The model every turn asks for; `None` leaves it to the thread, which started on the default.
    model: Option<String>,
    started_fresh: bool,
}

impl CodexProcess {
    async fn shutdown(self) {
        drop(self.writer);
        self.agent.finish(&[&self.thread_id]).await;
    }
}

/// The settings a panel thread runs with, on top of the user's configuration. Codex merges
/// `mcp_servers` with the user's: every server there is switched off by name, so a message in the
/// chat cannot reach it. `features` are dotted keys, because a whole `features` table would
/// replace the one [`DISABLED_PANEL_FEATURES`] sets and switch the shell on again.
fn thread_config(user_config: &Value, mcp: Option<&McpEndpoint>) -> Value {
    let mut servers: serde_json::Map<String, Value> = user_config
        .get("mcp_servers")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|servers| servers.keys())
        .map(|name| (name.clone(), json!({ "enabled": false })))
        .collect();
    if let Some(endpoint) = mcp {
        servers.insert(
            TEAMS_SERVER.to_owned(),
            json!({
                "url": endpoint.url,
                "bearer_token_env_var": MCP_TOKEN_ENV,
                "enabled": true,
            }),
        );
    }
    let mut config = json!({ "mcp_servers": servers });
    for feature in DISABLED_THREAD_FEATURES {
        config[format!("features.{feature}")] = json!(false);
    }
    config
}

/// The model the panel asks Codex for: the user's choice in the panel, else the `-m`/`--model` of
/// the profile's command. `None` leaves it to Codex's own configuration. It is sent with the thread
/// requests, because `codex app-server` accepts the command line flag but does not apply it.
fn requested_model(config: &PanelSessionConfig) -> Option<String> {
    let tokens = split_command(&config.profile.command);
    let (program_idx, _) = unwrap_launcher_command(&tokens);
    let from_command = tokens
        .iter()
        .enumerate()
        .skip(program_idx + 1)
        .take_while(|(_, token)| *token != "--")
        .find_map(|(index, token)| {
            let value = match token.as_str() {
                "-m" | "--model" => tokens.get(index + 1)?.as_str(),
                _ => token
                    .strip_prefix("--model=")
                    .or_else(|| token.strip_prefix("-m="))
                    .or_else(|| {
                        token
                            .strip_prefix("-m")
                            .filter(|rest| !token.starts_with("--") && !rest.is_empty())
                    })?,
            };
            normalized_model_override(Some(value))
        });
    normalized_model_override(config.model_override.as_deref())
        .or(from_command)
        .map(str::to_owned)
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
    let (program_idx, _) = unwrap_launcher_command(&raw_tokens);

    // Preserve any leading launcher tokens (`npx -y @openai/codex`) before Codex's own arguments.
    // Codex accepts `-m`/`--model` BEFORE `app-server`, while `-p`/`--profile` is rejected by
    // Codex's `app-server` subcommand validator (only runtime commands like `exec` accept it).
    let mut args = launcher_prefix(&raw_tokens, program_idx);
    if let Some(model) = requested_model(config) {
        args.extend(["-m".to_owned(), model]);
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

    // The server itself is named in the thread's settings (`thread_config`); the token only ever
    // travels in the environment.
    let mcp_env = config
        .mcp
        .as_ref()
        .map(|endpoint| (MCP_TOKEN_ENV.to_owned(), endpoint.token.clone()));

    let invocation = wrap_environment(
        &config.profile.environment,
        &config.working_dir,
        program,
        args,
    );
    (invocation, mcp_env)
}

/// Queries Codex's `app-server` `model/list` RPC for the live list of supported models.
pub(crate) async fn list_models(profile: &AgentProfile) -> ProbeOutcome<Vec<PanelModelOption>> {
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
    let (agent, stdin, stdout) = match AgentChild::launch(&invocation, &[]).await {
        Ok(launched) => launched,
        Err(error) => return ProbeOutcome::stopped(Err(error)),
    };
    let mut writer = JsonRpcWriter::new(stdin);
    let mut stdout_reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();

    let result = tokio::time::timeout(MODEL_LIST_TIMEOUT, async {
        initialize(
            &mut writer,
            &mut stdout_reader,
            &mut line_buf,
            &agent.stderr_tail,
        )
        .await?;
        let models = fetch_models(
            &mut writer,
            &mut stdout_reader,
            &mut line_buf,
            &agent.stderr_tail,
        )
        .await?;
        Ok(models)
    })
    .await
    .unwrap_or_else(|_| Err("Codex app-server timed out listing models".to_owned()));

    let stopped = agent.kill(&[]).await;
    ProbeOutcome {
        result,
        stop_unconfirmed: !stopped,
    }
}

/// Completes the `initialize` handshake every app-server connection starts with.
async fn initialize(
    writer: &mut JsonRpcWriter,
    stdout: &mut BufReader<ChildStdout>,
    line_buf: &mut Vec<u8>,
    stderr_tail: &Arc<Mutex<VecDeque<String>>>,
) -> Result<(), WaitError> {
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
    wait_for_response(writer, stdout, line_buf, &init_id, stderr_tail).await?;
    writer.send_notification("initialized", Value::Null).await?;
    Ok(())
}

async fn fetch_models(
    writer: &mut JsonRpcWriter,
    stdout: &mut BufReader<ChildStdout>,
    line_buf: &mut Vec<u8>,
    stderr_tail: &Arc<Mutex<VecDeque<String>>>,
) -> Result<Vec<PanelModelOption>, WaitError> {
    let mut options = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MODEL_LIST_MAX_PAGES {
        let params = match &cursor {
            Some(next) => json!({ "cursor": next }),
            None => json!({}),
        };
        let req_id = writer.send_request("model/list", params).await?;
        let page = wait_for_response(writer, stdout, line_buf, &req_id, stderr_tail).await?;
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
}

/// The user's effective Codex configuration in `cwd`. Without it the panel does not know which of
/// the user's MCP servers to switch off, so it does not start.
async fn read_user_config(
    writer: &mut JsonRpcWriter,
    stdout: &mut BufReader<ChildStdout>,
    line_buf: &mut Vec<u8>,
    cwd: &str,
    stderr_tail: &Arc<Mutex<VecDeque<String>>>,
) -> Result<Value, WaitError> {
    let read_id = writer
        .send_request("config/read", json!({ "cwd": cwd }))
        .await?;
    let answer = match wait_for_response(writer, stdout, line_buf, &read_id, stderr_tail).await {
        Err(WaitError::Rejected(message)) => {
            return Err(WaitError::Rejected(format!(
                "Codex did not share its configuration, so your other MCP servers cannot be kept out of the chat panel. Update Codex and try again. ({message})"
            )));
        }
        answer => answer?,
    };
    match answer.get("config") {
        Some(config) if config.is_object() => Ok(config.clone()),
        _ => Err(WaitError::Rejected(
            "Codex sent no configuration, so your other MCP servers cannot be kept out of the chat panel."
                .to_owned(),
        )),
    }
}

/// The model a new thread starts with: the one in the user's Codex configuration, else the one
/// Codex lists as its default. `None` when Codex does not say.
async fn default_model(
    writer: &mut JsonRpcWriter,
    stdout: &mut BufReader<ChildStdout>,
    line_buf: &mut Vec<u8>,
    user_config: &Value,
    stderr_tail: &Arc<Mutex<VecDeque<String>>>,
) -> Result<Option<String>, WaitError> {
    let configured = user_config.get("model").and_then(Value::as_str);
    if let Some(model) = normalized_model_override(configured) {
        return Ok(Some(model.to_owned()));
    }
    match fetch_models(writer, stdout, line_buf, stderr_tail).await {
        Ok(models) => Ok(models
            .into_iter()
            .find(|model| model.is_default)
            .map(|model| model.id)),
        Err(WaitError::Rejected(_)) if !writer.is_poisoned() => Ok(None),
        Err(error) => Err(error),
    }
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

async fn spawn_and_initialize(
    config: &PanelSessionConfig,
    resume_thread_id: Option<&str>,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
) -> Startup<CodexProcess> {
    let cwd = match resolve_session_cwd(&config.profile.environment, &config.working_dir).await {
        Ok(cwd) => cwd,
        Err(error) => return Startup::failed(error),
    };
    let (invocation, mcp_env) = build_codex_app_server_invocation(config);
    let mut env = Vec::new();
    if let Some((key, value)) = mcp_env {
        if matches!(config.profile.environment, Environment::Wsl { .. }) && cfg!(windows) {
            let wslenv = match std::env::var("WSLENV") {
                Ok(existing) if !existing.is_empty() => format!("{existing}:{key}/u"),
                _ => format!("{key}/u"),
            };
            env.push(("WSLENV".to_owned(), wslenv));
        }
        env.push((key, value));
    }
    let (agent, stdin, stdout) = match AgentChild::launch(&invocation, &env).await {
        Ok(launched) => launched,
        Err(message) => return Startup::failed(message),
    };

    let stderr_tail = Arc::clone(&agent.stderr_tail);
    let mut writer = JsonRpcWriter::new(stdin);
    let mut stdout_reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();
    let progress = ResumeProgress::default();

    let handshake = async {
        initialize(&mut writer, &mut stdout_reader, &mut line_buf, &stderr_tail).await?;
        let user_config = read_user_config(
            &mut writer,
            &mut stdout_reader,
            &mut line_buf,
            &cwd,
            &stderr_tail,
        )
        .await?;

        let thread_params = |model: Option<&str>| {
            let mut params = json!({
                "cwd": cwd,
                "approvalPolicy": "untrusted",
                // The panel declines every request itself, whatever reviewer the user configured.
                "approvalsReviewer": "user",
                "sandbox": "read-only",
                "config": thread_config(&user_config, config.mcp.as_ref()),
                "developerInstructions":
                    (!config.system_prompt.is_empty()).then_some(&config.system_prompt),
            });
            if let Some(model) = model {
                params["model"] = json!(model);
            }
            params
        };
        let requested = requested_model(config);

        let mut reopened = None;
        if let Some(existing_id) = resume_thread_id {
            // Codex reopens a thread on the model it last used unless the request names one: with
            // Default picked, the default is named. A Codex that does not say what its default is
            // gets a fresh thread, which starts on it.
            let model = match &requested {
                Some(model) => Some(model.clone()),
                None => {
                    default_model(
                        &mut writer,
                        &mut stdout_reader,
                        &mut line_buf,
                        &user_config,
                        &stderr_tail,
                    )
                    .await?
                }
            };
            if let Some(model) = model {
                let mut params = thread_params(Some(&model));
                params["threadId"] = json!(existing_id);
                progress.mark_requested();
                let resume_id = writer.send_request("thread/resume", params).await?;
                match wait_for_response(
                    &mut writer,
                    &mut stdout_reader,
                    &mut line_buf,
                    &resume_id,
                    &stderr_tail,
                )
                .await
                {
                    Ok(result) => reopened = Some((result, Some(model))),
                    // Only a rejected resume falls back to a fresh thread. A transport failure
                    // means this process is unusable, so it is reported instead of reused.
                    Err(error) if !error.is_rejection() || writer.is_poisoned() => {
                        return Err(WaitError::Transport(error.into()));
                    }
                    Err(_) => progress.mark_replaced(events),
                }
            } else {
                progress.mark_replaced(events);
            }
        }
        let (response, model, started_fresh) = match reopened {
            Some((response, model)) => (response, model, false),
            None => {
                let start_id = writer
                    .send_request("thread/start", thread_params(requested.as_deref()))
                    .await?;
                let response = wait_for_response(
                    &mut writer,
                    &mut stdout_reader,
                    &mut line_buf,
                    &start_id,
                    &stderr_tail,
                )
                .await?;
                (response, requested, true)
            }
        };

        let thread_id = response
            .pointer("/thread/id")
            .or_else(|| response.get("threadId"))
            .and_then(Value::as_str)
            .ok_or_else(|| "Codex app-server returned no thread id".to_owned())?
            .to_owned();
        Ok((thread_id, model, started_fresh))
    };
    let ((thread_id, model, started_fresh), agent) = match run_handshake(
        handshake,
        agent,
        resume_thread_id,
        &progress,
        events,
        commands,
    )
    .await
    {
        Ok(started) => started,
        Err(ended) => return ended,
    };

    let _ = events.send(PanelSessionEvent::SessionReady(thread_id.clone()));

    Startup::Ready(CodexProcess {
        agent,
        writer,
        stdout: stdout_reader,
        line_buf,
        thread_id,
        model,
        started_fresh,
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
                if !matches!(pending, PendingCancel::None) {
                    let should_exit = matches!(pending, PendingCancel::Shutdown);
                    let _ = events.send(PanelSessionEvent::TurnInterrupted);
                    if should_exit && let Some(proc) = process.take() {
                        proc.shutdown().await;
                    }
                    let outcome = PanelTurnOutcome::interrupted(String::new());
                    settle_turn(outcome, &mut active_thread_id, &events, done);
                    if should_exit {
                        break;
                    }
                    continue;
                }

                if process.is_none() {
                    let saved = resumable_session(&mut active_thread_id, &events);
                    match spawn_and_initialize(&config, saved.as_deref(), &events, &mut commands)
                        .await
                    {
                        Startup::Ready(spawned) => {
                            active_thread_id = Some(spawned.thread_id.clone());
                            process = Some(spawned);
                        }
                        Startup::Ended {
                            outcome,
                            forget_session,
                            should_exit,
                        } => {
                            if forget_session {
                                active_thread_id = None;
                            }
                            settle_turn(outcome, &mut active_thread_id, &events, done);
                            if should_exit {
                                break;
                            }
                            continue;
                        }
                    }
                }

                let proc = process.as_mut().expect("process initialized above");
                let turn_prompt = if proc.started_fresh {
                    &fresh_prompt
                } else {
                    &prompt
                };
                let (outcome, keep_process, should_exit) =
                    run_single_turn(proc, turn_prompt, &events, &mut commands).await;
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
                // A poisoned writer may have left a partial frame on stdin: never reuse it.
                let keep_process = keep_process && !proc.writer.is_poisoned();
                if !keep_process && let Some(dead) = process.take() {
                    dead.shutdown().await;
                }
                settle_turn(outcome, &mut active_thread_id, &events, done);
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

/// True unless a notification names another thread (a sub-agent's, on the same connection) or
/// another turn. A turn can only complete once its own id is known.
fn belongs_to_turn(method: &str, params: &Value, thread_id: &str, turn_id: Option<&str>) -> bool {
    let named_thread = params.get("threadId").and_then(Value::as_str);
    if named_thread.is_some_and(|named| named != thread_id) {
        return false;
    }
    let named_turn = params
        .get("turnId")
        .or_else(|| params.pointer("/turn/id"))
        .and_then(Value::as_str);
    match (named_turn, turn_id) {
        (Some(named), Some(current)) => named == current,
        (Some(_), None) => method != "turn/completed",
        (None, _) => true,
    }
}

async fn run_single_turn(
    proc: &mut CodexProcess,
    prompt: &str,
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
    if let Some(model) = &proc.model {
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
                // Nothing of the question was sent unless the writer says so (`is_poisoned`).
                !should_exit,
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

    let mut turn = TurnReader::default();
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
                    interrupt_write_limit(interrupt_deadline),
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
            line = turn.next_line(&mut proc.stdout, &mut proc.line_buf) => {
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
                                        if interrupt_requested {
                                            return stopped_turn(text, &proc.thread_id, events, true);
                                        }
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
                                if !belongs_to_turn(&method, &params, &proc.thread_id, turn_id.as_deref()) {
                                    continue;
                                }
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
                                            .unwrap_or_default();
                                        // Only a status that ends a turn leaves a usable process.
                                        let ended =
                                            matches!(status, "completed" | "interrupted" | "failed");
                                        if status == "interrupted" || (interrupt_requested && status != "completed") {
                                            return stopped_turn(text, &proc.thread_id, events, ended);
                                        }
                                        if status != "completed" {
                                            let message = params
                                                .pointer("/turn/error/message")
                                                .and_then(Value::as_str)
                                                .map_or_else(
                                                    || match status {
                                                        "failed" => "Codex turn failed".to_owned(),
                                                        "" => "Codex ended the turn without a status.".to_owned(),
                                                        other => format!(
                                                            "Codex ended the turn with an unknown status ({other})."
                                                        ),
                                                    },
                                                    str::to_owned,
                                                );
                                            let _ = events.send(PanelSessionEvent::TurnFailed(message.clone()));
                                            return (
                                                PanelTurnOutcome::Failed {
                                                    message,
                                                    session_id: Some(proc.thread_id.clone()),
                                                },
                                                ended,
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
                    ended => {
                        if interrupt_requested {
                            return stopped_turn(text, &proc.thread_id, events, false);
                        }
                        let message = match ended {
                            Err(error) => format!("failed reading from Codex app-server: {error}"),
                            Ok(_) => proc.agent.last_stderr().unwrap_or_else(|| {
                                "Codex app-server exited before answering".to_owned()
                            }),
                        };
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
            } else if server == TEAMS_SERVER {
                format!("teams:{tool}")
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
    fn codex_invocation_hardens_tools_and_preserves_model() {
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
        assert_eq!(
            env,
            Some((
                "RUSTY_TEAMS_MCP_TOKEN".to_owned(),
                "super-secret-token".to_owned()
            ))
        );
    }

    #[test]
    fn codex_without_mcp_passes_no_token_and_wraps_wsl() {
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
        assert!(env.is_none());
    }

    #[test]
    fn a_panel_thread_switches_off_every_server_of_the_user() {
        let user_config = json!({
            "model": "m",
            "mcp_servers": {
                "github": { "command": "gh-mcp" },
                "we.ird name": { "url": "https://example.com" },
                // The app's own entry for agents outside the panel: it has the full key.
                "teams": { "url": "http://127.0.0.1:41234/mcp" },
            },
        });
        let endpoint = McpEndpoint {
            url: "http://127.0.0.1:41234/mcp-readonly".to_owned(),
            token: "super-secret-token".to_owned(),
        };
        let config = thread_config(&user_config, Some(&endpoint));
        assert_eq!(
            config["mcp_servers"],
            json!({
                "github": { "enabled": false },
                "we.ird name": { "enabled": false },
                "teams": { "enabled": false },
                "rusty_teams_panel": {
                    "url": "http://127.0.0.1:41234/mcp-readonly",
                    "bearer_token_env_var": "RUSTY_TEAMS_MCP_TOKEN",
                    "enabled": true,
                },
            })
        );
        assert!(!config.to_string().contains("super-secret-token"));
        for feature in DISABLED_THREAD_FEATURES {
            assert_eq!(config[format!("features.{feature}")], json!(false));
        }
        // A whole table would replace the switches given on the command line.
        assert!(config.get("features").is_none());

        assert_eq!(
            thread_config(&json!({ "mcp_servers": null }), None)["mcp_servers"],
            json!({})
        );
    }

    #[test]
    fn only_the_panels_own_turn_is_listened_to() {
        let own = json!({ "threadId": "t", "turn": { "id": "1" } });
        assert!(belongs_to_turn("turn/completed", &own, "t", Some("1")));
        // A sub-agent's turn on the same connection, and the late end of an earlier question.
        assert!(!belongs_to_turn("turn/completed", &own, "other", Some("1")));
        assert!(!belongs_to_turn("turn/completed", &own, "t", Some("2")));
        assert!(!belongs_to_turn("turn/completed", &own, "t", None));
        assert!(belongs_to_turn("turn/started", &own, "t", None));
        let delta = json!({ "threadId": "t", "turnId": "1", "delta": "x" });
        assert!(belongs_to_turn(
            "item/agentMessage/delta",
            &delta,
            "t",
            Some("1")
        ));
        assert!(!belongs_to_turn(
            "item/agentMessage/delta",
            &delta,
            "t",
            Some("2")
        ));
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
