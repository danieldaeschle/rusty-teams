use tokio::sync::{mpsc, oneshot};

use crate::action::AgentAction;
use crate::invocation::{build_invocation, resume_invocation, supports_resume};
use crate::panel_session::{
    PanelSessionConfig, PanelSessionEvent, PanelTurnOutcome, SessionCommand,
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

    while let Some(command) = commands.recv().await {
        match command {
            SessionCommand::Ask {
                prompt,
                events,
                done,
            } => {
                let outcome = execute_turn(
                    &config,
                    resumable,
                    &mut active_session_id,
                    &mut session_established,
                    &prompt,
                    &events,
                    &mut commands,
                )
                .await;
                let _ = done.send(outcome);
            }
            SessionCommand::Interrupt => {}
            SessionCommand::Shutdown => break,
        }
    }
}

async fn execute_turn(
    config: &PanelSessionConfig,
    resumable: bool,
    active_session_id: &mut Option<String>,
    session_established: &mut bool,
    prompt: &str,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
) -> PanelTurnOutcome {
    let action = AgentAction::ask_chat(&config.profile.id);
    let mut retried_fresh = false;

    loop {
        let should_resume = resumable && *session_established && active_session_id.is_some();
        let session_id = if should_resume {
            active_session_id.clone().expect("checked above")
        } else {
            crate::new_session_id()
        };

        let full_prompt = if !should_resume && !config.system_prompt.is_empty() {
            format!("{}\n\n{prompt}", config.system_prompt)
        } else {
            prompt.to_owned()
        };

        let plan = if should_resume {
            resume_invocation(
                &config.profile,
                &action,
                &full_prompt,
                &session_id,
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
                return PanelTurnOutcome::Failed {
                    message: error.to_string(),
                    session_id: active_session_id.clone(),
                };
            }
        };

        let (update_tx, mut update_rx) = mpsc::unbounded_channel();
        let (stop_tx, stop_rx) = oneshot::channel();
        let mut stop_tx = Some(stop_tx);

        let run_future = run(plan, config.profile.output, update_tx, stop_rx);
        tokio::pin!(run_future);

        let mut observed_session_id = session_id.clone();
        let mut partial_text = String::new();
        let mut had_output = false;

        let outcome = loop {
            tokio::select! {
                outcome = &mut run_future => break outcome,
                Some(update) = update_rx.recv() => {
                    if let RunUpdate::Event(event) = update {
                        match event {
                            RunEvent::SessionId(id) => {
                                observed_session_id = id.clone();
                                let _ = events.send(PanelSessionEvent::SessionReady(id));
                            }
                            RunEvent::Step(step) => {
                                let _ = events.send(PanelSessionEvent::Step(step));
                            }
                            RunEvent::Text(text) => {
                                had_output = true;
                                partial_text.push_str(&text);
                                let _ = events.send(PanelSessionEvent::TextDelta(text));
                            }
                            _ => {}
                        }
                    }
                }
                command = commands.recv() => {
                    match command {
                        Some(SessionCommand::Interrupt | SessionCommand::Shutdown) | None => {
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

        // Drain any trailing events emitted right before `run_future` completed.
        while let Ok(update) = update_rx.try_recv() {
            if let RunUpdate::Event(RunEvent::SessionId(id)) = update {
                observed_session_id = id.clone();
                let _ = events.send(PanelSessionEvent::SessionReady(id));
            }
        }

        match outcome.status {
            RunStatus::Completed { final_text } => {
                if resumable {
                    *active_session_id = Some(observed_session_id.clone());
                    *session_established = true;
                    let _ = events.send(PanelSessionEvent::SessionReady(observed_session_id));
                }
                let _ = events.send(PanelSessionEvent::TurnCompleted {
                    final_text: final_text.clone(),
                });
                return PanelTurnOutcome::Completed {
                    final_text,
                    session_id: active_session_id.clone(),
                };
            }
            RunStatus::Stopped => {
                let _ = events.send(PanelSessionEvent::TurnInterrupted);
                return PanelTurnOutcome::Interrupted {
                    partial_text,
                    session_id: active_session_id.clone(),
                };
            }
            RunStatus::Failed { message, .. } => {
                if should_resume && !had_output && !retried_fresh {
                    retried_fresh = true;
                    *active_session_id = None;
                    *session_established = false;
                    continue;
                }
                let _ = events.send(PanelSessionEvent::TurnFailed(message.clone()));
                return PanelTurnOutcome::Failed {
                    message,
                    session_id: active_session_id.clone(),
                };
            }
        }
    }
}
