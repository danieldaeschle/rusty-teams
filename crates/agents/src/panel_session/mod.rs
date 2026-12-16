pub(crate) mod acp;
mod claude;
mod codex;
mod jsonrpc;
mod oneshot;
pub mod policy;

use std::path::PathBuf;

use tokio::process::Child;
use tokio::sync::{mpsc, oneshot as tokio_oneshot};

use crate::invocation::{Invocation, McpEndpoint, supports_resume};
use crate::profile::{AgentProfile, OutputFormat};
use crate::runner::run_stop_invocation;
use crate::template::split_command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelProtocol {
    ClaudeStreamJson,
    CodexAppServer,
    Acp,
    CliOneShot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelSessionConfig {
    pub profile: AgentProfile,
    pub working_dir: String,
    pub system_prompt: String,
    pub resume_session_id: Option<String>,
    pub mcp: Option<McpEndpoint>,
    pub mcp_config_directory: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelSessionEvent {
    SessionReady(String),
    Step(String),
    TextDelta(String),
    TurnCompleted { final_text: String },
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
}

pub(crate) enum SessionCommand {
    Ask {
        prompt: String,
        events: mpsc::UnboundedSender<PanelSessionEvent>,
        done: tokio_oneshot::Sender<PanelTurnOutcome>,
    },
    Interrupt,
    Shutdown,
}

/// Cloneable handle that interrupts the currently running turn without tearing down the session.
#[derive(Clone)]
pub struct PanelInterruptHandle {
    commands: mpsc::UnboundedSender<SessionCommand>,
}

impl PanelInterruptHandle {
    pub fn interrupt(&self) {
        let _ = self.commands.send(SessionCommand::Interrupt);
    }

    pub fn shutdown(&self) {
        let _ = self.commands.send(SessionCommand::Shutdown);
    }
}

/// A long-lived, protocol-native CLI agent session backing one chat Agents panel conversation.
pub struct PanelSession {
    protocol: PanelProtocol,
    stateful: bool,
    commands: mpsc::UnboundedSender<SessionCommand>,
    session_id: Option<String>,
    task: tokio::task::JoinHandle<()>,
}

impl PanelSession {
    /// Spawns the session actor on the current Tokio runtime.
    pub fn start(config: PanelSessionConfig) -> Self {
        let protocol = detect_panel_protocol(&config.profile);
        let stateful = match protocol {
            PanelProtocol::ClaudeStreamJson
            | PanelProtocol::CodexAppServer
            | PanelProtocol::Acp => true,
            PanelProtocol::CliOneShot => supports_resume(&config.profile),
        };
        let session_id = config.resume_session_id.clone();
        let (commands_tx, commands_rx) = mpsc::unbounded_channel();
        let task = match protocol {
            PanelProtocol::ClaudeStreamJson => tokio::spawn(claude::run_actor(config, commands_rx)),
            PanelProtocol::CodexAppServer => tokio::spawn(codex::run_actor(config, commands_rx)),
            PanelProtocol::Acp => tokio::spawn(acp::run_actor(config, commands_rx)),
            PanelProtocol::CliOneShot => tokio::spawn(oneshot::run_actor(config, commands_rx)),
        };
        Self {
            protocol,
            stateful,
            commands: commands_tx,
            session_id,
            task,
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
        }
    }

    pub fn interrupt(&self) {
        let _ = self.commands.send(SessionCommand::Interrupt);
    }

    pub async fn ask(
        &mut self,
        prompt: String,
        events: mpsc::UnboundedSender<PanelSessionEvent>,
    ) -> PanelTurnOutcome {
        let (done_tx, done_rx) = tokio_oneshot::channel();
        if self
            .commands
            .send(SessionCommand::Ask {
                prompt,
                events,
                done: done_tx,
            })
            .is_err()
        {
            return PanelTurnOutcome::Failed {
                message: "the agent session is closed".to_owned(),
                session_id: self.session_id.clone(),
            };
        }
        match done_rx.await {
            Ok(outcome) => {
                if let Some(id) = outcome.session_id() {
                    self.session_id = Some(id.to_owned());
                }
                outcome
            }
            Err(_) => PanelTurnOutcome::Failed {
                message: "the agent session stopped unexpectedly".to_owned(),
                session_id: self.session_id.clone(),
            },
        }
    }

    pub fn shutdown(&mut self) {
        let _ = self.commands.send(SessionCommand::Shutdown);
    }
}

impl Drop for PanelSession {
    fn drop(&mut self) {
        let _ = self.commands.send(SessionCommand::Shutdown);
        if self.task.is_finished() {
            return;
        }
        // Let the actor receive Shutdown and close child stdin cleanly; `kill_on_drop` is the backstop.
    }
}

/// Detects the native app-interface protocol for a CLI profile.
pub fn detect_panel_protocol(profile: &AgentProfile) -> PanelProtocol {
    if profile.output == OutputFormat::Acp {
        return PanelProtocol::Acp;
    }
    let tokens = split_command(&profile.command);
    let program = tokens
        .first()
        .map(|token| normalized_program(token))
        .unwrap_or_default();
    if program == "agy" || tokens.iter().skip(1).any(|token| token == "acp") {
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

fn normalized_program(program: &str) -> String {
    let lower = program.to_ascii_lowercase();
    let base = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
    [".exe", ".cmd", ".bat"]
        .iter()
        .find_map(|suffix| base.strip_suffix(suffix))
        .unwrap_or(base)
        .to_owned()
}

pub(crate) async fn kill_child_process(child: &mut Child) {
    #[cfg(windows)]
    if let Some(process_id) = child.id() {
        let invocation = Invocation {
            program: "taskkill".to_owned(),
            args: ["/PID", &process_id.to_string(), "/T", "/F"]
                .map(String::from)
                .to_vec(),
            cwd: None,
            stdin: None,
        };
        run_stop_invocation(&invocation).await;
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
