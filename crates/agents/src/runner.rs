use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

use crate::invocation::{Invocation, RunPlan};
use crate::panel_session::lifecycle::{end_tree, stop_in_distro};
use crate::panel_session::{
    MAX_STDERR_LINE_BYTES, PanelProcess, TurnReader, in_panel_session, kill_child_process,
    read_bounded_line_with_limit,
};
use crate::parse::{OutputParser, RunEvent};
use crate::process_tree::ProcessTree;
use crate::profile::OutputFormat;
use crate::saved_process::LeftRunning;

const STDERR_TAIL_LINES: usize = 20;
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const STOP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
/// How long what an agent started may keep its output open once the agent itself is gone.
const OUTPUT_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunUpdate {
    Event(RunEvent),
    Started {
        process_id: u32,
        /// Tells the process from a later one with the same id ([`crate::ProcessMark`]). `None`
        /// in the first report: a second one brings it, unless the system cannot tell it.
        identity: Option<String>,
    },
    /// An ACP agent loaded or opened its session and took up the prompt: it answered
    /// `session/prompt` without an error, or reported work on it, asked a permission for it or
    /// asked for the client's files or terminals first. Sent at most once, and not for a prompt
    /// that was only written. A command has the prompt once it started.
    PromptSent,
    /// The stop of the process failed: what it left, for the next one
    /// ([`crate::ProcessStop::after`]). Sent before an outcome with `stop_unconfirmed`.
    StopFailed(LeftRunning),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunOutcome {
    pub status: RunStatus,
    pub exit_code: Option<i32>,
    /// The agent may still run inside its WSL distro: the stop that ends it there failed. The run
    /// must not be taken as over for anything that needs its session or working directory.
    pub stop_unconfirmed: bool,
}

/// The Windows creation flags of every agent process: `CREATE_NO_WINDOW`. `ProcessTree::spawn`
/// adds `CREATE_SUSPENDED` to these, since setting flags replaces them.
#[cfg(windows)]
pub(crate) const CREATION_FLAGS: u32 = 0x0800_0000;

pub(crate) fn command_for(invocation: &Invocation) -> Command {
    #[cfg(test)]
    if let Some(redirected) = crate::panel_session::wsl_teardown_tests::redirected(invocation) {
        return command_for(&redirected);
    }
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
    command.creation_flags(CREATION_FLAGS);
    // Its own process group, so a stop can end what the agent started too (`kill_process_group`).
    #[cfg(unix)]
    command.process_group(0);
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

/// Reports the process id at once, then again with the identity once the system tells it: that
/// can take seconds, and an app that ends meanwhile must still have saved what the agent is.
pub(crate) async fn announce_start(child: &Child, events: &mpsc::UnboundedSender<RunUpdate>) {
    let Some(process_id) = child.id() else {
        return;
    };
    let _ = events.send(RunUpdate::Started {
        process_id,
        identity: None,
    });
    if let Some(identity) = process_identity(child).await {
        let _ = events.send(RunUpdate::Started {
            process_id,
            identity: Some(identity),
        });
    }
}

/// Reports what a stop that was not confirmed left of `tree`. `None`: that is not known any more.
pub(crate) fn report_left(tree: Option<&ProcessTree>, events: &mpsc::UnboundedSender<RunUpdate>) {
    let left = tree.map_or_else(
        || LeftRunning::unseen(std::time::SystemTime::now()),
        ProcessTree::left,
    );
    let _ = events.send(RunUpdate::StopFailed(left));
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
        env: Vec::new(),
    };
    run_stop_invocation_within(&invocation, std::time::Duration::from_secs(5)).await;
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

/// How the process of a run came to its end.
enum Ended {
    Exited(Option<i32>),
    Stopped,
    /// Its output cannot be read any further, so its result will never be known.
    Unreadable(String),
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
    // What the run starts, for its end. In the chat panel the next question may use the same
    // session and folder, so nothing may be left then. A message action that succeeded may leave
    // something running on purpose; Stop ends everything for both.
    let (mut child, tree) = match ProcessTree::spawn(&mut command, in_panel_session()) {
        Ok(started) => started,
        Err(error) => {
            return failed(
                format!("cannot start {}: {error}", plan.run.program),
                Vec::new(),
                None,
            );
        }
    };
    // Together, and recorded first: both ask the system for the identity, which can take seconds,
    // and an app that ends meanwhile must have saved that the agent runs.
    let (process, ()) = tokio::join!(
        PanelProcess::started(&child, &plan.run),
        announce_start(&child, &events),
    );
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return failed(
            "cannot attach to the process pipes".to_string(),
            Vec::new(),
            None,
        );
    };

    // Stopped while the start was recorded: the agent must not get its question then.
    let asked = stop.try_recv();
    let stopped_at_start = asked.is_ok();
    let mut stop_armed = asked == Err(oneshot::error::TryRecvError::Empty);

    let prompt = plan.run.stdin.clone();
    let stdin_task = tokio::spawn(async move {
        let mut stdin = stdin;
        if stopped_at_start {
            // Open until the agent is gone: it could take the end of its input for a question.
            std::future::pending::<()>().await;
        }
        if let Some(prompt) = prompt {
            let _ = stdin.write_all(prompt.as_bytes()).await;
        }
        let _ = stdin.shutdown().await;
    });

    let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
    let mut stderr_task = {
        let stderr_tail = Arc::clone(&stderr_tail);
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            let mut line_buf = Vec::new();
            while let Ok(Some(line)) =
                read_bounded_line_with_limit(&mut reader, &mut line_buf, MAX_STDERR_LINE_BYTES)
                    .await
            {
                if let Ok(mut tail) = stderr_tail.lock() {
                    if tail.len() == STDERR_TAIL_LINES {
                        tail.pop_front();
                    }
                    tail.push_back(line);
                }
            }
        })
    };

    let mut parser = OutputParser::new(format);
    if in_panel_session() {
        parser = parser.with_whole_text();
    }
    let mut final_text: Option<String> = None;
    let mut failure_message: Option<String> = None;
    let mut stdout = BufReader::new(stdout);
    let mut line_buf = Vec::new();
    let mut turn = TurnReader::default();

    let mut session_reported = false;
    let mut handle_events = |parsed: Vec<RunEvent>| {
        for event in parsed {
            match &event {
                // One run is one session. Each report is saved, so repeating it costs the reader.
                RunEvent::SessionId(_) if std::mem::replace(&mut session_reported, true) => {
                    continue;
                }
                RunEvent::Final(text) => final_text = Some(text.clone()),
                RunEvent::Failed(message) => failure_message = Some(message.clone()),
                _ => {}
            }
            let _ = events.send(RunUpdate::Event(event));
        }
    };

    // An agent can close its output and go on working: Stop counts until the process is gone.
    // It can also go and leave a process behind that keeps the output open.
    let mut reading = true;
    let mut exited = None;
    // False when the end of the agent's own process could not be seen.
    let mut gone = true;
    let drained = tokio::time::sleep(OUTPUT_GRACE);
    tokio::pin!(drained);
    let mut ended = loop {
        if stopped_at_start {
            break Ended::Stopped;
        }
        tokio::select! {
            stop_result = &mut stop, if stop_armed => {
                if stop_result.is_ok() {
                    break Ended::Stopped;
                }
                stop_armed = false;
            }
            line = turn.next_answer_line(&mut stdout, &mut line_buf), if reading => match line {
                Ok(Some(line)) => handle_events(parser.feed(&line)),
                Ok(None) => reading = false,
                Err(error) => break Ended::Unreadable(error.to_string()),
            },
            status = child.wait(), if exited.is_none() => {
                gone = status.is_ok();
                exited = Some(status.ok().and_then(|status| status.code()));
                drained.as_mut().reset(tokio::time::Instant::now() + OUTPUT_GRACE);
            }
            () = &mut drained, if exited.is_some() => {
                let unfinished = String::from_utf8_lossy(&line_buf);
                if !unfinished.is_empty() {
                    // Counted like a line that was read to its end.
                    if let Err(error) = turn.count(unfinished.len()) {
                        break Ended::Unreadable(error.to_string());
                    }
                    handle_events(parser.feed(&unfinished));
                }
                line_buf.clear();
                reading = false;
            }
        }
        if let Some(exit_code) = exited
            && !reading
        {
            break Ended::Exited(exit_code);
        }
    };
    if matches!(ended, Ended::Exited(_)) {
        // Something the agent left running may hold its pipes: what it has to say is not waited
        // for long. Stop counts meanwhile, and ends that too.
        stdin_task.abort();
        let mut drained = std::pin::pin!(tokio::time::timeout(OUTPUT_GRACE, &mut stderr_task));
        loop {
            tokio::select! {
                stop_result = &mut stop, if stop_armed => {
                    if stop_result.is_ok() {
                        ended = Ended::Stopped;
                        break;
                    }
                    stop_armed = false;
                }
                _ = &mut drained => break,
            }
        }
    }
    let exit_code = match ended {
        Ended::Exited(exit_code) => exit_code,
        Ended::Stopped | Ended::Unreadable(_) => {
            // An answer often comes without a line break: what was read of it counts.
            handle_events(parser.feed_unfinished(&line_buf));
            let gone = kill_child_process(&mut child).await;
            // Also when the agent itself is gone already and only left something that keeps its
            // output open: its id is no longer known then, its tree still is.
            let tree_ended = end_tree(Some(&tree), &[]).await;
            let stopped = stop_in_distro(plan.stop.as_ref(), &[]).await && tree_ended && gone;
            process.ended(stopped);
            if !stopped {
                report_left(Some(&tree), &events);
            }
            stdin_task.abort();
            stderr_task.abort();
            return RunOutcome {
                stop_unconfirmed: !stopped,
                ..match ended {
                    Ended::Unreadable(message) => failed(message, snapshot(&stderr_tail), None),
                    _ => RunOutcome {
                        status: RunStatus::Stopped,
                        exit_code: None,
                        stop_unconfirmed: false,
                    },
                }
            };
        }
    };
    handle_events(parser.finish());

    stderr_task.abort();
    let tail = snapshot(&stderr_tail);

    match (exit_code, final_text) {
        (Some(0), Some(final_text)) => {
            // What a message action left running on purpose (a server it built) stays. In the chat
            // panel the next question may use the same session, so nothing of this one may.
            let stopped = !in_panel_session() || {
                let tree_ended = end_tree(Some(&tree), &[]).await;
                stop_in_distro(plan.stop.as_ref(), &[]).await && tree_ended && gone
            };
            process.ended(stopped);
            if !stopped {
                report_left(Some(&tree), &events);
            }
            RunOutcome {
                status: RunStatus::Completed { final_text },
                exit_code,
                stop_unconfirmed: !stopped,
            }
        }
        _ => {
            let message = failure_message
                .or_else(|| tail.last().cloned())
                .unwrap_or_else(|| match exit_code {
                    Some(code) => format!("exited with code {code}"),
                    None => "exited without a result".to_string(),
                });
            // Only a message action that succeeded may leave something running: a failed run ends
            // what it started, also outside the panel. The launcher may also have ended without the
            // agent it started in the distro.
            let tree_ended = end_tree(Some(&tree), &[]).await && gone;
            let stopped = stop_in_distro(plan.stop.as_ref(), &[]).await && tree_ended;
            process.ended(stopped);
            if !stopped {
                report_left(Some(&tree), &events);
            }
            RunOutcome {
                stop_unconfirmed: !stopped,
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
