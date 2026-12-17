use serde::{Deserialize, Serialize};

const CLAUDE_COMMAND: &str =
    "claude -p --output-format stream-json --verbose --session-id {session_id}";
const COPILOT_COMMAND: &str = "copilot -p {prompt} --output-format json --session-id {session_id}";
pub(crate) const LEGACY_CLAUDE_WSL_OPEN_SESSION: &str =
    "wt.exe wsl.exe --cd {cwd} -e claude --resume {session_id}";
pub(crate) const LEGACY_COPILOT_WSL_OPEN_SESSION: &str =
    "wt.exe wsl.exe --cd {cwd} -e copilot --resume {session_id}";
const CLAUDE_WSL_OPEN_SESSION: &str =
    "wt.exe wsl.exe --cd {cwd} -e sh -lc \"exec claude --resume {session_id}\"";
const COPILOT_WSL_OPEN_SESSION: &str =
    "wt.exe wsl.exe --cd {cwd} -e sh -lc \"exec copilot --resume {session_id}\"";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Environment {
    #[default]
    Host,
    Wsl {
        distro: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputFormat {
    #[default]
    ClaudeStreamJson,
    CopilotJsonl,
    Acp,
    #[serde(other)]
    Text,
}

/// Where a run is answered. Missing JSON stays a command, so older settings keep working.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentBackend {
    #[default]
    Command,
    OpenAi {
        base_url: String,
        model: String,
        #[serde(default)]
        api_key: String,
    },
    Anthropic {
        model: String,
        #[serde(default)]
        api_key: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentProfile {
    pub id: String,
    pub name: String,
    pub environment: Environment,
    pub command: String,
    pub output: OutputFormat,
    pub open_session_command: String,
    pub mcp_config_flag: String,
    pub backend: AgentBackend,
    /// Advanced by Settings each time the API endpoint (or a CLI agent's command or WSL distro) is
    /// edited, so a later edit back to an earlier value is still a new destination: history and
    /// native sessions saved for the old one are not restored.
    pub destination_revision: u64,
}

/// Windows Terminal exists only on Windows; elsewhere a preset has no open session command.
fn windows_terminal(command: &str) -> String {
    if cfg!(windows) {
        command.to_string()
    } else {
        String::new()
    }
}

/// Normalizes an API endpoint URL for destination fingerprinting: trims whitespace and trailing
/// slashes, lowercases only the scheme and host, and preserves path/query case as written so
/// path-case edits on case-sensitive servers clear saved history.
pub fn normalize_endpoint_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, suffix) = rest.split_at(authority_end);
        let normalized_authority = match authority.rsplit_once('@') {
            Some((userinfo, host)) => format!("{userinfo}@{}", host.to_ascii_lowercase()),
            None => authority.to_ascii_lowercase(),
        };
        format!(
            "{}://{}{}",
            scheme.to_ascii_lowercase(),
            normalized_authority,
            suffix
        )
    } else {
        let host_end = trimmed.find(['/', '?', '#']).unwrap_or(trimmed.len());
        let (host, suffix) = trimmed.split_at(host_end);
        format!("{}{}", host.to_ascii_lowercase(), suffix)
    }
}

impl AgentProfile {
    /// Stable recipient fingerprint for API-backed profiles (`None` for local CLI profiles).
    /// Editing an API profile's endpoint or account in place changes it (also when the edit returns
    /// to an earlier URL), so saved Teams-derived Q&A history is never replayed to another server
    /// or account.
    pub fn destination(&self) -> Option<String> {
        match &self.backend {
            // Revision 0 keeps transcripts saved before revisions existed.
            AgentBackend::Command => match self.destination_revision {
                0 => None,
                revision => Some(format!("cli#{revision}")),
            },
            AgentBackend::OpenAi { base_url, .. } => {
                let url = normalize_endpoint_url(base_url);
                Some(match self.destination_revision {
                    0 => format!("openai:{url}"),
                    revision => format!("openai#{revision}:{url}"),
                })
            }
            AgentBackend::Anthropic { .. } => Some(match self.destination_revision {
                0 => "anthropic".to_owned(),
                revision => format!("anthropic#{revision}"),
            }),
        }
    }

    /// True when message action runs of this agent reach the read-write Teams MCP server, through
    /// a config flag. Never for ACP agents: their actions get no Teams MCP server (the chat Agents
    /// panel's read-only endpoint is not this one), so they cannot schedule wakeups or take part
    /// in draft revisions.
    pub fn uses_teams_mcp(&self) -> bool {
        !self.mcp_config_flag.is_empty() && self.output != OutputFormat::Acp
    }

    pub fn is_command(&self) -> bool {
        matches!(self.backend, AgentBackend::Command)
    }

    pub fn is_chat(&self) -> bool {
        !self.is_command()
    }

    pub fn backend_label(&self) -> String {
        match &self.backend {
            AgentBackend::Command => String::new(),
            AgentBackend::OpenAi {
                base_url, model, ..
            } => {
                let model = if model.is_empty() { "no model" } else { model };
                format!("{model} · {base_url}")
            }
            AgentBackend::Anthropic { model, .. } => {
                let model = if model.is_empty() { "no model" } else { model };
                format!("Anthropic · {model}")
            }
        }
    }

    pub fn command_program(&self) -> &str {
        self.command.split_whitespace().next().unwrap_or("")
    }

    pub(crate) fn migrate_open_session_command(&mut self) {
        let replacement = match self.open_session_command.as_str() {
            LEGACY_CLAUDE_WSL_OPEN_SESSION => CLAUDE_WSL_OPEN_SESSION,
            LEGACY_COPILOT_WSL_OPEN_SESSION => COPILOT_WSL_OPEN_SESSION,
            _ => return,
        };
        self.open_session_command = replacement.to_string();
    }

    pub(crate) fn migrate_legacy_presets(&mut self) {
        self.migrate_open_session_command();
    }

    pub fn claude_wsl() -> Self {
        Self {
            id: "claude".to_string(),
            name: "Claude Code (WSL)".to_string(),
            environment: Environment::Wsl { distro: None },
            command: CLAUDE_COMMAND.to_string(),
            output: OutputFormat::ClaudeStreamJson,
            open_session_command: CLAUDE_WSL_OPEN_SESSION.to_string(),
            mcp_config_flag: "--mcp-config".to_string(),
            backend: AgentBackend::Command,
            destination_revision: 0,
        }
    }

    pub fn claude_host() -> Self {
        Self {
            id: "claude-host".to_string(),
            name: "Claude Code".to_string(),
            environment: Environment::Host,
            command: CLAUDE_COMMAND.to_string(),
            output: OutputFormat::ClaudeStreamJson,
            open_session_command: windows_terminal("wt.exe -d {cwd} claude --resume {session_id}"),
            mcp_config_flag: "--mcp-config".to_string(),
            backend: AgentBackend::Command,
            destination_revision: 0,
        }
    }

    pub fn copilot_host() -> Self {
        Self {
            id: "copilot-host".to_string(),
            name: "Copilot CLI".to_string(),
            environment: Environment::Host,
            command: COPILOT_COMMAND.to_string(),
            output: OutputFormat::CopilotJsonl,
            open_session_command: windows_terminal("wt.exe -d {cwd} copilot --resume {session_id}"),
            mcp_config_flag: "--additional-mcp-config".to_string(),
            backend: AgentBackend::Command,
            destination_revision: 0,
        }
    }

    pub fn codex_host() -> Self {
        Self {
            id: "codex".to_string(),
            name: "Codex CLI".to_string(),
            environment: Environment::Host,
            command: "codex exec --skip-git-repo-check {prompt}".to_string(),
            output: OutputFormat::Text,
            ..Self::default()
        }
    }

    pub fn cursor_host() -> Self {
        Self {
            id: "cursor".to_string(),
            name: "Cursor CLI".to_string(),
            environment: Environment::Host,
            command: "agent -p --trust --approve-mcps {prompt}".to_string(),
            output: OutputFormat::Text,
            ..Self::default()
        }
    }

    pub fn agy_host() -> Self {
        Self {
            id: "agy".to_string(),
            name: "Antigravity CLI".to_string(),
            environment: Environment::Host,
            command: "agy -p {prompt}".to_string(),
            output: OutputFormat::Text,
            ..Self::default()
        }
    }

    pub fn ollama() -> Self {
        Self::open_ai("ollama", "Ollama", "http://127.0.0.1:11434/v1", "", "")
    }

    pub fn openai() -> Self {
        Self::open_ai(
            "openai",
            "OpenAI",
            "https://api.openai.com/v1",
            "gpt-4o",
            "",
        )
    }

    pub fn openrouter() -> Self {
        Self::open_ai(
            "openrouter",
            "OpenRouter",
            "https://openrouter.ai/api/v1",
            "openrouter/auto",
            "",
        )
    }

    pub fn openai_compatible() -> Self {
        Self::open_ai(
            "openai-compatible",
            "OpenAI-compatible",
            "http://127.0.0.1:8080/v1",
            "",
            "",
        )
    }

    pub fn anthropic() -> Self {
        Self {
            id: "anthropic".to_string(),
            name: "Anthropic".to_string(),
            backend: AgentBackend::Anthropic {
                model: "claude-sonnet-4-5".to_string(),
                api_key: String::new(),
            },
            ..Self::default()
        }
    }

    fn open_ai(id: &str, name: &str, base_url: &str, model: &str, api_key: &str) -> Self {
        Self {
            id: id.to_string(),
            name: name.to_string(),
            backend: AgentBackend::OpenAi {
                base_url: base_url.to_string(),
                model: model.to_string(),
                api_key: api_key.to_string(),
            },
            ..Self::default()
        }
    }

    pub fn copilot_wsl() -> Self {
        Self {
            id: "copilot".to_string(),
            name: "Copilot CLI (WSL)".to_string(),
            environment: Environment::Wsl { distro: None },
            command: COPILOT_COMMAND.to_string(),
            output: OutputFormat::CopilotJsonl,
            open_session_command: COPILOT_WSL_OPEN_SESSION.to_string(),
            mcp_config_flag: "--additional-mcp-config".to_string(),
            backend: AgentBackend::Command,
            destination_revision: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api(base_url: &str, destination_revision: u64) -> AgentProfile {
        AgentProfile {
            backend: AgentBackend::OpenAi {
                base_url: base_url.to_owned(),
                model: "m".to_owned(),
                api_key: String::new(),
            },
            destination_revision,
            ..AgentProfile::default()
        }
    }

    #[test]
    fn an_endpoint_edited_back_to_an_earlier_url_is_a_new_destination() {
        let first = api("https://x.example/v1", 0).destination();
        assert_eq!(first.as_deref(), Some("openai:https://x.example/v1"));
        // Host case and a trailing slash do not change where requests go.
        assert_eq!(api("https://X.example/v1/", 0).destination(), first);
        // Edited to Y and back to X: two revisions later it no longer matches the old history.
        let back = api("https://x.example/v1", 2).destination();
        assert_ne!(back, first);
        assert_eq!(back.as_deref(), Some("openai#2:https://x.example/v1"));
        assert_eq!(AgentProfile::default().destination(), None);
        let edited_cli = AgentProfile {
            destination_revision: 1,
            ..AgentProfile::default()
        };
        assert_eq!(edited_cli.destination().as_deref(), Some("cli#1"));
    }

    #[test]
    fn another_anthropic_account_is_another_destination() {
        let anthropic = |destination_revision| AgentProfile {
            backend: AgentBackend::Anthropic {
                model: "m".to_owned(),
                api_key: "k".to_owned(),
            },
            destination_revision,
            ..AgentProfile::default()
        };
        // Revision 0 still matches the transcripts saved before revisions existed.
        assert_eq!(anthropic(0).destination().as_deref(), Some("anthropic"));
        assert_eq!(anthropic(3).destination().as_deref(), Some("anthropic#3"));
    }
}
