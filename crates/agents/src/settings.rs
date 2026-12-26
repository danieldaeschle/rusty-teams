use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use crate::action::AgentAction;
use crate::profile::{AgentBackend, AgentProfile, OutputFormat};
use crate::template::{is_known_placeholder, placeholders_in};

pub const SETTINGS_KEY: &str = "agents.settings";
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
    /// Empty means Microsoft Copilot. Otherwise the id of a chat profile.
    pub write_with: String,
    /// Show the Agents panel in the chat header instead of Copilot.
    pub show_agents_instead_of_copilot: bool,
    /// Agent selected in the chat Agents panel. Empty picks the first configured agent.
    pub chat_agent_id: String,
    /// Model selected in the chat Agents panel, keyed by agent id.
    /// Missing or empty uses the agent's default model.
    pub chat_agent_models: HashMap<String, String>,
    /// Ids of deleted agents. A new agent never takes one, so it cannot inherit the saved panel
    /// transcripts and native sessions that are still stored under it.
    pub retired_agent_ids: Vec<String>,
    /// Config folders besides `~/.claude` whose `sessions` folder lists running sessions, such
    /// as the `CLAUDE_CONFIG_DIR` of a second Claude Code profile.
    pub session_folders: Vec<String>,
    /// Agents of [`AgentSettings::saved_without_protocol`] for which the
    /// [`AgentSettings::acp_agents`] could not be read. They are saved without it again, so that
    /// the next start asks again.
    #[serde(skip)]
    pub unknown_protocol: BTreeSet<String>,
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
            show_agents_instead_of_copilot: false,
            chat_agent_id: String::new(),
            chat_agent_models: HashMap::new(),
            retired_agent_ids: Vec::new(),
            session_folders: Vec::new(),
            unknown_protocol: BTreeSet::new(),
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

/// Whether a saved agent speaks ACP: its `output` does not say so (`AgentSettings::to_json`).
const SPEAKS_ACP: &str = "speaks_acp";

/// See [`AgentSettings::acp_agents`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpAgent {
    pub command: String,
    pub teams_tools: Option<bool>,
}

/// See [`AgentSettings::destinations`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedDestination {
    pub revision: u64,
    /// `AgentProfile::recipient`.
    pub recipient: String,
}

fn saved_agents(
    settings: &mut serde_json::Value,
) -> impl Iterator<Item = &mut serde_json::Map<String, serde_json::Value>> {
    let agents = settings
        .get_mut("agents")
        .and_then(|agents| agents.as_array_mut());
    agents
        .into_iter()
        .flatten()
        .filter_map(|agent| agent.as_object_mut())
}

impl AgentSettings {
    /// Chat profile chosen under «Write with», or `None` for Microsoft Copilot.
    pub fn write_with_profile(&self) -> Option<&AgentProfile> {
        if self.write_with.is_empty() {
            return None;
        }
        self.agents
            .iter()
            .find(|agent| agent.id == self.write_with && agent.is_chat())
    }

    /// Agent selected for the chat Agents panel, falling back to the first configured agent.
    pub fn chat_agent_profile(&self) -> Option<&AgentProfile> {
        self.agents
            .iter()
            .find(|agent| agent.id == self.chat_agent_id)
            .or_else(|| self.agents.first())
    }

    /// Selected panel model override for an agent, or `None` when using the agent's default. A
    /// command that runs once per question gets no model from the panel: a choice made before the
    /// agent was changed to one is kept, but does not count.
    pub fn chat_agent_model(&self, agent_id: &str) -> Option<&str> {
        let agent = self.agents.iter().find(|agent| agent.id == agent_id);
        let runs_as_written = |agent: &AgentProfile| {
            agent.is_command()
                && crate::detect_panel_protocol(agent) == crate::PanelProtocol::CliOneShot
        };
        if agent.is_some_and(runs_as_written) {
            return None;
        }
        self.chat_agent_models
            .get(agent_id)
            .map(String::as_str)
            .map(str::trim)
            .filter(|model| !model.is_empty())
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

    /// An agent that speaks ACP is saved as one with `Text` output, and apart from the settings as
    /// one of the [`AgentSettings::acp_agents`]: a version of the app from before ACP cannot read
    /// settings that name an output it does not know, and would save its defaults over all of
    /// them. What it does not know in them, such as `SPEAKS_ACP`, is gone once it saves them.
    pub fn to_json(&self) -> String {
        let mut json = serde_json::to_value(self).unwrap_or_else(|_| serde_json::json!({}));
        for agent in saved_agents(&mut json) {
            let acp = agent.get("output") == Some(&serde_json::json!(OutputFormat::Acp));
            if acp {
                agent.insert("output".to_owned(), serde_json::json!(OutputFormat::Text));
            }
            let id = agent.get("id").and_then(|id| id.as_str());
            if acp || !id.is_some_and(|id| self.unknown_protocol.contains(id)) {
                agent.insert(SPEAKS_ACP.to_owned(), acp.into());
            }
        }
        json.to_string()
    }

    /// What [`AgentSettings::to_json`] does not save of the agents that speak ACP, by their id.
    pub fn acp_agents(&self) -> BTreeMap<String, AcpAgent> {
        let agents = self.agents.iter();
        agents
            .filter(|agent| agent.output == OutputFormat::Acp)
            .map(|agent| {
                let saved = AcpAgent {
                    command: agent.command.clone(),
                    teams_tools: agent.acp_teams_tools,
                };
                (agent.id.clone(), saved)
            })
            .collect()
    }

    /// The `destination_revision` of each agent and whom it was for, by the agent's id. An earlier
    /// version drops the revision from the settings it saves.
    pub fn destinations(&self) -> BTreeMap<String, SavedDestination> {
        let agents = self.agents.iter();
        agents
            .map(|agent| {
                let saved = SavedDestination {
                    revision: agent.destination_revision,
                    recipient: agent.recipient(),
                };
                (agent.id.clone(), saved)
            })
            .collect()
    }

    /// Gives the `agents` an earlier version saved last their revision back. One that is not known
    /// to talk to whom it did before gets the revision `fresh`, which no agent had yet: what was
    /// told the one before must not reach another account. True when one did.
    pub fn restore_destinations(
        &mut self,
        agents: &BTreeSet<String>,
        saved: &BTreeMap<String, SavedDestination>,
        fresh: u64,
    ) -> bool {
        let mut changed = false;
        for agent in &mut self.agents {
            if !agents.contains(&agent.id) {
                continue;
            }
            let before = saved.get(&agent.id);
            agent.destination_revision = match before {
                Some(before) if before.recipient == agent.recipient() => before.revision,
                _ => {
                    changed = true;
                    fresh.max(before.map_or(0, |before| before.revision.saturating_add(1)))
                }
            };
        }
        changed
    }

    /// The ids of the agents an earlier version saved last: the settings `json` does not say
    /// whether they speak ACP. Those get it back from [`AgentSettings::restore_acp`].
    pub fn saved_without_protocol(json: &str) -> BTreeSet<String> {
        let mut raw = serde_json::from_str(json).unwrap_or_default();
        saved_agents(&mut raw)
            .filter(|agent| !agent.contains_key(SPEAKS_ACP))
            .filter_map(|agent| Some(agent.get("id")?.as_str()?.to_owned()))
            .collect()
    }

    /// An agent that got another command or another output in an earlier version is not the one
    /// that spoke ACP any more.
    pub fn restore_acp(&mut self, saved: &BTreeMap<String, AcpAgent>) {
        for agent in &mut self.agents {
            if let Some(acp) = saved.get(&agent.id)
                && agent.output == OutputFormat::Text
                && agent.command == acp.command
            {
                agent.output = OutputFormat::Acp;
                agent.acp_teams_tools = acp.teams_tools;
            }
        }
    }

    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        let mut raw: serde_json::Value = serde_json::from_str(json)?;
        for agent in saved_agents(&mut raw) {
            if agent.get(SPEAKS_ACP) == Some(&true.into()) {
                agent.insert("output".to_owned(), serde_json::json!(OutputFormat::Acp));
            }
        }
        // Installs that already picked an API chat profile for «Write with» get the Agents
        // panel with that profile. A missing field marks settings saved before the switch existed.
        let had_switch = raw.get("show_agents_instead_of_copilot").is_some();
        let mut settings: Self = serde_json::from_value(raw)?;
        for agent in &mut settings.agents {
            agent.migrate_legacy_presets();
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
        // Not when the panel would refuse that profile: plain `http://` to another computer is
        // still used by «Write with», and the user keeps what worked.
        let migrated = settings
            .write_with_profile()
            .filter(|profile| {
                !matches!(&profile.backend, crate::AgentBackend::OpenAi { base_url, .. }
                    if crate::is_non_loopback_http(base_url))
            })
            .map(|profile| profile.id.clone());
        if !had_switch && let Some(agent_id) = migrated {
            settings.show_agents_instead_of_copilot = true;
            settings.chat_agent_id = agent_id;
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
    fn a_model_does_not_count_for_an_agent_that_runs_once_per_question() {
        let mut settings = AgentSettings {
            agents: vec![AgentProfile::claude_host()],
            ..AgentSettings::default()
        };
        let id = settings.agents[0].id.clone();
        settings
            .chat_agent_models
            .insert(id.clone(), "opus".to_owned());
        assert_eq!(settings.chat_agent_model(&id), Some("opus"));
        let claude = settings.agents[0].clone();
        settings.agents[0].command = "mine --ask {prompt}".to_owned();
        settings.agents[0].output = OutputFormat::Text;
        assert_eq!(settings.chat_agent_model(&id), None);
        // Changed back, the choice is there again.
        settings.agents[0] = claude;
        assert_eq!(settings.chat_agent_model(&id), Some("opus"));
    }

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
        let heir = settings
            .agents
            .iter()
            .find(|agent| agent.id != deleted)
            .unwrap()
            .clone();
        assert_eq!(settings.remove_agent(&deleted), Some(heir.name));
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
        assert!(settings.write_with_profile().is_none());
    }

    fn with_ollama() -> AgentSettings {
        let mut settings = AgentSettings::default();
        settings.agents.push(AgentProfile::ollama());
        settings.agents.last_mut().unwrap().backend = AgentBackend::OpenAi {
            base_url: "http://127.0.0.1:11434/v1".to_owned(),
            model: "qwen3.5:9b".to_owned(),
            api_key: String::new(),
        };
        settings
    }

    #[test]
    fn agents_in_chat_switch_defaults_off_and_round_trips() {
        let settings = AgentSettings::from_json("{}").unwrap();
        assert!(!settings.show_agents_instead_of_copilot);
        assert!(settings.chat_agent_id.is_empty());

        let mut chosen = with_ollama();
        chosen.show_agents_instead_of_copilot = true;
        chosen.chat_agent_id = "ollama".to_owned();
        let loaded = AgentSettings::from_json(&chosen.to_json()).unwrap();
        assert_eq!(loaded, chosen);
        assert!(loaded.show_agents_instead_of_copilot);
        assert_eq!(loaded.chat_agent_id, "ollama");
    }

    #[test]
    fn old_write_with_profile_turns_the_agents_switch_on_once() {
        let old = r#"{"agents":[{"id":"ollama","name":"Ollama","backend":{"type":"open_ai","base_url":"http://127.0.0.1:11434/v1","model":"qwen3.5:9b","api_key":""}}],"write_with":"ollama"}"#;
        let loaded = AgentSettings::from_json(old).unwrap();
        assert!(loaded.show_agents_instead_of_copilot);
        assert_eq!(loaded.chat_agent_id, "ollama");

        // The panel refuses plain http to another computer, so such a profile is left where it
        // works.
        let lan = old.replace("127.0.0.1", "192.168.1.50");
        assert!(
            !AgentSettings::from_json(&lan)
                .unwrap()
                .show_agents_instead_of_copilot
        );

        // Once saved, an explicit off stays off.
        let mut switched_off = loaded.clone();
        switched_off.show_agents_instead_of_copilot = false;
        let reloaded = AgentSettings::from_json(&switched_off.to_json()).unwrap();
        assert!(!reloaded.show_agents_instead_of_copilot);
        assert_eq!(reloaded.chat_agent_id, "ollama");
    }

    #[test]
    fn fresh_default_and_cli_write_with_stay_off() {
        assert!(
            !AgentSettings::from_json("{}")
                .unwrap()
                .show_agents_instead_of_copilot
        );
        let cli = r#"{"agents":[{"id":"claude","command":"claude -p"}],"write_with":"claude"}"#;
        assert!(
            !AgentSettings::from_json(cli)
                .unwrap()
                .show_agents_instead_of_copilot
        );
        let missing = r#"{"agents":[{"id":"claude","command":"claude -p"}],"write_with":"gone"}"#;
        assert!(
            !AgentSettings::from_json(missing)
                .unwrap()
                .show_agents_instead_of_copilot
        );
    }

    #[test]
    fn chat_agent_profile_falls_back_to_the_first_agent() {
        let mut settings = with_ollama();
        assert_eq!(
            settings
                .chat_agent_profile()
                .map(|profile| profile.id.as_str()),
            Some("claude")
        );
        settings.chat_agent_id = "ollama".to_owned();
        assert_eq!(
            settings
                .chat_agent_profile()
                .map(|profile| profile.id.as_str()),
            Some("ollama")
        );
        settings.chat_agent_id = "gone".to_owned();
        assert_eq!(
            settings
                .chat_agent_profile()
                .map(|profile| profile.id.as_str()),
            Some("claude")
        );
        settings.agents.clear();
        assert!(settings.chat_agent_profile().is_none());
    }

    #[test]
    fn legacy_agy_preset_stays_text_for_actions_and_unknown_output_falls_back_to_text() {
        let legacy = r#"{"agents":[{"id":"agy","name":"Antigravity CLI","command":"agy -p {prompt}","output":"Text"},{"id":"custom-agy","name":"Custom","command":"agy -p --custom {prompt}","output":"Text"},{"id":"future","name":"Future","command":"tool","output":"FutureFormat"}]}"#;
        let loaded = AgentSettings::from_json(legacy).unwrap();
        // Legacy `agy -p` stays untouched in saved settings so message actions keep their prior
        // authority and older releases stay compatible; the chat panel upgrades it in-flight to ACP.
        assert_eq!(loaded.agents[0].command, "agy -p {prompt}");
        assert_eq!(loaded.agents[0].output, crate::OutputFormat::Text);
        assert_eq!(
            crate::detect_panel_protocol(&loaded.agents[0]),
            crate::PanelProtocol::Acp
        );
        // User-customized commands stay untouched.
        assert_eq!(loaded.agents[1].command, "agy -p --custom {prompt}");
        assert_eq!(loaded.agents[1].output, crate::OutputFormat::Text);
        // Unknown future output formats deserialize as Text instead of failing the whole settings file.
        assert_eq!(loaded.agents[2].output, crate::OutputFormat::Text);
    }

    #[test]
    fn an_acp_agent_is_saved_so_that_an_earlier_version_reads_the_settings() {
        let mut settings = AgentSettings::default();
        settings.agents[0].output = OutputFormat::Acp;
        settings.agents[0].acp_teams_tools = Some(false);
        let others: Vec<_> = settings.agents[1..].iter().map(|it| it.output).collect();
        let json = settings.to_json();
        // Before ACP there were these outputs, and any other one failed the whole file.
        let saved: serde_json::Value = serde_json::from_str(&json).unwrap();
        for agent in saved["agents"].as_array().unwrap() {
            let output = agent["output"].as_str().unwrap();
            assert!(["ClaudeStreamJson", "CopilotJsonl", "Text"].contains(&output));
        }
        assert_eq!(AgentSettings::from_json(&json).unwrap(), settings);
        assert!(AgentSettings::saved_without_protocol(&json).is_empty());
        // The earlier version saves them without what it does not know.
        let mut saved = saved;
        for agent in saved["agents"].as_array_mut().unwrap() {
            let agent = agent.as_object_mut().unwrap();
            agent.remove("speaks_acp");
            agent.remove("acp_teams_tools");
        }
        let json = saved.to_string();
        let ids: BTreeSet<_> = settings.agents.iter().map(|it| it.id.clone()).collect();
        assert_eq!(AgentSettings::saved_without_protocol(&json), ids);
        let mut loaded = AgentSettings::from_json(&json).unwrap();
        assert_eq!(loaded.agents[0].output, OutputFormat::Text);
        let mut edited = loaded.clone();
        loaded.restore_acp(&settings.acp_agents());
        assert_eq!(loaded.agents[0], settings.agents[0]);
        edited.agents[0].command = "other {prompt}".to_owned();
        edited.restore_acp(&settings.acp_agents());
        assert_eq!(edited.agents[0].output, OutputFormat::Text);
        let loaded_others: Vec<_> = loaded.agents[1..].iter().map(|it| it.output).collect();
        assert_eq!(loaded_others, others);
        // Settings saved with the output's own name are still read.
        let named = AgentSettings::from_json(r#"{"agents":[{"id":"a","output":"Acp"}]}"#).unwrap();
        assert_eq!(named.agents[0].output, OutputFormat::Acp);
    }
}
