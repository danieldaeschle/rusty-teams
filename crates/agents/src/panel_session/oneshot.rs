use tokio::sync::{mpsc, oneshot};

use crate::action::AgentAction;
use crate::invocation::{build_invocation, resume_invocation, supports_resume};
use crate::panel_session::lifecycle::settle_turn;
use crate::panel_session::{
    PanelSessionConfig, PanelSessionEvent, PanelTurnOutcome, PendingCancel, SessionCommand,
    drain_queued_cancel, note_stop_unconfirmed,
};
use crate::parse::RunEvent;
use crate::runner::{RunStatus, RunUpdate, run};

pub(crate) async fn run_actor(
    config: PanelSessionConfig,
    mut commands: mpsc::UnboundedReceiver<SessionCommand>,
) {
    let resumable = supports_resume(&config.profile);
    let mut active_session_id = config
        .resume_session_id
        .clone()
        .filter(|id| !id.trim().is_empty());
    let mut session_established = active_session_id.is_some();
    let mut completed_any_turn = false;

    while let Some(command) = commands.recv().await {
        match command {
            SessionCommand::Ask {
                prompt,
                fresh_prompt,
                events,
                done,
                cancel,
            } => {
                // The CLI gets the question as an argument: stopped before that, it is not started.
                let pending = if cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    PendingCancel::Interrupt
                } else {
                    drain_queued_cancel(&mut commands, active_session_id.as_deref())
                };
                if !matches!(pending, PendingCancel::None) {
                    let _ = events.send(PanelSessionEvent::TurnInterrupted);
                    let _ = done.send(PanelTurnOutcome::Interrupted {
                        partial_text: String::new(),
                        session_id: active_session_id.clone(),
                    });
                    if matches!(pending, PendingCancel::Shutdown) {
                        break;
                    }
                    continue;
                }
                let (outcome, should_exit) = execute_turn(
                    &config,
                    resumable,
                    &mut active_session_id,
                    &mut session_established,
                    &mut completed_any_turn,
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
            SessionCommand::Shutdown => break,
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_turn(
    config: &PanelSessionConfig,
    resumable: bool,
    active_session_id: &mut Option<String>,
    session_established: &mut bool,
    completed_any_turn: &mut bool,
    prompt: &str,
    fresh_prompt: &str,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
) -> (PanelTurnOutcome, bool) {
    // Runs in the session's folder, as the other panel protocols do; a resume needs the same one.
    let mut action = AgentAction::ask_chat(&config.profile.id);
    action.working_dir = config.working_dir.clone();
    let mut retried_fresh = false;

    loop {
        let should_resume = resumable && *session_established && active_session_id.is_some();
        let session_id = if should_resume {
            active_session_id.clone().expect("checked above")
        } else {
            crate::new_session_id()
        };

        let body = if should_resume { prompt } else { fresh_prompt };
        let full_prompt = if !should_resume && !config.system_prompt.is_empty() {
            format!("{}\n\n{body}", config.system_prompt)
        } else {
            body.to_owned()
        };

        let plan = if should_resume {
            resume_invocation(
                &config.profile,
                &action,
                &full_prompt,
                &session_id,
                None,
                config.mcp.as_ref(),
                config.mcp_config_directory.as_deref(),
            )
        } else {
            build_invocation(
                &config.profile,
                &action,
                &full_prompt,
                &session_id,
                config.mcp.as_ref(),
                config.mcp_config_directory.as_deref(),
            )
        };

        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => {
                return (
                    PanelTurnOutcome::Failed {
                        message: error.to_string(),
                        session_id: active_session_id.clone(),
                    },
                    false,
                );
            }
        };

        let (update_tx, mut update_rx) = mpsc::unbounded_channel();
        let (stop_tx, stop_rx) = oneshot::channel();
        let mut stop_tx = Some(stop_tx);

        let run_future = run(plan, config.profile.output, update_tx, stop_rx);
        tokio::pin!(run_future);

        // Only the very first attempt to resume a persisted session may be asked again afresh.
        let first_resume = should_resume && !*completed_any_turn && !retried_fresh;
        let mut observed = ObservedRun {
            session_id: session_id.clone(),
            first_resume,
            partial_text: String::new(),
            has_text: false,
            shown: 0,
            used_tools: false,
        };
        // Stop was accepted for this question, also when it came too late for the run to see it.
        let mut stop_requested = false;
        let mut shutdown_requested = false;

        let outcome = loop {
            tokio::select! {
                outcome = &mut run_future => break outcome,
                Some(update) = update_rx.recv() => observed.apply(update, events),
                command = commands.recv(), if !shutdown_requested => {
                    match command {
                        Some(SessionCommand::Interrupt) => {
                            stop_requested = true;
                            if let Some(sender) = stop_tx.take() {
                                let _ = sender.send(());
                            }
                        }
                        Some(SessionCommand::Shutdown) | None => {
                            stop_requested = true;
                            shutdown_requested = true;
                            if let Some(sender) = stop_tx.take() {
                                let _ = sender.send(());
                            }
                        }
                        Some(SessionCommand::Ask { done, .. }) => {
                            let _ = done.send(PanelTurnOutcome::Failed {
                                message: "another question is already running".to_owned(),
                                session_id: active_session_id.clone(),
                            });
                        }
                    }
                }
            }
        };

        // The run can end before the last commands and updates were taken: they count the same.
        match drain_queued_cancel(commands, active_session_id.as_deref()) {
            PendingCancel::None => {}
            PendingCancel::Interrupt => stop_requested = true,
            PendingCancel::Shutdown => {
                stop_requested = true;
                shutdown_requested = true;
            }
        }
        while let Ok(update) = update_rx.try_recv() {
            observed.apply(update, events);
        }
        let had_output = observed.had_output();
        let ObservedRun {
            session_id: observed_session_id,
            partial_text,
            ..
        } = observed;
        let stop_unconfirmed = outcome.stop_unconfirmed;
        if stop_unconfirmed {
            note_stop_unconfirmed(&[&session_id, &observed_session_id]);
        }

        let status = match outcome.status {
            // A run that failed after Stop is a stopped question: it is neither reported as a
            // failure nor asked again in a fresh session.
            RunStatus::Failed { .. } if stop_requested => RunStatus::Stopped,
            status => status,
        };
        // It had got to work, so the CLI has the session, also when it was stopped or failed
        // then: the next question goes on with it. Should the CLI refuse it, that one is asked
        // again in a fresh session.
        let completed = matches!(status, RunStatus::Completed { .. });
        if resumable && had_output && !completed && !stop_unconfirmed {
            *completed_any_turn &= should_resume;
            *active_session_id = Some(observed_session_id.clone());
            *session_established = true;
        }
        match status {
            RunStatus::Completed { final_text } => {
                *completed_any_turn = true;
                if resumable {
                    *active_session_id = Some(observed_session_id.clone());
                    *session_established = true;
                    let _ = events.send(PanelSessionEvent::SessionReady(observed_session_id));
                }
                let _ = events.send(PanelSessionEvent::TurnCompleted {
                    final_text: final_text.clone(),
                });
                return (
                    PanelTurnOutcome::Completed {
                        final_text,
                        session_id: active_session_id.clone(),
                    },
                    shutdown_requested,
                );
            }
            RunStatus::Stopped => {
                let _ = events.send(PanelSessionEvent::TurnInterrupted);
                return (
                    PanelTurnOutcome::Interrupted {
                        partial_text: partial_text.trim().to_owned(),
                        session_id: active_session_id.clone(),
                    },
                    shutdown_requested,
                );
            }
            RunStatus::Failed {
                message,
                stderr_tail,
            } => {
                // Only fall back when the CLI said that it does not have the session, and nothing
                // else: after any other failure, a network error say, the session is still there,
                // and the CLI may have worked on the question. Not beside a process that may
                // still run: a fresh session would work in the same folder.
                let refused = [&partial_text, &message]
                    .into_iter()
                    .chain(&stderr_tail)
                    .any(|said| refuses_session(said, &session_id));
                if first_resume && !had_output && refused && !stop_unconfirmed {
                    retried_fresh = true;
                    *active_session_id = None;
                    *session_established = false;
                    let _ = events.send(PanelSessionEvent::SessionReset);
                    continue;
                }
                let _ = events.send(PanelSessionEvent::TurnFailed(message.clone()));
                return (
                    PanelTurnOutcome::Failed {
                        message,
                        session_id: active_session_id.clone(),
                    },
                    shutdown_requested,
                );
            }
        }
    }
}

/// What the panel has seen of one CLI run so far.
struct ObservedRun {
    session_id: String,
    /// The run may be asked again in a fresh session, if its saved one is refused.
    first_resume: bool,
    partial_text: String,
    /// `partial_text` is not only white space.
    has_text: bool,
    /// How much of `partial_text` the panel shows.
    shown: usize,
    used_tools: bool,
}

impl ObservedRun {
    /// Whether the run got to work on the question. Plain output can also be the CLI saying that
    /// it does not have the session.
    fn had_output(&self) -> bool {
        self.used_tools
            || self.has_text
                && !(self.first_resume && refuses_session(&self.partial_text, &self.session_id))
    }

    /// Passes one run update on to the panel and keeps what the turn's outcome needs.
    fn apply(&mut self, update: RunUpdate, events: &mpsc::UnboundedSender<PanelSessionEvent>) {
        let RunUpdate::Event(event) = update else {
            return;
        };
        match event {
            RunEvent::SessionId(id) => {
                self.session_id = id.clone();
                let _ = events.send(PanelSessionEvent::SessionReady(id));
            }
            RunEvent::Step(step) => {
                self.used_tools = true;
                let _ = events.send(PanelSessionEvent::Step(step));
            }
            RunEvent::Text(text) => {
                self.has_text |= !text.trim().is_empty();
                self.partial_text.push_str(&text);
                // A refusal is not shown: the answer of the fresh session would follow it.
                if self.had_output() {
                    let unseen = self.partial_text[self.shown..].to_owned();
                    self.shown = self.partial_text.len();
                    let _ = events.send(PanelSessionEvent::TextDelta(unseen));
                }
            }
            _ => {}
        }
    }
}

/// Whether output, or a line of the errors, is a CLI's message that it cannot resume `session_id` ("No conversation
/// found with session ID: ..."). Kept narrow: an answer taken for it is asked for a second time,
/// while a refusal in other words is only shown as the output of a failed run.
pub(super) fn refuses_session(output: &str, session_id: &str) -> bool {
    const NOUNS: [&str; 4] = ["session", "conversation", "thread", "chat"];
    const LONGEST: usize = 500;
    // Asked for each piece of an answer: a long one is not searched for where its text starts.
    if output.len() > 4 * LONGEST {
        return false;
    }
    let output = output.trim();
    if output.len() > LONGEST {
        return false;
    }
    let words = |text: &str| {
        text.split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let session_id = session_id.to_lowercase();
    let first_line = output.lines().next().unwrap_or_default().to_lowercase();
    // An answer can name the session or speak of a missing one too. So a line with the id must
    // also say what is wrong with the session, and one without it must say nothing else.
    let named = first_line.contains(&session_id);
    let said = if named {
        words(&first_line.replace(&session_id, " session "))
    } else {
        words(&output.to_lowercase())
    };
    let said = said.strip_prefix("error ").unwrap_or(&said);
    NOUNS.iter().any(|noun| {
        [
            format!("no {noun} found"),
            format!("no such {noun}"),
            format!("no saved {noun}"),
            format!("{noun} not found"),
            format!("{noun} does not exist"),
            format!("{noun} expired"),
            format!("{noun} has expired"),
            format!("unknown {noun}"),
            format!("invalid {noun}"),
            format!("cannot load {noun}"),
            format!("cannot resume {noun}"),
            format!("could not resume {noun}"),
            format!("failed to resume {noun}"),
            format!("unable to resume {noun}"),
            format!("failed to load {noun}"),
            format!("could not load {noun}"),
            format!("could not find {noun}"),
            format!("no {noun} with"),
            format!("{noun} was not found"),
        ]
        .iter()
        .any(|refusal| said == refusal || named && said.contains(refusal.as_str()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_message_about_the_missing_session_is_a_refusal() {
        for refusal in [
            // Claude Code, Qwen Code and Gemini CLI.
            "No conversation found with session ID: saved-1",
            "No saved session found with ID saved-1. Run `qwen --resume` without an ID to choose.",
            "Error resuming session: Invalid session identifier \"saved-1\".\n  Searched for sessions.",
            "Error: Session 'SAVED-1' not found",
            "Error: cannot load saved-1",
            "Could not find session saved-1",
            "No session with ID saved-1",
            "Session saved-1 was not found.\nRun x --list",
            "Session expired.",
        ] {
            assert!(refuses_session(refusal, "saved-1"), "{refusal}");
        }
        for answer in [
            "Session saved-1: the owner is Ada",
            "Session saved-1: the owner was not found",
            "The \"session not found\" error comes from the proxy.",
            "No conversation found\n\nI searched all chats of last week.",
        ] {
            assert!(!refuses_session(answer, "saved-1"), "{answer}");
        }
    }

    #[tokio::test]
    async fn a_question_stopped_before_its_start_does_not_start_the_cli() {
        for cancel in [SessionCommand::Interrupt, SessionCommand::Shutdown] {
            let mut profile = crate::profile::AgentProfile::claude_host();
            // Its launch cannot be prepared: the question fails as soon as that is tried.
            profile.command = "cli {unknown} {prompt}".to_owned();
            let config = PanelSessionConfig {
                profile,
                working_dir: String::new(),
                system_prompt: String::new(),
                resume_session_id: None,
                model_override: None,
                mcp: None,
                mcp_config_directory: None,
            };
            let (commands, queued) = mpsc::unbounded_channel();
            let (events, _received) = mpsc::unbounded_channel();
            let (done, outcome) = oneshot::channel();
            let ask = SessionCommand::Ask {
                prompt: "started".to_owned(),
                fresh_prompt: "started".to_owned(),
                events,
                done,
                cancel: Default::default(),
            };
            assert!(commands.send(ask).is_ok() && commands.send(cancel).is_ok());
            drop(commands);
            run_actor(config, queued).await;
            let outcome = outcome.await.unwrap();
            assert!(
                matches!(outcome, PanelTurnOutcome::Interrupted { .. }),
                "{outcome:?}"
            );
        }
    }

    #[test]
    fn text_taken_after_the_run_ended_is_kept_like_live_text() {
        let (events, mut received) = mpsc::unbounded_channel();
        let mut observed = ObservedRun {
            session_id: "sid-1".to_owned(),
            first_resume: false,
            partial_text: String::new(),
            has_text: false,
            shown: 0,
            used_tools: false,
        };
        observed.apply(
            RunUpdate::Event(RunEvent::Text("early ".to_owned())),
            &events,
        );
        observed.apply(RunUpdate::Event(RunEvent::Text("late".to_owned())), &events);
        observed.apply(
            RunUpdate::Event(RunEvent::SessionId("sid-2".to_owned())),
            &events,
        );
        assert_eq!(observed.partial_text, "early late");
        assert!(observed.had_output());
        assert_eq!(observed.session_id, "sid-2");
        assert_eq!(
            received.try_recv().ok(),
            Some(PanelSessionEvent::TextDelta("early ".to_owned()))
        );
    }
}
