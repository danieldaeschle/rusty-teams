use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::mpsc;

use crate::invocation::{
    Invocation, WSL_PROGRAM, WSL_SCRIPT, expand_home, mcp_config_argument, write_mcp_config,
    wsl_prefix, wsl_stop_invocation,
};
use crate::panel_session::policy::{
    allowed_claude_tools_csv, disallowed_claude_tools_csv, friendly_tool_step,
    is_allowed_claude_tool,
};
use crate::panel_session::{
    PanelSessionConfig, PanelSessionEvent, PanelTurnOutcome, SessionCommand, kill_child_process,
};
use crate::profile::Environment;
use crate::runner::{command_for, run_stop_invocation};
use crate::template::split_command;

const STDERR_TAIL_LINES: usize = 20;
const INTERRUPT_GRACE: Duration = Duration::from_secs(5);
const MANAGED_VALUE_FLAGS: [&str; 9] = [
    "--input-format",
    "--output-format",
    "--permission-prompt-tool",
    "--permission-mode",
    "--session-id",
    "--resume",
    "--allowedTools",
    "--disallowedTools",
    "--mcp-config",
];
const MANAGED_SWITCHES: [&str; 4] = ["-p", "--print", "--verbose", "--include-partial-messages"];

struct ClaudeProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: tokio::io::Lines<BufReader<ChildStdout>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_task: tokio::task::JoinHandle<()>,
    session_id: String,
    resumed: bool,
    cleanup_paths: Vec<PathBuf>,
    environment: Environment,
}

impl ClaudeProcess {
    async fn shutdown(mut self) {
        let _ = self.stdin.shutdown().await;
        if tokio::time::timeout(Duration::from_secs(2), self.child.wait())
            .await
            .is_err()
        {
            kill_child_process(&mut self.child).await;
            if let Some(stop) = wsl_stop_invocation(&self.environment, &self.session_id) {
                run_stop_invocation(&stop).await;
            }
        }
        self.stderr_task.abort();
        for path in self.cleanup_paths {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub(crate) fn build_claude_panel_invocation(
    config: &PanelSessionConfig,
    session_id: &str,
    resume: bool,
) -> Result<(Invocation, Vec<PathBuf>), String> {
    let raw_tokens = split_command(&config.profile.command);
    let program = raw_tokens
        .first()
        .cloned()
        .filter(|token| !token.is_empty())
        .unwrap_or_else(|| "claude".to_owned());

    let mut args = vec![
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
        "--allowedTools".to_owned(),
        allowed_claude_tools_csv(),
        "--disallowedTools".to_owned(),
        disallowed_claude_tools_csv(),
    ];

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

    // Preserve user-specified flags such as --model or --effort while skipping flags managed above.
    let mut index = 1;
    while index < raw_tokens.len() {
        let token = &raw_tokens[index];
        if MANAGED_SWITCHES.contains(&token.as_str())
            || token == "{prompt}"
            || token == "{session_id}"
        {
            index += 1;
            continue;
        }
        if MANAGED_VALUE_FLAGS.contains(&token.as_str()) || token == "--append-system-prompt" {
            index += 2;
            continue;
        }
        if MANAGED_VALUE_FLAGS
            .iter()
            .any(|flag| token.starts_with(&format!("{flag}=")))
            || token.starts_with("--append-system-prompt=")
        {
            index += 1;
            continue;
        }
        args.push(token.clone());
        index += 1;
    }

    let mut cleanup = Vec::new();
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
        cleanup.push(path);
    }

    let invocation = wrap_environment(
        &config.profile.environment,
        &config.working_dir,
        program,
        args,
    );
    Ok((invocation, cleanup))
}

pub(crate) fn wrap_environment(
    environment: &Environment,
    working_dir: &str,
    program: String,
    args: Vec<String>,
) -> Invocation {
    match environment {
        Environment::Host => Invocation {
            program,
            args,
            cwd: Some(PathBuf::from(expand_home(working_dir))),
            stdin: None,
        },
        Environment::Wsl { .. } => {
            let mut wsl_args = wsl_prefix(environment);
            wsl_args.extend(
                ["-e", "sh", "-lc", WSL_SCRIPT, "sh"]
                    .into_iter()
                    .map(String::from),
            );
            wsl_args.push(working_dir.to_owned());
            wsl_args.push(program);
            wsl_args.extend(args);
            Invocation {
                program: WSL_PROGRAM.to_owned(),
                args: wsl_args,
                cwd: None,
                stdin: None,
            }
        }
    }
}

fn spawn_claude(
    config: &PanelSessionConfig,
    session_id: String,
    resume: bool,
) -> Result<ClaudeProcess, String> {
    let (invocation, cleanup_paths) = build_claude_panel_invocation(config, &session_id, resume)?;
    let mut command = command_for(&invocation);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|error| {
        for path in &cleanup_paths {
            let _ = std::fs::remove_file(path);
        }
        format!("cannot start {}: {error}", invocation.program)
    })?;

    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        for path in &cleanup_paths {
            let _ = std::fs::remove_file(path);
        }
        return Err("cannot attach to Claude Code pipes".to_owned());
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

    Ok(ClaudeProcess {
        child,
        stdin,
        stdout: BufReader::new(stdout).lines(),
        stderr_tail,
        stderr_task,
        session_id,
        resumed: resume,
        cleanup_paths,
        environment: config.profile.environment.clone(),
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
                events,
                done,
            } => {
                let outcome = execute_turn(
                    &config,
                    &mut process,
                    &mut active_session_id,
                    &mut control_seq,
                    &prompt,
                    &events,
                    &mut commands,
                )
                .await;
                let _ = done.send(outcome);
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

async fn execute_turn(
    config: &PanelSessionConfig,
    process: &mut Option<ClaudeProcess>,
    active_session_id: &mut Option<String>,
    control_seq: &mut u64,
    prompt: &str,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
) -> PanelTurnOutcome {
    let mut retried_fresh = false;
    loop {
        if process.is_none() {
            let (session_id, resume) = match active_session_id.clone() {
                Some(existing) => (existing, true),
                None => (crate::new_session_id(), false),
            };
            match spawn_claude(config, session_id, resume) {
                Ok(spawned) => *process = Some(spawned),
                Err(message) => {
                    return PanelTurnOutcome::Failed {
                        message,
                        session_id: active_session_id.clone(),
                    };
                }
            }
        }

        let proc = process.as_mut().expect("process initialized above");
        let was_resumed = proc.resumed;

        let turn_result = run_single_turn(proc, control_seq, prompt, events, commands).await;
        match turn_result {
            SingleTurn::Completed {
                final_text,
                session_id,
            } => {
                *active_session_id = Some(session_id.clone());
                return PanelTurnOutcome::Completed {
                    final_text,
                    session_id: Some(session_id),
                };
            }
            SingleTurn::Interrupted {
                partial_text,
                session_id,
                keep_process,
            } => {
                *active_session_id = Some(session_id.clone());
                if !keep_process && let Some(dead) = process.take() {
                    dead.shutdown().await;
                }
                return PanelTurnOutcome::Interrupted {
                    partial_text,
                    session_id: Some(session_id),
                };
            }
            SingleTurn::Shutdown {
                partial_text,
                session_id,
            } => {
                if let Some(dead) = process.take() {
                    dead.shutdown().await;
                }
                return PanelTurnOutcome::Interrupted {
                    partial_text,
                    session_id: Some(session_id),
                };
            }
            SingleTurn::Failed {
                message,
                had_output,
                keep_process,
            } => {
                if !keep_process && let Some(dead) = process.take() {
                    dead.shutdown().await;
                }
                // If a persisted --resume session no longer exists on disk, transparently start fresh once.
                if was_resumed && !had_output && !retried_fresh {
                    retried_fresh = true;
                    *active_session_id = None;
                    if let Some(dead) = process.take() {
                        dead.shutdown().await;
                    }
                    continue;
                }
                return PanelTurnOutcome::Failed {
                    message,
                    session_id: active_session_id.clone(),
                };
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
    },
}

async fn write_json_line(stdin: &mut ChildStdin, payload: &Value) -> Result<(), String> {
    let mut line = serde_json::to_string(payload).map_err(|error| error.to_string())?;
    line.push('\n');
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|error| format!("failed to write to Claude Code: {error}"))?;
    stdin
        .flush()
        .await
        .map_err(|error| format!("failed to flush Claude Code stdin: {error}"))
}

async fn run_single_turn(
    proc: &mut ClaudeProcess,
    control_seq: &mut u64,
    prompt: &str,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
) -> SingleTurn {
    let user_message = json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": prompt,
        }
    });
    if let Err(message) = write_json_line(&mut proc.stdin, &user_message).await {
        return SingleTurn::Failed {
            message,
            had_output: false,
            keep_process: false,
        };
    }

    let mut streamed_text = String::new();
    let mut assistant_text = String::new();
    let mut last_step: Option<String> = None;
    let mut had_output = false;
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
                            let request_id = format!("interrupt-{}", *control_seq);
                            *control_seq += 1;
                            let payload = build_interrupt_request(&request_id);
                            let _ = write_json_line(&mut proc.stdin, &payload).await;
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
            line = proc.stdout.next_line() => {
                match line {
                    Ok(Some(line)) => {
                        let Ok(value) = serde_json::from_str::<Value>(&line) else {
                            continue;
                        };
                        match value.get("type").and_then(Value::as_str) {
                            Some("control_request") => {
                                let response = handle_control_request(&value);
                                if let Err(message) = write_json_line(&mut proc.stdin, &response).await {
                                    return SingleTurn::Failed {
                                        message,
                                        had_output,
                                        keep_process: false,
                                    };
                                }
                            }
                            Some("system") => {
                                if value.get("subtype").and_then(Value::as_str) == Some("init")
                                    && let Some(id) = value.get("session_id").and_then(Value::as_str)
                                {
                                    proc.session_id = id.to_owned();
                                    let _ = events.send(PanelSessionEvent::SessionReady(proc.session_id.clone()));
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
                                if let Some(id) = value.get("session_id").and_then(Value::as_str) {
                                    proc.session_id = id.to_owned();
                                }
                                let subtype = value.get("subtype").and_then(Value::as_str).unwrap_or("");
                                let is_error = value.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                                if interrupt_requested || subtype == "interrupted" {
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
                                let message = extract_result_error(&value, subtype);
                                let _ = events.send(PanelSessionEvent::TurnFailed(message.clone()));
                                return SingleTurn::Failed {
                                    message,
                                    had_output,
                                    keep_process: true,
                                };
                            }
                            _ => {}
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::InvalidData => continue,
                    _ => {
                        let tail_message = proc
                            .stderr_tail
                            .lock()
                            .ok()
                            .and_then(|tail| tail.back().cloned());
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
                        let message = tail_message
                            .unwrap_or_else(|| "Claude Code exited before answering".to_owned());
                        return SingleTurn::Failed {
                            message,
                            had_output,
                            keep_process: false,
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
                    assistant_text.clear();
                    assistant_text.push_str(text);
                }
            }
            _ => {}
        }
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
            mcp: None,
            mcp_config_directory: None,
        }
    }

    #[test]
    fn claude_panel_invocation_sets_control_protocol_and_read_only_flags() {
        let mut config = test_config(None);
        config.profile.command =
            "claude -p --model claude-haiku-4-5 --output-format stream-json --verbose --session-id {session_id}"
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
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair == ["--append-system-prompt", "Stay read-only."])
        );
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
}
