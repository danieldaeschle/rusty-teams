use agents::{AgentAction, AgentBackend, AgentProfile, Environment, OutputFormat};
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
use super::settings_forms::{agents_chat_toggle, link_dropdown, resume_toggle};
use crate::i18n::{tr, tr_args, tr_with};
use crate::runtime;
use crate::theme;
use crate::views::widgets::icon;
use app_agents_state::agents::errors::localize_agent_message;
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
    /// The last key stored for this agent and the endpoint origin it was stored for. It comes
    /// back only when the endpoint returns to that origin; any other origin needs it typed again.
    pub key_home: KeyHome,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct KeyHome {
    pub origin: Option<String>,
    pub key: String,
}

/// The agent page's fields when it commits.
pub(super) struct AgentEdit {
    pub name: String,
    pub distro: String,
    pub command: String,
    pub open_session: String,
    pub mcp_flag: String,
    pub base_url: String,
    pub model: String,
    /// Set only by an edit of the key field itself.
    pub typed_key: String,
}

/// What a commit changed beyond the profile itself.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct EditEffect {
    /// The model or endpoint changed: a panel model chosen for the old one may not exist.
    pub clear_model_override: bool,
    /// Where Test or the model list goes changed: a reply still on its way is about the old one.
    pub probe_stale: bool,
    /// The endpoint moved to another origin: what the key field shows was typed for the old one.
    pub typed_key_stale: bool,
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
    /// Ticket of the Test or model list whose reply may still set `probe`. Switching agents or
    /// editing where that request went issues a new one, so a late reply is dropped.
    probe_request: u64,
    pub(super) found: Vec<agents::CliHit>,
    scanned: bool,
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
            form_subscriptions: Vec::new(),
            _runs_subscription: subscription,
        }
    }

    pub(super) fn go_back(&mut self, cx: &mut Context<Self>) {
        self.page = Page::List;
        self.agent_form = None;
        self.action_form = None;
        self.folder_form = None;
        self.form_subscriptions.clear();
        self.probe = Probe::Idle;
        self.models.clear();
        self.probe_request += 1;
        cx.notify();
    }

    /// Drops a Test or model list still running for what the agent was before an edit.
    fn invalidate_probe(&mut self, cx: &mut Context<Self>) {
        self.probe_request += 1;
        self.probe = Probe::Idle;
        self.models.clear();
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
        let (base_url, model, key_home) = match &profile.backend {
            AgentBackend::OpenAi {
                base_url,
                model,
                api_key,
            } => (
                base_url.clone(),
                model.clone(),
                KeyHome {
                    origin: crate::agents::api_origin(base_url),
                    key: api_key.clone(),
                },
            ),
            AgentBackend::Anthropic { model, .. } => {
                (String::new(), model.clone(), KeyHome::default())
            }
            AgentBackend::Command => (String::new(), String::new(), KeyHome::default()),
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
            base_url: self.base_url_input(&base_url, window, cx),
            model: self.line_input(&model, window, cx, Self::commit_agent),
            api_key: self.line_input("", window, cx, Self::commit_api_key),
            key_home,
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

    /// The key field empties as soon as the address moves to another origin. Left filled, editing
    /// one letter of the old key would store it for the new address and send it there.
    fn base_url_input(
        &mut self,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let value = value.to_owned();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
        self.form_subscriptions.push(cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if !matches!(event, InputEvent::Change) {
                    return;
                }
                let effect = this.commit_agent_with_key(String::new(), cx);
                if effect.typed_key_stale
                    && let Some(form) = &this.agent_form
                {
                    form.api_key
                        .update(cx, |input, cx| input.set_value("", window, cx));
                }
            },
        ));
        input
    }

    fn watch_model_refresh(&mut self, input: &Entity<InputState>, cx: &mut Context<Self>) {
        self.form_subscriptions
            .push(cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Blur) {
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
        // The key field keeps showing what was typed, but that was for the address of that
        // moment: an edit of another field must not store it for a new one.
        self.commit_agent_with_key(String::new(), cx);
    }

    fn commit_api_key(&mut self, cx: &mut Context<Self>) {
        let typed_key = self.agent_form.as_ref().map(|form| {
            let typed = form.api_key.read(cx).value();
            typed.trim().to_owned()
        });
        self.commit_agent_with_key(typed_key.unwrap_or_default(), cx);
    }

    fn commit_agent_with_key(&mut self, typed_key: String, cx: &mut Context<Self>) -> EditEffect {
        let Some(form) = &self.agent_form else {
            return EditEffect::default();
        };
        let id = form.id.clone();
        let edit = AgentEdit {
            name: form.name.read(cx).value().to_string(),
            distro: form.distro.read(cx).value().trim().to_owned(),
            command: form.command.read(cx).value().to_string(),
            open_session: form.open_session.read(cx).value().to_string(),
            mcp_flag: form.mcp_flag.read(cx).value().trim().to_owned(),
            base_url: form.base_url.read(cx).value().trim().to_owned(),
            model: form.model.read(cx).value().trim().to_owned(),
            typed_key,
        };
        let mut key_home = form.key_home.clone();
        let mut effect = EditEffect::default();
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    let Some(agent) = settings.agents.iter_mut().find(|agent| agent.id == id)
                    else {
                        return;
                    };
                    effect = apply_agent_edit(agent, edit, &mut key_home);
                    if effect.clear_model_override {
                        settings.chat_agent_models.remove(&id);
                    }
                },
                cx,
            )
        });
        if let Some(form) = &mut self.agent_form {
            form.key_home = key_home;
        }
        if effect.probe_stale {
            self.invalidate_probe(cx);
        }
        effect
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
        // Listing models sends the key, if there is one: never in cleartext to another computer.
        if let Some(url) = crate::agents::cleartext_models_endpoint(&profile) {
            self.models.clear();
            self.probe = Probe::Missing(tr_with(
                "agents.settings.insecure_http_blocked",
                &[("url", url.as_str())],
            ));
            cx.notify();
            return;
        }
        self.probe = Probe::Running;
        cx.notify();
        let receiver = runtime::spawn(async move { agents::list_models(&profile).await });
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
                        set_agent_environment(agent, environment);
                    }
                },
                cx,
            )
        });
        self.invalidate_probe(cx);
    }

    pub(super) fn set_output(&mut self, output: OutputFormat, cx: &mut Context<Self>) {
        let Some(id) = self.agent_form.as_ref().map(|form| form.id.clone()) else {
            return;
        };
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(|settings| pick_output(settings, &id, output), cx)
        });
        // An ACP agent is tested with a handshake, any other with `--version`.
        self.invalidate_probe(cx);
    }

    /// The Teams tools switch of an ACP agent. It is saved on its own and leaves the MCP flag as
    /// it is: an ACP command line never gets that flag, but the agent run as another output does.
    pub(super) fn set_acp_teams_tools(&mut self, on: bool, cx: &mut Context<Self>) {
        let Some(id) = self.agent_form.as_ref().map(|form| form.id.clone()) else {
            return;
        };
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    if let Some(agent) = settings.agents.iter_mut().find(|agent| agent.id == id) {
                        agent.acp_teams_tools = Some(on);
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

    pub(super) fn set_show_agents_instead_of_copilot(
        &mut self,
        show: bool,
        cx: &mut Context<Self>,
    ) {
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    settings.show_agents_instead_of_copilot = show;
                    if show && settings.chat_agent_id.is_empty() {
                        if let Some(agent_id) = settings
                            .write_with_profile()
                            .map(|profile| profile.id.clone())
                        {
                            settings.chat_agent_id = agent_id;
                        }
                    }
                },
                cx,
            )
        });
    }

    pub(super) fn rescan(&mut self, cx: &mut Context<Self>) {
        self.found = agents::scan_clis();
        self.scanned = true;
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
        // Its processes may still hold Teams tools tokens: they stop working now.
        crate::agent_api::revoke_agent_tokens(&id, cx);
        let mut heir = None;
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    heir = settings.remove_agent(&id);
                    settings.chat_agent_models.remove(&id);
                    if !settings.retired_agent_ids.contains(&id) {
                        settings.retired_agent_ids.push(id);
                    }
                },
                cx,
            )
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

    fn delete_folder(&mut self, index: usize, cx: &mut Context<Self>) {
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    if index < settings.session_folders.len() {
                        settings.session_folders.remove(index);
                    }
                },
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
        let Some(profile) = self.current_agent(cx) else {
            return;
        };
        if profile.is_chat() {
            self.refresh_models(cx);
            return;
        }
        self.probe_request += 1;
        let ticket = self.probe_request;
        if profile.command.trim().is_empty() {
            self.probe = Probe::Missing(tr("agents.settings.command_empty"));
            cx.notify();
            return;
        }
        self.probe = Probe::Running;
        cx.notify();
        let receiver = if profile.output == OutputFormat::Acp {
            // An ACP server may reject `--version`: test the configured command's handshake.
            runtime::spawn(async move { agents::probe_acp_agent(&profile).await })
        } else {
            let invocation = agents::version_check_invocation(&profile);
            // `--version` exits by itself: there is no stop to report.
            runtime::spawn(async move {
                agents::ProbeOutcome::stopped(agents::probe(&invocation).await)
            })
        };
        cx.spawn(async move |this, cx| {
            let outcome = receiver
                .await
                .unwrap_or_else(|_| agents::ProbeOutcome::stopped(Err(tr("state.cancelled"))));
            Self::finish_test(&this, ticket, outcome, cx);
        })
        .detach();
    }

    /// Shows a Test's result on the page it was started from.
    fn finish_test(
        this: &WeakEntity<Self>,
        ticket: u64,
        outcome: agents::ProbeOutcome<String>,
        cx: &mut AsyncApp,
    ) {
        // Also when Settings was closed or another agent was opened since: the tested one may be
        // running either way. The test's own result below stands.
        if outcome.stop_unconfirmed {
            cx.update(|cx| {
                crate::agents::raise_notice(tr("agents.settings.test_stop_unconfirmed"), cx)
            });
        }
        this.update(cx, |this, cx| {
            // Another agent was opened, or this one's command changed, since it started.
            if this.probe_request != ticket {
                return;
            }
            this.probe = match outcome.result {
                Ok(line) => Probe::Found(line),
                Err(error) => Probe::Missing(localize_agent_message(&error)),
            };
            cx.notify();
        })
        .ok();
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
        let settings = self.runs.read(cx).settings();
        // Deleted agents' ids stay taken: their panel transcripts are still stored under them.
        let existing: Vec<String> = settings
            .agents
            .iter()
            .map(|agent| agent.id.clone())
            .chain(settings.retired_agent_ids.iter().cloned())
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

    fn move_action(&mut self, index: usize, up: bool, cx: &mut Context<Self>) {
        self.runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    move_item(&mut settings.actions, index, up);
                },
                cx,
            )
        });
    }
}

/// Another system is another agent: what the panel saved for the old one stays with it.
fn set_agent_environment(agent: &mut AgentProfile, environment: Environment) {
    if agent.environment != environment {
        agent.environment = environment;
        agent.destination_revision = agent.destination_revision.saturating_add(1);
    }
}

/// So is another protocol: a session id of one means nothing to the other.
fn set_agent_output(agent: &mut AgentProfile, output: OutputFormat) {
    if agent.output != output {
        agent.output = output;
        agent.destination_revision = agent.destination_revision.saturating_add(1);
    }
}

/// The user picked `output` for the agent, also when it had it: that is known now, whatever an
/// earlier version left open.
fn pick_output(settings: &mut agents::AgentSettings, id: &str, output: OutputFormat) {
    settings.unknown_protocol.remove(id);
    if let Some(agent) = settings.agents.iter_mut().find(|agent| agent.id == id) {
        set_agent_output(agent, output);
    }
}

/// Applies the agent page's fields to `agent`.
///
/// A saved API key belongs to the endpoint origin (scheme, host and port) it was entered for: when
/// the origin changes and no new key is typed, the key is cleared, so neither a question nor the
/// model list sends it to another host. It comes back if the endpoint returns to its origin.
/// Another endpoint, or another key (another account) at the same one, is another destination:
/// the panel does not replay the old Q&A there.
pub(super) fn apply_agent_edit(
    agent: &mut AgentProfile,
    edit: AgentEdit,
    key_home: &mut KeyHome,
) -> EditEffect {
    let mut effect = EditEffect::default();
    agent.name = edit.name;
    if agent.is_chat() {
        let mut new_destination = false;
        match &mut agent.backend {
            AgentBackend::OpenAi {
                base_url: url,
                model: current,
                api_key,
            } => {
                if agents::normalize_endpoint_url(url)
                    != agents::normalize_endpoint_url(&edit.base_url)
                {
                    new_destination = true;
                    effect.clear_model_override = true;
                    effect.probe_stale = true;
                }
                let origin = crate::agents::api_origin(&edit.base_url);
                let origin_changed = crate::agents::api_origin(url) != origin;
                *url = edit.base_url;
                if *current != edit.model {
                    effect.clear_model_override = true;
                }
                *current = edit.model;
                if !edit.typed_key.is_empty() {
                    if *api_key != edit.typed_key {
                        new_destination = true;
                        effect.probe_stale = true;
                    }
                    *api_key = edit.typed_key;
                    *key_home = KeyHome {
                        origin,
                        key: api_key.clone(),
                    };
                } else if origin_changed {
                    effect.typed_key_stale = true;
                    *api_key = if origin.is_some() && origin == key_home.origin {
                        key_home.key.clone()
                    } else {
                        String::new()
                    };
                }
            }
            AgentBackend::Anthropic {
                model: current,
                api_key,
            } => {
                if *current != edit.model {
                    effect.clear_model_override = true;
                }
                *current = edit.model;
                if !edit.typed_key.is_empty() && *api_key != edit.typed_key {
                    new_destination = true;
                    effect.probe_stale = true;
                    *api_key = edit.typed_key;
                }
            }
            AgentBackend::Command => {}
        }
        if new_destination {
            agent.destination_revision = agent.destination_revision.saturating_add(1);
        }
    } else {
        // Another command or distro is another agent: its saved transcript and native session
        // must not be resumed or replayed by the new one, and a Test still running is about the
        // old one.
        let distro_changed = matches!(
            &agent.environment,
            Environment::Wsl { distro: Some(current) } if *current != edit.distro
        );
        if agent.command.trim() != edit.command.trim() || distro_changed {
            agent.destination_revision = agent.destination_revision.saturating_add(1);
            effect.probe_stale = true;
        }
        agent.command = edit.command;
        agent.open_session_command = edit.open_session;
        agent.mcp_config_flag = edit.mcp_flag;
        if let Environment::Wsl {
            distro: Some(current),
        } = &mut agent.environment
        {
            *current = edit.distro;
        }
    }
    effect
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
        ]
    } else {
        vec![
            ("Claude Code", AgentProfile::claude_host),
            ("Copilot CLI", AgentProfile::copilot_host),
            ("Codex CLI", AgentProfile::codex_host),
            ("DeepSeek Harness", AgentProfile::dsh_host),
            ("Hermes Agent", AgentProfile::hermes_host),
        ]
    };
    presets.extend([
        ("Ollama", AgentProfile::ollama as fn() -> AgentProfile),
        ("OpenAI", AgentProfile::openai),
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

fn list_row(
    id: (&'static str, usize),
    leading: Option<AnyElement>,
    title: String,
    detail: String,
    mono: Option<String>,
) -> Stateful<Div> {
    h_flex()
        .id(id)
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

fn small_button(id: (&'static str, usize), name: IconName, enabled: bool) -> Stateful<Div> {
    div()
        .id(id)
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
            .on_click(move |_, window, cx| {
                open.update(cx, |this, cx| this.open_agent(&id, window, cx))
            })
        });
        let action_rows = settings.actions.iter().enumerate().map(|(index, action)| {
            let (open, id) = (cx.entity(), action.id.clone());
            let (up, down) = (cx.entity(), cx.entity());
            let agent_name = settings
                .agents
                .iter()
                .find(|agent| agent.id == action.agent_id)
                .map(|agent| agent.name.clone())
                .unwrap_or_else(|| tr("agents.settings.unknown_agent"));
            list_row(
                ("action-row", index),
                None,
                super::display_action_label(&action.label),
                format!("{agent_name} - {}", action.working_dir),
                None,
            )
            .on_click(move |_, window, cx| {
                open.update(cx, |this, cx| this.open_action(&id, window, cx))
            })
            .child(
                h_flex()
                    .flex_none()
                    .child(
                        small_button(("action-up", index), IconName::ArrowUp, index > 0).on_click(
                            move |_, _, cx| {
                                cx.stop_propagation();
                                up.update(cx, |this, cx| this.move_action(index, true, cx))
                            },
                        ),
                    )
                    .child(
                        small_button(
                            ("action-down", index),
                            IconName::ArrowDown,
                            index + 1 < action_count,
                        )
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            down.update(cx, |this, cx| this.move_action(index, false, cx))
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
                let original = folder.clone();
                list_row(
                    ("session-folder", index),
                    None,
                    folder.clone(),
                    format!("{}/sessions", folder.trim_end_matches(['/', '\\'])),
                    None,
                )
                .on_click(move |_, window, cx| {
                    let original = Some(original.clone());
                    open.update(cx, |this, cx| this.open_folder(original, window, cx))
                })
                .child(
                    small_button(("session-folder-delete", index), IconName::Trash, true).on_click(
                        move |event, _, cx| {
                            cx.stop_propagation();
                            // A second click would delete the row that moved under the pointer.
                            if event.click_count() == 1 {
                                delete.update(cx, |this, cx| this.delete_folder(index, cx))
                            }
                        },
                    ),
                )
            });
        let write_entries = write_with_entries(&settings, &this);
        let write_label = write_with_label(&settings);
        let rewrite_hint = if settings.show_agents_instead_of_copilot {
            tr("agents.settings.rewrite_hint_composer")
        } else {
            tr("agents.settings.rewrite_hint")
        };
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
                    .label(tr("common.add"))
                    .on_click(move |_, window, cx| {
                        let profile = profile.clone();
                        this.update(cx, |this, cx| this.add_agent(profile, window, cx))
                    }),
            )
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
            .child(v_flex().w_full().px(px(8.)).children(found_rows).when(
                found.is_empty(),
                |rows| {
                    rows.child(
                        div()
                            .px(px(12.))
                            .py(px(8.))
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                            .child(tr("agents.settings.no_cli_found")),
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
            .child(agents_chat_toggle(
                settings.show_agents_instead_of_copilot,
                this.clone(),
            ))
            .child(section_header(
                tr("agents.settings.session_folders_header"),
                Some(add_folder.into_any_element()),
            ))
            .child(
                v_flex().w_full().px(px(8.)).children(folder_rows).child(
                    div()
                        .px(px(12.))
                        .py(px(8.))
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(tr("agents.settings.session_folders_hint")),
                ),
            )
            .child(
                v_flex()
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
                        div()
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                            .child(rewrite_hint),
                    )
                    .child(dropdown("write-with", write_label, write_entries)),
            )
            .child(resume_toggle(settings.resume_interrupted_runs, this))
            .child(
                div()
                    .w_full()
                    .px(px(PAGE_PADDING))
                    .pt(px(16.))
                    .pb(px(16.))
                    .text_size(theme::text_small())
                    .line_height(relative(1.5))
                    .text_color(theme::text_faint())
                    .child(tr("agents.settings.note")),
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

    use super::{
        AgentEdit, AgentsSettings, EditEffect, KeyHome, Probe, apply_agent_edit, move_item,
        set_agent_environment, set_agent_output, unique_id,
    };
    use crate::agents::AgentRuns;
    use crate::app_state::{AppHandle, AppState, Mode};
    use crate::i18n::tr;
    use agents::{AgentBackend, AgentProfile, Environment, OutputFormat, ProbeOutcome};
    use gpui_kit::component::input::InputState;
    use gpui_kit::{AppContext as _, Entity, TestAppContext, VisualTestContext};
    use store::Store;

    fn api_agent(base_url: &str, api_key: &str) -> AgentProfile {
        AgentProfile {
            id: "api".to_owned(),
            name: "API".to_owned(),
            backend: AgentBackend::OpenAi {
                base_url: base_url.to_owned(),
                model: "m".to_owned(),
                api_key: api_key.to_owned(),
            },
            ..AgentProfile::default()
        }
    }

    fn home_of(agent: &AgentProfile) -> KeyHome {
        match &agent.backend {
            AgentBackend::OpenAi {
                base_url, api_key, ..
            } => KeyHome {
                origin: crate::agents::api_origin(base_url),
                key: api_key.clone(),
            },
            _ => KeyHome::default(),
        }
    }

    fn edit(agent: &AgentProfile, base_url: &str, typed_key: &str) -> AgentEdit {
        AgentEdit {
            name: agent.name.clone(),
            distro: String::new(),
            command: agent.command.clone(),
            open_session: agent.open_session_command.clone(),
            mcp_flag: agent.mcp_config_flag.clone(),
            base_url: base_url.to_owned(),
            model: "m".to_owned(),
            typed_key: typed_key.to_owned(),
        }
    }

    fn key_of(agent: &AgentProfile) -> &str {
        match &agent.backend {
            AgentBackend::OpenAi { api_key, .. } | AgentBackend::Anthropic { api_key, .. } => {
                api_key
            }
            AgentBackend::Command => "",
        }
    }

    #[test]
    fn a_saved_key_never_follows_the_endpoint_to_another_origin() {
        let mut agent = api_agent("https://api.example.com/v1", "sk-old");
        let mut home = home_of(&agent);

        // Another path on the same origin keeps the key.
        let path = edit(&agent, "https://API.example.com:443/v2", "");
        let effect = apply_agent_edit(&mut agent, path, &mut home);
        assert_eq!(key_of(&agent), "sk-old");
        assert!(!effect.typed_key_stale);

        // Another host clears it, and a new destination starts.
        let revision = agent.destination_revision;
        let host = edit(&agent, "https://evil.example/v1", "");
        let effect = apply_agent_edit(&mut agent, host, &mut home);
        assert_eq!(key_of(&agent), "");
        assert!(effect.probe_stale && effect.clear_model_override && effect.typed_key_stale);
        assert!(agent.destination_revision > revision);

        // So do another scheme or port.
        let scheme = edit(&agent, "http://api.example.com/v1", "");
        apply_agent_edit(&mut agent, scheme, &mut home);
        assert_eq!(key_of(&agent), "");

        // Back on its own origin the key returns.
        let back = edit(&agent, "https://api.example.com/v1", "");
        apply_agent_edit(&mut agent, back, &mut home);
        assert_eq!(key_of(&agent), "sk-old");
    }

    #[gpui_kit::test]
    fn a_typed_key_leaves_the_field_when_the_address_moves(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let runs = cx.new(|cx| AgentRuns::new(app, cx));
        // A key is not sent over plain HTTP to another computer, so opening the page lists no
        // models here.
        runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    settings.agents = vec![api_agent("http://api.example.com/v1", "sk-first")]
                },
                cx,
            )
        });
        let saved_key = |cx: &mut VisualTestContext| {
            runs.read_with(cx, |runs, _| key_of(&runs.settings().agents[0]).to_owned())
        };
        let (view, cx) = cx.add_window_view(|_, cx| AgentsSettings::new(runs.clone(), cx));
        let (base_url, api_key) = view.update_in(cx, |this, window, cx| {
            this.open_agent("api", window, cx);
            let form = this.agent_form.as_ref().unwrap();
            (form.base_url.clone(), form.api_key.clone())
        });
        let set = |input: &Entity<InputState>, text: &str, cx: &mut VisualTestContext| {
            let text = text.to_owned();
            input.update_in(cx, |input, window, cx| input.replace_all(text, window, cx));
            cx.run_until_parked();
        };
        let shown = |cx: &mut VisualTestContext| {
            api_key.read_with(cx, |input, _| input.value().to_string())
        };

        set(&api_key, "sk-old", cx);
        assert_eq!(saved_key(cx), "sk-old");
        // Another path on the same server keeps it.
        set(&base_url, "http://api.example.com/v2", cx);
        assert_eq!(
            (shown(cx).as_str(), saved_key(cx).as_str()),
            ("sk-old", "sk-old")
        );

        // Another server: the field is empty, so an edit of it cannot store the old key there.
        set(&base_url, "https://other.example/v1", cx);
        assert_eq!((shown(cx).as_str(), saved_key(cx).as_str()), ("", ""));
        set(&api_key, "sk-new", cx);
        assert_eq!(saved_key(cx), "sk-new");
    }

    #[gpui_kit::test]
    fn the_reason_no_models_were_loaded_shows_in_full(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let runs = cx.new(|cx| AgentRuns::new(app, cx));
        runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| settings.agents = vec![api_agent("http://api.example.com/v1", "sk")],
                cx,
            )
        });
        let (view, cx) = cx.add_window_view(|_, cx| AgentsSettings::new(runs.clone(), cx));
        cx.simulate_resize(gpui_kit::size(gpui_kit::px(600.), gpui_kit::px(900.)));
        view.update_in(cx, |this, window, cx| this.open_agent("api", window, cx));
        cx.run_until_parked();
        let refused = view.read_with(cx, |this, _| matches!(this.probe, Probe::Missing(_)));
        assert!(refused, "the key would go out unencrypted");
        let shown = cx.debug_bounds("agent-form/status").unwrap();
        view.update(cx, |this, cx| {
            this.probe = Probe::Missing("short".to_owned());
            cx.notify();
        });
        cx.run_until_parked();
        let one_line = cx.debug_bounds("agent-form/status").unwrap();
        assert!(
            shown.size.height >= one_line.size.height * 2.,
            "{shown:?} {one_line:?}"
        );
        assert!(shown.right() <= gpui_kit::px(600.), "{shown:?}");
    }

    #[gpui_kit::test]
    fn the_acp_teams_tools_switch_keeps_the_mcp_flag_of_other_outputs(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let runs = cx.new(|cx| AgentRuns::new(app, cx));
        let copilot = AgentProfile {
            output: OutputFormat::Acp,
            ..AgentProfile::copilot_host()
        };
        let id = copilot.id.clone();
        runs.update(cx, |runs, cx| {
            runs.update_settings(|settings| settings.agents = vec![copilot], cx)
        });
        let saved = |cx: &mut VisualTestContext| {
            runs.read_with(cx, |runs, _| runs.settings().agents[0].clone())
        };
        let (view, cx) = cx.add_window_view(|_, cx| AgentsSettings::new(runs.clone(), cx));

        view.update_in(cx, |this, window, cx| {
            this.open_agent(&id, window, cx);
            this.set_acp_teams_tools(false, cx);
        });
        cx.run_until_parked();
        let off = saved(cx);
        assert!(!off.uses_teams_mcp());
        assert_eq!(off.mcp_config_flag, "--additional-mcp-config");

        // Settings left and the agent opened again: its page starts from what was saved.
        view.update_in(cx, |this, window, cx| {
            this.go_back(cx);
            this.open_agent(&id, window, cx);
            this.set_acp_teams_tools(true, cx);
            this.set_output(OutputFormat::CopilotJsonl, cx);
        });
        cx.run_until_parked();
        let copilot = saved(cx);
        assert_eq!(copilot.mcp_config_flag, "--additional-mcp-config");
        assert!(copilot.uses_teams_mcp());
    }

    #[gpui_kit::test]
    fn the_teams_tools_text_leaves_its_switch_in_the_form(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let runs = cx.new(|cx| AgentRuns::new(app, cx));
        let agent = AgentProfile {
            output: OutputFormat::Acp,
            ..AgentProfile::copilot_host()
        };
        let id = agent.id.clone();
        runs.update(cx, |runs, cx| {
            runs.update_settings(|settings| settings.agents = vec![agent], cx)
        });
        let (view, cx) = cx.add_window_view(|_, cx| AgentsSettings::new(runs.clone(), cx));
        view.update_in(cx, |this, window, cx| this.open_agent(&id, window, cx));
        for width in [900., 480.] {
            cx.simulate_resize(gpui_kit::size(gpui_kit::px(width), gpui_kit::px(4000.)));
            cx.run_until_parked();
            let switch = cx.debug_bounds("agent-form/teams-tools-switch").unwrap();
            assert!(
                switch.right() <= gpui_kit::px(width) && switch.size.width > gpui_kit::px(0.),
                "{switch:?} in a window {width} wide"
            );
        }
    }

    #[gpui_kit::test]
    fn the_test_stop_warning_shows_after_settings_closed(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        cx.update(|cx| cx.set_global(AppHandle(app.clone())));
        let runs = cx.new(|cx| AgentRuns::new(app.clone(), cx));
        let answered = || ProbeOutcome {
            result: Ok("agent 1.0".to_owned()),
            stop_unconfirmed: true,
        };
        let warning = Some(tr("agents.settings.test_stop_unconfirmed"));
        let take_notice = |cx: &mut TestAppContext| {
            let text = app.read_with(cx, |state, _| {
                state.notice.as_ref().map(|notice| notice.text.clone())
            });
            app.update(cx, |state, cx| state.dismiss_notice(cx));
            text
        };
        let view = cx.new(|cx| AgentsSettings::new(runs.clone(), cx));
        let settings = view.downgrade();

        // The page still shows the tested agent: its answer stands beside the warning.
        AgentsSettings::finish_test(&settings, 0, answered(), &mut cx.to_async());
        let found = Probe::Found("agent 1.0".to_owned());
        assert!(view.read_with(cx, |this, _| this.probe == found));
        assert_eq!(take_notice(cx), warning);

        // Another agent was opened since: the answer is dropped, the warning is not.
        view.update(cx, |this, cx| this.go_back(cx));
        AgentsSettings::finish_test(&settings, 0, answered(), &mut cx.to_async());
        assert!(view.read_with(cx, |this, _| this.probe == Probe::Idle));
        assert_eq!(take_notice(cx), warning);

        // Settings was closed before the test returned: the warning still shows.
        drop(view);
        cx.run_until_parked();
        assert!(settings.upgrade().is_none());
        AgentsSettings::finish_test(&settings, 1, answered(), &mut cx.to_async());
        assert_eq!(take_notice(cx), warning);
    }

    #[test]
    fn another_system_or_protocol_is_another_agent() {
        let mut agent = AgentProfile::claude_host();
        let revision = agent.destination_revision;
        set_agent_environment(&mut agent, Environment::Host);
        set_agent_output(&mut agent, OutputFormat::ClaudeStreamJson);
        assert_eq!(agent.destination_revision, revision);
        set_agent_environment(&mut agent, Environment::Wsl { distro: None });
        assert_eq!(agent.destination_revision, revision + 1);
        set_agent_output(&mut agent, OutputFormat::Acp);
        assert_eq!(agent.destination_revision, revision + 2);
    }

    #[test]
    fn a_picked_output_answers_what_an_earlier_version_left_open() {
        let mut settings = agents::AgentSettings::default();
        let ids: Vec<_> = settings.agents.iter().map(|it| it.id.clone()).collect();
        settings.agents[0].output = OutputFormat::Text;
        settings.unknown_protocol = ids.iter().cloned().collect();
        super::pick_output(&mut settings, &ids[0], OutputFormat::Text);
        assert_eq!(settings.agents[0].output, OutputFormat::Text);
        assert!(!settings.unknown_protocol.contains(&ids[0]));
        assert!(settings.unknown_protocol.contains(&ids[1]));
    }

    #[test]
    fn a_key_typed_with_the_new_endpoint_is_kept_and_becomes_its_home() {
        let mut agent = api_agent("https://api.example.com/v1", "sk-old");
        let mut home = home_of(&agent);
        let moved = edit(&agent, "https://other.example/v1", "sk-new");
        apply_agent_edit(&mut agent, moved, &mut home);
        assert_eq!(key_of(&agent), "sk-new");
        let away = edit(&agent, "https://api.example.com/v1", "");
        apply_agent_edit(&mut agent, away, &mut home);
        assert_eq!(key_of(&agent), "");
        let back = edit(&agent, "https://other.example/v1", "");
        apply_agent_edit(&mut agent, back, &mut home);
        assert_eq!(key_of(&agent), "sk-new");
    }

    #[test]
    fn another_key_at_the_same_endpoint_is_another_destination() {
        let mut agent = api_agent("https://api.example.com/v1", "sk-one");
        let mut home = home_of(&agent);
        let before = agent.destination();

        let same = edit(&agent, "https://api.example.com/v1", "sk-one");
        let effect = apply_agent_edit(&mut agent, same, &mut home);
        assert_eq!(effect, EditEffect::default());
        assert_eq!(agent.destination(), before);

        let other = edit(&agent, "https://api.example.com/v1", "sk-two");
        let effect = apply_agent_edit(&mut agent, other, &mut home);
        assert!(effect.probe_stale);
        assert_eq!(key_of(&agent), "sk-two");
        assert_ne!(agent.destination(), before);

        let mut anthropic = AgentProfile::anthropic();
        let mut home = KeyHome::default();
        let revision = anthropic.destination_revision;
        let mut key = edit(&anthropic, "", "sk-ant");
        key.model = match &anthropic.backend {
            AgentBackend::Anthropic { model, .. } => model.clone(),
            _ => unreachable!(),
        };
        apply_agent_edit(&mut anthropic, key, &mut home);
        assert_eq!(key_of(&anthropic), "sk-ant");
        assert!(anthropic.destination_revision > revision);
    }

    #[test]
    fn a_new_command_makes_a_running_test_stale() {
        let mut agent = AgentProfile::claude_host();
        let mut home = KeyHome::default();
        let unchanged = edit(&agent, "", "");
        assert!(!apply_agent_edit(&mut agent, unchanged, &mut home).probe_stale);
        let mut changed = edit(&agent, "", "");
        changed.command = "claude-other -p".to_owned();
        assert!(apply_agent_edit(&mut agent, changed, &mut home).probe_stale);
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
