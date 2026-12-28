//! One text answer from the agent chosen under "Write with": a chat API or a command.

use tokio::sync::{mpsc, oneshot};

use crate::action::{AgentAction, program_name, rejects_claude_flags};
use crate::invocation::build_invocation;
use crate::profile::{AgentProfile, OutputFormat};
use crate::runner::{RunStatus, run};

const COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// The flags that keep a known CLI from acting on its own. The text can quote other people, so
/// the agent must only answer. Claude Code also leaves out the user's hooks and CLAUDE.md, which
/// could change the answer. `None` when the CLI has no such flags.
fn text_only_args(profile: &AgentProfile) -> Option<&'static [&'static str]> {
    let program = program_name(&profile.command);
    if program == "codex" {
        Some(&["--sandbox", "read-only", "--ephemeral"])
    } else if program == "copilot" || profile.output == OutputFormat::CopilotJsonl {
        Some(&["--deny-tool=shell", "--deny-tool=write"])
    } else if program == "claude"
        || (profile.output == OutputFormat::ClaudeStreamJson
            && !rejects_claude_flags(&profile.command))
    {
        Some(&[
            "--tools",
            "",
            "--strict-mcp-config",
            "--safe-mode",
            "--no-session-persistence",
        ])
    } else {
        None
    }
}

/// Whether the agent can still use its tools while it writes a text.
pub fn writes_without_tool_limit(profile: &AgentProfile) -> bool {
    profile.is_command() && text_only_args(profile).is_none()
}

pub async fn complete_text(
    profile: &AgentProfile,
    system: &str,
    user: &str,
) -> Result<String, String> {
    if profile.is_chat() {
        return crate::chat::complete_text(profile, system, user).await;
    }
    run_command(profile, &format!("{system}\n\n{user}"), COMMAND_TIMEOUT).await
}

async fn run_command(
    profile: &AgentProfile,
    prompt: &str,
    limit: std::time::Duration,
) -> Result<String, String> {
    let action = AgentAction {
        extra_args: String::new(),
        ..AgentAction::answer_this(&profile.id)
    };
    let session_id = crate::new_session_id();
    let mut plan = build_invocation(profile, &action, prompt, &session_id, None, None)
        .map_err(|error| error.to_string())?;
    plan.run.args.extend(
        text_only_args(profile)
            .unwrap_or_default()
            .iter()
            .map(|arg| (*arg).to_owned()),
    );
    let (events, _) = mpsc::unbounded_channel();
    let (stop, stopped) = oneshot::channel();
    let timer = tokio::spawn(async move {
        tokio::time::sleep(limit).await;
        let _ = stop.send(());
    });
    let outcome = run(plan, profile.output, events, stopped).await;
    timer.abort();
    match outcome.status {
        RunStatus::Completed { final_text } if !final_text.trim().is_empty() => {
            Ok(final_text.trim().to_owned())
        }
        RunStatus::Completed { .. } => Err("the model returned an empty answer".to_owned()),
        RunStatus::Failed { message, .. } => Err(message),
        RunStatus::Stopped => Err(format!("no answer within {} seconds", limit.as_secs())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_clis_write_without_their_tools() {
        for (profile, flag) in [
            (AgentProfile::claude_host(), "--tools"),
            (AgentProfile::claude_wsl(), "--tools"),
            (AgentProfile::copilot_host(), "--deny-tool=shell"),
            (AgentProfile::codex_host(), "read-only"),
        ] {
            assert!(text_only_args(&profile).unwrap().contains(&flag));
            assert!(!writes_without_tool_limit(&profile), "{}", profile.name);
        }
        for profile in [
            AgentProfile::cursor_host(),
            AgentProfile::agy_host(),
            AgentProfile::dsh_host(),
            AgentProfile::hermes_host(),
            AgentProfile::opencode_host(),
        ] {
            assert!(writes_without_tool_limit(&profile), "{}", profile.name);
        }
        assert!(!writes_without_tool_limit(&AgentProfile::ollama()));
    }

    #[cfg(unix)]
    fn shell(script: &str) -> AgentProfile {
        AgentProfile {
            id: "shell".to_owned(),
            command: format!("sh -c '{script}' sh {{prompt}}"),
            output: OutputFormat::Text,
            ..AgentProfile::default()
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_gets_both_prompts_and_answers_with_its_text() {
        let answer = complete_text(&shell("printf %s \"$1\""), "Fix it.", "helo").await;
        assert_eq!(answer.unwrap(), "Fix it.\n\nhelo");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_fails_says_why() {
        let answer = complete_text(&shell("echo signed out >&2; exit 1"), "s", "u").await;
        assert_eq!(answer.unwrap_err(), "signed out");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_hangs_is_stopped() {
        let limit = std::time::Duration::from_millis(100);
        let started = std::time::Instant::now();
        let answer = run_command(&shell("sleep 30"), "u", limit).await;
        assert!(answer.unwrap_err().starts_with("no answer within"));
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }
}
