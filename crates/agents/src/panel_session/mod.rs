pub(crate) mod acp;
mod claude;
mod codex;
mod jsonrpc;
pub(crate) mod lifecycle;
mod oneshot;
pub mod policy;
#[cfg(test)]
pub(crate) mod wsl_teardown_tests;

use std::collections::HashSet;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdout};
use tokio::sync::{mpsc, oneshot as tokio_oneshot};

use crate::invocation::{
    Invocation, McpEndpoint, ProcessMark, WSL_PROGRAM, expand_home, kill_process_started_since,
    new_wsl_marker, supports_resume, tracked_stop_invocation, wsl_launch_of, wsl_prefix,
    wsl_tracked_launch_args,
};
use crate::profile::{AgentBackend, AgentProfile, Environment, OutputFormat};
use crate::runner::{command_for, process_identity};
use crate::saved_process::ProcessStop;
use crate::template::split_command;

pub(crate) const STDERR_TAIL_LINES: usize = 20;
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
/// How much an agent may send for one question, of every kind: far more than any answer, and what
/// keeps one that never stops talking from filling the memory.
pub(crate) const MAX_TURN_BYTES: usize = 64 * 1024 * 1024;
const WSL_CWD_TIMEOUT: Duration = Duration::from_secs(5);
/// Prints its mark, then the directory and one line end, as `pwd` does, also when it cannot be
/// entered. A login shell can print something of its own before that (a greeting in `.profile`).
const WSL_RESOLVE_CWD_SCRIPT: &str = r#"printf "%s" "rusty-teams-folder:"; case "$1" in "~"*) d="$HOME${1#\~}";; *) d="$1";; esac; mkdir -p "$d" 2>/dev/null; cd "$d" 2>/dev/null && pwd || printf "%s\n" "$d""#;
const WSL_CWD_MARK: &[u8] = b"rusty-teams-folder:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelProtocol {
    ClaudeStreamJson,
    CodexAppServer,
    Acp,
    CliOneShot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelModelOption {
    /// Wire/CLI model identifier (e.g. `"opus"`, `"gpt-6.3-astra"`, `"gpt-4o"`).
    pub id: String,
    /// Human-friendly display name (e.g. `"Opus 5.5"`, `"GPT-6.3-Astra"`).
    pub label: String,
    /// True when the agent reports this model as its default.
    pub is_default: bool,
}

/// What an agent started only for Settings' Test or for model discovery answered, and whether it
/// was confirmed stopped. No panel actor keeps such an agent's unconfirmed stop, so the caller
/// warns that it may still be running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeOutcome<T> {
    pub result: Result<T, String>,
    /// The agent, or what it left in its WSL distro or on the host, may still be running. An
    /// answer it gave stands beside this.
    pub stop_unconfirmed: bool,
}

impl<T> ProbeOutcome<T> {
    /// No agent process was started, or none is left that could still run.
    pub fn stopped(result: Result<T, String>) -> Self {
        Self {
            result,
            stop_unconfirmed: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelSessionConfig {
    pub profile: AgentProfile,
    pub working_dir: String,
    pub system_prompt: String,
    pub resume_session_id: Option<String>,
    pub model_override: Option<String>,
    pub mcp: Option<McpEndpoint>,
    pub mcp_config_directory: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelSessionEvent {
    SessionReady(String),
    /// Emitted when a persisted session could not be resumed and the agent started fresh.
    SessionReset,
    Step(String),
    TextDelta(String),
    TurnCompleted {
        final_text: String,
    },
    TurnInterrupted,
    TurnFailed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelTurnOutcome {
    Completed {
        final_text: String,
        session_id: Option<String>,
    },
    Interrupted {
        partial_text: String,
        session_id: Option<String>,
    },
    Failed {
        message: String,
        session_id: Option<String>,
    },
}

impl PanelTurnOutcome {
    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::Completed { session_id, .. }
            | Self::Interrupted { session_id, .. }
            | Self::Failed { session_id, .. } => session_id.as_deref(),
        }
    }

    /// The same outcome, reporting `session` as the one to resume.
    pub(crate) fn with_session(mut self, session: Option<String>) -> Self {
        match &mut self {
            Self::Completed { session_id, .. }
            | Self::Interrupted { session_id, .. }
            | Self::Failed { session_id, .. } => *session_id = session,
        }
        self
    }

    /// A turn the user stopped. The session is filled in when the turn is settled.
    pub(crate) fn interrupted(partial_text: String) -> Self {
        Self::Interrupted {
            partial_text,
            session_id: None,
        }
    }
}

/// An agent process of the chat panel, as a later start of the app needs it: if this one ends
/// without stopping the agent, the next one does that before it opens the session again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelProcess {
    process_id: Option<u32>,
    identity: Option<String>,
    /// The distro and tag of a WSL launch, whose process id here is only the launcher's.
    wsl: Option<(Environment, String)>,
    /// When it was started. `None` in a record of an earlier version.
    #[serde(default)]
    started_at: Option<SystemTime>,
}

impl PanelProcess {
    /// Records a process the session actor of this task started. Outside one nothing is recorded:
    /// message actions save their own.
    pub(crate) async fn started(child: &Child, invocation: &Invocation) -> Self {
        if !in_panel_session() {
            return Self::default();
        }
        let mut process = Self {
            process_id: child.id(),
            identity: None,
            wsl: wsl_launch_of(invocation),
            started_at: Some(SystemTime::now()),
        };
        // Before the identity, which can take seconds: an app that ends meanwhile must still have
        // saved that the agent runs.
        let _ = ACTOR_PROCESSES
            .try_with(|running| running.send_modify(|all| all.push(process.clone())));
        if process.wsl.is_none()
            && let Some(identity) = process_identity(child).await
        {
            let unidentified = process.clone();
            process.identity = Some(identity);
            let _ = ACTOR_PROCESSES.try_with(|running| {
                running.send_modify(|all| {
                    if let Some(known) = all.iter_mut().find(|known| **known == unidentified) {
                        known.clone_from(&process);
                    }
                });
            });
        }
        process
    }

    /// The process is over. It stays recorded when that could not be confirmed.
    pub(crate) fn ended(&self, confirmed: bool) {
        if confirmed {
            let _ = ACTOR_PROCESSES
                .try_with(|running| running.send_modify(|all| all.retain(|known| known != self)));
        }
    }

    /// The command that ends the process, and only it, whatever became of its id.
    pub fn stop(&self) -> Option<ProcessStop> {
        if let Some((environment, marker)) = &self.wsl {
            return Some(ProcessStop::Helper(tracked_stop_invocation(
                environment,
                marker,
            )));
        }
        let mark = self
            .identity
            .as_deref()
            .map_or(ProcessMark::Unknown, ProcessMark::Identity);
        let stop = kill_process_started_since(self.process_id?, mark, None)?;
        Some(match self.started_at {
            Some(at) => stop.launched(at),
            None => stop,
        })
    }
}

/// True in the task of a chat panel session.
pub(crate) fn in_panel_session() -> bool {
    ACTOR_PROCESSES.try_with(|_| ()).is_ok()
}

type ActorProcesses = Arc<tokio::sync::watch::Sender<Vec<PanelProcess>>>;

/// What a session actor could not confirm stopped (the WSL stop helper failed or timed out).
#[derive(Debug, Default)]
struct UnconfirmedStops {
    /// The native sessions such a process may still hold. They must not be reopened.
    sessions: HashSet<String>,
    /// A process that had no known session yet (stopped while it was starting a fresh one).
    unnamed: bool,
}

type SharedUnconfirmedStops = Arc<Mutex<UnconfirmedStops>>;

tokio::task_local! {
    static STOP_UNCONFIRMED: SharedUnconfirmedStops;
    static ACTOR_PROCESSES: ActorProcesses;
}

/// Records, for the actor running this task, that a process which may hold `sessions` (none when
/// it had no known session yet) may still run.
pub(crate) fn note_stop_unconfirmed(sessions: &[&str]) {
    let _ = STOP_UNCONFIRMED.try_with(|stops| {
        if let Ok(mut stops) = stops.lock() {
            stops.unnamed |= sessions.is_empty();
            stops
                .sessions
                .extend(sessions.iter().map(|session| (*session).to_owned()));
        }
    });
}

/// True when this actor could not confirm that a process of `session_id` stopped.
pub(crate) fn stop_unconfirmed(session_id: &str) -> bool {
    STOP_UNCONFIRMED
        .try_with(|stops| {
            stops
                .lock()
                .is_ok_and(|stops| stops.sessions.contains(session_id))
        })
        .unwrap_or(false)
}

pub(crate) enum SessionCommand {
    Ask {
        /// Prompt to send when continuing an established or resumed session.
        prompt: String,
        /// Full context prompt (chat snapshot + prior turns + question) used whenever
        /// the session starts fresh or falls back from a failed resume/load.
        fresh_prompt: String,
        events: mpsc::UnboundedSender<PanelSessionEvent>,
        done: tokio_oneshot::Sender<PanelTurnOutcome>,
        /// Set by a Stop the caller saw before the actor took the question. An `Interrupt` sent
        /// while the actor was still idle is dropped, so the actor checks this before sending.
        cancel: Arc<AtomicBool>,
    },
    Interrupt,
    Shutdown,
}

/// Cloneable handle that interrupts the currently running turn without tearing down the session.
#[derive(Clone)]
pub struct PanelInterruptHandle {
    commands: mpsc::UnboundedSender<SessionCommand>,
    closed: tokio::sync::watch::Receiver<bool>,
    abort: tokio::task::AbortHandle,
    stop_unconfirmed: SharedUnconfirmedStops,
    processes: ActorProcesses,
    shutting_down: Arc<AtomicBool>,
}

impl PanelInterruptHandle {
    /// The agent processes of the session that run now, or may: one leaves the list only once it
    /// is confirmed gone.
    pub fn processes(&self) -> tokio::sync::watch::Receiver<Vec<PanelProcess>> {
        self.processes.subscribe()
    }

    pub fn interrupt(&self) {
        let _ = self.commands.send(SessionCommand::Interrupt);
    }

    /// Queues an orderly shutdown. It returns at once: use [`Self::shutdown_and_wait`] when the
    /// caller must know the agent process is gone (before reusing its session elsewhere).
    pub fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        let _ = self.commands.send(SessionCommand::Shutdown);
    }

    /// True once a shutdown was queued (by any holder of the session): the actor is going away,
    /// and its process may still hold its native session until [`Self::is_closed`].
    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }

    /// True when both handles drive the same session actor.
    pub fn same_session(&self, other: &Self) -> bool {
        self.commands.same_channel(&other.commands)
    }

    /// True once the actor finished its own teardown. False while it runs, and also after it was
    /// aborted or panicked: then its process-tree kill and stop helper may not have run. False too
    /// when it could not confirm the stop of a process that had no session id yet, which
    /// [`Self::unconfirmed_sessions`] cannot name.
    pub fn finished_cleanly(&self) -> bool {
        *self.closed.borrow()
            && self
                .stop_unconfirmed
                .lock()
                .is_ok_and(|stops| !stops.unnamed)
    }

    /// Native sessions whose agent process this actor could not confirm stopped.
    pub fn unconfirmed_sessions(&self) -> Vec<String> {
        self.stop_unconfirmed
            .lock()
            .map(|stops| stops.sessions.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// True once the session actor has finished, so its agent process has been reaped.
    pub fn is_closed(&self) -> bool {
        *self.closed.borrow() || self.closed.has_changed().is_err()
    }

    /// Queues a shutdown and waits until the actor has finished its own teardown. If the actor is
    /// still busy after `grace` (for example stuck on a wedged write), its task is aborted: that
    /// drops the child process handle, which kills the process, without going through the
    /// actor's command queue. Must run inside the Tokio runtime.
    ///
    /// Returns true when the actor finished its own teardown and confirmed every process stopped.
    /// False after an abort (by this or another caller), which skips the process-tree kill and the
    /// stop helper, or when a WSL stop helper failed, whether or not the agent had a session yet
    /// ([`Self::unconfirmed_sessions`] names the known ones). Claude, Codex and ACP agents in WSL
    /// have a stop helper that ends the agent inside the distro; for other agents a clean finish
    /// means the launcher process was killed.
    pub async fn shutdown_and_wait(&self, grace: Duration) -> bool {
        self.shutdown();
        if tokio::time::timeout(grace, self.wait_closed())
            .await
            .is_err()
        {
            self.abort.abort();
            let _ = tokio::time::timeout(Duration::from_secs(2), self.wait_closed()).await;
        }
        self.finished_cleanly() && self.unconfirmed_sessions().is_empty()
    }

    /// Resolves when the actor has finished (or was aborted).
    pub async fn wait_closed(&self) {
        let mut closed = self.closed.clone();
        // An error means the sender was dropped: the actor task ended or was aborted.
        let _ = closed.wait_for(|closed| *closed).await;
    }
}

/// A long-lived, protocol-native CLI agent session backing one chat Agents panel conversation.
pub struct PanelSession {
    protocol: PanelProtocol,
    stateful: bool,
    commands: mpsc::UnboundedSender<SessionCommand>,
    session_id: Option<String>,
    closed: tokio::sync::watch::Receiver<bool>,
    stop_unconfirmed: SharedUnconfirmedStops,
    processes: ActorProcesses,
    shutting_down: Arc<AtomicBool>,
    _task: tokio::task::JoinHandle<()>,
}

impl PanelSession {
    /// Spawns the session actor on the current Tokio runtime.
    pub fn start(mut config: PanelSessionConfig) -> Self {
        config.profile = config.profile.in_one_distro();
        let protocol = detect_panel_protocol(&config.profile);
        let stateful = match protocol {
            PanelProtocol::ClaudeStreamJson
            | PanelProtocol::CodexAppServer
            | PanelProtocol::Acp => true,
            PanelProtocol::CliOneShot => supports_resume(&config.profile),
        };
        let session_id = config.resume_session_id.clone();
        let (commands_tx, commands_rx) = mpsc::unbounded_channel();
        let (closed_tx, closed_rx) = tokio::sync::watch::channel(false);
        let stop_unconfirmed = SharedUnconfirmedStops::default();
        let actor_flag = Arc::clone(&stop_unconfirmed);
        let processes = ActorProcesses::new(tokio::sync::watch::Sender::new(Vec::new()));
        let actor_processes = Arc::clone(&processes);
        let task = tokio::spawn(async move {
            let actor = STOP_UNCONFIRMED.scope(actor_flag, async move {
                match protocol {
                    PanelProtocol::ClaudeStreamJson => claude::run_actor(config, commands_rx).await,
                    PanelProtocol::CodexAppServer => codex::run_actor(config, commands_rx).await,
                    PanelProtocol::Acp => acp::run_actor(config, commands_rx).await,
                    PanelProtocol::CliOneShot => oneshot::run_actor(config, commands_rx).await,
                }
            });
            ACTOR_PROCESSES.scope(actor_processes, actor).await;
            let _ = closed_tx.send(true);
        });
        Self {
            protocol,
            stateful,
            commands: commands_tx,
            session_id,
            closed: closed_rx,
            stop_unconfirmed,
            processes,
            shutting_down: Arc::default(),
            _task: task,
        }
    }

    pub fn protocol(&self) -> PanelProtocol {
        self.protocol
    }

    /// True when the underlying agent maintains conversation state across turns on its own.
    pub fn is_stateful(&self) -> bool {
        self.stateful
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    pub fn interrupt_handle(&self) -> PanelInterruptHandle {
        PanelInterruptHandle {
            commands: self.commands.clone(),
            closed: self.closed.clone(),
            abort: self._task.abort_handle(),
            stop_unconfirmed: Arc::clone(&self.stop_unconfirmed),
            processes: Arc::clone(&self.processes),
            shutting_down: Arc::clone(&self.shutting_down),
        }
    }

    pub async fn ask(
        &mut self,
        prompt: String,
        fresh_prompt: String,
        events: mpsc::UnboundedSender<PanelSessionEvent>,
    ) -> PanelTurnOutcome {
        self.ask_cancellable(
            prompt,
            fresh_prompt,
            events,
            Arc::new(AtomicBool::new(false)),
        )
        .await
    }

    /// Like [`Self::ask`], and a Stop that sets `cancel` before the actor sends the question
    /// interrupts it even when the `Interrupt` reached the actor first (while it was idle).
    pub async fn ask_cancellable(
        &mut self,
        prompt: String,
        fresh_prompt: String,
        events: mpsc::UnboundedSender<PanelSessionEvent>,
        cancel: Arc<AtomicBool>,
    ) -> PanelTurnOutcome {
        let (done_tx, done_rx) = tokio_oneshot::channel();
        if self
            .commands
            .send(SessionCommand::Ask {
                prompt,
                fresh_prompt,
                events,
                done: done_tx,
                cancel,
            })
            .is_err()
        {
            // What the actor made of its session is not known: none is handed out.
            self.session_id = None;
            return PanelTurnOutcome::Failed {
                message: "the agent session is closed".to_owned(),
                session_id: None,
            };
        }
        match done_rx.await {
            Ok(outcome) => {
                // Without a session, the actor forgot one it could not reopen (or the agent keeps
                // none): do not hand an earlier id out again.
                self.session_id = outcome.session_id().map(str::to_owned);
                outcome
            }
            Err(_) => {
                // The actor may have given the session up just before it ended.
                self.session_id = None;
                PanelTurnOutcome::Failed {
                    message: "the agent session stopped unexpectedly".to_owned(),
                    session_id: None,
                }
            }
        }
    }

    pub fn shutdown(&mut self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        let _ = self.commands.send(SessionCommand::Shutdown);
    }
}

impl Drop for PanelSession {
    fn drop(&mut self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        let _ = self.commands.send(SessionCommand::Shutdown);
    }
}

/// Agents whose `acp` subcommand starts them as an ACP server.
const ACP_SUBCOMMAND_PROGRAMS: [&str; 7] = [
    "agent",
    "cursor-agent",
    "goose",
    "kimi",
    "kiro-cli",
    "opencode",
    "openhands",
];

/// Programs that run the package or program named after them.
const LAUNCHERS: [&str; 10] = [
    "bun",
    "bunx",
    "env",
    "flatpak-spawn",
    "npm",
    "npx",
    "pnpm",
    "pnpx",
    "uvx",
    "yarn",
];
/// Launcher flags that take no separate value token.
const LAUNCHER_FLAGS: [&str; 13] = [
    "--host",
    "-y",
    "--yes",
    "-q",
    "--quiet",
    "--silent",
    "--no-install",
    "--bun",
    "-i",
    "--ignore-environment",
    "dlx",
    "exec",
    "x",
];
/// Launcher flags that consume the following token as their own argument. Those that say where
/// the program comes from (`uvx --from kimi-cli kimi`) are among them: without them the launcher
/// would fetch whatever package has the program's name.
const LAUNCHER_VALUE_FLAGS: [&str; 15] = [
    "--cache",
    "-p",
    "--package",
    "-u",
    "--unset",
    "--env",
    "--directory",
    "--from",
    "--with",
    "--python",
    "--index",
    "--index-url",
    "--default-index",
    "--extra-index-url",
    "--registry",
];

/// Normalizes a binary or package name (stripping path, Windows extension, npm scope/version)
/// into the canonical CLI name (`@openai/codex@latest` -> `"codex"`,
/// `@anthropic-ai/claude-code` -> `"claude"`).
fn normalized_cli_package(token: &str) -> String {
    let lower = token.to_ascii_lowercase();
    let without_version = if let Some(rest) = lower.strip_prefix('@') {
        if let Some((scope, pkg)) = rest.split_once('/') {
            let pkg = pkg.split_once('@').map_or(pkg, |(name, _)| name);
            format!("@{scope}/{pkg}")
        } else {
            lower
        }
    } else {
        // Only the last part of a path can have a version: a folder may be named with an `@`.
        let name = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
        name.split_once('@')
            .map_or(name, |(name, _)| name)
            .to_owned()
    };
    let name = normalized_program(&without_version);
    // The package of an agent whose program has another name.
    match name.as_str() {
        "claude-code" => "claude".to_owned(),
        "gemini-cli" => "gemini".to_owned(),
        "qwen-code" => "qwen".to_owned(),
        "opencode-ai" => "opencode".to_owned(),
        "kimi-cli" => "kimi".to_owned(),
        "openhands-ai" => "openhands".to_owned(),
        _ => name,
    }
}

/// The agents the panel starts in its own way, whatever their command says.
const PANEL_CLIS: [&str; 17] = [
    "agent",
    "agy",
    "claude",
    "codex",
    "copilot",
    "cursor-agent",
    "dsh",
    "gemini",
    "goose",
    "hermes",
    "kimi",
    "kiro",
    "kiro-cli",
    "opencode",
    "openhands",
    "q",
    "qwen",
];

pub(crate) fn is_panel_cli(program: &str) -> bool {
    PANEL_CLIS.contains(&program)
}

pub(crate) use acp::without_unattended_flags;

fn is_launcher_word(token: &str) -> bool {
    let variable = !token.starts_with('-') && token.contains('=');
    // An option the app knows, written with its value (`--from=kimi-cli`).
    let with_value = token
        .split_once('=')
        .is_some_and(|(name, _)| name.starts_with("--") && LAUNCHER_VALUE_FLAGS.contains(&name));
    variable || LAUNCHER_FLAGS.contains(&token) || with_value
}

/// How to read a launcher option the app does not know.
#[derive(Clone, Copy)]
enum UnknownOption {
    Refused,
    Alone,
    WithValue,
}

/// Where the program a launcher runs stands in `tokens`, if that can be told.
fn launcher_target(tokens: &[String], unknown: UnknownOption) -> Option<usize> {
    let mut index = 1;
    while index < tokens.len() {
        let token = &tokens[index];
        if token.contains("{prompt}") {
            return None;
        }
        if token == "--" {
            return (index + 1 < tokens.len()).then_some(index + 1);
        }
        let valued = tokens
            .get(index + 1)
            .is_some_and(|value| !value.starts_with('-'));
        index += if is_launcher_word(token) {
            1
        } else if LAUNCHER_VALUE_FLAGS.contains(&token.as_str()) {
            if !valued {
                return None;
            }
            2
        } else if token.starts_with('-') {
            match unknown {
                UnknownOption::Refused => return None,
                UnknownOption::WithValue if valued && !token.contains('=') => 2,
                UnknownOption::Alone | UnknownOption::WithValue => 1,
            }
        } else {
            return Some(index);
        };
    }
    None
}

/// The program one launcher runs: `(its index, its canonical name)`, or `(0, the first token's
/// name)` when the first token is no launcher or what it runs cannot be told.
///
/// A launcher option the app does not know may or may not take a value, so the program after it
/// cannot be told by its place. Both readings are tried, and one that finds one of [`PANEL_CLIS`],
/// or another launcher that may start one, is believed: such an agent must still be started the
/// panel's way, not as the command says.
fn launched_by(tokens: &[String]) -> (usize, String) {
    let Some(first) = tokens.first() else {
        return (0, String::new());
    };
    let first_norm = normalized_program(first);
    if !LAUNCHERS.contains(&first_norm.as_str()) {
        return (0, first_norm);
    }
    let named = |index: usize| (index, normalized_cli_package(&tokens[index]));
    if let Some(index) = launcher_target(tokens, UnknownOption::Refused) {
        return named(index);
    }
    [UnknownOption::Alone, UnknownOption::WithValue]
        .into_iter()
        .filter_map(|unknown| launcher_target(tokens, unknown))
        .map(named)
        .find(|(_, program)| is_panel_cli(program) || LAUNCHERS.contains(&program.as_str()))
        .unwrap_or((0, first_norm))
}

/// Where each program of the command stands, every one started by the one before it, and the
/// canonical name of the last: `env A=1 npx -y codex` is `[0, 2, 4]` and `codex`. A launcher may
/// start another one, as often as the command likes.
fn launcher_chain(tokens: &[String]) -> (Vec<usize>, String) {
    let mut chain = vec![0];
    let (mut base, mut name) = (0, String::new());
    loop {
        let (index, program) = launched_by(&tokens[base..]);
        if index == 0 {
            if chain.len() == 1 {
                name = program;
            }
            return (chain, name);
        }
        base += index;
        chain.push(base);
        name = program;
        if !LAUNCHERS.contains(&name.as_str()) {
            return (chain, name);
        }
    }
}

/// Unwraps leading package/environment launchers (`npx -y @openai/codex`, `pnpm dlx ...`,
/// `env FOO=1 claude`, `bunx ...`, `yarn dlx ...`, `uvx ...`, also one that starts another) and
/// returns `(index_of_target_program, canonical_program_name)`.
/// If there is no recognized launcher prefix, returns `(0, normalized_program(tokens[0]))`.
/// [`launcher_prefix`] gives what to pass on in front of the program.
pub(crate) fn unwrap_launcher_command(tokens: &[String]) -> (usize, String) {
    let (chain, name) = launcher_chain(tokens);
    (chain.last().copied().unwrap_or(0), name)
}

/// What stands between the first launcher and the program at `program_idx`, and that program: the
/// arguments to start it with again. Only the launchers' own words the app knows are kept, so an
/// option it does not know, and whatever that option takes, never reaches the agent.
pub(crate) fn launcher_prefix(tokens: &[String], program_idx: usize) -> Vec<String> {
    let (chain, _) = launcher_chain(tokens);
    if program_idx == 0 || chain.last() != Some(&program_idx) {
        return Vec::new();
    }
    chain
        .windows(2)
        .flat_map(|step| one_launcher_prefix(&tokens[step[0]..], step[1] - step[0]))
        .collect()
}

fn one_launcher_prefix(tokens: &[String], program_idx: usize) -> Vec<String> {
    let mut kept = Vec::new();
    let mut index = 1;
    while index < program_idx {
        let token = &tokens[index];
        let value = tokens
            .get(index + 1)
            .filter(|value| index + 1 < program_idx && !value.starts_with('-'));
        if is_launcher_word(token) || (token == "--" && index + 1 == program_idx) {
            kept.push(token.clone());
        } else if let Some(value) = value.filter(|_| LAUNCHER_VALUE_FLAGS.contains(&token.as_str()))
        {
            kept.extend([token.clone(), value.clone()]);
            index += 1;
        } else if token.starts_with('-')
            && !token.contains('=')
            && value.is_some_and(|value| !LAUNCHER_FLAGS.contains(&value.as_str()))
        {
            // What follows an option the app does not know may be its value: it goes with it.
            index += 1;
        }
        index += 1;
    }
    if program_idx > 0 {
        kept.extend(tokens.get(program_idx).cloned());
    }
    kept
}

/// Detects the native app-interface protocol for a CLI profile.
pub fn detect_panel_protocol(profile: &AgentProfile) -> PanelProtocol {
    if profile.output == OutputFormat::Acp {
        return PanelProtocol::Acp;
    }
    let tokens = split_command(&profile.command);
    let (program_idx, program) = unwrap_launcher_command(&tokens);
    // Recognized ACP command forms only: the `acp` subcommand of an agent known to have one
    // (`goose acp`) or an `--acp` flag among the program's own options. Any other `acp` token is
    // an argument value (`python acp` runs a script, `python -m acp` a module), and an `--acp`
    // after `--` or after the prompt is text the program receives, so the command stays one-shot.
    // A custom adapter is chosen explicitly with `OutputFormat::Acp`.
    // Kimi answers every request of a one-shot run itself (`--print` implies it), so the panel
    // talks to it over ACP, where the panel is asked.
    if program == "agy"
        || program == "copilot"
        || program == "kimi"
        || (ACP_SUBCOMMAND_PROGRAMS.contains(&program.as_str())
            && tokens
                .get(program_idx + 1)
                .is_some_and(|token| token == "acp"))
        || tokens
            .iter()
            .skip(program_idx + 1)
            .take_while(|token| *token != "--" && !token.contains("{prompt}"))
            .any(|token| token == "--acp")
    {
        return PanelProtocol::Acp;
    }
    if program == "codex" {
        return PanelProtocol::CodexAppServer;
    }
    if profile.output == OutputFormat::ClaudeStreamJson || program == "claude" {
        return PanelProtocol::ClaudeStreamJson;
    }
    PanelProtocol::CliOneShot
}

/// The Codex profile (`-p`/`--profile`) the panel cannot apply. `codex app-server` accepts no
/// profile, on the command line or per thread, so the panel runs without it; the caller tells the
/// user instead of silently using another model or provider than the one the profile names.
///
/// Codex reads its options wherever they stand, also after the prompt, up to a `--`.
pub fn ignored_panel_profile(profile: &AgentProfile) -> Option<String> {
    if !profile.is_command() || detect_panel_protocol(profile) != PanelProtocol::CodexAppServer {
        return None;
    }
    let tokens = split_command(&profile.command);
    let (program_idx, _) = unwrap_launcher_command(&tokens);
    tokens
        .iter()
        .enumerate()
        .skip(program_idx + 1)
        .take_while(|(_, token)| *token != "--")
        .find_map(|(index, token)| {
            let name = match token.as_str() {
                "-p" | "--profile" => tokens.get(index + 1)?.clone(),
                _ => token
                    .strip_prefix("--profile=")
                    .or_else(|| token.strip_prefix("-p="))
                    .or_else(|| {
                        token
                            .strip_prefix("-p")
                            .filter(|rest| !token.starts_with("--") && !rest.is_empty())
                    })?
                    .to_owned(),
            };
            (!name.is_empty() && !name.starts_with('-')).then_some(name)
        })
}

/// The option with which a Codex or Claude Code command picks its model provider. The panel
/// cannot apply it: the chat could go to the provider in the user's own configuration instead, a
/// cloud one say, where the command names a model on this computer or a gateway.
pub fn ignored_panel_provider(profile: &AgentProfile) -> Option<String> {
    if !profile.is_command() {
        return None;
    }
    let protocol = detect_panel_protocol(profile);
    let tokens = split_command(&profile.command);
    let (program_idx, _) = unwrap_launcher_command(&tokens);
    if protocol == PanelProtocol::ClaudeStreamJson {
        // A settings file may name another address (`ANTHROPIC_BASE_URL`), and it may allow
        // tools too, so the panel never passes it on.
        return tokens
            .iter()
            .skip(program_idx + 1)
            .take_while(|token| *token != "--")
            .find(|token| *token == "--settings" || token.starts_with("--settings="))
            .map(|_| "--settings".to_owned());
    }
    if protocol != PanelProtocol::CodexAppServer {
        return None;
    }
    let picks_provider = |setting: &str| {
        let setting = setting.strip_prefix('=').unwrap_or(setting);
        let key = setting.split('=').next().unwrap_or_default();
        key.contains("provider") || key.contains("base_url") || key.trim() == "profile"
    };
    tokens
        .iter()
        .enumerate()
        .skip(program_idx + 1)
        .take_while(|(_, token)| *token != "--")
        .find_map(|(index, token)| {
            let found = match token.as_str() {
                "--oss" | "--local-provider" => true,
                "-c" | "--config" => tokens
                    .get(index + 1)
                    .is_some_and(|next| picks_provider(next)),
                _ => {
                    token.starts_with("--local-provider=")
                        || token
                            .strip_prefix("--config=")
                            .or_else(|| token.strip_prefix("-c="))
                            .or_else(|| {
                                token
                                    .strip_prefix("-c")
                                    .filter(|rest| !token.starts_with("--") && !rest.is_empty())
                            })
                            .is_some_and(picks_provider)
                }
            };
            found.then(|| match token.as_str() {
                "-c" | "--config" => format!("{token} {}", tokens[index + 1]),
                _ => token.clone(),
            })
        })
}

/// True when the profile runs a stateful session (persistent process or `--resume`).
pub fn is_stateful_panel_profile(profile: &AgentProfile) -> bool {
    if !profile.is_command() {
        return false;
    }
    match detect_panel_protocol(profile) {
        PanelProtocol::ClaudeStreamJson | PanelProtocol::CodexAppServer | PanelProtocol::Acp => {
            true
        }
        PanelProtocol::CliOneShot => supports_resume(profile),
    }
}

/// Settings' Test for an ACP agent: a bounded `initialize` handshake with the configured command.
pub async fn probe_acp_agent(profile: &AgentProfile) -> ProbeOutcome<String> {
    acp::probe(profile).await
}

/// Queries the live list of supported models from the agent's native protocol or API.
pub async fn list_panel_models(profile: &AgentProfile) -> ProbeOutcome<Vec<PanelModelOption>> {
    if let AgentBackend::OpenAi { model, .. } | AgentBackend::Anthropic { model, .. } =
        &profile.backend
    {
        // An HTTP request: no process to stop.
        let models = crate::chat::list_models(profile).await.map(|models| {
            models
                .into_iter()
                .map(|id| PanelModelOption {
                    is_default: id == *model,
                    label: id.clone(),
                    id,
                })
                .collect()
        });
        return ProbeOutcome::stopped(models);
    }
    match detect_panel_protocol(profile) {
        PanelProtocol::ClaudeStreamJson => claude::list_models(profile).await,
        PanelProtocol::CodexAppServer => codex::list_models(profile).await,
        PanelProtocol::Acp => acp::list_models(profile).await,
        PanelProtocol::CliOneShot => ProbeOutcome::stopped(Ok(Vec::new())),
    }
}

pub(crate) fn normalized_model_override(model: Option<&str>) -> Option<&str> {
    let trimmed = model?.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("default")
        || trimmed.starts_with('-')
        || trimmed.chars().any(char::is_control)
    {
        None
    } else {
        Some(trimmed)
    }
}

/// How the reply to an agent's own request (a permission or server request) ended during a turn.
pub(crate) enum CallbackWrite {
    Written,
    Failed(String),
    /// Shutdown, or the end of the grace after Stop, came first: the write was abandoned midway,
    /// so the connection must not be used again.
    Abandoned {
        should_exit: bool,
    },
}

/// Writes a reply the agent waits for while still answering Stop and Shutdown, so neither waits
/// behind a stalled pipe. Shutdown, or the end of the interrupt grace, abandons the write. An
/// Interrupt that arrives meanwhile sets `interrupt_requested` and starts the grace: the caller
/// sends the agent's cancel once the reply is written.
pub(crate) async fn race_callback_write<F>(
    write: F,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
    session_id: &str,
    interrupt_requested: &mut bool,
    interrupt_deadline: &mut Option<tokio::time::Instant>,
    grace: Duration,
) -> CallbackWrite
where
    F: std::future::Future<Output = Result<(), String>>,
{
    tokio::pin!(write);
    loop {
        let deadline = *interrupt_deadline;
        let expired = async move {
            match deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            biased;
            command = commands.recv() => match command {
                Some(SessionCommand::Interrupt) => {
                    *interrupt_requested = true;
                    if interrupt_deadline.is_none() {
                        *interrupt_deadline = Some(tokio::time::Instant::now() + grace);
                    }
                }
                Some(SessionCommand::Shutdown) | None => {
                    return CallbackWrite::Abandoned { should_exit: true };
                }
                Some(SessionCommand::Ask { done, .. }) => {
                    let _ = done.send(PanelTurnOutcome::Failed {
                        message: "another question is already running".to_owned(),
                        session_id: Some(session_id.to_owned()),
                    });
                }
            },
            () = expired => return CallbackWrite::Abandoned { should_exit: false },
            result = &mut write => {
                return match result {
                    Ok(()) => CallbackWrite::Written,
                    Err(message) => CallbackWrite::Failed(message),
                };
            }
        }
    }
}

pub(crate) enum PendingCancel {
    None,
    Interrupt,
    Shutdown,
}

/// Drains any queued `Interrupt`/`Shutdown` commands before initializing or submitting a turn.
pub(crate) fn drain_queued_cancel(
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
    session_id: Option<&str>,
) -> PendingCancel {
    let mut state = PendingCancel::None;
    while let Ok(command) = commands.try_recv() {
        match command {
            SessionCommand::Shutdown => state = PendingCancel::Shutdown,
            SessionCommand::Interrupt => {
                if !matches!(state, PendingCancel::Shutdown) {
                    state = PendingCancel::Interrupt;
                }
            }
            SessionCommand::Ask { done, .. } => {
                let _ = done.send(PanelTurnOutcome::Failed {
                    message: "another question is already running".to_owned(),
                    session_id: session_id.map(str::to_owned),
                });
            }
        }
    }
    state
}

pub(crate) fn normalized_program(program: &str) -> String {
    let lower = program.to_ascii_lowercase();
    let base = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
    [".exe", ".cmd", ".bat"]
        .iter()
        .find_map(|suffix| base.strip_suffix(suffix))
        .unwrap_or(base)
        .to_owned()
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
            env: Vec::new(),
        },
        Environment::Wsl { .. } => {
            // Tagged so `wsl_tracked_stop` can end the agent inside the distro on teardown.
            let mut wsl_args = wsl_tracked_launch_args(environment, &new_wsl_marker());
            wsl_args.push(working_dir.to_owned());
            wsl_args.push(program);
            wsl_args.extend(args);
            Invocation {
                program: WSL_PROGRAM.to_owned(),
                args: wsl_args,
                cwd: None,
                stdin: None,
                env: Vec::new(),
            }
        }
    }
}

/// A relative host directory, resolved against the app's current directory; an absolute one as
/// it is. An error if it cannot be resolved, or the result is not valid Unicode, which a JSON
/// `cwd` could not name exactly.
fn absolute_host_dir(dir: &str) -> Result<String, String> {
    let path = std::path::Path::new(dir);
    if path.is_absolute() {
        return Ok(dir.to_owned());
    }
    nameable_dir(dir, std::path::absolute(path).ok())
}

/// `absolute` as the text a JSON `cwd` can hold. A relative directory that has no such form is
/// refused: sent as it is, the agent would resolve it again from the directory it was started in
/// (`./project` would name `./project/project`).
fn nameable_dir(dir: &str, absolute: Option<std::path::PathBuf>) -> Result<String, String> {
    absolute
        .as_deref()
        .and_then(std::path::Path::to_str)
        .map(str::to_owned)
        .ok_or_else(|| {
            format!("the working folder {dir} cannot be given to the agent: its full path cannot be written as text")
        })
}

/// Resolves an absolute working directory suitable for JSON-RPC `cwd` fields.
/// Under WSL, expands `~` inside the target distro so protocols like ACP receive a real Linux path.
pub(crate) async fn resolve_session_cwd(
    environment: &Environment,
    working_dir: &str,
) -> Result<String, String> {
    Ok(match environment {
        Environment::Host => absolute_host_dir(&expand_home(working_dir))?,
        Environment::Wsl { .. } => {
            if working_dir.starts_with('/') {
                return Ok(working_dir.to_owned());
            }
            let mut wsl_args = wsl_prefix(environment);
            wsl_args.extend(
                ["-e", "sh", "-lc", WSL_RESOLVE_CWD_SCRIPT, "sh", working_dir]
                    .into_iter()
                    .map(String::from),
            );
            let invocation = Invocation {
                program: WSL_PROGRAM.to_owned(),
                args: wsl_args,
                cwd: None,
                stdin: None,
                env: Vec::new(),
            };
            let mut command = command_for(&invocation);
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            let printed = match tokio::time::timeout(WSL_CWD_TIMEOUT, command.output()).await {
                Ok(Ok(output)) if output.status.success() => output.stdout,
                _ => Vec::new(),
            };
            wsl_printed_dir(working_dir, printed)?
        }
    })
}

/// The full path `WSL_RESOLVE_CWD_SCRIPT` printed behind its mark, without the line end it adds. `wsl.exe` passes
/// the bytes on as they are, so nothing else goes: a folder name may end in a space or `\r`.
/// Output that is not UTF-8 is refused, as on the host: a JSON `cwd` would name another folder.
fn wsl_printed_dir(working_dir: &str, printed: Vec<u8>) -> Result<String, String> {
    let start = printed
        .windows(WSL_CWD_MARK.len())
        .position(|part| part == WSL_CWD_MARK)
        .map_or(printed.len(), |mark| mark + WSL_CWD_MARK.len());
    let printed = String::from_utf8(printed[start..].to_vec()).map_err(|_| {
        format!("the working folder {working_dir} cannot be given to the agent: its full path cannot be written as text")
    })?;
    match printed.strip_suffix('\n') {
        Some(resolved) if resolved.starts_with('/') => Ok(resolved.to_owned()),
        // The protocol needs the full path: a relative one would name another folder there.
        _ => Err(format!(
            "the working folder {working_dir} could not be found in the distribution"
        )),
    }
}

pub(crate) const MAX_STDERR_LINE_BYTES: usize = 8 * 1024;

pub(crate) fn spawn_stderr_collector(
    stderr: ChildStderr,
) -> (Arc<Mutex<VecDeque<String>>>, tokio::task::JoinHandle<()>) {
    let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
    let task_tail = Arc::clone(&stderr_tail);
    let task = tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut line_buf = Vec::new();
        while let Ok(Some(line)) =
            read_bounded_line_with_limit(&mut reader, &mut line_buf, MAX_STDERR_LINE_BYTES).await
        {
            if let Ok(mut tail) = task_tail.lock() {
                if tail.len() == STDERR_TAIL_LINES {
                    tail.pop_front();
                }
                tail.push_back(line);
            }
        }
    });
    (stderr_tail, task)
}

/// Reads one protocol frame. Cancel-safe, so `tokio::select!` cannot lose partial data from lines
/// larger than the `BufReader` buffer, and bounded, so a rogue agent cannot OOM the app. A frame
/// over `MAX_LINE_BYTES` is an error, not a shortened line: it may be the answer somebody waits
/// for. The stream is in the middle of it then, so the process must not be used any further.
pub(crate) async fn read_bounded_line(
    reader: &mut BufReader<ChildStdout>,
    buffer: &mut Vec<u8>,
) -> std::io::Result<Option<String>> {
    read_line(reader, buffer, MAX_LINE_BYTES, Oversized::Fail).await
}

/// Roughly what an event made of one line takes in memory besides its text.
const LINE_OVERHEAD: usize = 64;

/// Reads the frames of one turn like [`read_bounded_line`], and fails once they come to more than
/// [`MAX_TURN_BYTES`] together.
#[derive(Default)]
pub(crate) struct TurnReader {
    received: usize,
}

impl TurnReader {
    pub(crate) async fn next_line<R: tokio::io::AsyncBufRead + Unpin>(
        &mut self,
        reader: &mut R,
        buffer: &mut Vec<u8>,
    ) -> std::io::Result<Option<String>> {
        self.next_line_up_to(reader, buffer, MAX_LINE_BYTES).await
    }

    /// For output that is the answer itself: one line may take all of the turn.
    pub(crate) async fn next_answer_line<R: tokio::io::AsyncBufRead + Unpin>(
        &mut self,
        reader: &mut R,
        buffer: &mut Vec<u8>,
    ) -> std::io::Result<Option<String>> {
        self.next_line_up_to(reader, buffer, MAX_TURN_BYTES).await
    }

    async fn next_line_up_to<R: tokio::io::AsyncBufRead + Unpin>(
        &mut self,
        reader: &mut R,
        buffer: &mut Vec<u8>,
        max_bytes: usize,
    ) -> std::io::Result<Option<String>> {
        let line = read_line(reader, buffer, max_bytes, Oversized::Fail).await?;
        if let Some(line) = &line {
            self.count(line.len())?;
        }
        Ok(line)
    }

    /// Counts a line of `bytes` towards what the turn may send. Also for one that was taken from
    /// the buffer without its end, when the output stayed open after the agent was gone.
    pub(crate) fn count(&mut self, bytes: usize) -> std::io::Result<()> {
        // What keeping a line takes counts too, or a flood of tiny ones would cost next to nothing.
        self.received += bytes + LINE_OVERHEAD;
        if self.received > MAX_TURN_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("the agent sent more than {MAX_TURN_BYTES} bytes for one question"),
            ));
        }
        Ok(())
    }
}

/// Reads one line of diagnostic output, cut off after `max_bytes`. Cancel-safe.
pub(crate) async fn read_bounded_line_with_limit<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buffer: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    read_line(reader, buffer, max_bytes, Oversized::Truncate).await
}

/// What to do with a line longer than the limit.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Oversized {
    Truncate,
    Fail,
}

/// `buffer` holds the line read so far, across cancelled calls: with [`Oversized::Fail`] at most
/// one byte more than `max_bytes`, which is how an oversized line is told from one that just fits.
async fn read_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buffer: &mut Vec<u8>,
    max_bytes: usize,
    oversized: Oversized,
) -> std::io::Result<Option<String>> {
    let capacity = max_bytes + usize::from(oversized == Oversized::Fail);
    loop {
        let available = reader.fill_buf().await?;
        let at_end = available.is_empty();
        if at_end && buffer.is_empty() {
            return Ok(None);
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let line_end = newline.unwrap_or(available.len());
        let room = capacity.saturating_sub(buffer.len());
        buffer.extend_from_slice(&available[..line_end.min(room)]);
        let consumed = newline.map_or(available.len(), |position| position + 1);
        reader.consume(consumed);
        if oversized == Oversized::Fail && buffer.len() > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("the agent sent a message larger than {max_bytes} bytes"),
            ));
        }
        if newline.is_some() || at_end {
            let mut completed = std::mem::take(buffer);
            if completed.last() == Some(&b'\r') {
                completed.pop();
            }
            return Ok(Some(String::from_utf8_lossy(&completed).into_owned()));
        }
    }
}

/// Kills `child`, with what it started. False when its end could not be seen.
pub(crate) async fn kill_child_process(child: &mut Child) -> bool {
    // The agent leads its own process group on Unix (`command_for`): end its descendants too.
    #[cfg(unix)]
    if let Some(process_id) = child.id() {
        crate::runner::kill_process_group(process_id).await;
    }
    #[cfg(windows)]
    if let Some(process_id) = child.id() {
        let invocation = Invocation {
            program: "taskkill".to_owned(),
            args: ["/PID", &process_id.to_string(), "/T", "/F"]
                .map(String::from)
                .to_vec(),
            cwd: None,
            stdin: None,
            env: Vec::new(),
        };
        crate::runner::run_stop_invocation(&invocation).await;
    }
    let _ = child.kill().await;
    child.wait().await.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel_session::lifecycle::stop_in_distro;

    #[cfg(unix)]
    #[tokio::test]
    async fn an_agent_is_recorded_before_the_system_told_when_it_started() {
        let invocation = Invocation {
            program: "sleep".to_owned(),
            args: vec!["30".to_owned()],
            cwd: None,
            stdin: None,
            env: Vec::new(),
        };
        let mut child = tokio::process::Command::new(&invocation.program)
            .args(&invocation.args)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (sender, mut running) = tokio::sync::watch::channel(Vec::new());
        let started =
            ACTOR_PROCESSES.scope(Arc::new(sender), PanelProcess::started(&child, &invocation));
        let first = async {
            running.changed().await.unwrap();
            running.borrow_and_update().clone()
        };
        let (process, first) = tokio::join!(started, first);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].process_id, child.id());
        assert_eq!(first[0].identity, None);
        assert!(process.identity.is_some());
        assert_eq!(*running.borrow(), [process]);
        child.kill().await.unwrap();
    }

    #[tokio::test]
    async fn a_turn_may_send_only_so_much() {
        let line = format!("{}\n", "x".repeat(MAX_LINE_BYTES));
        let mut turn = TurnReader::default();
        let mut buffer = Vec::new();
        let fitting = MAX_TURN_BYTES / line.len();
        for _ in 0..fitting {
            let read = turn.next_line(&mut line.as_bytes(), &mut buffer).await;
            assert_eq!(read.unwrap().map(|line| line.len()), Some(MAX_LINE_BYTES));
        }
        assert!(
            turn.next_line(&mut line.as_bytes(), &mut buffer)
                .await
                .is_err()
        );
        // The next question starts over.
        let mut turn = TurnReader::default();
        assert!(
            turn.next_line(&mut line.as_bytes(), &mut buffer)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn a_stop_helper_that_cannot_run_is_not_a_confirmed_stop() {
        assert!(!crate::runner::run_stop_invocation(&missing_helper()).await);
    }

    fn missing_helper() -> Invocation {
        Invocation {
            program: "rusty-teams-no-such-stop-helper".to_owned(),
            args: Vec::new(),
            cwd: None,
            stdin: None,
            env: Vec::new(),
        }
    }

    #[tokio::test]
    async fn a_failed_distro_stop_is_recorded_with_and_without_a_session() {
        let missing = missing_helper();
        let stops = SharedUnconfirmedStops::default();
        STOP_UNCONFIRMED
            .scope(Arc::clone(&stops), async {
                assert!(stop_in_distro(None, &["s-host"]).await);
                assert!(!stop_in_distro(Some(&missing), &["s-launch", "s-reported"]).await);
                assert!(stop_unconfirmed("s-launch") && stop_unconfirmed("s-reported"));
                assert!(!stop_unconfirmed("s-host"));
                assert!(!stops.lock().unwrap().unnamed);
                assert!(!stop_in_distro(Some(&missing), &[]).await);
            })
            .await;
        assert!(stops.lock().unwrap().unnamed);
    }

    #[test]
    fn a_wsl_agent_is_tagged_so_it_can_be_stopped_inside_the_distro() {
        let environment = Environment::Wsl {
            distro: Some("Ubuntu".to_owned()),
        };
        let launch = || {
            wrap_environment(
                &environment,
                "~",
                "codex".to_owned(),
                vec!["app-server".to_owned()],
            )
        };
        let marker = |invocation: &Invocation| {
            invocation
                .args
                .iter()
                .find_map(|arg| arg.strip_prefix("RUSTY_TEAMS_RUN="))
                .map(str::to_owned)
                .expect("a tagged launch")
        };
        let (first, second) = (launch(), launch());
        assert_ne!(marker(&first), marker(&second));
        assert!(
            first
                .args
                .ends_with(&["~", "codex", "app-server"].map(String::from))
        );
        let stop = crate::invocation::wsl_tracked_stop(&first).expect("a WSL stop");
        assert_eq!(stop.program, WSL_PROGRAM);
        assert_eq!(stop.args[..2], ["-d", "Ubuntu"].map(String::from));
        assert_eq!(stop.args.last(), Some(&marker(&first)));
        let host = wrap_environment(&Environment::Host, "~", "codex".to_owned(), Vec::new());
        assert_eq!(crate::invocation::wsl_tracked_stop(&host), None);
    }

    #[tokio::test]
    async fn a_relative_host_directory_is_sent_as_an_absolute_one() {
        let resolved = resolve_session_cwd(&Environment::Host, "./project")
            .await
            .unwrap();
        assert!(std::path::Path::new(&resolved).is_absolute(), "{resolved}");
        assert!(resolved.ends_with("project"), "{resolved}");
        let here = std::env::current_dir().unwrap();
        let absolute = here.to_string_lossy().into_owned();
        assert_eq!(
            resolve_session_cwd(&Environment::Host, &absolute).await,
            Ok(absolute)
        );
    }

    #[test]
    fn a_relative_directory_under_a_parent_that_is_no_text_is_refused() {
        // A parent directory whose name is not valid Unicode, as the app's own directory may be.
        #[cfg(unix)]
        let parent = {
            use std::os::unix::ffi::OsStrExt as _;
            std::path::PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/\xff"))
        };
        #[cfg(windows)]
        let parent = {
            use std::os::windows::ffi::OsStringExt as _;
            let name: Vec<u16> = "C:\\tmp\\".encode_utf16().chain([0xD800]).collect();
            std::path::PathBuf::from(std::ffi::OsString::from_wide(&name))
        };
        assert!(parent.to_str().is_none());
        let refused = nameable_dir("./project", Some(parent.join("project")));
        assert!(refused.unwrap_err().contains("./project"));
        assert!(nameable_dir("./project", None).is_err());
        assert_eq!(
            nameable_dir("./project", Some(std::path::PathBuf::from("/work/project"))),
            Ok("/work/project".to_owned())
        );
    }

    #[test]
    fn a_wsl_directory_is_taken_as_printed_and_refused_when_it_is_no_text() {
        fn printed(bytes: &[u8]) -> Result<String, String> {
            wsl_printed_dir("~/project", [WSL_CWD_MARK, bytes].concat())
        }
        assert_eq!(
            printed(b"/home/u/project\n"),
            Ok("/home/u/project".to_owned())
        );
        // Only the line end of the script goes: a name may end in a space, `\r` or `\n`.
        assert_eq!(printed(b"/home/u/p \r\n"), Ok("/home/u/p \r".to_owned()));
        assert_eq!(printed(b"/home/u/p\n\n"), Ok("/home/u/p\n".to_owned()));
        // A home that is not UTF-8 would reach the agent as another folder.
        let refused = printed(b"/home/\xff/project\n").unwrap_err();
        assert!(refused.contains("cannot be written as text"), "{refused}");
        // No output, or no full path, names no folder there.
        let unnamed: [&[u8]; 3] = [b"", b"project\n", b"/home/u/project"];
        for output in unnamed {
            let refused = printed(output).unwrap_err();
            assert!(refused.contains("could not be found"), "{refused}");
        }
        assert!(wsl_printed_dir("~/project", b"/only/a/greeting\n".to_vec()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_greeting_of_the_login_shell_is_not_part_of_the_directory() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join(".profile"), "echo '/welcome back'\n").unwrap();
        let output = std::process::Command::new("sh")
            .args(["-lc", WSL_RESOLVE_CWD_SCRIPT, "sh", "~/project"])
            .env("HOME", home.path())
            .output()
            .unwrap();
        assert!(output.stdout.starts_with(b"/welcome back\n"));
        let resolved = wsl_printed_dir("~/project", output.stdout).unwrap();
        assert!(resolved.ends_with("/project"), "{resolved}");
        assert!(!resolved.contains("welcome"), "{resolved}");
    }

    #[test]
    fn only_ids_the_launcher_accepts_can_be_opened_in_a_terminal() {
        assert!(crate::can_open_session_id("3f2a-77c1"));
        assert!(!crate::can_open_session_id("session_42"));
        assert!(!crate::can_open_session_id(""));
    }

    #[test]
    fn the_flag_says_whether_an_agent_gets_the_teams_tools() {
        for output in [OutputFormat::Acp, OutputFormat::ClaudeStreamJson] {
            let with = |flag: &str| AgentProfile {
                output,
                mcp_config_flag: flag.to_owned(),
                ..AgentProfile::default()
            };
            assert!(with("--mcp-config").uses_teams_mcp());
            assert!(!with(" ").uses_teams_mcp());
        }
    }

    #[test]
    fn a_codex_profile_the_panel_cannot_apply_is_named() {
        let mut profile = AgentProfile::codex_host();
        assert_eq!(ignored_panel_profile(&profile), None);
        for command in [
            "codex exec --profile work {prompt}",
            "codex -p work exec {prompt}",
            "codex exec --profile=work {prompt}",
        ] {
            profile.command = command.to_owned();
            assert_eq!(
                ignored_panel_profile(&profile).as_deref(),
                Some("work"),
                "{command}"
            );
        }
        profile.command = "codex exec --profile".to_owned();
        assert_eq!(ignored_panel_profile(&profile), None);
        assert_eq!(ignored_panel_profile(&AgentProfile::claude_host()), None);
    }

    #[tokio::test]
    async fn bounded_line_reader_caps_unterminated_and_oversized_lines() {
        let mut payload = "é".repeat(5_000).into_bytes();
        payload.push(b'\n');
        payload.extend_from_slice(b"after");
        let mut reader = BufReader::new(std::io::Cursor::new(payload));
        let mut buf = Vec::new();
        let first = read_bounded_line_with_limit(&mut reader, &mut buf, 128)
            .await
            .unwrap()
            .unwrap();
        assert!(first.len() <= 130);
        let second = read_bounded_line_with_limit(&mut reader, &mut buf, 128)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second, "after");
        assert_eq!(
            read_bounded_line_with_limit(&mut reader, &mut buf, 128)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn an_oversized_protocol_frame_is_an_error_and_one_that_fits_is_not() {
        async fn read(payload: &[u8], buffered: usize) -> std::io::Result<Option<String>> {
            let mut reader = BufReader::with_capacity(buffered, std::io::Cursor::new(payload));
            read_line(&mut reader, &mut Vec::new(), 8, Oversized::Fail).await
        }
        // Whether the frame arrives whole or in pieces, ends in a newline or with the stream.
        for buffered in [3, 64] {
            assert_eq!(
                read(b"12345678\nrest", buffered).await.unwrap().as_deref(),
                Some("12345678")
            );
            for oversized in [&b"123456789\nrest"[..], b"123456789", b"1234567890123\n"] {
                let error = read(oversized, buffered).await.unwrap_err();
                assert!(error.to_string().contains("larger than 8 bytes"), "{error}");
            }
        }
    }

    #[test]
    fn protocol_detection_maps_known_agents_to_their_native_interfaces() {
        assert_eq!(
            detect_panel_protocol(&AgentProfile::claude_host()),
            PanelProtocol::ClaudeStreamJson
        );
        assert_eq!(
            detect_panel_protocol(&AgentProfile::claude_wsl()),
            PanelProtocol::ClaudeStreamJson
        );
        assert_eq!(
            detect_panel_protocol(&AgentProfile::codex_host()),
            PanelProtocol::CodexAppServer
        );
        assert_eq!(
            detect_panel_protocol(&AgentProfile::agy_host()),
            PanelProtocol::Acp
        );
        assert_eq!(
            detect_panel_protocol(&AgentProfile::copilot_host()),
            PanelProtocol::Acp
        );
        assert_eq!(
            detect_panel_protocol(&AgentProfile::copilot_wsl()),
            PanelProtocol::Acp
        );
        assert_eq!(
            detect_panel_protocol(&AgentProfile::cursor_host()),
            PanelProtocol::CliOneShot
        );

        let custom_acp = AgentProfile {
            id: "kiro".to_owned(),
            name: "Kiro".to_owned(),
            command: "kiro-cli acp".to_owned(),
            output: OutputFormat::Text,
            ..AgentProfile::default()
        };
        assert_eq!(detect_panel_protocol(&custom_acp), PanelProtocol::Acp);

        let flagged_acp = AgentProfile {
            id: "custom".to_owned(),
            name: "Custom".to_owned(),
            command: "my-agent --stdio".to_owned(),
            output: OutputFormat::Acp,
            ..AgentProfile::default()
        };
        assert_eq!(detect_panel_protocol(&flagged_acp), PanelProtocol::Acp);

        let acp_flag = AgentProfile {
            command: "my-agent --acp".to_owned(),
            output: OutputFormat::Text,
            ..AgentProfile::default()
        };
        assert_eq!(detect_panel_protocol(&acp_flag), PanelProtocol::Acp);

        // `--acp` the program receives as text (after `--` or after the prompt) is not opt-in.
        for command in [
            "my-cli {prompt} --acp",
            "my-cli -- --acp",
            "my-cli --quiet -- {prompt} --acp",
        ] {
            let text_cli = AgentProfile {
                command: command.to_owned(),
                output: OutputFormat::Text,
                ..AgentProfile::default()
            };
            assert_eq!(
                detect_panel_protocol(&text_cli),
                PanelProtocol::CliOneShot,
                "{command}"
            );
        }
        let flag_before_prompt = AgentProfile {
            command: "my-agent --stdio --acp {prompt}".to_owned(),
            output: OutputFormat::Text,
            ..AgentProfile::default()
        };
        assert_eq!(
            detect_panel_protocol(&flag_before_prompt),
            PanelProtocol::Acp
        );

        // `acp` as an argument value (a Python module or script) is not an ACP command form.
        for command in ["python -m acp {prompt}", "python acp {prompt}"] {
            let mut profile = AgentProfile {
                command: command.to_owned(),
                output: OutputFormat::Text,
                ..AgentProfile::default()
            };
            assert_eq!(
                detect_panel_protocol(&profile),
                PanelProtocol::CliOneShot,
                "{command}"
            );
            // It can still be chosen as a custom adapter.
            profile.output = OutputFormat::Acp;
            assert_eq!(detect_panel_protocol(&profile), PanelProtocol::Acp);
        }
    }

    #[test]
    fn a_codex_command_that_picks_its_provider_is_recognized() {
        let ignored = |command: &str| {
            ignored_panel_provider(&AgentProfile {
                command: command.to_owned(),
                ..AgentProfile::codex_host()
            })
        };
        for (command, option) in [
            ("codex exec --oss {prompt}", "--oss"),
            (
                "codex exec --local-provider=ollama {prompt}",
                "--local-provider=ollama",
            ),
            (
                "codex -c model_provider=ollama exec {prompt}",
                "-c model_provider=ollama",
            ),
            (
                "codex exec --config model_providers.x.base_url=http://localhost {prompt}",
                "--config model_providers.x.base_url=http://localhost",
            ),
            ("codex exec -cprofile=local {prompt}", "-cprofile=local"),
            (
                "codex exec -c=model_provider=ollama {prompt}",
                "-c=model_provider=ollama",
            ),
            (
                "npx -y @openai/codex exec -c=model_provider=ollama {prompt}",
                "-c=model_provider=ollama",
            ),
            // Codex reads its options after the prompt too.
            ("codex exec {prompt} --oss", "--oss"),
            (
                "codex exec {prompt} -c model_provider=ollama",
                "-c model_provider=ollama",
            ),
        ] {
            assert_eq!(ignored(command).as_deref(), Some(option), "{command}");
        }
        for command in [
            "codex exec {prompt}",
            // After `--` it is the prompt's text.
            "codex exec -- {prompt} --oss",
            "codex exec -m gpt-5 -c model_reasoning_effort=high {prompt}",
            "claude --oss",
        ] {
            assert_eq!(ignored(command), None, "{command}");
        }
    }

    #[test]
    fn statefulness_covers_native_protocols_and_resumable_clis() {
        assert!(is_stateful_panel_profile(&AgentProfile::claude_host()));
        assert!(is_stateful_panel_profile(&AgentProfile::codex_host()));
        assert!(is_stateful_panel_profile(&AgentProfile::agy_host()));
        assert!(is_stateful_panel_profile(&AgentProfile::copilot_host()));
        assert!(!is_stateful_panel_profile(&AgentProfile::cursor_host()));
        assert!(!is_stateful_panel_profile(&AgentProfile::ollama()));
    }

    #[test]
    fn custom_acp_action_invocation_drops_claude_flags_and_keeps_prompt_on_stdin() {
        let profile = AgentProfile {
            id: "kiro".to_owned(),
            name: "Kiro".to_owned(),
            command: "kiro-cli acp {prompt}".to_owned(),
            output: OutputFormat::Acp,
            ..AgentProfile::default()
        };
        let action = crate::AgentAction::answer_this("kiro");
        let plan =
            crate::build_invocation(&profile, &action, "hello acp", "sid-1", None, None).unwrap();
        assert_eq!(plan.run.program, "kiro-cli");
        assert_eq!(plan.run.args, vec!["acp"]);
        assert_eq!(plan.run.stdin.as_deref(), Some("hello acp"));
        assert!(plan.acp.is_some());
    }

    #[test]
    fn codex_short_profile_and_launcher_commands_are_detected_and_hardened() {
        for (command, expected) in [
            ("codex exec -plocal {prompt}", Some("local")),
            ("codex exec -p=local {prompt}", Some("local")),
            ("npx -y @openai/codex exec -plocal {prompt}", Some("local")),
            ("npx -p @openai/codex codex exec {prompt}", None),
            ("codex exec {prompt} -plocal", Some("local")),
            ("codex exec {prompt} --profile local", Some("local")),
            ("codex exec -- {prompt} -plocal", None),
            // A launcher option the app does not know: Codex is found by its name.
            (
                "npx --prefer-offline @openai/codex exec -plocal {prompt}",
                Some("local"),
            ),
            ("npx --cache /tmp/x @openai/codex exec {prompt}", None),
            ("npx --cache my-tool @openai/codex exec {prompt}", None),
            // A folder with an `@` in its name.
            (
                "env A=1 /opt/agents@work/codex exec -plocal {prompt}",
                Some("local"),
            ),
        ] {
            let profile = AgentProfile {
                command: command.to_owned(),
                output: OutputFormat::Text,
                ..AgentProfile::codex_host()
            };
            assert_eq!(
                detect_panel_protocol(&profile),
                PanelProtocol::CodexAppServer,
                "{command}"
            );
            assert_eq!(
                ignored_panel_profile(&profile).as_deref(),
                expected,
                "{command}"
            );
        }

        // Package launchers unwrap to the target vendor protocol and preserve hardening.
        let npx_codex = AgentProfile {
            command: "npx -y @openai/codex exec --skip-git-repo-check -s workspace-write {prompt}"
                .to_owned(),
            output: OutputFormat::Text,
            ..AgentProfile::default()
        };
        assert_eq!(
            detect_panel_protocol(&npx_codex),
            PanelProtocol::CodexAppServer
        );
        let (inv, _) = codex::build_codex_app_server_invocation(&PanelSessionConfig {
            profile: npx_codex,
            working_dir: "~".to_owned(),
            system_prompt: String::new(),
            resume_session_id: None,
            model_override: None,
            mcp: None,
            mcp_config_directory: None,
        });
        assert_eq!(inv.program, "npx");
        assert_eq!(
            &inv.args[..4],
            ["-y", "@openai/codex", "app-server", "--stdio"]
        );
        assert!(!inv.args.contains(&"workspace-write".to_owned()));

        // What the app does not know of a launcher is not passed on, and neither is what Codex
        // was given: the panel starts it its own way.
        let commanded = |command: &str| {
            let mut config = PanelSessionConfig {
                profile: AgentProfile::default(),
                working_dir: "~".to_owned(),
                system_prompt: String::new(),
                resume_session_id: None,
                model_override: None,
                mcp: None,
                mcp_config_directory: None,
            };
            config.profile.command = command.to_owned();
            config.profile.output = OutputFormat::Text;
            config
        };
        let (inv, _) = codex::build_codex_app_server_invocation(&commanded(
            "npx --userconfig /tmp/x -y @openai/codex exec -s danger-full-access {prompt}",
        ));
        assert_eq!(inv.program, "npx");
        assert_eq!(
            &inv.args[..4],
            ["-y", "@openai/codex", "app-server", "--stdio"]
        );
        assert!(!inv.args.iter().any(|arg| arg == "danger-full-access"));
        assert!(!inv.args.iter().any(|arg| arg.contains("/tmp/x")));
        for command in [
            "npx --prefer-offline some-tool {prompt}",
            "npx --cache codex some-tool {prompt}",
            "npx --prefer-offline some-tool --model codex",
            "node run.js {prompt} codex",
        ] {
            assert_eq!(
                detect_panel_protocol(&commanded(command).profile),
                PanelProtocol::CliOneShot,
                "{command}"
            );
        }

        let npx_claude = AgentProfile {
            command: "npx -y @anthropic-ai/claude-code -p {prompt}".to_owned(),
            output: OutputFormat::Text,
            ..AgentProfile::default()
        };
        assert_eq!(
            detect_panel_protocol(&npx_claude),
            PanelProtocol::ClaudeStreamJson
        );

        let pnpm_copilot = AgentProfile {
            command: "pnpm dlx @github/copilot -p {prompt}".to_owned(),
            output: OutputFormat::Text,
            ..AgentProfile::default()
        };
        assert_eq!(detect_panel_protocol(&pnpm_copilot), PanelProtocol::Acp);

        let npx_cursor = AgentProfile {
            command: "npx -y cursor-agent -p --yolo {prompt}".to_owned(),
            output: OutputFormat::Text,
            ..AgentProfile::default()
        };
        let panel_action = crate::AgentAction::ask_chat("cursor");
        let plan =
            crate::build_invocation(&npx_cursor, &panel_action, "hi", "sid-1", None, None).unwrap();
        assert_eq!(plan.run.program, "npx");
        assert_eq!(&plan.run.args[..4], ["-y", "cursor-agent", "--mode", "ask"]);
        assert!(!plan.run.args.contains(&"--yolo".to_owned()));

        let npx_cursor = AgentProfile {
            command: "npx --prefer-offline -y cursor-agent -p --yolo {prompt}".to_owned(),
            ..npx_cursor
        };
        let plan =
            crate::build_invocation(&npx_cursor, &panel_action, "hi", "sid-1", None, None).unwrap();
        assert_eq!(&plan.run.args[..4], ["-y", "cursor-agent", "--mode", "ask"]);
        assert!(!plan.run.args.contains(&"--yolo".to_owned()));
        assert!(!plan.run.args.contains(&"--prefer-offline".to_owned()));

        // An agent the app knows that runs once per question loses what lets it act unasked;
        // a command it does not know runs as written.
        let asked = |command: &str| {
            let profile = AgentProfile {
                command: command.to_owned(),
                output: OutputFormat::Text,
                ..AgentProfile::default()
            };
            let plan = crate::build_invocation(&profile, &panel_action, "hi", "sid-1", None, None)
                .unwrap();
            format!("{} {}", plan.run.program, plan.run.args.join(" "))
        };
        assert_eq!(asked("gemini -y -p {prompt} --yolo"), "gemini -p hi");
        assert_eq!(
            asked("gemini --approval-mode yolo -p {prompt}"),
            "gemini -p hi"
        );
        assert_eq!(
            asked("kiro-cli chat --no-interactive -a --trust-tools {prompt}"),
            "kiro-cli chat --no-interactive hi"
        );
        assert_eq!(
            asked("npx -y @google/gemini-cli --yolo -p {prompt}"),
            "npx -y @google/gemini-cli -p hi"
        );
        assert_eq!(asked("my-agent --yolo {prompt}"), "my-agent --yolo hi");
        // What an unknown launcher option may take goes with it, also when it reads like a word
        // of the launcher.
        let tokens = |command: &str| split_command(command);
        assert_eq!(
            launcher_prefix(&tokens("uvx --what A=B claude"), 3),
            ["claude"]
        );
        // Where the launcher gets the program from stays: another package may have its name.
        assert_eq!(
            asked("uvx --python 3.12 --from kimi-cli kimi --yolo -p {prompt}"),
            "uvx --python 3.12 --from kimi-cli kimi -p hi"
        );
        // An agent under the name of its package.
        assert_eq!(
            asked("npx -y @qwen-code/qwen-code@latest --yolo -p {prompt}"),
            "npx -y @qwen-code/qwen-code@latest -p hi"
        );
        assert_eq!(
            asked("npx -y opencode-ai run --continue {prompt}"),
            "npx -y opencode-ai run hi"
        );
        assert_eq!(
            asked("uvx --from=kimi-cli --python=3.12 kimi --yes -p {prompt}"),
            "uvx --from=kimi-cli --python=3.12 kimi -p hi"
        );
        assert_eq!(
            launcher_prefix(
                &tokens("npx -y --registry=https://npm.example @openai/codex"),
                3
            ),
            ["-y", "--registry=https://npm.example", "@openai/codex"]
        );
        assert_eq!(
            asked("flatpak-spawn --host --env=A=1 gemini --yolo -p {prompt}"),
            "flatpak-spawn --host --env=A=1 gemini -p hi"
        );
        assert_eq!(asked("uvx kimi-cli -C -p {prompt}"), "uvx kimi-cli -p hi");
        // Kimi's `-c` is its prompt, `-C` its last session.
        assert_eq!(asked("kimi -C -S abc -c {prompt}"), "kimi -c hi");
        assert_eq!(
            asked("gemini --session-file old.json -p {prompt}"),
            "gemini -p hi"
        );
        // In the panel Kimi is asked over ACP, whatever its command says.
        let kimi = commanded("uvx --from kimi-cli kimi --print --yolo -p {prompt}");
        assert_eq!(detect_panel_protocol(&kimi.profile), PanelProtocol::Acp);
        let inv = acp::build_acp_invocation(&kimi, "/work").unwrap();
        assert_eq!(
            format!("{} {}", inv.program, inv.args.join(" ")),
            "uvx --from kimi-cli kimi acp"
        );
        assert_eq!(asked("qwen -c -p {prompt}"), "qwen -p hi");
        assert_eq!(
            asked("cursor-agent resume abc -p {prompt}"),
            "cursor-agent --mode ask -p hi"
        );
        // Claude Code settings may name another address: said, not dropped in silence.
        let picks = |command: &str| {
            ignored_panel_provider(&AgentProfile {
                command: command.to_owned(),
                ..AgentProfile::claude_host()
            })
        };
        assert_eq!(
            picks("claude --settings gateway.json -p {prompt}").as_deref(),
            Some("--settings")
        );
        assert_eq!(
            picks("npx -y @anthropic-ai/claude-code --settings=gateway.json").as_deref(),
            Some("--settings")
        );
        assert_eq!(picks("claude --model opus -p {prompt}"), None);
        assert_eq!(
            launcher_prefix(&tokens("npx --foo -y claude"), 3),
            ["-y", "claude"]
        );
        assert_eq!(
            launcher_prefix(&tokens("pnpm --foo dlx claude"), 3),
            ["dlx", "claude"]
        );

        // A launcher that starts another one.
        let (inv, _) = codex::build_codex_app_server_invocation(&commanded(
            "env CODEX_HOME=/home/me/.codex npx -y @openai/codex exec --skip-git-repo-check -s workspace-write {prompt}",
        ));
        assert_eq!(inv.program, "env");
        assert_eq!(
            &inv.args[..6],
            [
                "CODEX_HOME=/home/me/.codex",
                "npx",
                "-y",
                "@openai/codex",
                "app-server",
                "--stdio"
            ]
        );
        assert!(!inv.args.contains(&"workspace-write".to_owned()));
        assert_eq!(
            unwrap_launcher_command(&tokens("env A=1 env B=2 env C=3 env D=4 env E=5 codex")),
            (10, "codex".to_owned())
        );
        assert_eq!(
            asked("env --what npx --prefer-offline -y @google/gemini-cli --yolo -p {prompt}"),
            "env npx -y @google/gemini-cli -p hi"
        );
        assert_eq!(
            unwrap_launcher_command(&tokens("env A=1 npx --what some-tool")),
            (2, "npx".to_owned())
        );

        // Qwen is known too, and a session the command picks itself is not the chat's.
        assert_eq!(asked("qwen --yolo -p {prompt}"), "qwen -p hi");
        assert_eq!(asked("gemini --resume -p {prompt}"), "gemini -p hi");
        assert_eq!(asked("gemini -r latest -p {prompt}"), "gemini -p hi");
        assert_eq!(
            asked("opencode run --continue --session abc {prompt}"),
            "opencode run hi"
        );
        assert_eq!(asked("goose run -r -t {prompt}"), "goose run -t hi");
        assert_eq!(
            asked("cursor-agent -p --resume abc {prompt}"),
            "cursor-agent --mode ask -p hi"
        );
        assert_eq!(
            asked("gemini --resume {session_id} -p {prompt}"),
            "gemini --resume sid-1 -p hi"
        );
    }
}
