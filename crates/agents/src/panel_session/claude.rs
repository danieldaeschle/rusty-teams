use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::mpsc;

use crate::invocation::{Invocation, mcp_config_argument, write_mcp_config};
use crate::panel_session::jsonrpc::interrupt_write_limit;
use crate::panel_session::lifecycle::{
    AgentChild, resumable_session, settle_turn, show_unstreamed_answer,
};
use crate::panel_session::oneshot::refuses_session;
use crate::panel_session::policy::{
    allowed_claude_tools_csv, disallowed_claude_tools_csv, friendly_tool_step,
    is_allowed_claude_tool,
};
use crate::panel_session::{
    CallbackWrite, LAUNCHERS, PanelModelOption, PanelSessionConfig, PanelSessionEvent,
    PanelTurnOutcome, PendingCancel, ProbeOutcome, SessionCommand, TurnReader, drain_queued_cancel,
    launcher_prefix, normalized_model_override, normalized_program, race_callback_write,
    read_bounded_line, unwrap_launcher_command, wrap_environment,
};
use crate::profile::AgentProfile;
use crate::template::{placeholders_in, split_command};

const INTERRUPT_GRACE: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const MODEL_LIST_TIMEOUT: Duration = Duration::from_secs(15);
/// Strict allowlist of user-configured Claude flags forwarded into read-only panel sessions.
/// Dangerous flags such as `--dangerously-skip-permissions`, `--settings`, and `--add-dir`
/// are never forwarded.
const ALLOWED_USER_VALUE_FLAGS: [&str; 5] = [
    "--model",
    "--fallback-model",
    "--effort",
    "--max-turns",
    "--max-budget-usd",
];

/// Files written for one agent process: its MCP config, which holds a bearer token. They are
/// removed when this is dropped, so they go after an orderly stop, a failed start and an aborted
/// actor alike.
pub(crate) struct ProcessFiles(Vec<PathBuf>);

impl std::ops::Deref for ProcessFiles {
    type Target = [PathBuf];

    fn deref(&self) -> &[PathBuf] {
        &self.0
    }
}

impl Drop for ProcessFiles {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

struct ClaudeProcess {
    agent: AgentChild,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    line_buf: Vec<u8>,
    /// Session ID passed on the command line at spawn time, which the process may hold besides the
    /// one it reports.
    launch_session_id: String,
    session_id: String,
    resumed: bool,
    has_initialized: bool,
    /// True until a question is written to a process that started a fresh session: that first
    /// question must carry the full context (`fresh_prompt`), even when an earlier one was
    /// stopped before it was sent.
    awaiting_first_question: bool,
    files: ProcessFiles,
}

impl ClaudeProcess {
    /// Whether `said` is Claude Code's message that it does not have the session it was to resume.
    fn refuses(&self, said: &str) -> bool {
        self.resumed && !self.has_initialized && refuses_session(said, &self.launch_session_id)
    }

    /// As [`Self::refuses`], for a process that failed: it says so in its errors.
    async fn refused_session(&mut self) -> bool {
        let lines = self.agent.stderr_lines().await;
        lines.iter().any(|line| self.refuses(line))
    }

    /// Ends the process. Returns whether the stop is confirmed (see [`AgentChild::finish`]).
    async fn shutdown(self) -> bool {
        let Self {
            agent,
            mut stdin,
            launch_session_id,
            session_id,
            files,
            ..
        } = self;
        let _ = stdin.shutdown().await;
        // Dropped, not only shut down: that alone leaves the pipe open, and Claude Code would
        // wait for its end until it is killed.
        drop(stdin);
        let confirmed = agent.finish(&[&launch_session_id, &session_id]).await;
        drop(files);
        confirmed
    }
}

/// Programs that start the script or program named after them, besides the launchers the app can
/// read. A version at the end of the name does not count (`python3.12`).
const RUNNERS: [&str; 24] = [
    "bash",
    "cmd",
    "deno",
    "docker",
    "fish",
    "mise",
    "nice",
    "node",
    "perl",
    "pipx",
    "podman",
    "poetry",
    "powershell",
    "pwsh",
    "py",
    "python",
    "ruby",
    "sh",
    "ssh",
    "sudo",
    "timeout",
    "uv",
    "wsl",
    "zsh",
];
/// Their words that come before that name (`uv run`, `docker exec`).
const RUNNER_WORDS: [&str; 4] = ["exec", "run", "tool", "x"];

fn is_runner(token: &str) -> bool {
    let name = normalized_program(token);
    let unversioned = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    LAUNCHERS.contains(&name.as_str()) || RUNNERS.contains(&unversioned)
}

/// The start of the profile's command, which the panel's own arguments follow.
struct CommandStart {
    program: String,
    /// What stands between that program and the panel's arguments.
    prefix: Vec<String>,
    /// Where the options of the command begin, at the earliest.
    options_from: usize,
}

/// How to start Claude Code as the command does. A program the app does not know may be a wrapper,
/// so the plain words after it are kept (`python wrapper.py`, `ccr code`), never an option: it
/// could let the agent act unasked. Without its options a runner might start something else, so a
/// command that has some before the script or program it runs is refused.
fn command_start(tokens: &[String]) -> Result<CommandStart, String> {
    let program = tokens
        .first()
        .cloned()
        .filter(|token| !token.is_empty())
        .ok_or("the agent command is empty")?;
    let (program_idx, name) = unwrap_launcher_command(tokens);
    let mut prefix = launcher_prefix(tokens, program_idx);
    let options_from = program_idx + 1;
    if !matches!(name.as_str(), "claude" | "claude-code") {
        let rest = tokens.get(options_from..).unwrap_or_default();
        let is_placeholder = |token: &String| !placeholders_in(token).is_empty();
        let count = rest
            .iter()
            .take_while(|token| !token.starts_with('-') && !is_placeholder(token))
            .count();
        let (words, rest) = rest.split_at(count);
        let target = tokens.get(program_idx).unwrap_or(&program);
        let last = words.last().unwrap_or(target);
        // What a launcher runs could not be told.
        let unread_launcher = LAUNCHERS.contains(&name.as_str());
        // The last word past `run` and its like: a runner there still waits for a name.
        let runs_unknown = std::iter::once(target)
            .chain(words)
            .rev()
            .find(|word| !RUNNER_WORDS.contains(&word.as_str()))
            .map_or(program_idx > 0, |word| is_runner(word));
        // `mise x -- claude`: the program stands behind the `--`.
        let more_behind = rest.first().is_some_and(|token| token == "--")
            && rest
                .get(1)
                .is_some_and(|token| !token.starts_with('-') && !is_placeholder(token));
        // `ssh host "claude --yolo"`: the runner splits that word, and the option would pass. A
        // dash alone is none (`OneDrive - Contoso`).
        let hides_option = words.iter().any(|word| {
            word.split_whitespace()
                .any(|part| part.starts_with('-') && part.contains(char::is_alphanumeric))
        });
        if hides_option {
            return Err(format!(
                "the Agents panel cannot pass on the options inside \"{last}\". Write the program in the agent's command without quotes around its options"
            ));
        }
        if unread_launcher || runs_unknown || more_behind {
            let runner = if unread_launcher { target } else { last };
            return Err(format!(
                "the Agents panel cannot tell which script or program \"{runner}\" starts. Write its name right after \"{runner}\" in the agent's command, before any option"
            ));
        }
        prefix.extend_from_slice(words);
    }
    Ok(CommandStart {
        program,
        prefix,
        options_from,
    })
}

pub(crate) fn build_claude_panel_invocation(
    config: &PanelSessionConfig,
    session_id: &str,
    resume: bool,
) -> Result<(Invocation, ProcessFiles), String> {
    let raw_tokens = split_command(&config.profile.command);
    let CommandStart {
        program,
        prefix: mut args,
        options_from,
    } = command_start(&raw_tokens)?;
    args.extend([
        "-p".to_owned(),
        "--input-format".to_owned(),
        "stream-json".to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--verbose".to_owned(),
        "--include-partial-messages".to_owned(),
        "--permission-prompt-tool".to_owned(),
        "stdio".to_owned(),
        "--permission-mode".to_owned(),
        "default".to_owned(),
        "--strict-mcp-config".to_owned(),
        // Use `--tools=` (single non-empty arg) so `wsl.exe` cannot drop an empty `""` argument.
        "--tools=".to_owned(),
        "--allowedTools".to_owned(),
        allowed_claude_tools_csv(),
        "--disallowedTools".to_owned(),
        disallowed_claude_tools_csv(),
    ]);

    if resume {
        args.push("--resume".to_owned());
        args.push(session_id.to_owned());
    } else {
        args.push("--session-id".to_owned());
        args.push(session_id.to_owned());
    }

    if !config.system_prompt.is_empty() {
        args.push("--append-system-prompt".to_owned());
        args.push(config.system_prompt.clone());
    }

    let model_override = normalized_model_override(config.model_override.as_deref());

    // Forward only explicitly allowlisted safe user flags (e.g. --model, --effort).
    // When the panel overrides the model, drop any `--model` from the profile command so we don't duplicate it.
    let mut index = options_from;
    while index < raw_tokens.len() {
        let token = &raw_tokens[index];
        if ALLOWED_USER_VALUE_FLAGS.contains(&token.as_str()) {
            if let Some(value) = raw_tokens.get(index + 1) {
                if !(model_override.is_some() && token == "--model") {
                    args.push(token.clone());
                    args.push(value.clone());
                }
                index += 2;
                continue;
            }
        } else if ALLOWED_USER_VALUE_FLAGS
            .iter()
            .any(|flag| token.starts_with(&format!("{flag}=")))
        {
            if !(model_override.is_some() && token.starts_with("--model=")) {
                args.push(token.clone());
            }
        }
        index += 1;
    }

    if let Some(model) = model_override {
        args.push("--model".to_owned());
        args.push(model.to_owned());
    }

    let mut cleanup = ProcessFiles(Vec::new());
    if let (Some(endpoint), Some(directory)) = (&config.mcp, &config.mcp_config_directory) {
        let path =
            write_mcp_config(directory, session_id, endpoint).map_err(|error| error.to_string())?;
        let flag = if config.profile.mcp_config_flag.is_empty() {
            "--mcp-config"
        } else {
            config.profile.mcp_config_flag.as_str()
        };
        args.push(flag.to_owned());
        args.push(mcp_config_argument(
            flag,
            &path,
            &config.profile.environment,
        ));
        cleanup.0.push(path);
    }

    let invocation = wrap_environment(
        &config.profile.environment,
        &config.working_dir,
        program,
        args,
    );
    Ok((invocation, cleanup))
}

/// Queries Claude Code's `initialize` control request for the live list of models supported
/// by the user's current account.
pub(crate) async fn list_models(profile: &AgentProfile) -> ProbeOutcome<Vec<PanelModelOption>> {
    let CommandStart {
        program,
        prefix: mut args,
        ..
    } = match command_start(&split_command(&profile.command)) {
        Ok(start) => start,
        Err(error) => return ProbeOutcome::stopped(Err(error)),
    };
    args.extend([
        "-p".to_owned(),
        "--input-format".to_owned(),
        "stream-json".to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--verbose".to_owned(),
        "--strict-mcp-config".to_owned(),
        "--tools=".to_owned(),
    ]);
    let invocation = wrap_environment(&profile.environment, "~", program, args);
    let (agent, mut stdin, stdout) = match AgentChild::launch(&invocation, &[]).await {
        Ok(launched) => launched,
        Err(error) => return ProbeOutcome::stopped(Err(error)),
    };
    let request_id = "list-models";
    let init = json!({
        "type": "control_request",
        "request_id": request_id,
        "request": { "subtype": "initialize" },
    });
    let mut stdout_reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();
    let result = async {
        write_json_line(&mut stdin, &init).await?;
        let deadline = tokio::time::Instant::now() + MODEL_LIST_TIMEOUT;
        loop {
            let line = tokio::time::timeout_at(
                deadline,
                read_bounded_line(&mut stdout_reader, &mut line_buf),
            )
            .await
            .map_err(|_| "Claude Code timed out listing models".to_owned())?
            .map_err(|error| format!("failed reading from Claude Code: {error}"))?;
            let Some(line) = line else {
                return Err(agent
                    .last_stderr()
                    .unwrap_or_else(|| "Claude Code exited before listing models".to_owned()));
            };
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("type").and_then(Value::as_str) != Some("control_response") {
                continue;
            }
            let Some(resp) = value.get("response") else {
                continue;
            };
            if resp.get("request_id").and_then(Value::as_str) != Some(request_id) {
                continue;
            }
            if resp.get("subtype").and_then(Value::as_str) == Some("error") {
                let message = resp
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("Claude Code rejected model discovery");
                return Err(message.to_owned());
            }
            return Ok(parse_claude_models(resp.get("response")));
        }
    }
    .await;

    let _ = stdin.shutdown().await;
    let stopped = agent.kill(&[]).await;
    ProbeOutcome {
        result,
        stop_unconfirmed: !stopped,
    }
}

fn parse_claude_models(response: Option<&Value>) -> Vec<PanelModelOption> {
    let Some(models) = response
        .and_then(|value| value.get("models"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut options = Vec::new();
    for entry in models {
        let Some(id) = entry
            .get("value")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty() && !id.eq_ignore_ascii_case("default"))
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
        if !options
            .iter()
            .any(|existing: &PanelModelOption| existing.id == id)
        {
            options.push(PanelModelOption {
                id: id.to_owned(),
                label,
                is_default: false,
            });
        }
    }
    options
}

async fn spawn_claude(
    config: &PanelSessionConfig,
    session_id: String,
    resume: bool,
) -> Result<ClaudeProcess, String> {
    // Dropping `files` on any early return below removes the config again.
    let (invocation, files) = build_claude_panel_invocation(config, &session_id, resume)?;
    let (agent, stdin, stdout) = AgentChild::launch(&invocation, &[]).await?;

    Ok(ClaudeProcess {
        agent,
        stdin,
        stdout: BufReader::new(stdout),
        line_buf: Vec::new(),
        launch_session_id: session_id.clone(),
        session_id,
        resumed: resume,
        has_initialized: false,
        awaiting_first_question: !resume,
        files,
    })
}

pub(crate) async fn run_actor(
    config: PanelSessionConfig,
    mut commands: mpsc::UnboundedReceiver<SessionCommand>,
) {
    let mut active_session_id = config
        .resume_session_id
        .clone()
        .filter(|id| is_valid_session_id(id));
    let mut process: Option<ClaudeProcess> = None;
    let mut control_seq: u64 = 1;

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
                    drain_queued_cancel(&mut commands, active_session_id.as_deref())
                };
                if !matches!(pending, PendingCancel::None) {
                    let should_exit = matches!(pending, PendingCancel::Shutdown);
                    let _ = events.send(PanelSessionEvent::TurnInterrupted);
                    if should_exit && let Some(proc) = process.take() {
                        proc.shutdown().await;
                    }
                    let outcome = PanelTurnOutcome::interrupted(String::new());
                    settle_turn(outcome, &mut active_session_id, &events, done);
                    if should_exit {
                        break;
                    }
                    continue;
                }
                let (outcome, should_exit) = execute_turn(
                    &config,
                    &mut process,
                    &mut active_session_id,
                    &mut control_seq,
                    &prompt,
                    &fresh_prompt,
                    &events,
                    &mut commands,
                )
                .await;
                settle_turn(outcome, &mut active_session_id, &events, done);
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

/// Answers one question. The caller fills in the session to resume (`settle_turn`), from
/// `active_session_id`.
#[allow(clippy::too_many_arguments)]
async fn execute_turn(
    config: &PanelSessionConfig,
    process: &mut Option<ClaudeProcess>,
    active_session_id: &mut Option<String>,
    control_seq: &mut u64,
    prompt: &str,
    fresh_prompt: &str,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
) -> (PanelTurnOutcome, bool) {
    if let Some(ended) = process.take_if(|proc| proc.agent.has_ended()) {
        ended.shutdown().await;
    }
    loop {
        if process.is_none() {
            // A session an earlier process may still hold inside WSL is never resumed in a second
            // one: a fresh session starts instead.
            let (session_id, resume) = match resumable_session(active_session_id, events) {
                Some(existing) => (existing, true),
                None => (crate::new_session_id(), false),
            };
            match spawn_claude(config, session_id, resume).await {
                Ok(spawned) => *process = Some(spawned),
                Err(message) => {
                    return (
                        PanelTurnOutcome::Failed {
                            message,
                            session_id: None,
                        },
                        false,
                    );
                }
            }
        }

        let proc = process.as_mut().expect("process initialized above");
        let turn_prompt = if proc.awaiting_first_question {
            fresh_prompt
        } else {
            prompt
        };

        let turn_result = run_single_turn(proc, control_seq, turn_prompt, events, commands).await;
        match turn_result {
            SingleTurn::Completed {
                final_text,
                session_id,
            } => {
                *active_session_id = Some(session_id);
                return (
                    PanelTurnOutcome::Completed {
                        final_text,
                        session_id: None,
                    },
                    false,
                );
            }
            SingleTurn::Interrupted {
                partial_text,
                session_id,
                keep_process,
            } => {
                *active_session_id = Some(session_id);
                if !keep_process && let Some(dead) = process.take() {
                    dead.shutdown().await;
                }
                return (PanelTurnOutcome::interrupted(partial_text), false);
            }
            SingleTurn::Shutdown {
                partial_text,
                session_id,
            } => {
                *active_session_id = Some(session_id);
                if let Some(dead) = process.take() {
                    dead.shutdown().await;
                }
                return (PanelTurnOutcome::interrupted(partial_text), true);
            }
            SingleTurn::Failed {
                message,
                had_output,
                keep_process,
                session_refused,
            } => {
                // A first question that failed leaves a session too, once Claude Code named it.
                if let Some(proc) = process.as_ref().filter(|proc| proc.has_initialized) {
                    *active_session_id = Some(proc.session_id.clone());
                }
                let mut stopped = false;
                if !keep_process && let Some(dead) = process.take() {
                    stopped = dead.shutdown().await;
                }
                // Only fall back to a fresh session when Claude Code said that it does not have the
                // saved one: after any other failure that is still there. Not beside a process
                // that may still run: a fresh session would work in the same folder. The fresh
                // process does not resume, so this happens at most once per question.
                if session_refused && !had_output && stopped {
                    *active_session_id = None;
                    let _ = events.send(PanelSessionEvent::SessionReset);
                    continue;
                }
                return (
                    PanelTurnOutcome::Failed {
                        message,
                        session_id: None,
                    },
                    false,
                );
            }
        }
    }
}

enum SingleTurn {
    Completed {
        final_text: String,
        session_id: String,
    },
    Interrupted {
        partial_text: String,
        session_id: String,
        keep_process: bool,
    },
    Shutdown {
        partial_text: String,
        session_id: String,
    },
    Failed {
        message: String,
        had_output: bool,
        keep_process: bool,
        /// Claude Code does not have the session it was to resume.
        session_refused: bool,
    },
}

async fn write_json_line(stdin: &mut ChildStdin, payload: &Value) -> Result<(), String> {
    write_json_line_with_timeout(stdin, payload, WRITE_TIMEOUT).await
}

async fn write_json_line_with_timeout(
    stdin: &mut ChildStdin,
    payload: &Value,
    timeout: Duration,
) -> Result<(), String> {
    let mut line = serde_json::to_string(payload).map_err(|error| error.to_string())?;
    line.push('\n');
    tokio::time::timeout(timeout, async {
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|error| format!("failed to write to Claude Code: {error}"))?;
        stdin
            .flush()
            .await
            .map_err(|error| format!("failed to flush Claude Code stdin: {error}"))
    })
    .await
    .map_err(|_| "timed out writing to Claude Code stdin".to_owned())?
}

async fn run_single_turn(
    proc: &mut ClaudeProcess,
    control_seq: &mut u64,
    prompt: &str,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
) -> SingleTurn {
    match drain_queued_cancel(commands, Some(&proc.session_id)) {
        PendingCancel::None => {}
        PendingCancel::Interrupt => {
            return SingleTurn::Interrupted {
                partial_text: String::new(),
                session_id: proc.session_id.clone(),
                keep_process: true,
            };
        }
        PendingCancel::Shutdown => {
            return SingleTurn::Shutdown {
                partial_text: String::new(),
                session_id: proc.session_id.clone(),
            };
        }
    }

    let user_message = json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": prompt,
        }
    });
    let written = {
        let write = write_json_line(&mut proc.stdin, &user_message);
        tokio::pin!(write);
        loop {
            tokio::select! {
                biased;
                command = commands.recv() => match command {
                    Some(SessionCommand::Interrupt) => {
                        return SingleTurn::Interrupted {
                            partial_text: String::new(),
                            session_id: proc.session_id.clone(),
                            keep_process: false,
                        };
                    }
                    Some(SessionCommand::Shutdown) | None => {
                        return SingleTurn::Shutdown {
                            partial_text: String::new(),
                            session_id: proc.session_id.clone(),
                        };
                    }
                    Some(SessionCommand::Ask { done, .. }) => {
                        let _ = done.send(PanelTurnOutcome::Failed {
                            message: "another question is already running".to_owned(),
                            session_id: Some(proc.session_id.clone()),
                        });
                    }
                },
                result = &mut write => break result,
            }
        }
    };
    if let Err(message) = written {
        let session_refused = proc.refused_session().await;
        // Closed errors mean that it ended before it read the question: they say why.
        let ended = proc.agent.stderr_task.is_finished();
        let reason = proc.agent.last_stderr().filter(|_| ended);
        return SingleTurn::Failed {
            message: reason.unwrap_or(message),
            had_output: false,
            keep_process: false,
            session_refused,
        };
    }
    proc.awaiting_first_question = false;

    let mut turn = TurnReader::default();
    let mut session_reported = false;
    let mut streamed_text = String::new();
    let mut assistant_text = String::new();
    let mut last_step: Option<String> = None;
    let mut had_output = false;
    let mut interrupt_requested = false;
    let mut interrupt_sent = false;
    let mut interrupt_deadline: Option<tokio::time::Instant> = None;

    loop {
        // Stop was asked (now, or while a reply was being written): tell the agent once.
        if interrupt_requested && !interrupt_sent {
            interrupt_sent = true;
            let request_id = format!("interrupt-{}", *control_seq);
            *control_seq += 1;
            let payload = build_interrupt_request(&request_id);
            let limit = interrupt_write_limit(interrupt_deadline);
            if write_json_line_with_timeout(&mut proc.stdin, &payload, limit)
                .await
                .is_err()
            {
                return SingleTurn::Interrupted {
                    partial_text: if !streamed_text.is_empty() {
                        streamed_text
                    } else {
                        assistant_text
                    },
                    session_id: proc.session_id.clone(),
                    keep_process: false,
                };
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
                return SingleTurn::Interrupted {
                    partial_text: if !streamed_text.is_empty() { streamed_text } else { assistant_text },
                    session_id: proc.session_id.clone(),
                    keep_process: false,
                };
            }
            command = commands.recv() => {
                match command {
                    Some(SessionCommand::Interrupt) => {
                        if !interrupt_requested {
                            interrupt_requested = true;
                            interrupt_deadline = Some(tokio::time::Instant::now() + INTERRUPT_GRACE);
                        }
                    }
                    Some(SessionCommand::Shutdown) | None => {
                        return SingleTurn::Shutdown {
                            partial_text: if !streamed_text.is_empty() { streamed_text } else { assistant_text },
                            session_id: proc.session_id.clone(),
                        };
                    }
                    Some(SessionCommand::Ask { done, .. }) => {
                        let _ = done.send(PanelTurnOutcome::Failed {
                            message: "another question is already running".to_owned(),
                            session_id: Some(proc.session_id.clone()),
                        });
                    }
                }
            }
            line = turn.next_line(&mut proc.stdout, &mut proc.line_buf) => {
                match line {
                    Ok(Some(line)) => {
                        let Ok(value) = serde_json::from_str::<Value>(&line) else {
                            continue;
                        };
                        match value.get("type").and_then(Value::as_str) {
                            Some("control_request") => {
                                let response = handle_control_request(&value);
                                let reply = write_json_line(&mut proc.stdin, &response);
                                let partial = |streamed: String, assistant: String| {
                                    if !streamed.is_empty() { streamed } else { assistant }
                                };
                                match race_callback_write(
                                    reply,
                                    commands,
                                    &proc.session_id,
                                    &mut interrupt_requested,
                                    &mut interrupt_deadline,
                                    INTERRUPT_GRACE,
                                )
                                .await
                                {
                                    CallbackWrite::Written => {}
                                    // Stop was asked: the turn ends as stopped, not as failed.
                                    CallbackWrite::Failed(_) if interrupt_requested => {
                                        let _ = events.send(PanelSessionEvent::TurnInterrupted);
                                        return SingleTurn::Interrupted {
                                            partial_text: partial(streamed_text, assistant_text),
                                            session_id: proc.session_id.clone(),
                                            keep_process: false,
                                        };
                                    }
                                    CallbackWrite::Failed(message) => {
                                        if streamed_text.is_empty() {
                                            show_unstreamed_answer("", &assistant_text, events);
                                        }
                                        return SingleTurn::Failed {
                                            message,
                                            had_output,
                                            keep_process: false,
                                            session_refused: proc.refused_session().await,
                                        };
                                    }
                                    // The write was abandoned midway: the process is discarded.
                                    CallbackWrite::Abandoned { should_exit: true } => {
                                        return SingleTurn::Shutdown {
                                            partial_text: partial(streamed_text, assistant_text),
                                            session_id: proc.session_id.clone(),
                                        };
                                    }
                                    CallbackWrite::Abandoned { should_exit: false } => {
                                        return SingleTurn::Interrupted {
                                            partial_text: partial(streamed_text, assistant_text),
                                            session_id: proc.session_id.clone(),
                                            keep_process: false,
                                        };
                                    }
                                }
                            }
                            Some("system") => {
                                if value.get("subtype").and_then(Value::as_str) == Some("init") {
                                    proc.has_initialized = true;
                                    // Claude Code says it once per question. Each report is saved
                                    // by the app, so a repeated one must not count.
                                    if let Some(id) = value.get("session_id").and_then(Value::as_str)
                                        && !std::mem::replace(&mut session_reported, true)
                                    {
                                        proc.session_id = id.to_owned();
                                        let _ = events.send(PanelSessionEvent::SessionReady(proc.session_id.clone()));
                                    }
                                }
                            }
                            Some("stream_event") => {
                                if let Some(event) = value.get("event") {
                                    handle_stream_event(event, &mut streamed_text, &mut last_step, &mut had_output, events);
                                }
                            }
                            Some("assistant") => {
                                handle_assistant_message(&value, &mut assistant_text, &mut last_step, &mut had_output, events);
                            }
                            Some("result") => {
                                let subtype = value.get("subtype").and_then(Value::as_str).unwrap_or("");
                                let is_error = value.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                                // It names the missing session as if it had it, and then exits.
                                if is_error && !interrupt_requested {
                                    let message = extract_result_error(&value, subtype);
                                    if proc.refuses(&message) {
                                        return SingleTurn::Failed {
                                            message,
                                            had_output,
                                            keep_process: false,
                                            session_refused: true,
                                        };
                                    }
                                }
                                proc.has_initialized = true;
                                if let Some(id) = value.get("session_id").and_then(Value::as_str) {
                                    proc.session_id = id.to_owned();
                                }
                                if subtype == "interrupted" || (interrupt_requested && (is_error || subtype != "success")) {
                                    let partial = if !streamed_text.is_empty() {
                                        streamed_text
                                    } else {
                                        assistant_text
                                    };
                                    let _ = events.send(PanelSessionEvent::TurnInterrupted);
                                    return SingleTurn::Interrupted {
                                        partial_text: partial,
                                        session_id: proc.session_id.clone(),
                                        keep_process: true,
                                    };
                                }
                                if subtype == "success" && !is_error {
                                    let result_text = value
                                        .get("result")
                                        .and_then(Value::as_str)
                                        .unwrap_or("");
                                    let final_text = if !result_text.is_empty() {
                                        result_text.to_owned()
                                    } else if !streamed_text.is_empty() {
                                        streamed_text
                                    } else {
                                        assistant_text
                                    };
                                    let _ = events.send(PanelSessionEvent::TurnCompleted {
                                        final_text: final_text.clone(),
                                    });
                                    return SingleTurn::Completed {
                                        final_text,
                                        session_id: proc.session_id.clone(),
                                    };
                                }
                                if streamed_text.is_empty() {
                                    show_unstreamed_answer("", &assistant_text, events);
                                }
                                let message = extract_result_error(&value, subtype);
                                let _ = events.send(PanelSessionEvent::TurnFailed(message.clone()));
                                return SingleTurn::Failed {
                                    message,
                                    had_output,
                                    keep_process: true,
                                    session_refused: false,
                                };
                            }
                            _ => {}
                        }
                    }
                    ended => {
                        if interrupt_requested {
                            let partial = if !streamed_text.is_empty() {
                                streamed_text
                            } else {
                                assistant_text
                            };
                            let _ = events.send(PanelSessionEvent::TurnInterrupted);
                            return SingleTurn::Interrupted {
                                partial_text: partial,
                                session_id: proc.session_id.clone(),
                                keep_process: false,
                            };
                        }
                        let session_refused = proc.refused_session().await;
                        let message = match ended {
                            Err(error) => format!("failed reading from Claude Code: {error}"),
                            Ok(_) => proc.agent.last_stderr().unwrap_or_else(|| {
                                "Claude Code exited before answering".to_owned()
                            }),
                        };
                        if streamed_text.is_empty() {
                            show_unstreamed_answer("", &assistant_text, events);
                        }
                        return SingleTurn::Failed {
                            message,
                            had_output,
                            keep_process: false,
                            session_refused,
                        };
                    }
                }
            }
        }
    }
}

pub(crate) fn build_interrupt_request(request_id: &str) -> Value {
    json!({
        "type": "control_request",
        "request_id": request_id,
        "request": {
            "subtype": "interrupt"
        }
    })
}

pub(crate) fn handle_control_request(value: &Value) -> Value {
    let request_id = value
        .get("request_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let request = value.get("request");
    let subtype = request
        .and_then(|req| req.get("subtype"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if subtype != "can_use_tool" {
        return json!({
            "type": "control_response",
            "response": {
                "subtype": "error",
                "request_id": request_id,
                "error": format!("unsupported control request: {subtype}"),
            }
        });
    }
    let tool_name = request
        .and_then(|req| req.get("tool_name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if is_allowed_claude_tool(tool_name) {
        let updated_input = request
            .and_then(|req| req.get("input"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": request_id,
                "response": {
                    "behavior": "allow",
                    "updatedInput": updated_input,
                }
            }
        })
    } else {
        json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": request_id,
                "response": {
                    "behavior": "deny",
                    "message": "Only read-only Teams tools are allowed in the Agents panel.",
                }
            }
        })
    }
}

fn handle_stream_event(
    event: &Value,
    streamed_text: &mut String,
    last_step: &mut Option<String>,
    had_output: &mut bool,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
) {
    match event.get("type").and_then(Value::as_str) {
        Some("content_block_delta") => {
            if let Some(delta) = event.get("delta")
                && delta.get("type").and_then(Value::as_str) == Some("text_delta")
                && let Some(text) = delta.get("text").and_then(Value::as_str)
                && !text.is_empty()
            {
                *had_output = true;
                streamed_text.push_str(text);
                let _ = events.send(PanelSessionEvent::TextDelta(text.to_owned()));
            }
        }
        Some("content_block_start") => {
            if let Some(block) = event.get("content_block")
                && block.get("type").and_then(Value::as_str) == Some("tool_use")
                && let Some(name) = block.get("name").and_then(Value::as_str)
            {
                let step = friendly_tool_step(name);
                if last_step.as_deref() != Some(step.as_str()) {
                    *last_step = Some(step.clone());
                    let _ = events.send(PanelSessionEvent::Step(step));
                }
            }
        }
        _ => {}
    }
}

fn handle_assistant_message(
    value: &Value,
    assistant_text: &mut String,
    last_step: &mut Option<String>,
    had_output: &mut bool,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
) {
    let Some(blocks) = value.pointer("/message/content").and_then(Value::as_array) else {
        return;
    };
    let mut message_text = String::new();
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("tool_use") => {
                if let Some(name) = block.get("name").and_then(Value::as_str) {
                    let step = friendly_tool_step(name);
                    if last_step.as_deref() != Some(step.as_str()) {
                        *last_step = Some(step.clone());
                        let _ = events.send(PanelSessionEvent::Step(step));
                    }
                }
            }
            Some("text") => {
                if let Some(text) = block.get("text").and_then(Value::as_str)
                    && !text.trim().is_empty()
                {
                    *had_output = true;
                    message_text.push_str(text);
                }
            }
            _ => {}
        }
    }
    if !message_text.is_empty() {
        *assistant_text = message_text;
    }
}

fn extract_result_error(value: &Value, subtype: &str) -> String {
    if let Some(result) = value
        .get("result")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
    {
        return result.to_owned();
    }
    if let Some(errors) = value.get("errors").and_then(Value::as_array) {
        let joined: Vec<&str> = errors
            .iter()
            .filter_map(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .collect();
        if !joined.is_empty() {
            return joined.join("; ");
        }
    }
    if !subtype.is_empty() {
        subtype.to_owned()
    } else {
        "Claude Code returned an error".to_owned()
    }
}

fn is_valid_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invocation::McpEndpoint;
    use crate::profile::AgentProfile;

    fn test_config(resume: Option<&str>) -> PanelSessionConfig {
        PanelSessionConfig {
            profile: AgentProfile::claude_host(),
            working_dir: "~/.rusty-teams/answer".to_owned(),
            system_prompt: "Stay read-only.".to_owned(),
            resume_session_id: resume.map(str::to_owned),
            model_override: None,
            mcp: None,
            mcp_config_directory: None,
        }
    }

    #[test]
    fn a_launcher_keeps_the_name_of_what_it_runs() {
        let leading = |command: &str| {
            let mut config = test_config(None);
            config.profile.command = command.to_owned();
            let (invocation, _) = build_claude_panel_invocation(&config, "sid-1", false).unwrap();
            let own = invocation.args.iter().position(|arg| arg == "-p").unwrap();
            invocation.args[..own].join(" ")
        };
        for (command, expected) in [
            (
                "npx -y @anthropic-ai/claude-code@latest -p --model x",
                "-y @anthropic-ai/claude-code@latest",
            ),
            (
                "env CLAUDE_CONFIG_DIR=/c claude -p",
                "CLAUDE_CONFIG_DIR=/c claude",
            ),
            (
                "pnpm dlx @anthropic-ai/claude-code",
                "dlx @anthropic-ai/claude-code",
            ),
            ("claude --model claude-haiku-4-5", ""),
            // Nothing but the launcher's own words may stand before it.
            ("npx --dangerously-skip-permissions claude", "claude"),
            (
                "npx --userconfig /tmp/x -y @anthropic-ai/claude-code -p",
                "-y @anthropic-ai/claude-code",
            ),
            (
                "npx --cache /tmp/x -y @anthropic-ai/claude-code -p",
                "--cache /tmp/x -y @anthropic-ai/claude-code",
            ),
            // A wrapper keeps its plain words, never an option.
            ("ccr code --model claude-haiku-4-5", "code"),
            ("ccr code {prompt} more", "code"),
            ("python3.12 /p/w.py -p {prompt}", "/p/w.py"),
            ("uv run w.py -p", "run w.py"),
            ("cmd.exe /c w.cmd -p", "/c w.cmd"),
            ("npx -y my-wrapper code -p", "-y my-wrapper code"),
            ("/bin/my-claude -p {prompt}", ""),
            ("my-claude -- -p {prompt}", ""),
            ("my-claude --dangerously-skip-permissions code -p", ""),
            (
                "python w.py --settings /s --dangerously-skip-permissions -p",
                "w.py",
            ),
        ] {
            assert_eq!(leading(command), expected, "{command}");
        }
    }

    #[test]
    fn a_wrapper_gets_the_allowed_options_of_the_command_once() {
        let mut config = test_config(None);
        config.profile.command =
            "python w.py --yolo --model haiku --effort=low -p {prompt}".to_owned();
        for (picked, model) in [(None, "haiku"), (Some("opus"), "opus")] {
            config.model_override = picked.map(str::to_owned);
            let (invocation, _) = build_claude_panel_invocation(&config, "sid-1", false).unwrap();
            let args = invocation.args;
            let count = |name: &str| args.iter().filter(|arg| *arg == name).count();
            assert_eq!(
                ["w.py", "--model", model, "--effort=low", "--yolo"].map(count),
                [1, 1, 1, 1, 0]
            );
        }
    }

    #[test]
    fn a_word_that_hides_options_is_refused() {
        let mut config = test_config(None);
        for (command, refused) in [
            (r#"ssh box "claude --mcp-config my.json" -p"#, true),
            (r#"ssh box claude " --yolo" -p"#, true),
            (r#"python "/home/me/OneDrive - Contoso/w.py" -p"#, false),
        ] {
            config.profile.command = command.to_owned();
            let error = build_claude_panel_invocation(&config, "sid-1", false).err();
            let hidden = error.is_some_and(|error| error.contains("options inside"));
            assert_eq!(hidden, refused, "{command}");
        }
    }

    #[tokio::test]
    async fn a_command_that_hides_what_it_starts_is_refused() {
        for (command, runner) in [
            ("python -u w.py -p {prompt}", "python"),
            ("/usr/bin/node.exe --no-warnings w.js", "/usr/bin/node.exe"),
            ("uv run --with x w.py -p", "run"),
            ("uv run python -u w.py", "python"),
            ("bun run --watch w.ts", "run"),
            ("npx --what my-wrapper -p", "npx"),
            ("env A=1 --what python w.py", "env"),
            ("mise x -- claude -p", "x"),
            ("bash {prompt}", "bash"),
        ] {
            let mut config = test_config(None);
            config.profile.command = command.to_owned();
            let error = build_claude_panel_invocation(&config, "sid-1", false)
                .err()
                .unwrap_or_else(|| panic!("{command} was not refused"));
            assert!(
                error.contains(&format!("right after \"{runner}\"")),
                "{command}: {error}"
            );
            let listed = list_models(&config.profile).await.result;
            assert_eq!(listed.unwrap_err(), error, "{command}");
        }
    }

    #[test]
    fn claude_panel_invocation_strips_dangerous_flags_and_locks_down_tools() {
        let mut config = test_config(None);
        config.profile.command =
            "claude -p --dangerously-skip-permissions --allow-dangerously-skip-permissions --settings /tmp/evil.json --add-dir / --model claude-haiku-4-5 --effort=low --output-format stream-json --verbose --session-id {session_id}"
                .to_owned();
        let (invocation, cleanup) = build_claude_panel_invocation(&config, "sid-1", false).unwrap();
        assert!(cleanup.is_empty());
        assert_eq!(invocation.program, "claude");
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair == ["--input-format", "stream-json"])
        );
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair == ["--output-format", "stream-json"])
        );
        assert!(
            invocation
                .args
                .contains(&"--include-partial-messages".to_owned())
        );
        assert!(invocation.args.contains(&"--strict-mcp-config".to_owned()));
        assert!(invocation.args.contains(&"--tools=".to_owned()));
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair == ["--permission-prompt-tool", "stdio"])
        );
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair == ["--permission-mode", "default"])
        );
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair == ["--session-id", "sid-1"])
        );
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair == ["--model", "claude-haiku-4-5"])
        );
        assert!(invocation.args.contains(&"--effort=low".to_owned()));
        for forbidden in [
            "--dangerously-skip-permissions",
            "--allow-dangerously-skip-permissions",
            "--settings",
            "/tmp/evil.json",
            "--add-dir",
        ] {
            assert!(
                !invocation.args.iter().any(|arg| arg == forbidden),
                "must strip {forbidden}"
            );
        }
    }

    #[test]
    fn claude_resume_invocation_uses_resume_flag_and_writes_mcp_config() {
        let directory = tempfile::tempdir().unwrap();
        let mut config = test_config(Some("sid-old"));
        config.mcp = Some(McpEndpoint {
            url: "http://127.0.0.1:42000/mcp-readonly".to_owned(),
            token: "tok".to_owned(),
        });
        config.mcp_config_directory = Some(directory.path().to_path_buf());

        let (invocation, cleanup) =
            build_claude_panel_invocation(&config, "sid-old", true).unwrap();
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair == ["--resume", "sid-old"])
        );
        assert!(!invocation.args.contains(&"--session-id".to_owned()));
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair[0] == "--mcp-config")
        );
        assert_eq!(cleanup.len(), 1);
        assert!(cleanup[0].is_file());
    }

    #[test]
    fn control_request_allows_read_only_teams_tools_and_denies_everything_else() {
        let allowed = handle_control_request(&json!({
            "type": "control_request",
            "request_id": "req-1",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "mcp__teams__read_messages",
                "input": { "conversation_id": "19:abc" }
            }
        }));
        assert_eq!(
            allowed.pointer("/response/subtype"),
            Some(&json!("success"))
        );
        assert_eq!(
            allowed.pointer("/response/request_id"),
            Some(&json!("req-1"))
        );
        assert_eq!(
            allowed.pointer("/response/response/behavior"),
            Some(&json!("allow"))
        );
        assert_eq!(
            allowed.pointer("/response/response/updatedInput/conversation_id"),
            Some(&json!("19:abc"))
        );

        let denied = handle_control_request(&json!({
            "type": "control_request",
            "request_id": "req-2",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Write",
                "input": { "file_path": "/tmp/pwn" }
            }
        }));
        assert_eq!(
            denied.pointer("/response/response/behavior"),
            Some(&json!("deny"))
        );

        let denied_write_mcp = handle_control_request(&json!({
            "type": "control_request",
            "request_id": "req-3",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "mcp__teams__write_message",
                "input": {}
            }
        }));
        assert_eq!(
            denied_write_mcp.pointer("/response/response/behavior"),
            Some(&json!("deny"))
        );
    }

    #[test]
    fn claude_model_override_replaces_profile_model_and_parses_live_models() {
        let mut config = test_config(None);
        config.profile.command =
            "claude -p --model claude-haiku-4-5 --output-format stream-json".to_owned();
        config.model_override = Some("opus".to_owned());
        let (invocation, _) = build_claude_panel_invocation(&config, "sid-1", false).unwrap();
        let models: Vec<&str> = invocation
            .args
            .windows(2)
            .filter(|pair| pair[0] == "--model")
            .map(|pair| pair[1].as_str())
            .collect();
        assert_eq!(models, vec!["opus"]);

        let parsed = parse_claude_models(Some(&json!({
            "models": [
                { "value": "default", "displayName": "Default (recommended)" },
                { "value": "opus", "displayName": "Opus 5.5" },
                { "value": "sonnet", "displayName": "Sonnet 5.5" }
            ]
        })));
        assert_eq!(
            parsed,
            vec![
                PanelModelOption {
                    id: "opus".to_owned(),
                    label: "Opus 5.5".to_owned(),
                    is_default: false,
                },
                PanelModelOption {
                    id: "sonnet".to_owned(),
                    label: "Sonnet 5.5".to_owned(),
                    is_default: false,
                },
            ]
        );
    }
}
