//! One text answer from the agent chosen under "Write with": a chat API or a command.

use tokio::sync::{mpsc, oneshot};

use crate::action::{AgentAction, program_name, rejects_claude_flags};
use crate::invocation::build_invocation;
use crate::profile::{AgentProfile, OutputFormat};
use crate::runner::{RunStatus, run};
use crate::template::split_command;

const COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// The flags that keep a known CLI from acting on its own. The text can quote other people, so
/// the agent must only answer. Claude Code also leaves out the user's hooks and CLAUDE.md, which
/// could change the answer.
fn text_only_args(profile: &AgentProfile) -> &'static [&'static str] {
    let program = program_name(&profile.command);
    if program == "codex" {
        // Codex refuses a second `--sandbox`, so the user's own choice stays.
        let own_sandbox = split_command(&profile.command).iter().any(|token| {
            ["-s", "--full-auto", "--yolo"].contains(&token.as_str())
                || token.starts_with("--sandbox")
                || token.starts_with("--dangerously-bypass-approvals")
        });
        if own_sandbox {
            &[]
        } else {
            &["--sandbox", "read-only"]
        }
    } else if program == "copilot" || profile.output == OutputFormat::CopilotJsonl {
        &["--deny-tool=shell", "--deny-tool=write"]
    } else if is_claude(profile) {
        &[
            // One word: `wsl.exe` or a `.cmd` file could drop an empty argument.
            "--tools=",
            "--strict-mcp-config",
            "--safe-mode",
            "--no-session-persistence",
        ]
    } else {
        &[]
    }
}

fn is_claude(profile: &AgentProfile) -> bool {
    program_name(&profile.command) == "claude"
        || (profile.output == OutputFormat::ClaudeStreamJson
            && !rejects_claude_flags(&profile.command))
}

/// Whether the agent can still use a tool while it writes a text. Only Claude Code can switch
/// all of them off: Codex and Copilot CLI keep the MCP servers of their own settings.
pub fn writes_without_tool_limit(profile: &AgentProfile) -> bool {
    // A script around Claude Code may drop our flags, and flags of the user can bring tools back.
    let limited = program_name(&profile.command) == "claude"
        && !["--tools", "--mcp-config", "--dangerously-skip-permissions"]
            .iter()
            .any(|flag| profile.command.contains(flag));
    profile.is_command() && !limited
}

/// Stops the command with its children when the answer is no longer wanted.
struct StopOnDrop(Option<oneshot::Sender<()>>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        if let Some(stop) = self.0.take() {
            let _ = stop.send(());
        }
    }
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
    plan.run
        .args
        .extend(text_only_args(profile).iter().map(|arg| (*arg).to_owned()));
    let (events, _) = mpsc::unbounded_channel();
    let (stop, stopped) = oneshot::channel();
    let _stop = StopOnDrop(Some(stop));
    // A task of its own, so it can still stop the command after this future is dropped.
    let running = tokio::spawn(run(plan, profile.output, events, stopped));
    let no_answer = || format!("no answer within {} seconds", limit.as_secs());
    let outcome = tokio::time::timeout(limit, running)
        .await
        .map_err(|_| no_answer())?
        .map_err(|error| error.to_string())?;
    match outcome.status {
        RunStatus::Completed { final_text } if !final_text.trim().is_empty() => {
            Ok(final_text.trim().to_owned())
        }
        RunStatus::Completed { .. } => Err("the model returned an empty answer".to_owned()),
        RunStatus::Failed { message, .. } => Err(message),
        RunStatus::Stopped => Err(no_answer()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_claude_code_writes_without_any_tool() {
        for (profile, flag, limited) in [
            (AgentProfile::claude_host(), "--tools=", true),
            (AgentProfile::claude_wsl(), "--tools=", true),
            (AgentProfile::copilot_host(), "--deny-tool=shell", false),
            (AgentProfile::codex_host(), "read-only", false),
        ] {
            assert!(text_only_args(&profile).contains(&flag));
            assert_eq!(!writes_without_tool_limit(&profile), limited);
        }
        let mut own_servers = AgentProfile::claude_host();
        own_servers.command.push_str(" --mcp-config own.json");
        assert!(writes_without_tool_limit(&own_servers));
        let mut wrapped = AgentProfile::claude_host();
        wrapped.command = "my-claude.sh".to_owned();
        assert!(writes_without_tool_limit(&wrapped));
        let mut own_sandbox = AgentProfile::codex_host();
        own_sandbox.command = "codex exec --sandbox=workspace-write {prompt}".to_owned();
        assert!(text_only_args(&own_sandbox).is_empty());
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

    #[cfg(unix)]
    #[tokio::test]
    async fn a_dropped_answer_stops_the_command() {
        let file = std::env::temp_dir().join(format!("writer-{}", crate::new_session_id()));
        let script = format!("sleep 1; touch {}", file.display());
        let profile = shell(&script);
        let answer = complete_text(&profile, "s", "u");
        let limit = std::time::Duration::from_millis(300);
        assert!(tokio::time::timeout(limit, answer).await.is_err());
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        assert!(!file.exists());
    }
}
