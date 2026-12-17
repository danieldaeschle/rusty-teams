use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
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
    Started {
        process_id: u32,
        /// Tells the process from a later one with the same id ([`crate::ProcessMark`]).
        identity: Option<String>,
    },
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
    /// The agent may still run inside its WSL distro: the stop that ends it there failed. The run
    /// must not be taken as over for anything that needs its session or working directory.
    pub stop_unconfirmed: bool,
}

pub(crate) fn command_for(invocation: &Invocation) -> Command {
    #[cfg(test)]
    if let Some(redirected) = crate::panel_session::wsl_teardown_tests::redirected(invocation) {
        return command_for(&redirected);
    }
    let program = crate::catalog::resolve_program(&invocation.program)
        .unwrap_or_else(|| PathBuf::from(&invocation.program));
    let mut command = Command::new(program);
    command.args(&invocation.args);
    if let Some(cwd) = &invocation.cwd {
        if [crate::ANSWER_WORKING_DIR, crate::BUILD_WORKING_DIR]
            .iter()
            .any(|own| cwd.ends_with(own.trim_start_matches("~/")))
        {
            let _ = std::fs::create_dir_all(cwd);
        }
        command.current_dir(cwd);
    }
    prepend_user_bin(&mut command);
    // The graphics drivers the app leaves out for itself (`app_base::linux_gpu`).
    #[cfg(target_os = "linux")]
    if std::env::var("VK_LOADER_DRIVERS_DISABLE")
        .is_ok_and(|value| value.ends_with("rusty-teams-sleeping-gpu"))
    {
        command.env_remove("VK_LOADER_DRIVERS_DISABLE");
    }
    command.kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    // Its own process group, so a stop can end what the agent started too (`kill_process_group`).
    #[cfg(unix)]
    command.process_group(0);
    command
}

pub(crate) async fn announce_start(child: &Child, events: &mpsc::UnboundedSender<RunUpdate>) {
    if let Some(process_id) = child.id() {
        let identity = process_identity(child).await;
        let _ = events.send(RunUpdate::Started {
            process_id,
            identity,
        });
    }
}

/// When the system says `child` started: no later process with its id has the same.
#[cfg(windows)]
pub(crate) async fn process_identity(child: &Child) -> Option<String> {
    use windows::Win32::Foundation::{FILETIME, HANDLE};
    use windows::Win32::System::Threading::GetProcessTimes;

    let handle = HANDLE(child.raw_handle()?);
    let mut created = FILETIME::default();
    let (mut exited, mut kernel, mut user) = (created, created, created);
    // SAFETY: `child` owns the handle and outlives the call, which only fills the four times.
    unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) }.ok()?;
    let ticks = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    Some(ticks.to_string())
}

/// When the system says `child` started: no later process with its id has the same.
#[cfg(unix)]
pub(crate) async fn process_identity(child: &Child) -> Option<String> {
    let script = format!(
        r#"{}; identity "$1""#,
        crate::invocation::PROCESS_IDENTITY_FUNCTION
    );
    let output = Command::new("sh")
        .args(["-c", &script, "sh", &child.id()?.to_string()])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(std::time::Duration::from_secs(5), output)
        .await
        .ok()?
        .ok()?;
    first_line(&output.stdout)
}

/// Kills the process group `process_id` leads: every command from [`command_for`] leads its own.
/// Call it before the leader is reaped, so the id cannot have been reused.
#[cfg(unix)]
pub(crate) async fn kill_process_group(process_id: u32) {
    let invocation = Invocation {
        program: "sh".to_string(),
        args: [
            "-c",
            r#"kill -s KILL -- "-$1" 2>/dev/null; true"#,
            "sh",
            &process_id.to_string(),
        ]
        .map(String::from)
        .to_vec(),
        cwd: None,
        stdin: None,
    };
    run_stop_invocation_within(&invocation, std::time::Duration::from_secs(5)).await;
}

fn prepend_user_bin(command: &mut Command) {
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

#[cfg(windows)]
fn taskkill_tree(process_id: u32) -> Invocation {
    Invocation {
        program: "taskkill".to_string(),
        args: ["/PID", &process_id.to_string(), "/T", "/F"]
            .map(String::from)
            .to_vec(),
        cwd: None,
        stdin: None,
    }
}

fn failed(message: String, stderr_tail: Vec<String>, exit_code: Option<i32>) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Failed {
            message,
            stderr_tail,
        },
        exit_code,
        stop_unconfirmed: false,
    }
}

/// Runs a stop helper. True when it started and exited successfully within the time limit.
pub async fn run_stop_invocation(invocation: &Invocation) -> bool {
    run_stop_invocation_within(invocation, STOP_TIMEOUT).await
}

pub async fn run_stop_invocation_within(
    invocation: &Invocation,
    limit: std::time::Duration,
) -> bool {
    let mut command = command_for(invocation);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    match tokio::time::timeout(limit, child.wait()).await {
        Ok(Ok(status)) => status.success(),
        Ok(Err(_)) => false,
        Err(_) => {
            let _ = child.kill().await;
            false
        }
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
    let outcome = if format == OutputFormat::Acp {
        crate::panel_session::acp::run_oneshot_action(plan, events, stop).await
    } else {
        run_plan(plan, format, events, stop).await
    };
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
    announce_start(&child, &events).await;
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
                    #[cfg(windows)]
                    if let Some(process_id) = child.id() {
                        run_stop_invocation(&taskkill_tree(process_id)).await;
                    }
                    #[cfg(unix)]
                    if let Some(process_id) = child.id() {
                        kill_process_group(process_id).await;
                    }
                    let _ = child.kill().await;
                    let stopped =
                        crate::panel_session::lifecycle::stop_in_distro(plan.stop.as_ref(), &[]).await;
                    stdin_task.abort();
                    stderr_task.abort();
                    return RunOutcome {
                        status: RunStatus::Stopped,
                        exit_code: None,
                        stop_unconfirmed: !stopped,
                    };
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
            stop_unconfirmed: false,
        },
        _ => {
            let message = failure_message
                .or_else(|| tail.last().cloned())
                .unwrap_or_else(|| match exit_code {
                    Some(code) => format!("exited with code {code}"),
                    None => "exited without a result".to_string(),
                });
            // The launcher may have ended without the agent it started in the distro.
            let stopped = crate::panel_session::lifecycle::stop_in_distro(plan.stop.as_ref(), &[]);
            RunOutcome {
                stop_unconfirmed: !stopped.await,
                ..failed(message, tail, exit_code)
            }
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
