use agents::{AgentAction, AgentBackend, AgentProfile, Environment, OutputFormat};
use app_ui_kit::spoken::{SpokenControl as _, announcement, counted, joined, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputEvent, InputState, TextareaState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::environment_label;
use super::runs::AgentRuns;
use super::settings_controls::{Choice, MenuEntry, PAGE_PADDING, dropdown, section_header};
use super::settings_forms::{link_dropdown, resume_toggle};
use crate::i18n::{tr, tr_args, tr_with};
use crate::runtime;
use crate::theme;
use crate::views::widgets::icon;
use app_agents_state::agents::errors::localize_agent_message;
use app_agents_state::agents::provider_keys::with_api_key;
use app_agents_state::agents::raise_notice;

const DEFAULT_DISTRO: &str = "Ubuntu";
const PROMPT_MIN_ROWS: usize = 4;
const PROMPT_MAX_ROWS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Page {
    List,
    Agent,
    Action,
    Folder,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Probe {
    Idle,
    Running,
    Found(String),
    Missing(String),
}

pub(super) struct AgentForm {
    pub id: String,
    pub name: Entity<InputState>,
    pub distro: Entity<InputState>,
    pub command: Entity<InputState>,
    pub open_session: Entity<InputState>,
    pub mcp_flag: Entity<InputState>,
    pub base_url: Entity<InputState>,
    pub model: Entity<InputState>,
    pub api_key: Entity<InputState>,
}

pub(super) struct ActionForm {
    pub id: String,
    pub label: Entity<InputState>,
    pub working_dir: Entity<InputState>,
    pub prompt: Entity<TextareaState>,
    pub extra_args: Entity<InputState>,
}

pub(super) struct FolderForm {
    /// The folder being edited, `None` while adding one.
    pub original: Option<String>,
    pub path: Entity<InputState>,
}

pub struct AgentsSettings {
    pub(super) runs: Entity<AgentRuns>,
    pub(super) page: Page,
    pub(super) agent_form: Option<AgentForm>,
    pub(super) action_form: Option<ActionForm>,
    pub(super) folder_form: Option<FolderForm>,
    pub(super) probe: Probe,
    pub(super) models: Vec<String>,
    probe_request: u64,
    pub(super) found: Vec<agents::CliHit>,
    scanned: bool,
    /// How often the user asked for a scan or a test on this page: each result is said.
    pub(super) results_asked: usize,
    form_subscriptions: Vec<Subscription>,
    _runs_subscription: Subscription,
}

pub fn unique_id(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_owned();
    }
    (2..)
        .map(|suffix| format!("{base}-{suffix}"))
        .find(|candidate| !taken(candidate))
        .unwrap_or_else(|| base.to_owned())
}

pub fn move_item<T>(items: &mut [T], index: usize, up: bool) -> bool {
    let target = if up {
        index.checked_sub(1)
    } else {
        Some(index + 1).filter(|target| *target < items.len())
    };
    match target {
        Some(target) if index < items.len() => {
            items.swap(index, target);
            true
        }
        _ => false,
    }
}

impl AgentsSettings {
    pub fn new(runs: Entity<AgentRuns>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&runs, |_, _, cx| cx.notify());
        AgentsSettings {
            runs,
            page: Page::List,
            agent_form: None,
            action_form: None,
            folder_form: None,
            probe: Probe::Idle,
            models: Vec::new(),
            probe_request: 0,
            found: Vec::new(),
            scanned: false,
            results_asked: 0,
            form_subscriptions: Vec::new(),
            _runs_subscription: subscription,
        }
    }

    /// What was said already is not said again. A test that still runs says its result later.
    pub fn forget_results(&mut self) {
        if self.probe != Probe::Running {
            self.results_asked = 0;
        }
    }

    pub(super) fn go_back(&mut self, cx: &mut Context<Self>) {
        self.page = Page::List;
        self.results_asked = 0;
        self.agent_form = None;
        self.action_form = None;
        self.folder_form = None;
        self.form_subscriptions.clear();
        self.probe = Probe::Idle;
        self.models.clear();
        self.probe_request += 1;
        cx.notify();
    }

    fn line_input(
        &mut self,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_change: fn(&mut Self, &mut Context<Self>),
    ) -> Entity<InputState> {
        let value = value.to_owned();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
        self.form_subscriptions.push(cx.subscribe(
            &input,
            move |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    on_change(this, cx);
                }
            },
        ));
        input
    }

    fn open_agent(&mut self, agent_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = self
            .runs
            .read(cx)
            .settings()
            .agents
            .iter()
            .find(|profile| profile.id == agent_id)
            .cloned()
        else {
            return;
        };
        self.go_back(cx);
        let distro = match &profile.environment {
            Environment::Wsl {
                distro: Some(distro),
            } => distro.clone(),
            _ => String::new(),
        };
        let (base_url, model) = match &profile.backend {
            AgentBackend::OpenAi {
                base_url, model, ..
            } => (base_url.clone(), model.clone()),
            AgentBackend::Anthropic { model, .. } => (String::new(), model.clone()),
            AgentBackend::Command => (String::new(), String::new()),
        };
        self.agent_form = Some(AgentForm {
            id: profile.id.clone(),
            name: self.line_input(&profile.name, window, cx, Self::commit_agent),
            distro: self.line_input(&distro, window, cx, Self::commit_agent),
            command: self.line_input(&profile.command, window, cx, Self::commit_agent),
            open_session: self.line_input(
                &profile.open_session_command,
                window,
                cx,
                Self::commit_agent,
            ),
            mcp_flag: self.line_input(&profile.mcp_config_flag, window, cx, Self::commit_agent),
            base_url: self.line_input(&base_url, window, cx, Self::commit_agent),
            model: self.line_input(&model, window, cx, Self::commit_agent),
            api_key: self.line_input("", window, cx, Self::commit_agent),
        });
        let inputs = self
            .agent_form
            .as_ref()
            .map(|form| (form.base_url.clone(), form.api_key.clone()));
        if let Some((base_url, api_key)) = inputs {
            self.watch_model_refresh(&base_url, cx);
            self.watch_model_refresh(&api_key, cx);
        }
        self.page = Page::Agent;
        if profile.is_chat() {
            self.refresh_models(cx);
        }
        cx.notify();
    }

    fn watch_model_refresh(&mut self, input: &Entity<InputState>, cx: &mut Context<Self>) {
        self.form_subscriptions
            .push(cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Blur) {
                    this.forget_results();
                    this.commit_agent(cx);
                    this.refresh_models(cx);
                }
            }));
    }

    fn open_action(&mut self, action_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(action) = self
            .runs
            .read(cx)
            .settings()
            .actions
            .iter()
            .find(|action| action.id == action_id)
            .cloned()
        else {
            return;
        };
        self.go_back(cx);
        let prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(PROMPT_MIN_ROWS, PROMPT_MAX_ROWS)
                .default_value(action.prompt_template.clone())
        });
        self.form_subscriptions
            .push(cx.subscribe(&prompt, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.commit_action(cx);
                }
            }));
        self.action_form = Some(ActionForm {
            id: action.id.clone(),
            label: self.line_input(
                &super::display_action_label(&action.label),
                window,
                cx,
                Self::commit_action,
            ),
            working_dir: self.line_input(&action.working_dir, window, cx, Self::commit_action),
            prompt,
            extra_args: self.line_input(&action.extra_args, window, cx, Self::commit_action),
        });
        self.page = Page::Action;
        cx.notify();
    }

    pub(super) fn commit_agent(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.agent_form else {
            return;
        };
        let id = form.id.clone();
        let name = form.name.read(cx).value().to_string();
        let distro = form.distro.read(cx).value().trim().to_owned();
        let command = form.command.read(cx).value().to_string();
        let open_session = form.open_session.read(cx).value().to_string();
        let mcp_flag = form.mcp_flag.read(cx).value().trim().to_owned();
        let base_url = form.base_url.read(cx).value().trim().to_owned();
        let model = form.model.read(cx).value().trim().to_owned();
        let typed_key = form.api_key.read(cx).value().trim().to_owned();
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    let Some(agent) = settings.agents.iter_mut().find(|agent| agent.id == id)
                    else {
                        return;
                    };
                    agent.name = name;
                    if agent.is_chat() {
                        match &mut agent.backend {
                            AgentBackend::OpenAi {
                                base_url: url,
                                model: current,
                                api_key,
                            } => {
                                *url = base_url;
                                *current = model;
                                if !typed_key.is_empty() {
                                    *api_key = typed_key;
                                }
                            }
                            AgentBackend::Anthropic {
                                model: current,
                                api_key,
                            } => {
                                *current = model;
                                if !typed_key.is_empty() {
                                    *api_key = typed_key;
                                }
                            }
                            AgentBackend::Command => {}
                        }
                    } else {
                        agent.command = command;
                        agent.open_session_command = open_session;
                        agent.mcp_config_flag = mcp_flag;
                        if let Environment::Wsl {
                            distro: Some(current),
                        } = &mut agent.environment
                        {
                            *current = distro;
                        }
                    }
                },
                cx,
            )
        });
    }

    pub(super) fn set_model(&mut self, model: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.agent_form else {
            return;
        };
        form.model
            .update(cx, |input, cx| input.set_value(model, window, cx));
        self.commit_agent(cx);
    }

    pub(super) fn refresh_models(&mut self, cx: &mut Context<Self>) {
        let Some(profile) = self.current_agent(cx) else {
            return;
        };
        if !profile.is_chat() {
            return;
        }
        self.probe_request += 1;
        let ticket = self.probe_request;
        self.probe = Probe::Running;
        cx.notify();
        let receiver = runtime::spawn(async move {
            let profile = with_api_key(profile).await?;
            agents::list_models(&profile).await
        });
        cx.spawn(async move |this, cx| {
            let result = receiver
                .await
                .unwrap_or_else(|_| Err(tr("state.cancelled")));
            this.update(cx, |this, cx| {
                if this.probe_request != ticket {
                    return;
                }
                match result {
                    Ok(names) => {
                        let count = names.len();
                        this.models = names;
                        this.probe = Probe::Found(if count == 1 {
                            tr("agents.settings.models_one")
                        } else {
                            tr_with(
                                "agents.settings.models_many",
                                &[("count", &count.to_string())],
                            )
                        });
                    }
                    Err(error) => {
                        this.models.clear();
                        this.probe = Probe::Missing(localize_agent_message(&error));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn commit_action(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.action_form else {
            return;
        };
        let id = form.id.clone();
        let label = form.label.read(cx).value().to_string();
        let working_dir = form.working_dir.read(cx).value().trim().to_owned();
        let prompt = form.prompt.read(cx).value().to_string();
        let extra_args = form.extra_args.read(cx).value().to_string();
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    let Some(action) = settings.actions.iter_mut().find(|action| action.id == id)
                    else {
                        return;
                    };
                    action.label = label;
                    action.working_dir = working_dir;
                    action.prompt_template = prompt;
                    action.extra_args = extra_args;
                },
                cx,
            )
        });
    }

    pub(super) fn set_environment(
        &mut self,
        environment: Environment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = &self.agent_form else {
            return;
        };
        let id = form.id.clone();
        if matches!(environment, Environment::Wsl { distro: Some(_) })
            && form.distro.read(cx).value().trim().is_empty()
        {
            form.distro
                .update(cx, |input, cx| input.set_value(DEFAULT_DISTRO, window, cx));
        }
        let distro = form.distro.read(cx).value().trim().to_owned();
        let environment = match environment {
            Environment::Wsl { distro: Some(_) } => Environment::Wsl {
                distro: Some(distro),
            },
            other => other,
        };
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    if let Some(agent) = settings.agents.iter_mut().find(|agent| agent.id == id) {
                        agent.environment = environment;
                    }
                },
                cx,
            )
        });
        self.probe = Probe::Idle;
        self.probe_request += 1;
    }

    pub(super) fn set_output(&mut self, output: OutputFormat, cx: &mut Context<Self>) {
        let Some(id) = self.agent_form.as_ref().map(|form| form.id.clone()) else {
            return;
        };
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    if let Some(agent) = settings.agents.iter_mut().find(|agent| agent.id == id) {
                        agent.output = output;
                    }
                },
                cx,
            )
        });
    }

    pub(super) fn set_action_agent(&mut self, agent_id: String, cx: &mut Context<Self>) {
        self.update_action(cx, move |action| action.agent_id = agent_id);
    }

    pub(super) fn set_write_with(&mut self, agent_id: String, cx: &mut Context<Self>) {
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(|settings| settings.write_with = agent_id, cx)
        });
    }

    pub(super) fn rescan(&mut self, cx: &mut Context<Self>) {
        self.found = agents::scan_clis();
        self.scanned = true;
        self.results_asked += 1;
        cx.notify();
    }

    pub(super) fn set_resume_interrupted_runs(&mut self, resume: bool, cx: &mut Context<Self>) {
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(|settings| settings.resume_interrupted_runs = resume, cx)
        });
    }

    pub(super) fn set_ask_extra(&mut self, ask: bool, cx: &mut Context<Self>) {
        self.update_action(cx, move |action| action.ask_extra_instructions = ask);
    }

    fn update_action(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut AgentAction)) {
        let Some(id) = self.action_form.as_ref().map(|form| form.id.clone()) else {
            return;
        };
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    if let Some(action) = settings.actions.iter_mut().find(|action| action.id == id)
                    {
                        change(action);
                    }
                },
                cx,
            )
        });
    }

    pub(super) fn insert_placeholder(
        &mut self,
        placeholder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self.action_form.as_ref().map(|form| form.prompt.clone()) else {
            return;
        };
        let text = format!("{{{placeholder}}}");
        prompt.update(cx, |prompt, cx| {
            prompt.insert(text, window, cx);
            prompt.focus(window, cx);
        });
        self.commit_action(cx);
    }

    pub(super) fn delete_agent(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.agent_form.as_ref().map(|form| form.id.clone()) else {
            return;
        };
        self.go_back(cx);
        let mut heir = None;
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(|settings| heir = settings.remove_agent(&id), cx)
        });
        if let Some(name) = heir {
            raise_notice(
                tr_with("agents.settings.actions_moved", &[("name", name.as_str())]),
                cx,
            );
        }
    }

    fn open_folder(
        &mut self,
        original: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.go_back(cx);
        // Typing only redraws the page for its button: Add, Save or Enter keeps the folder.
        let value = original.clone().unwrap_or_default();
        let path = self.line_input(&value, window, cx, |_, cx| cx.notify());
        self.form_subscriptions
            .push(cx.subscribe(&path, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.save_folder(cx);
                }
            }));
        path.update(cx, |path, cx| path.focus(window, cx));
        self.folder_form = Some(FolderForm { original, path });
        self.page = Page::Folder;
        cx.notify();
    }

    pub(super) fn save_folder(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.folder_form else {
            return;
        };
        let original = form.original.clone();
        let path = form.path.read(cx).value().trim().to_owned();
        if path.is_empty() {
            return;
        }
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    let folders = &mut settings.session_folders;
                    let edited = original
                        .and_then(|original| folders.iter().position(|folder| *folder == original));
                    match edited {
                        Some(index) => folders[index] = path,
                        None => folders.push(path),
                    }
                    let mut seen = std::collections::HashSet::new();
                    folders.retain(|folder| seen.insert(folder.clone()));
                },
                cx,
            )
        });
        self.go_back(cx);
    }

    fn delete_folder(&mut self, deleted: &str, cx: &mut Context<Self>) {
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| settings.session_folders.retain(|folder| folder != deleted),
                cx,
            )
        });
    }

    pub(super) fn delete_action(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.action_form.as_ref().map(|form| form.id.clone()) else {
            return;
        };
        self.go_back(cx);
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| settings.actions.retain(|action| action.id != id),
                cx,
            )
        });
    }

    pub(super) fn test_agent(&mut self, cx: &mut Context<Self>) {
        self.results_asked += 1;
        let Some(profile) = self.current_agent(cx) else {
            return;
        };
        if profile.is_chat() {
            self.refresh_models(cx);
            return;
        }
        self.probe_request += 1;
        if profile.command.trim().is_empty() {
            self.probe = Probe::Missing(tr("agents.settings.command_empty"));
            cx.notify();
            return;
        }
        let ticket = self.probe_request;
        self.probe = Probe::Running;
        cx.notify();
        let invocation = agents::version_check_invocation(&profile);
        let receiver = runtime::spawn(async move { agents::probe(&invocation).await });
        cx.spawn(async move |this, cx| {
            let result = receiver
                .await
                .unwrap_or_else(|_| Err(tr("state.cancelled")));
            this.update(cx, |this, cx| this.finish_test(ticket, result, cx))
                .ok();
        })
        .detach();
    }

    /// A result that comes after the user went on to another agent is dropped.
    fn finish_test(&mut self, ticket: u64, result: Result<String, String>, cx: &mut Context<Self>) {
        if self.probe_request != ticket {
            return;
        }
        self.probe = match result {
            Ok(line) => Probe::Found(line),
            Err(error) => Probe::Missing(localize_agent_message(&error)),
        };
        cx.notify();
    }

    pub(super) fn current_agent(&self, cx: &App) -> Option<AgentProfile> {
        let id = &self.agent_form.as_ref()?.id;
        self.runs
            .read(cx)
            .settings()
            .agents
            .iter()
            .find(|agent| &agent.id == id)
            .cloned()
    }

    fn add_agent(&mut self, preset: AgentProfile, window: &mut Window, cx: &mut Context<Self>) {
        let mut profile = preset;
        let existing: Vec<String> = self
            .runs
            .read(cx)
            .settings()
            .agents
            .iter()
            .map(|agent| agent.id.clone())
            .collect();
        profile.id = unique_id(&profile.id, |candidate| {
            existing.iter().any(|id| id == candidate)
        });
        let id = profile.id.clone();
        let chat = profile.is_chat();
        let mut action = AgentAction::answer_this(&id);
        action.extra_args.clear();
        let mut args = std::collections::HashMap::new();
        args.insert("name".to_owned(), profile.name.clone());
        action.label = tr_args("agents.settings.answer_with", &args);
        action.id = unique_id(&format!("answer-{id}"), |candidate| {
            self.runs
                .read(cx)
                .settings()
                .actions
                .iter()
                .any(|action| action.id == candidate)
        });
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    settings.agents.push(profile);
                    if chat {
                        settings.actions.push(action);
                    }
                },
                cx,
            )
        });
        self.open_agent(&id, window, cx);
    }

    fn add_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = self.runs.read(cx).settings();
        let agent_id = settings
            .agents
            .first()
            .map(|agent| agent.id.clone())
            .unwrap_or_default();
        let mut action = AgentAction::answer_this(&agent_id);
        action.label = tr("agents.settings.new_action");
        action.id = unique_id("action", |candidate| {
            settings.actions.iter().any(|action| action.id == candidate)
        });
        let id = action.id.clone();
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(|settings| settings.actions.push(action), cx)
        });
        self.open_action(&id, window, cx);
    }

    fn move_action(&mut self, moved: &ActionKey, up: bool, cx: &mut Context<Self>) {
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    if let Some(index) = moved.index_in(&settings.actions) {
                        move_item(&mut settings.actions, index, up);
                    }
                },
                cx,
            )
        });
    }
}

type Preset = (&'static str, fn() -> AgentProfile);

fn agent_presets() -> Vec<Preset> {
    fn custom() -> AgentProfile {
        AgentProfile {
            id: "custom".to_owned(),
            name: tr("agents.settings.custom_agent"),
            environment: Environment::Host,
            output: OutputFormat::Text,
            ..AgentProfile::default()
        }
    }
    // WSL and the "Windows" Claude preset exist only on Windows.
    let mut presets: Vec<Preset> = if cfg!(windows) {
        vec![
            ("Claude Code (WSL)", AgentProfile::claude_wsl),
            ("Claude Code (Windows)", AgentProfile::claude_host),
            ("Copilot CLI (WSL)", AgentProfile::copilot_wsl),
            ("OpenCode", AgentProfile::opencode_host),
        ]
    } else {
        vec![
            ("Claude Code", AgentProfile::claude_host),
            ("Copilot CLI", AgentProfile::copilot_host),
            ("Codex CLI", AgentProfile::codex_host),
            ("DeepSeek Harness", AgentProfile::dsh_host),
            ("Hermes Agent", AgentProfile::hermes_host),
            ("OpenCode", AgentProfile::opencode_host),
        ]
    };
    presets.extend([
        ("Ollama", AgentProfile::ollama as fn() -> AgentProfile),
        ("OpenAI", AgentProfile::openai),
        ("Gemini", AgentProfile::gemini),
        ("OpenRouter", AgentProfile::openrouter),
        ("Anthropic", AgentProfile::anthropic),
        ("OpenAI-compatible", AgentProfile::openai_compatible),
        ("Custom", custom),
    ]);
    presets
}

fn write_with_label(settings: &agents::AgentSettings) -> String {
    if settings.write_with.is_empty() {
        return "Microsoft Copilot".to_owned();
    }
    settings
        .agents
        .iter()
        .find(|agent| agent.id == settings.write_with && agent.is_chat())
        .map(|agent| agent.name.clone())
        .unwrap_or_else(|| "Microsoft Copilot".to_owned())
}

fn write_with_entries(
    settings: &agents::AgentSettings,
    this: &Entity<AgentsSettings>,
) -> Vec<MenuEntry> {
    let mut entries = vec![write_with_entry(
        this,
        "Microsoft Copilot",
        "",
        settings.write_with.is_empty(),
    )];
    for agent in settings.agents.iter().filter(|agent| agent.is_chat()) {
        entries.push(write_with_entry(
            this,
            &agent.name,
            &agent.id,
            settings.write_with == agent.id,
        ));
    }
    entries
}

fn write_with_entry(
    this: &Entity<AgentsSettings>,
    label: &str,
    agent_id: &str,
    selected: bool,
) -> MenuEntry {
    let (this, agent_id) = (this.clone(), agent_id.to_owned());
    let choose: Choice = std::rc::Rc::new(move |_, cx| {
        let agent_id = agent_id.clone();
        this.update(cx, |this, cx| this.set_write_with(agent_id, cx))
    });
    MenuEntry {
        label: label.to_owned(),
        selected,
        choose,
    }
}

/// A screen reader reads the texts as the name of the row, beside the buttons in it.
fn list_row(
    id: impl Into<ElementId>,
    leading: Option<AnyElement>,
    title: String,
    detail: String,
    mono: Option<String>,
) -> Stateful<Div> {
    h_flex()
        .id(id)
        .group_named(joined([
            title.clone(),
            detail.clone(),
            mono.clone().unwrap_or_default(),
        ]))
        .w_full()
        .px(px(12.))
        .py(px(8.))
        .gap(px(12.))
        .items_center()
        .rounded(px(8.))
        .cursor_pointer()
        .hover(|row| row.bg(theme::popup_hover()))
        .children(leading)
        .child(
            v_flex()
                .flex_1()
                .min_w(px(0.))
                .gap(px(2.))
                .child(
                    div()
                        .text_size(theme::text_body())
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(detail),
                )
                .children(mono.map(|command| {
                    div()
                        .truncate()
                        .text_size(theme::text_caption())
                        .text_color(theme::text_faint())
                        .child(command)
                })),
        )
}

/// Finds an action or its row again after others moved. A settings file edited by hand can have
/// the same id twice, so the whole action counts.
#[derive(Clone)]
struct ActionKey {
    action: AgentAction,
    earlier: usize,
}

impl ActionKey {
    fn of(actions: &[AgentAction], index: usize) -> Self {
        let action = &actions[index];
        let earlier = actions[..index].iter().filter(|other| *other == action);
        Self {
            action: action.clone(),
            earlier: earlier.count(),
        }
    }

    fn index_in(&self, actions: &[AgentAction]) -> Option<usize> {
        let mut same = (0..actions.len()).filter(|index| actions[*index] == self.action);
        same.nth(self.earlier)
    }

    fn row_id(&self) -> ElementId {
        (
            ElementId::from(("action-row", self.earlier)),
            format!("{:?}", self.action),
        )
            .into()
    }
}

/// Goes with the folder, so a late press on "Delete" does not reach the next one.
fn folder_row_id(folders: &[String], index: usize) -> ElementId {
    let folder = &folders[index];
    let earlier = folders[..index].iter().filter(|other| *other == folder);
    (
        ElementId::from(("session-folder", earlier.count())),
        folder.clone(),
    )
        .into()
}

fn small_button(
    id: impl Into<ElementId>,
    label: String,
    name: IconName,
    enabled: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .button_named(label)
        .aria_disabled(!enabled)
        .size(px(28.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(7.))
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|button| button.bg(theme::surface_raised()))
        })
        .when(!enabled, |button| button.opacity(0.4))
        .child(icon(name, 14., theme::text_muted()))
}

impl AgentsSettings {
    fn list_page(&mut self, cx: &mut Context<Self>) -> Div {
        if !self.scanned {
            self.found = agents::scan_clis();
            self.scanned = true;
        }
        let settings = self.runs.read(cx).settings().clone();
        let found: Vec<agents::CliHit> = self
            .found
            .iter()
            .filter(|hit| !agents::already_installed(&settings.agents, &hit.profile))
            .cloned()
            .collect();
        let this = cx.entity();
        let preset_entries: Vec<MenuEntry> = agent_presets()
            .into_iter()
            .map(|(label, build)| {
                let this = this.clone();
                let choose: Choice = std::rc::Rc::new(move |window, cx| {
                    this.update(cx, |this, cx| this.add_agent(build(), window, cx))
                });
                MenuEntry {
                    label: label.to_owned(),
                    selected: false,
                    choose,
                }
            })
            .collect();
        let add_action = {
            let this = this.clone();
            Button::new("add-action")
                .link()
                .label(tr("agents.settings.add_action"))
                .on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| this.add_action(window, cx))
                })
        };
        let action_count = settings.actions.len();
        let agent_rows = settings.agents.iter().enumerate().map(|(index, agent)| {
            let (open, id) = (cx.entity(), agent.id.clone());
            list_row(
                ("agent-row", index),
                Some(
                    div()
                        .size(px(28.))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .rounded(px(7.))
                        .bg(theme::surface_raised())
                        .child(icon(IconName::Bot, 14., theme::accent_text()))
                        .into_any_element(),
                ),
                agent.name.clone(),
                if agent.is_chat() {
                    agent.backend_label()
                } else {
                    environment_label(&agent.environment)
                },
                agent.is_command().then(|| agent.command.clone()),
            )
            .on_press(move |_, window, cx| {
                open.update(cx, |this, cx| this.open_agent(&id, window, cx))
            })
        });
        let action_rows = settings.actions.iter().enumerate().map(|(index, action)| {
            let (open, id) = (cx.entity(), action.id.clone());
            let (up, down) = (cx.entity(), cx.entity());
            let key = ActionKey::of(&settings.actions, index);
            let (raised, lowered) = (key.clone(), key.clone());
            let label = super::display_action_label(&action.label);
            let agent_name = settings
                .agents
                .iter()
                .find(|agent| agent.id == action.agent_id)
                .map(|agent| agent.name.clone())
                .unwrap_or_else(|| tr("agents.settings.unknown_agent"));
            list_row(
                key.row_id(),
                None,
                label.clone(),
                format!("{agent_name} - {}", action.working_dir),
                None,
            )
            .on_press(move |_, window, cx| {
                open.update(cx, |this, cx| this.open_action(&id, window, cx))
            })
            .child(
                h_flex()
                    .flex_none()
                    .child(
                        small_button(
                            "action-up",
                            joined([tr("sidebar.move_up"), label.clone()]),
                            IconName::ArrowUp,
                            index > 0,
                        )
                        .on_press(move |_, _, cx| {
                            cx.stop_propagation();
                            up.update(cx, |this, cx| this.move_action(&raised, true, cx))
                        }),
                    )
                    .child(
                        small_button(
                            "action-down",
                            joined([tr("sidebar.move_down"), label.clone()]),
                            IconName::ArrowDown,
                            index + 1 < action_count,
                        )
                        .on_press(move |_, _, cx| {
                            cx.stop_propagation();
                            down.update(cx, |this, cx| this.move_action(&lowered, false, cx))
                        }),
                    ),
            )
        });
        let add_folder = {
            let this = this.clone();
            Button::new("add-session-folder")
                .link()
                .label(tr("agents.settings.add_folder"))
                .on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| this.open_folder(None, window, cx))
                })
        };
        let folder_rows = settings
            .session_folders
            .iter()
            .enumerate()
            .map(|(index, folder)| {
                let (open, delete) = (cx.entity(), cx.entity());
                let (original, deleted) = (folder.clone(), folder.clone());
                list_row(
                    folder_row_id(&settings.session_folders, index),
                    None,
                    folder.clone(),
                    format!("{}/sessions", folder.trim_end_matches(['/', '\\'])),
                    None,
                )
                .on_press(move |_, window, cx| {
                    let original = Some(original.clone());
                    open.update(cx, |this, cx| this.open_folder(original, window, cx))
                })
                .child(
                    small_button(
                        "session-folder-delete",
                        joined([tr("common.delete"), folder.clone()]),
                        IconName::Trash,
                        true,
                    )
                    .on_press(move |event, _, cx| {
                        cx.stop_propagation();
                        // A second click would delete the row that moved under the pointer.
                        if event.click_count() == 1 {
                            delete.update(cx, |this, cx| this.delete_folder(&deleted, cx))
                        }
                    }),
                )
            });
        let write_entries = write_with_entries(&settings, &this);
        let write_label = write_with_label(&settings);
        let rescan = this.clone();
        let found_rows = found.iter().enumerate().map(|(index, hit)| {
            let (this, profile) = (this.clone(), hit.profile.clone());
            list_row(
                ("found-cli", index),
                None,
                hit.profile.name.clone(),
                hit.binary.display().to_string(),
                Some(hit.profile.command.clone()),
            )
            .child(
                Button::new(("add-found", index))
                    .link()
                    .accessibility_label(joined([tr("common.add"), hit.profile.name.clone()]))
                    .label(tr("common.add"))
                    .on_click(move |_, window, cx| {
                        let profile = profile.clone();
                        this.update(cx, |this, cx| this.add_agent(profile, window, cx))
                    }),
            )
        });
        let scan_result = (self.results_asked > 0).then(|| {
            let names = joined(found.iter().map(|hit| hit.profile.name.clone()));
            let result = match names.is_empty() {
                true => tr("agents.settings.no_cli_found"),
                false => counted(&tr("agents.settings.on_this_computer"), names),
            };
            announcement(("scan-result", self.results_asked), result)
        });
        let on_computer = tr("agents.settings.on_this_computer");
        let agents_header = tr("agents.settings.agents_header");
        let actions_header = tr("agents.settings.actions_header");
        v_flex()
            .w_full()
            .child(section_header(
                on_computer.clone(),
                Some(
                    Button::new("rescan-clis")
                        .link()
                        .label(tr("agents.settings.scan_again"))
                        .on_click(move |_, _, cx| rescan.update(cx, |this, cx| this.rescan(cx)))
                        .into_any_element(),
                ),
            ))
            .children(scan_result)
            .child(v_flex().w_full().px(px(8.)).children(found_rows).when(
                found.is_empty(),
                |rows| {
                    rows.child(
                        read_text("no-cli-found", tr("agents.settings.no_cli_found"))
                            .px(px(12.))
                            .py(px(8.))
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted()),
                    )
                },
            ))
            .child(section_header(
                agents_header.clone(),
                Some(
                    link_dropdown("add-agent", tr("agents.settings.add_agent"), preset_entries)
                        .into_any_element(),
                ),
            ))
            .child(v_flex().w_full().px(px(8.)).children(agent_rows))
            .child(section_header(
                actions_header,
                Some(add_action.into_any_element()),
            ))
            .child(v_flex().w_full().px(px(8.)).children(action_rows))
            .child(section_header(
                tr("agents.settings.session_folders_header"),
                Some(add_folder.into_any_element()),
            ))
            .child(
                v_flex().w_full().px(px(8.)).children(folder_rows).child(
                    read_text(
                        "session-folders-hint",
                        tr("agents.settings.session_folders_hint"),
                    )
                    .px(px(12.))
                    .py(px(8.))
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted()),
                ),
            )
            .child(
                v_flex()
                    .id("write-with-field")
                    .group_named(tr("agents.settings.write_with"))
                    .w_full()
                    .px(px(PAGE_PADDING))
                    .pt(px(16.))
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(theme::text_body())
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tr("agents.settings.write_with")),
                    )
                    .child(
                        read_text("rewrite-hint", tr("agents.settings.rewrite_hint"))
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted()),
                    )
                    .child(dropdown("write-with", write_label, write_entries)),
            )
            .child(resume_toggle(settings.resume_interrupted_runs, this))
            .child(
                read_text("agents-note", tr("agents.settings.note"))
                    .w_full()
                    .px(px(PAGE_PADDING))
                    .pt(px(16.))
                    .pb(px(16.))
                    .text_size(theme::text_small())
                    .line_height(relative(1.5))
                    .text_color(theme::text_faint()),
            )
    }
}

impl Render for AgentsSettings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.page {
            Page::List => self.list_page(cx).into_any_element(),
            Page::Agent => self.agent_page(window, cx).into_any_element(),
            Page::Action => self.action_page(window, cx).into_any_element(),
            Page::Folder => self.folder_page(window, cx).into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use store::Store;

    use super::{AgentProfile, AgentsSettings, Probe, move_item, unique_id};
    use crate::agents::AgentRuns;
    use crate::app_state::{AppState, Mode};

    fn settings_page(cx: &mut TestAppContext) -> Entity<AgentsSettings> {
        let store = Arc::new(Store::open_in_memory().expect("in-memory store"));
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let runs = cx.new(|cx| AgentRuns::new(app, cx));
        cx.new(|cx| AgentsSettings::new(runs, cx))
    }

    #[gpui_kit::test]
    fn a_result_for_the_agent_before_is_dropped(cx: &mut TestAppContext) {
        settings_page(cx).update(cx, |page, cx| {
            let ticket = page.probe_request;
            page.go_back(cx);
            page.finish_test(ticket, Ok("claude 2.0".into()), cx);
            assert!(page.probe == Probe::Idle);
            page.finish_test(page.probe_request, Ok("codex 1.0".into()), cx);
            assert!(page.probe == Probe::Found("codex 1.0".into()));
        });
    }

    #[gpui_kit::test]
    fn a_test_of_an_empty_command_ends_the_one_before(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let page = settings_page(cx);
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            page.update(cx, |page, cx| {
                let agent = AgentProfile {
                    command: String::new(),
                    ..AgentProfile::claude_host()
                };
                let id = agent.id.clone();
                page.runs.update(cx, |runs, cx| {
                    runs.update_settings(|settings| settings.agents = vec![agent], cx)
                });
                page.open_agent(&id, window, cx);
                let ticket = page.probe_request;
                page.test_agent(cx);
                page.finish_test(ticket, Ok("claude 2.0".into()), cx);
                assert!(matches!(page.probe, Probe::Missing(_)));
            })
        });
    }

    #[gpui_kit::test]
    fn a_test_that_runs_is_still_said(cx: &mut TestAppContext) {
        settings_page(cx).update(cx, |page, _| {
            page.results_asked = 1;
            page.probe = Probe::Running;
            page.forget_results();
            assert_eq!(page.results_asked, 1);
            page.probe = Probe::Found("12 models".into());
            page.forget_results();
            assert_eq!(page.results_asked, 0);
        });
    }

    #[test]
    fn ids_get_a_numeric_suffix_when_taken() {
        let taken = ["claude", "claude-2"];
        let is_taken = |candidate: &str| taken.contains(&candidate);
        assert_eq!(unique_id("copilot", is_taken), "copilot");
        assert_eq!(unique_id("claude", is_taken), "claude-3");
    }

    #[test]
    fn moving_swaps_neighbours_and_stops_at_the_ends() {
        let mut items = vec!["a", "b", "c"];
        assert!(move_item(&mut items, 1, true));
        assert_eq!(items, ["b", "a", "c"]);
        assert!(move_item(&mut items, 1, false));
        assert_eq!(items, ["b", "c", "a"]);
        assert!(!move_item(&mut items, 0, true));
        assert!(!move_item(&mut items, 2, false));
        assert_eq!(items, ["b", "c", "a"]);
    }
}
