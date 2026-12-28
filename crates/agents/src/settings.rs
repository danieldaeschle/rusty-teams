use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::action::AgentAction;
use crate::profile::{AgentBackend, AgentProfile};
use crate::template::{is_known_placeholder, placeholders_in};

pub const SETTINGS_KEY: &str = "agents.settings";
pub const DEFAULT_PROOFREAD_PROMPT: &str = "Correct spelling, grammar, punctuation and wrongly used words. Keep the wording, tone, meaning and language otherwise. If nothing is wrong, return the text unchanged.";
pub const RECENT_WORKING_DIR_LIMIT: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SettingsProblem {
    #[error("action {action_id} references unknown agent {agent_id}")]
    UnknownAgent { action_id: String, agent_id: String },
    #[error("agent {agent_id} has an empty command")]
    EmptyCommand { agent_id: String },
    #[error("{item_id} uses unknown placeholder {{{placeholder}}}")]
    UnknownPlaceholder {
        item_id: String,
        placeholder: String,
    },
    #[error("agent {agent_id} has an empty model")]
    EmptyModel { agent_id: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentSettings {
    pub agents: Vec<AgentProfile>,
    pub actions: Vec<AgentAction>,
    pub resume_interrupted_runs: bool,
    pub recent_working_dirs: HashMap<String, Vec<String>>,
    /// Empty means Microsoft Copilot. Otherwise the id of an agent.
    pub write_with: String,
    /// What "Proofread" asks the user's own agent. Empty means `DEFAULT_PROOFREAD_PROMPT`.
    pub proofread_prompt: String,
    /// Config folders besides `~/.claude` whose `sessions` folder lists running sessions, such
    /// as the `CLAUDE_CONFIG_DIR` of a second Claude Code profile.
    pub session_folders: Vec<String>,
}

impl Default for AgentSettings {
    fn default() -> Self {
        Self {
            agents: if cfg!(windows) {
                vec![AgentProfile::claude_wsl(), AgentProfile::copilot_wsl()]
            } else {
                vec![
                    host_preset_of(AgentProfile::claude_wsl()),
                    host_preset_of(AgentProfile::copilot_wsl()),
                ]
            },
            actions: vec![
                AgentAction::answer_this("claude"),
                AgentAction::build_this("claude"),
            ],
            resume_interrupted_runs: true,
            recent_working_dirs: HashMap::new(),
            write_with: String::new(),
            proofread_prompt: String::new(),
            session_folders: Vec::new(),
        }
    }
}

/// WSL exists only on Windows: elsewhere the same agent runs on this computer. It keeps its id,
/// so actions, stored runs and agent labels still find it.
fn host_preset_of(wsl: AgentProfile) -> AgentProfile {
    let host = if wsl.id == AgentProfile::copilot_wsl().id {
        AgentProfile::copilot_host()
    } else {
        AgentProfile::claude_host()
    };
    AgentProfile { id: wsl.id, ..host }
}

/// True when the command starts Windows Terminal, by any path or case.
fn runs_windows_terminal(command: &str) -> bool {
    let program = crate::template::split_command(command)
        .into_iter()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    program.rsplit(['/', '\\']).next() == Some("wt.exe")
}

fn check_placeholders(item_id: &str, texts: &[&str], problems: &mut Vec<SettingsProblem>) {
    for text in texts {
        for placeholder in placeholders_in(text) {
            if !is_known_placeholder(&placeholder) {
                problems.push(SettingsProblem::UnknownPlaceholder {
                    item_id: item_id.to_string(),
                    placeholder,
                });
            }
        }
    }
}

impl AgentSettings {
    /// Agent chosen under «Write with», or `None` for Microsoft Copilot.
    pub fn write_with_profile(&self) -> Option<&AgentProfile> {
        if self.write_with.is_empty() {
            return None;
        }
        self.agents.iter().find(|agent| agent.id == self.write_with)
    }

    pub fn proofread_prompt(&self) -> &str {
        let own = self.proofread_prompt.trim();
        if own.is_empty() {
            DEFAULT_PROOFREAD_PROMPT
        } else {
            own
        }
    }

    /// Keeps the default out of the saved settings, so a better one reaches everybody.
    pub fn set_proofread_prompt(&mut self, prompt: &str) {
        self.proofread_prompt = if prompt.trim() == DEFAULT_PROOFREAD_PROMPT {
            String::new()
        } else {
            prompt.to_owned()
        };
    }

    /// Each action with its agent. An action whose agent was deleted is left out.
    pub fn actions_with_agent(&self) -> impl Iterator<Item = (&AgentAction, &AgentProfile)> {
        self.actions.iter().filter_map(|action| {
            let agent = self
                .agents
                .iter()
                .find(|agent| agent.id == action.agent_id)?;
            Some((action, agent))
        })
    }

    /// Deletes an agent and gives its actions to the first one left, whose name comes back when
    /// there was an action to give.
    pub fn remove_agent(&mut self, agent_id: &str) -> Option<String> {
        self.agents.retain(|agent| agent.id != agent_id);
        // A new agent can get the same id, and must not become the writer unasked.
        if self.write_with == agent_id {
            self.write_with.clear();
        }
        let heir = self.agents.first()?;
        let mut given = false;
        for action in &mut self.actions {
            if action.agent_id == agent_id {
                action.agent_id = heir.id.clone();
                given = true;
            }
        }
        given.then(|| heir.name.clone())
    }

    /// True when the agent exists and has a command to open its sessions.
    pub fn can_open_session(&self, agent_id: &str) -> bool {
        // `find`, like the click, so a duplicate id cannot show a button the click cannot use.
        self.agents
            .iter()
            .find(|agent| agent.id == agent_id)
            .is_some_and(|agent| !agent.open_session_command.trim().is_empty())
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }

    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        let mut settings: Self = serde_json::from_str(json)?;
        for agent in &mut settings.agents {
            agent.migrate_open_session_command();
            if agent.command == crate::profile::CODEX_COMMAND && agent.mcp_config_flag.is_empty() {
                agent.mcp_config_flag = "-c".to_string();
            }
            // Installs off Windows saved the WSL presets before they were OS-aware; unedited ones move.
            if !cfg!(windows)
                && (*agent == AgentProfile::claude_wsl() || *agent == AgentProfile::copilot_wsl())
            {
                *agent = host_preset_of(agent.clone());
            }
            // Windows Terminal never starts off Windows; an empty command hides "Open session".
            if !cfg!(windows) && runs_windows_terminal(&agent.open_session_command) {
                agent.open_session_command.clear();
            }
        }
        for action in &mut settings.actions {
            action.migrate_defaults();
        }
        Ok(settings)
    }

    pub fn recent_working_dirs_of(&self, agent_id: &str) -> &[String] {
        self.recent_working_dirs
            .get(agent_id)
            .map_or(&[], Vec::as_slice)
    }

    pub fn remember_working_dir(&mut self, agent_id: &str, working_dir: &str) {
        let recent = self
            .recent_working_dirs
            .entry(agent_id.to_owned())
            .or_default();
        recent.retain(|existing| existing != working_dir);
        recent.insert(0, working_dir.to_owned());
        recent.truncate(RECENT_WORKING_DIR_LIMIT);
    }

    pub fn validate(&self) -> Vec<SettingsProblem> {
        let mut problems = Vec::new();
        for agent in &self.agents {
            if agent.is_command() && agent.command.trim().is_empty() {
                problems.push(SettingsProblem::EmptyCommand {
                    agent_id: agent.id.clone(),
                });
            }
            let model = match &agent.backend {
                AgentBackend::OpenAi { model, .. } | AgentBackend::Anthropic { model, .. } => {
                    model.as_str()
                }
                AgentBackend::Command => "",
            };
            if agent.is_chat() && model.trim().is_empty() {
                problems.push(SettingsProblem::EmptyModel {
                    agent_id: agent.id.clone(),
                });
            }
            check_placeholders(
                &agent.id,
                &[&agent.command, &agent.open_session_command],
                &mut problems,
            );
        }
        for action in &self.actions {
            if !self.agents.iter().any(|agent| agent.id == action.agent_id) {
                problems.push(SettingsProblem::UnknownAgent {
                    action_id: action.id.clone(),
                    agent_id: action.agent_id.clone(),
                });
            }
            check_placeholders(
                &action.id,
                &[&action.prompt_template, &action.extra_args],
                &mut problems,
            );
        }
        problems
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_round_trips_and_is_valid() {
        let settings = AgentSettings::default();
        let loaded = AgentSettings::from_json(&settings.to_json()).unwrap();
        assert_eq!(loaded, settings);
        assert!(settings.validate().is_empty());
    }

    #[test]
    fn default_agents_run_where_the_app_runs() {
        let settings = AgentSettings::default();
        for agent in &settings.agents {
            assert_eq!(
                matches!(agent.environment, crate::profile::Environment::Wsl { .. }),
                cfg!(windows),
                "{}",
                agent.id
            );
            if !cfg!(windows) {
                assert_eq!(agent.open_session_command, "", "{}", agent.id);
            }
        }
        let ids: Vec<&str> = settings
            .agents
            .iter()
            .map(|agent| agent.id.as_str())
            .collect();
        assert_eq!(ids, ["claude", "copilot"]);
    }

    #[test]
    fn saved_wsl_presets_move_to_this_computer_off_windows() {
        let mut saved = AgentSettings::default();
        saved.agents = vec![AgentProfile::claude_wsl(), AgentProfile::copilot_wsl()];
        let mut edited = AgentProfile::claude_wsl();
        edited.id = "mine".to_string();
        edited.command.push_str(" --model opus");
        saved.agents.push(edited.clone());
        let mut legacy = AgentProfile::claude_wsl();
        legacy.open_session_command = crate::profile::LEGACY_CLAUDE_WSL_OPEN_SESSION.to_string();
        saved.agents.push(legacy);
        let mut kitty = AgentProfile::claude_host();
        kitty.id = "kitty".to_string();
        kitty.open_session_command = "kitty claude --resume {session_id}".to_string();
        saved.agents.push(kitty);
        for (index, command) in [
            r#""wt.exe" -d {cwd} claude"#,
            r"WT.EXE claude",
            r"C:\Users\me\AppData\Local\Microsoft\WindowsApps\wt.exe claude",
            "wt.exe-shim claude",
        ]
        .iter()
        .enumerate()
        {
            let mut agent = AgentProfile::claude_host();
            agent.id = format!("wt{index}");
            agent.open_session_command = command.to_string();
            saved.agents.push(agent);
        }
        let loaded = AgentSettings::from_json(&saved.to_json()).unwrap();
        let opens = |index: usize| !loaded.agents[index].open_session_command.is_empty();
        assert_eq!(
            loaded.agents[3].environment,
            if cfg!(windows) {
                crate::profile::Environment::Wsl { distro: None }
            } else {
                crate::profile::Environment::Host
            }
        );
        assert!(opens(4));
        assert_eq!(
            [opens(5), opens(6), opens(7)],
            [cfg!(windows); 3],
            "wt.exe by any path or case"
        );
        assert!(opens(8), "wt.exe-shim is another program");
        if cfg!(windows) {
            let mut expected = saved.agents.clone();
            expected[3] = AgentProfile::claude_wsl();
            assert_eq!(loaded.agents, expected);
        } else {
            assert_eq!(loaded.agents[..2], AgentSettings::default().agents[..]);
        }
        assert_eq!(loaded.agents[2].command, edited.command);
        assert_eq!(
            loaded.agents[2].open_session_command.is_empty(),
            !cfg!(windows)
        );
    }

    #[test]
    fn only_agents_with_an_open_command_open_sessions() {
        let mut settings = AgentSettings::default();
        settings.agents.push(AgentProfile::codex_host());
        settings.agents[0].open_session_command = "term claude --resume {session_id}".to_string();
        settings.agents[1].open_session_command = "  ".to_string();
        assert!(settings.can_open_session("claude"));
        assert!(!settings.can_open_session("copilot"));
        assert!(!settings.can_open_session("codex"));
        assert!(!settings.can_open_session("ghost"));
    }

    fn action_agent_pairs(settings: &AgentSettings) -> Vec<(&str, &str)> {
        settings
            .actions_with_agent()
            .map(|(action, agent)| (action.id.as_str(), agent.id.as_str()))
            .collect()
    }

    fn unknown_agent_actions(settings: &AgentSettings) -> Vec<String> {
        settings
            .validate()
            .into_iter()
            .filter_map(|problem| match problem {
                SettingsProblem::UnknownAgent { action_id, .. } => Some(action_id),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn actions_of_a_deleted_agent_are_left_out() {
        let mut settings = AgentSettings::default();
        settings.actions[1].agent_id = "copilot".to_string();
        assert_eq!(
            action_agent_pairs(&settings),
            [("answer-this", "claude"), ("build-this", "copilot")]
        );

        settings.agents.retain(|agent| agent.id != "claude");
        assert_eq!(action_agent_pairs(&settings), [("build-this", "copilot")]);
        assert_eq!(unknown_agent_actions(&settings), ["answer-this"]);

        settings.agents.clear();
        assert!(action_agent_pairs(&settings).is_empty());
        assert_eq!(
            unknown_agent_actions(&settings),
            ["answer-this", "build-this"]
        );
        assert_eq!(settings.actions.len(), 2, "the user can still repair them");

        settings.agents.push(AgentProfile::codex_host());
        settings.actions[0].agent_id = "codex".to_string();
        assert_eq!(action_agent_pairs(&settings), [("answer-this", "codex")]);
        assert_eq!(unknown_agent_actions(&settings), ["build-this"]);
    }

    #[test]
    fn from_json_migrates_legacy_wsl_open_session_commands_only() {
        let legacy = AgentSettings::from_json(&format!(
            r#"{{"agents":[{{"id":"claude","open_session_command":"{}"}},{{"id":"copilot","open_session_command":"{}"}},{{"id":"mine","open_session_command":"wt.exe wsl.exe -e claude --resume {{session_id}}"}}]}}"#,
            crate::profile::LEGACY_CLAUDE_WSL_OPEN_SESSION,
            crate::profile::LEGACY_COPILOT_WSL_OPEN_SESSION,
        ))
        .unwrap();
        // Off Windows every wt.exe command is cleared, as Windows Terminal cannot start there.
        let on_windows = |command: &str| {
            if cfg!(windows) {
                command.to_string()
            } else {
                String::new()
            }
        };
        assert_eq!(
            legacy.agents[0].open_session_command,
            on_windows(&AgentProfile::claude_wsl().open_session_command)
        );
        assert_eq!(
            legacy.agents[1].open_session_command,
            on_windows(&AgentProfile::copilot_wsl().open_session_command)
        );
        assert_eq!(
            legacy.agents[2].open_session_command,
            on_windows("wt.exe wsl.exe -e claude --resume {session_id}")
        );
    }

    #[test]
    fn saved_codex_defaults_receive_run_credentials_without_replacing_custom_flags() {
        let mut codex = AgentProfile::codex_host();
        codex.mcp_config_flag.clear();
        let mut custom = codex.clone();
        custom.mcp_config_flag = "--custom".to_string();
        let settings = AgentSettings {
            agents: vec![codex, custom.clone()],
            ..AgentSettings::default()
        };
        let loaded = AgentSettings::from_json(&settings.to_json()).unwrap();
        assert_eq!(loaded.agents[0], AgentProfile::codex_host());
        assert_eq!(loaded.agents[1], custom);
    }

    #[test]
    fn recent_working_dirs_are_newest_first_deduped_limited_and_per_agent() {
        let mut settings = AgentSettings::default();
        assert!(settings.recent_working_dirs_of("claude").is_empty());
        for index in 0..7 {
            settings.remember_working_dir("claude", &format!("/repo/{index}"));
        }
        settings.remember_working_dir("claude", "/repo/4");
        settings.remember_working_dir("copilot", "/other");
        assert_eq!(
            settings.recent_working_dirs_of("claude"),
            ["/repo/4", "/repo/6", "/repo/5", "/repo/3", "/repo/2"]
        );
        assert_eq!(settings.recent_working_dirs_of("copilot"), ["/other"]);
        let loaded = AgentSettings::from_json(&settings.to_json()).unwrap();
        assert_eq!(loaded, settings);
        assert!(
            AgentSettings::from_json("{}")
                .unwrap()
                .recent_working_dirs
                .is_empty()
        );
    }

    #[test]
    fn empty_object_loads_defaults() {
        assert_eq!(
            AgentSettings::from_json("{}").unwrap(),
            AgentSettings::default()
        );
    }

    #[test]
    fn resume_defaults_on_and_can_be_switched_off() {
        assert!(
            AgentSettings::from_json("{}")
                .unwrap()
                .resume_interrupted_runs
        );
        let off = AgentSettings::from_json(r#"{"resume_interrupted_runs":false}"#).unwrap();
        assert!(!off.resume_interrupted_runs);
    }

    #[test]
    fn partial_json_fills_missing_fields() {
        let loaded = AgentSettings::from_json(
            r#"{"agents":[{"id":"x","command":"x {session_id}"}],"actions":[{"id":"a","agent_id":"x"}]}"#,
        )
        .unwrap();
        assert_eq!(loaded.agents.len(), 1);
        assert_eq!(
            loaded.agents[0].output,
            crate::OutputFormat::ClaudeStreamJson
        );
        assert_eq!(loaded.actions[0].working_dir, "");
        let only_actions = AgentSettings::from_json(r#"{"actions":[]}"#).unwrap();
        assert_eq!(only_actions.agents.len(), 2);
    }

    #[test]
    fn a_deleted_agent_leaves_its_actions_to_another_one() {
        let mut settings = AgentSettings::default();
        let deleted = settings.actions[0].agent_id.clone();
        settings.write_with = deleted.clone();
        let heir = settings
            .agents
            .iter()
            .find(|agent| agent.id != deleted)
            .unwrap()
            .clone();
        assert_eq!(settings.remove_agent(&deleted), Some(heir.name));
        assert!(settings.write_with.is_empty());
        assert_eq!(settings.actions[0].agent_id, heir.id);
        assert_eq!(
            settings.actions_with_agent().count(),
            settings.actions.len()
        );
        assert_eq!(settings.remove_agent("ghost"), None);
    }

    #[test]
    fn validate_finds_problems() {
        let mut settings = AgentSettings::default();
        settings.actions[0].agent_id = "ghost".to_string();
        settings.agents[1].command = String::new();
        settings.agents[0].command.push_str(" {bogus}");
        settings.actions[1].prompt_template.push_str(" {nope}");
        let problems = settings.validate();
        assert!(problems.contains(&SettingsProblem::UnknownAgent {
            action_id: "answer-this".to_string(),
            agent_id: "ghost".to_string(),
        }));
        assert!(problems.contains(&SettingsProblem::EmptyCommand {
            agent_id: "copilot".to_string(),
        }));
        assert!(problems.contains(&SettingsProblem::UnknownPlaceholder {
            item_id: "claude".to_string(),
            placeholder: "bogus".to_string(),
        }));
        assert!(problems.contains(&SettingsProblem::UnknownPlaceholder {
            item_id: "build-this".to_string(),
            placeholder: "nope".to_string(),
        }));
    }

    #[test]
    fn a_profile_without_backend_stays_a_command() {
        let loaded = AgentSettings::from_json(
            r#"{"agents":[{"id":"legacy","name":"Legacy","command":"claude -p"}]}"#,
        )
        .unwrap();
        assert!(loaded.agents[0].is_command());
        assert!(loaded.write_with.is_empty());
    }

    #[test]
    fn chat_profiles_need_a_model_and_write_with_round_trips() {
        let mut settings = AgentSettings::default();
        settings.agents.push(AgentProfile::ollama());
        assert!(settings.validate().contains(&SettingsProblem::EmptyModel {
            agent_id: "ollama".to_string(),
        }));
        settings.agents.last_mut().unwrap().backend = AgentBackend::OpenAi {
            base_url: "http://127.0.0.1:11434/v1".to_owned(),
            model: "qwen3.5:9b".to_owned(),
            api_key: String::new(),
        };
        settings.write_with = "ollama".to_owned();
        let loaded = AgentSettings::from_json(&settings.to_json()).unwrap();
        assert_eq!(loaded.write_with, "ollama");
        assert!(loaded.validate().is_empty());
    }

    #[test]
    fn write_with_profile_is_none_for_microsoft_and_missing_ids() {
        let mut settings = AgentSettings::default();
        assert!(settings.write_with_profile().is_none());
        settings.write_with = "missing".to_owned();
        assert!(settings.write_with_profile().is_none());
        settings.agents.push(AgentProfile::ollama());
        settings.agents.last_mut().unwrap().backend = AgentBackend::OpenAi {
            base_url: "http://127.0.0.1:11434/v1".to_owned(),
            model: "qwen3.5:9b".to_owned(),
            api_key: String::new(),
        };
        settings.write_with = "ollama".to_owned();
        assert_eq!(
            settings
                .write_with_profile()
                .map(|profile| profile.name.as_str()),
            Some("Ollama")
        );
        settings.write_with = "claude".to_owned();
        assert!(settings.write_with_profile().unwrap().is_command());
    }

    #[test]
    fn an_empty_or_untouched_proofread_prompt_is_the_default() {
        let mut settings = AgentSettings::from_json("{}").unwrap();
        assert_eq!(settings.proofread_prompt(), DEFAULT_PROOFREAD_PROMPT);
        settings.set_proofread_prompt("Fix typos only.");
        let mut loaded = AgentSettings::from_json(&settings.to_json()).unwrap();
        assert_eq!(loaded.proofread_prompt(), "Fix typos only.");
        for prompt in [DEFAULT_PROOFREAD_PROMPT, "  "] {
            loaded.set_proofread_prompt(prompt);
            assert_eq!(loaded.proofread_prompt(), DEFAULT_PROOFREAD_PROMPT);
        }
    }
}
