use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

use crate::invocation::{Invocation, RunPlan};
use crate::parse::{OutputParser, RunEvent};
use crate::profile::OutputFormat;

const STDERR_TAIL_LINES: usize = 20;
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const STOP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunUpdate {
    Event(RunEvent),
    Stderr(String),
    Started(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunStatus {
    Completed {
        final_text: String,
    },
    Failed {
        message: String,
        stderr_tail: Vec<String>,
    },
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunOutcome {
    pub status: RunStatus,
    pub exit_code: Option<i32>,
}

fn command_for(invocation: &Invocation) -> Command {
    let mut command = Command::from(user_command(invocation));
    if let Some(cwd) = &invocation.cwd {
        if [crate::ANSWER_WORKING_DIR, crate::BUILD_WORKING_DIR]
            .iter()
            .any(|own| cwd.ends_with(own.trim_start_matches("~/")))
            || cwd.parent().is_some_and(|parent| {
                parent.ends_with(crate::BUILD_WORKING_DIR.trim_start_matches("~/"))
            })
        {
            let _ = std::fs::create_dir_all(cwd);
        }
        command.current_dir(cwd);
    }
    command.kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    command
}

/// The program of `invocation` as the user's shell would find and start it, without the
/// environment changes the app makes for itself.
pub fn user_command(invocation: &Invocation) -> std::process::Command {
    let program = crate::catalog::resolve_program(&invocation.program)
        .unwrap_or_else(|| PathBuf::from(&invocation.program));
    let mut command = std::process::Command::new(program);
    command
        .args(&invocation.args)
        .envs(invocation.env.iter().map(|(key, value)| (key, value)));
    prepend_user_bin(&mut command);
    // The graphics drivers the app leaves out for itself (`app_base::linux_gpu`).
    #[cfg(target_os = "linux")]
    if std::env::var("VK_LOADER_DRIVERS_DISABLE")
        .is_ok_and(|value| value.ends_with("rusty-teams-sleeping-gpu"))
    {
        command.env_remove("VK_LOADER_DRIVERS_DISABLE");
    }
    // Match the exact font list set by app_base::linux_fonts.
    #[cfg(target_os = "linux")]
    const OWN_FONT_FILE: &str = "RUSTY_TEAMS_FONTCONFIG_FILE";
    #[cfg(target_os = "linux")]
    if let Some(installed) = std::env::var_os(OWN_FONT_FILE) {
        if std::env::var_os("FONTCONFIG_FILE").as_ref() == Some(&installed) {
            command.env_remove("FONTCONFIG_FILE");
        }
        command.env_remove(OWN_FONT_FILE);
    }
    command
}

fn prepend_user_bin(command: &mut std::process::Command) {
    let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) else {
        return;
    };
    let bin = PathBuf::from(home).join(".local").join("bin");
    if !bin.is_dir() {
        return;
    }
    let mut paths = vec![bin];
    if let Some(path) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&path));
    }
    if let Ok(joined) = std::env::join_paths(paths) {
        command.env("PATH", joined);
    }
}

/// Ends the agent and what it started. Off Windows the agent leads its own process group.
fn kill_tree(process_id: u32) -> Invocation {
    let (program, args) = if cfg!(windows) {
        (
            "taskkill",
            vec![
                "/PID".into(),
                process_id.to_string(),
                "/T".into(),
                "/F".into(),
            ],
        )
    } else {
        (
            "sh",
            vec!["-c".into(), format!("kill -s KILL -- -{process_id}")],
        )
    };
    Invocation {
        program: program.to_string(),
        args,
        cwd: None,
        stdin: None,
        env: Vec::new(),
    }
}

fn failed(message: String, stderr_tail: Vec<String>, exit_code: Option<i32>) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Failed {
            message,
            stderr_tail,
        },
        exit_code,
    }
}

pub async fn run_stop_invocation(invocation: &Invocation) {
    run_stop_invocation_within(invocation, STOP_TIMEOUT).await;
}

pub async fn run_stop_invocation_within(invocation: &Invocation, limit: std::time::Duration) {
    let mut command = command_for(invocation);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Ok(mut child) = command.spawn()
        && tokio::time::timeout(limit, child.wait()).await.is_err()
    {
        let _ = child.kill().await;
    }
}

fn snapshot(tail: &Mutex<VecDeque<String>>) -> Vec<String> {
    tail.lock()
        .map(|lines| lines.iter().cloned().collect())
        .unwrap_or_default()
}

pub async fn run(
    plan: RunPlan,
    format: OutputFormat,
    events: mpsc::UnboundedSender<RunUpdate>,
    stop: oneshot::Receiver<()>,
) -> RunOutcome {
    let cleanup = plan.cleanup.clone();
    let outcome = run_plan(plan, format, events, stop).await;
    for path in cleanup {
        let _ = std::fs::remove_file(path);
    }
    outcome
}

async fn run_plan(
    plan: RunPlan,
    format: OutputFormat,
    events: mpsc::UnboundedSender<RunUpdate>,
    mut stop: oneshot::Receiver<()>,
) -> RunOutcome {
    let mut command = command_for(&plan.run);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return failed(
                format!("cannot start {}: {error}", plan.run.program),
                Vec::new(),
                None,
            );
        }
    };
    if let Some(process_id) = child.id() {
        let _ = events.send(RunUpdate::Started(process_id));
    }
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return failed(
            "cannot attach to the process pipes".to_string(),
            Vec::new(),
            None,
        );
    };

    let prompt = plan.run.stdin.clone();
    let stdin_task = tokio::spawn(async move {
        let mut stdin = stdin;
        if let Some(prompt) = prompt {
            let _ = stdin.write_all(prompt.as_bytes()).await;
        }
        let _ = stdin.shutdown().await;
    });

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

    let mut parser = OutputParser::new(format);
    let mut final_text: Option<String> = None;
    let mut failure_message: Option<String> = None;
    let mut stdout_lines = BufReader::new(stdout).lines();
    let mut stop_armed = true;

    let mut handle_events = |parsed: Vec<RunEvent>| {
        for event in parsed {
            match &event {
                RunEvent::Final(text) => final_text = Some(text.clone()),
                RunEvent::Failed(message) => failure_message = Some(message.clone()),
                _ => {}
            }
            let _ = events.send(RunUpdate::Event(event));
        }
    };

    loop {
        tokio::select! {
            stop_result = &mut stop, if stop_armed => {
                if stop_result.is_ok() {
                    if let Some(process_id) = child.id() {
                        run_stop_invocation(&kill_tree(process_id)).await;
                    }
                    let _ = child.kill().await;
                    if let Some(stop_invocation) = &plan.stop {
                        run_stop_invocation(stop_invocation).await;
                    }
                    stdin_task.abort();
                    stderr_task.abort();
                    return RunOutcome { status: RunStatus::Stopped, exit_code: None };
                }
                stop_armed = false;
            }
            line = stdout_lines.next_line() => match line {
                Ok(Some(line)) => handle_events(parser.feed(&line)),
                Err(error) if error.kind() == std::io::ErrorKind::InvalidData => continue,
                _ => break,
            }
        }
    }
    handle_events(parser.finish());

    let exit_code = child.wait().await.ok().and_then(|status| status.code());
    let _ = stdin_task.await;
    let _ = stderr_task.await;
    let tail = snapshot(&stderr_tail);

    match (exit_code, final_text) {
        (Some(0), Some(final_text)) => RunOutcome {
            status: RunStatus::Completed { final_text },
            exit_code,
        },
        _ => {
            let message = failure_message
                .or_else(|| tail.last().cloned())
                .unwrap_or_else(|| match exit_code {
                    Some(code) => format!("exited with code {code}"),
                    None => "exited without a result".to_string(),
                });
            failed(message, tail, exit_code)
        }
    }
}

fn first_line(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

pub async fn probe(invocation: &Invocation) -> Result<String, String> {
    let mut command = command_for(invocation);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command
        .spawn()
        .map_err(|error| format!("cannot start {}: {error}", invocation.program))?;
    let output = tokio::time::timeout(PROBE_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| "no answer within 10 seconds".to_string())?
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(first_line(&output.stdout)
            .or_else(|| first_line(&output.stderr))
            .unwrap_or_default());
    }
    Err(first_line(&output.stderr)
        .or_else(|| first_line(&output.stdout))
        .unwrap_or_else(|| match output.status.code() {
            Some(code) => format!("exited with code {code}"),
            None => "exited without a result".to_string(),
        }))
}
