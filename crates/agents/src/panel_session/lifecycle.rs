//! Starting and ending agent processes, shared by the Claude, Codex and ACP sessions: what a
//! launch needs for its teardown, how a startup ends, and which session a turn may report back.

use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{mpsc, oneshot};

use crate::invocation::{Invocation, wsl_tracked_stop};
use crate::panel_session::jsonrpc::WaitError;
use crate::panel_session::{
    PanelProcess, PanelSessionEvent, PanelTurnOutcome, SessionCommand, in_panel_session,
    kill_child_process, note_stop_unconfirmed, spawn_stderr_collector, stop_unconfirmed,
};
use crate::process_tree::ProcessTree;
use crate::runner::{
    RunUpdate, command_for, report_left, run_stop_invocation, run_stop_invocation_within,
};

/// How long an agent may take to exit by itself once its stdin is closed.
const EXIT_GRACE: Duration = Duration::from_secs(2);
const STOP_RETRY_TIMEOUT: Duration = Duration::from_secs(5);
const STDERR_GRACE: Duration = Duration::from_millis(500);

/// A running agent process and everything its teardown needs. Every exit after the launch goes
/// through [`Self::finish`] or [`Self::kill`], so a WSL agent is also ended inside its distro.
pub(super) struct AgentChild {
    pub(super) child: Child,
    pub(super) stderr_tail: Arc<Mutex<VecDeque<String>>>,
    pub(super) stderr_task: tokio::task::JoinHandle<()>,
    /// Ends the agent inside its distro (WSL only): it can outlive the `wsl.exe` launcher.
    pub(super) wsl_stop: Option<Invocation>,
    /// Ends what the agent started on the host and left running when it exited by itself.
    /// An ACP message action that succeeded takes it out first: it may leave something running
    /// on purpose.
    pub(super) tree: Option<ProcessTree>,
    pub(super) process: PanelProcess,
    /// Hears what a failed stop left. Only a message action stops that again; a panel session is
    /// not used any more then.
    pub(super) updates: Option<mpsc::UnboundedSender<RunUpdate>>,
}

impl AgentChild {
    /// Starts `invocation` with `env` added, and hands out its protocol pipes.
    pub(super) async fn launch(
        invocation: &Invocation,
        env: &[(String, String)],
    ) -> Result<(Self, ChildStdin, ChildStdout), String> {
        let wsl_stop = wsl_tracked_stop(invocation);
        let mut command = command_for(invocation);
        command
            .envs(env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, tree) = ProcessTree::spawn(&mut command, in_panel_session())
            .map_err(|error| format!("cannot start {}: {error}", invocation.program))?;
        let tree = Some(tree);
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            kill_child_process(&mut child).await;
            stop_in_distro(wsl_stop.as_ref(), &[]).await;
            return Err(format!(
                "cannot attach to the pipes of {}",
                invocation.program
            ));
        };
        let (stderr_tail, stderr_task) = spawn_stderr_collector(stderr);
        let process = PanelProcess::started(&child, invocation).await;
        let agent = Self {
            process,
            child,
            stderr_tail,
            stderr_task,
            wsl_stop,
            tree,
            updates: None,
        };
        Ok((agent, stdin, stdout))
    }

    /// Ends an agent whose stdin was closed: it may exit by itself for [`EXIT_GRACE`], then it is
    /// killed. Returns whether the stop is confirmed (see [`stop_in_distro`]).
    pub(super) async fn finish(mut self, sessions: &[&str]) -> bool {
        match tokio::time::timeout(EXIT_GRACE, self.child.wait()).await {
            Ok(Ok(_)) => self.stop_leftovers(sessions, true).await,
            // Still there, or not known to be gone.
            _ => self.kill(sessions).await,
        }
    }

    /// Kills the agent now. Returns whether the stop is confirmed (see [`stop_in_distro`]).
    pub(super) async fn kill(mut self, sessions: &[&str]) -> bool {
        let gone = kill_child_process(&mut self.child).await;
        self.stop_leftovers(sessions, gone).await
    }

    /// Whether the agent ended by itself since the last question: the next one starts it again in
    /// the same session.
    pub(super) fn has_ended(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }

    /// The last line the agent wrote to stderr, usually why it ended.
    pub(super) fn last_stderr(&self) -> Option<String> {
        self.stderr_tail
            .lock()
            .ok()
            .and_then(|lines| lines.back().cloned())
    }

    /// What the agent wrote to stderr last. It is read beside the agent's output: when that ended,
    /// the reason why can still be on its way.
    pub(super) async fn stderr_lines(&mut self) -> Vec<String> {
        if !self.stderr_task.is_finished() {
            let _ = tokio::time::timeout(STDERR_GRACE, &mut self.stderr_task).await;
        }
        let lines = self.stderr_tail.lock();
        lines.map_or_else(|_| Vec::new(), |lines| lines.iter().cloned().collect())
    }

    /// `gone`: the agent's own process was seen to end.
    async fn stop_leftovers(&self, sessions: &[&str], gone: bool) -> bool {
        if !gone {
            note_stop_unconfirmed(sessions);
        }
        let tree_ended = end_tree(self.tree.as_ref(), sessions).await;
        let confirmed =
            stop_in_distro(self.wsl_stop.as_ref(), sessions).await && tree_ended && gone;
        self.process.ended(confirmed);
        if !confirmed && let Some(updates) = &self.updates {
            report_left(self.tree.as_ref(), updates);
        }
        self.stderr_task.abort();
        confirmed
    }
}

/// Ends what a host agent left running after it exited (see [`ProcessTree`]). Returns false when
/// that cannot be confirmed, and then records `sessions` like [`stop_in_distro`] does. Without a
/// tree there is nothing to end.
pub(crate) async fn end_tree(tree: Option<&ProcessTree>, sessions: &[&str]) -> bool {
    let Some(tree) = tree else {
        return true;
    };
    let ended = tree.end().await;
    if !ended {
        note_stop_unconfirmed(sessions);
    }
    ended
}

/// Runs the in-distro stop of a WSL agent (`wsl_tracked_stop`) after its launcher is gone, also
/// when the launcher exited by itself: the Linux agent can outlive the Windows `wsl.exe`. Returns
/// false when it cannot be confirmed (the helper failed twice and WSL still has the distribution),
/// and then records `sessions`, the native sessions the agent may still hold, so they are not
/// reopened. Without a stop (a host agent) there is nothing to confirm here: [`end_tree`] does
/// that.
pub(crate) async fn stop_in_distro(stop: Option<&Invocation>, sessions: &[&str]) -> bool {
    let Some(stop) = stop else {
        return true;
    };
    let confirmed = run_stop_invocation(stop).await
        || run_stop_invocation_within(stop, STOP_RETRY_TIMEOUT).await
        // WSL without that distribution (none installed, or removed since) runs nothing in it.
        || !crate::profile::wsl_distro_registered(stop_distro(stop));
    if !confirmed {
        note_stop_unconfirmed(sessions);
    }
    confirmed
}

/// The distribution a stop built by `tracked_stop_invocation` runs in, `None` for the default one.
fn stop_distro(stop: &Invocation) -> Option<&str> {
    match stop.args.as_slice() {
        [flag, distro, ..] if flag == "-d" => Some(distro),
        _ => None,
    }
}

/// The session that may be resumed or reported for resuming. One whose process could not be
/// confirmed stopped is forgotten instead (the app is told with `SessionReset`), so nobody
/// resumes it beside the orphaned process. Asked before every respawn and every answer.
pub(super) fn resumable_session(
    active_session_id: &mut Option<String>,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
) -> Option<String> {
    if active_session_id.as_deref().is_some_and(stop_unconfirmed) {
        *active_session_id = None;
        let _ = events.send(PanelSessionEvent::SessionReset);
    }
    active_session_id.clone()
}

/// Answers a question with the session that may be resumed after it. Called once the teardown the
/// turn needed is over: only then is it known whether the session is free.
pub(super) fn settle_turn(
    outcome: PanelTurnOutcome,
    active_session_id: &mut Option<String>,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    done: oneshot::Sender<PanelTurnOutcome>,
) {
    let _ = done.send(outcome.with_session(resumable_session(active_session_id, events)));
}

/// Shows the answer text of a failed turn that the agent sent in one piece instead of streaming:
/// the failure itself carries only its message, and the panel keeps what it showed.
pub(super) fn show_unstreamed_answer(
    streamed: &str,
    answer: &str,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
) {
    if answer.trim().is_empty() || streamed.contains(answer.trim()) {
        return;
    }
    let gap = if streamed.is_empty() { "" } else { "\n\n" };
    let _ = events.send(PanelSessionEvent::TextDelta(format!("{gap}{answer}")));
}

/// How starting an agent process and opening its session ended.
pub(super) enum Startup<P> {
    Ready(P),
    /// No usable session. The process is gone and its stop is settled.
    Ended {
        outcome: PanelTurnOutcome,
        /// The saved session is not reported back or tried again: the next question starts fresh.
        forget_session: bool,
        should_exit: bool,
    },
}

impl<P> Startup<P> {
    /// A startup that failed before it touched the saved session.
    pub(super) fn failed(message: String) -> Self {
        Self::Ended {
            outcome: PanelTurnOutcome::Failed {
                message,
                session_id: None,
            },
            forget_session: false,
            should_exit: false,
        }
    }
}

/// How far a startup got with the saved session it was asked to reopen.
#[derive(Default)]
pub(super) struct ResumeProgress {
    requested: AtomicBool,
    replaced: AtomicBool,
}

impl ResumeProgress {
    /// The agent is being asked to reopen the saved session. If the transport fails from here on,
    /// trying the same session again would fail the same way on every question.
    pub(super) fn mark_requested(&self) {
        self.requested.store(true, Ordering::SeqCst);
    }

    /// Startup committed to a fresh session: from now on the saved one is never reported back,
    /// whatever happens to the fresh setup.
    pub(super) fn mark_replaced(&self, events: &mpsc::UnboundedSender<PanelSessionEvent>) {
        self.replaced.store(true, Ordering::SeqCst);
        let _ = events.send(PanelSessionEvent::SessionReset);
    }

    fn is_replaced(&self) -> bool {
        self.replaced.load(Ordering::SeqCst)
    }
}

/// Runs the handshake of the freshly launched `agent` while answering Stop and Shutdown. Without a
/// session at the end of it, the agent is killed and the startup is over.
pub(super) async fn run_handshake<T, P>(
    handshake: impl Future<Output = Result<T, WaitError>>,
    agent: AgentChild,
    saved_session: Option<&str>,
    progress: &ResumeProgress,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
) -> Result<(T, AgentChild), Startup<P>> {
    enum End {
        Stopped { should_exit: bool },
        Failed(WaitError),
    }
    let end = {
        tokio::pin!(handshake);
        loop {
            tokio::select! {
                biased;
                command = commands.recv() => match command {
                    Some(SessionCommand::Interrupt) => break End::Stopped { should_exit: false },
                    Some(SessionCommand::Shutdown) | None => {
                        break End::Stopped { should_exit: true };
                    }
                    Some(SessionCommand::Ask { done, .. }) => {
                        let _ = done.send(PanelTurnOutcome::Failed {
                            message: "another question is already running".to_owned(),
                            session_id: saved_session
                                .filter(|_| !progress.is_replaced())
                                .map(str::to_owned),
                        });
                    }
                },
                result = &mut handshake => match result {
                    Ok(started) => return Ok((started, agent)),
                    Err(error) => break End::Failed(error),
                },
            }
        }
    };
    if matches!(end, End::Stopped { .. }) {
        // Before the teardown, so a listener knows of the Stop without waiting for it.
        let _ = events.send(PanelSessionEvent::TurnInterrupted);
    }
    agent.kill(saved_session.as_slice()).await;
    Err(match end {
        End::Stopped { should_exit } => Startup::Ended {
            outcome: PanelTurnOutcome::interrupted(String::new()),
            forget_session: progress.is_replaced(),
            should_exit,
        },
        End::Failed(error) => {
            let lost = progress.requested.load(Ordering::SeqCst) && !error.is_rejection();
            if lost && !progress.is_replaced() {
                let _ = events.send(PanelSessionEvent::SessionReset);
            }
            Startup::Ended {
                outcome: PanelTurnOutcome::Failed {
                    message: error.into(),
                    session_id: None,
                },
                forget_session: lost || progress.is_replaced(),
                should_exit: false,
            }
        }
    })
}
