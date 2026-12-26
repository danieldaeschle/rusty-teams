use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const CLAUDE_COMMAND: &str =
    "claude -p --output-format stream-json --verbose --session-id {session_id}";
const COPILOT_COMMAND: &str = "copilot -p {prompt} --output-format json --session-id {session_id}";
pub(crate) const CODEX_COMMAND: &str = "codex exec --skip-git-repo-check {prompt}";
const DSH_COMMAND: &str = "dsh --profile headless {prompt}";
const HERMES_COMMAND: &str = "hermes chat --oneshot -Q -q {prompt}";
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

impl Environment {
    /// The same environment with the default WSL distro named, as long as Windows tells which one
    /// it is. The user can make another one the default at any time.
    pub fn resolved(&self) -> Environment {
        match self {
            Environment::Wsl { distro: None } => Environment::Wsl {
                distro: default_wsl_distro(),
            },
            environment => environment.clone(),
        }
    }
}

/// The unit tests compare whole command lines, which must not depend on the computer.
#[cfg(any(not(windows), test))]
fn default_wsl_distro() -> Option<String> {
    None
}

/// Where WSL lists the distributions of the user, one key each.
#[cfg(all(windows, not(test)))]
const LXSS: &str = r"Software\Microsoft\Windows\CurrentVersion\Lxss";

#[cfg(all(windows, not(test)))]
fn default_wsl_distro() -> Option<String> {
    let id = user_registry_string(LXSS, "DefaultDistribution")?;
    user_registry_string(&format!(r"{LXSS}\{id}"), "DistributionName")
}

/// Whether WSL has `distro` (`None`: its default one) for this user. A distribution that is not
/// there runs nothing, so a stop inside it that failed has nothing left to stop. True when the
/// list cannot be read.
pub(crate) fn wsl_distro_registered(distro: Option<&str>) -> bool {
    distro_among(
        registered_wsl_distros().as_deref(),
        distro
            .map(str::to_owned)
            .or_else(default_wsl_distro)
            .as_deref(),
    )
}

/// `names`: the registered distributions, `None` when they could not be read. `distro`: the one
/// asked for, `None` when no default could be found either.
fn distro_among(names: Option<&[String]>, distro: Option<&str>) -> bool {
    let Some(names) = names else {
        return true;
    };
    match distro {
        Some(distro) => names.iter().any(|name| name.eq_ignore_ascii_case(distro)),
        // Without a default WSL has no distribution, unless one is listed all the same.
        None => !names.is_empty(),
    }
}

/// The unit tests must not depend on the computer: every distribution may be there.
#[cfg(any(not(windows), test))]
fn registered_wsl_distros() -> Option<Vec<String>> {
    None
}

#[cfg(all(windows, not(test)))]
fn registered_wsl_distros() -> Option<Vec<String>> {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegEnumKeyW, RegOpenKeyExW,
    };
    use windows::core::HSTRING;

    let mut key = HKEY(std::ptr::null_mut());
    // SAFETY: `key` receives the opened key, which is closed below.
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(LXSS),
            None,
            KEY_READ,
            &mut key,
        )
    };
    if opened == ERROR_FILE_NOT_FOUND {
        // WSL has never had a distribution for this user.
        return Some(Vec::new());
    }
    if opened != ERROR_SUCCESS {
        return None;
    }
    let mut names = Some(Vec::new());
    for index in 0_u32.. {
        let mut id = [0_u16; 256];
        // SAFETY: `id` outlives the call, which is given its length.
        let read = unsafe { RegEnumKeyW(key, index, Some(&mut id[..])) };
        if read == ERROR_NO_MORE_ITEMS {
            break;
        }
        let name = (read == ERROR_SUCCESS)
            .then(|| {
                String::from_utf16(&id[..id.iter().position(|unit| *unit == 0).unwrap_or(id.len())])
                    .ok()
            })
            .flatten()
            .and_then(|id| user_registry_string(&format!(r"{LXSS}\{id}"), "DistributionName"));
        match (name, names.as_mut()) {
            (Some(name), Some(names)) => names.push(name),
            // One that cannot be read may be the one asked for.
            _ => {
                names = None;
                break;
            }
        }
    }
    // SAFETY: `key` was opened above and is not used after this.
    let _ = unsafe { RegCloseKey(key) };
    names
}

#[cfg(all(windows, not(test)))]
fn user_registry_string(key: &str, name: &str) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::HSTRING;

    let mut text = [0_u16; 256];
    let mut bytes = std::mem::size_of_val(&text) as u32;
    // SAFETY: `bytes` is the size of `text`, which outlives the call.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            &HSTRING::from(name),
            RRF_RT_REG_SZ,
            None,
            Some(text.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    }
    .ok()
    .ok()?;
    let value: Vec<u16> = text.into_iter().take_while(|unit| *unit != 0).collect();
    String::from_utf16(&value)
        .ok()
        .filter(|value| !value.is_empty())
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
    /// File flag for Claude/Copilot, or `-c` for Codex's TOML server override.
    pub mcp_config_flag: String,
    /// The Teams tools switch of an ACP agent. It is saved apart from the flag, so switching it
    /// off keeps the flag another output passes to its command. `None` in a profile saved before
    /// it existed: there a non-empty flag means on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_teams_tools: Option<bool>,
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
        // A request takes a backslash here for a slash.
        let authority_end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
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
        let host_end = trimmed.find(['/', '\\', '?', '#']).unwrap_or(trimmed.len());
        let (host, suffix) = trimmed.split_at(host_end);
        format!("{}{}", host.to_ascii_lowercase(), suffix)
    }
}

impl AgentProfile {
    /// The profile with the default WSL distro named. What looks a folder up and then starts the
    /// agent does both in that one, also when the user changes the default in between.
    pub(crate) fn in_one_distro(&self) -> Self {
        AgentProfile {
            environment: self.environment.resolved(),
            ..self.clone()
        }
    }

    /// Stable recipient fingerprint. `None` for a CLI profile that was never edited and does not
    /// run in the default WSL distro, whose name is part of it: another distro has other sessions.
    /// Editing an API profile's endpoint or account in place changes it (also when the edit returns
    /// to an earlier URL), so saved Teams-derived Q&A history is never replayed to another server
    /// or account.
    pub fn destination(&self) -> Option<String> {
        match &self.backend {
            // Revision 0 keeps transcripts saved before revisions existed.
            AgentBackend::Command => {
                let revision = self.destination_revision;
                match (&self.environment, self.environment.resolved()) {
                    (
                        Environment::Wsl { distro: None },
                        Environment::Wsl {
                            distro: Some(distro),
                        },
                    ) => Some(format!("cli#{revision}@{distro}")),
                    _ if revision == 0 => None,
                    _ => Some(format!("cli#{revision}")),
                }
            }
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

    /// Whom the profile talks to: everything that makes a new [`AgentProfile::destination`] when
    /// Settings changes it, but not how often that happened. A hash, as an API key is part of it.
    /// ACP counts as the `Text` it is saved as ([`crate::AgentSettings::to_json`]).
    pub(crate) fn recipient(&self) -> String {
        let parts = match &self.backend {
            AgentBackend::Command => {
                let output = match self.output {
                    OutputFormat::Acp => OutputFormat::Text,
                    output => output,
                };
                serde_json::json!(["cli", self.command.trim(), self.environment, output])
            }
            AgentBackend::OpenAi {
                base_url, api_key, ..
            } => serde_json::json!(["openai", normalize_endpoint_url(base_url), api_key]),
            AgentBackend::Anthropic { api_key, .. } => serde_json::json!(["anthropic", api_key]),
        };
        let hash = Sha256::digest(parts.to_string());
        hash.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// True when message action runs of this agent get the Teams tools. A CLI agent gets them
    /// through its MCP flag. An ACP agent gets them over the protocol when its switch in Settings
    /// is on, and the flag never reaches its arguments; a profile saved before the switch was its
    /// own goes by the flag, which recorded it then.
    pub fn uses_teams_mcp(&self) -> bool {
        match self.acp_teams_tools {
            Some(on) if self.output == OutputFormat::Acp => on,
            _ => !self.mcp_config_flag.trim().is_empty(),
        }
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
            acp_teams_tools: None,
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
            acp_teams_tools: None,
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
            acp_teams_tools: None,
            backend: AgentBackend::Command,
            destination_revision: 0,
        }
    }

    pub fn codex_host() -> Self {
        Self {
            id: "codex".to_string(),
            name: "Codex CLI".to_string(),
            environment: Environment::Host,
            command: CODEX_COMMAND.to_string(),
            output: OutputFormat::Text,
            mcp_config_flag: "-c".to_string(),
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

    pub fn dsh_host() -> Self {
        Self {
            id: "dsh".to_string(),
            name: "DeepSeek Harness".to_string(),
            environment: Environment::Host,
            command: DSH_COMMAND.to_string(),
            output: OutputFormat::Text,
            ..Self::default()
        }
    }

    pub fn hermes_host() -> Self {
        Self {
            id: "hermes".to_string(),
            name: "Hermes Agent".to_string(),
            environment: Environment::Host,
            command: HERMES_COMMAND.to_string(),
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
            acp_teams_tools: None,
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
    fn an_endpoint_keeps_the_case_of_its_path() {
        for (written, normal) in [
            ("HTTPS://Me@API.Example/V1/", "https://Me@api.example/V1"),
            (
                r"https://API.Example\TenantA/v1",
                r"https://api.example\TenantA/v1",
            ),
            (r"API.Example\TenantA", r"api.example\TenantA"),
        ] {
            assert_eq!(super::normalize_endpoint_url(written), normal);
        }
    }

    #[test]
    fn a_wsl_distribution_counts_as_gone_only_when_the_list_says_so() {
        let names = ["Ubuntu".to_owned(), "Debian".to_owned()];
        // A stop in a distribution WSL does not have confirms; one it has, or might have, does not.
        assert!(distro_among(Some(&names), Some("debian")));
        assert!(!distro_among(Some(&names), Some("Arch")));
        assert!(!distro_among(Some(&[]), Some("Ubuntu")));
        assert!(distro_among(None, Some("Arch")));
        // No default: WSL has no distribution, unless the list names one all the same.
        assert!(!distro_among(Some(&[]), None));
        assert!(distro_among(Some(&names), None));
        assert!(distro_among(None, None));
        // The tests never read the computer's WSL.
        assert!(wsl_distro_registered(Some("Arch")));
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

    #[test]
    fn the_acp_switch_decides_the_teams_tools_and_leaves_the_flag_to_other_outputs() {
        let acp = |flag: &str, switch: Option<bool>| AgentProfile {
            output: OutputFormat::Acp,
            mcp_config_flag: flag.to_owned(),
            acp_teams_tools: switch,
            ..AgentProfile::default()
        };
        assert!(!acp("--additional-mcp-config", Some(false)).uses_teams_mcp());
        assert!(acp("", Some(true)).uses_teams_mcp());
        // A profile saved before the switch was its own: the flag recorded it.
        assert!(acp("--additional-mcp-config", None).uses_teams_mcp());
        assert!(!acp(" ", None).uses_teams_mcp());
        // Another output goes by its own flag.
        let copilot = AgentProfile {
            output: OutputFormat::CopilotJsonl,
            ..acp("--additional-mcp-config", Some(false))
        };
        assert!(copilot.uses_teams_mcp());

        let saved: AgentProfile =
            serde_json::from_str(r#"{"output":"Acp","mcp_config_flag":"--mcp-config"}"#).unwrap();
        assert_eq!(saved.acp_teams_tools, None);
        assert!(saved.uses_teams_mcp());
        let unset = serde_json::to_value(AgentProfile::default()).unwrap();
        assert!(unset.get("acp_teams_tools").is_none());
    }
}
