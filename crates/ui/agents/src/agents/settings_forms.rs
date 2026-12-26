use std::rc::Rc;

use agents::{AgentBackend, Environment, OutputFormat};
use gpui_kit::assets::IconName;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Textarea,
    menu::{DropdownMenu as _, PopupMenuItem},
    switch::Switch,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::settings_controls::{Choice, MenuEntry, PAGE_PADDING, boxed, dropdown, text_field};
use super::settings_problems::{agent_problem, command_problem, placeholder_problem};
use super::settings_section::{AgentsSettings, Probe};
use crate::i18n::{tr, tr_with};
use crate::theme;
use crate::views::settings_rows::switch;
use crate::views::widgets::icon;

const PLACEHOLDER_CHIPS: [&str; 9] = [
    "message",
    "sender",
    "chat",
    "thread",
    "extra",
    "conversation_id",
    "message_id",
    "session_id",
    "agent",
];

fn host_label() -> String {
    if cfg!(windows) {
        "Windows".to_owned()
    } else {
        tr("agents.settings.host")
    }
}

fn field(
    label: String,
    control: impl IntoElement,
    hint: Option<AnyElement>,
    problem: Option<String>,
) -> Div {
    v_flex()
        .w_full()
        .gap(px(6.))
        .child(
            div()
                .text_size(theme::text_small())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_soft())
                .child(label),
        )
        .child(control)
        .children(hint)
        .children(problem.map(|problem| {
            div()
                .text_size(theme::text_small())
                .text_color(theme::red_soft())
                .child(problem)
        }))
}

fn hint(text: String) -> AnyElement {
    div()
        .text_size(theme::text_caption())
        .text_color(theme::text_faint())
        .child(text)
        .into_any_element()
}

fn warning(text: String) -> AnyElement {
    div()
        .text_size(theme::text_small())
        .text_color(theme::amber())
        .child(text)
        .into_any_element()
}

fn raised_button(id: &'static str, label: String) -> Stateful<Div> {
    h_flex()
        .id(id)
        .h(px(32.))
        .px(px(12.))
        .items_center()
        .rounded(px(8.))
        .cursor_pointer()
        .bg(theme::surface_raised())
        .hover(|button| button.bg(theme::popup_hover()))
        .text_size(theme::text_label())
        .child(label)
}

pub(super) fn link_dropdown(
    id: &'static str,
    label: String,
    entries: Vec<MenuEntry>,
) -> impl IntoElement {
    Button::new(id)
        .link()
        .label(label)
        .dropdown_menu(move |menu, _, _| {
            entries.iter().fold(menu, |menu, entry| {
                let choose = entry.choose.clone();
                menu.item(
                    PopupMenuItem::new(entry.label.clone())
                        .on_click(move |_, window, cx| choose(window, cx)),
                )
            })
        })
}

fn environment_choices() -> [(String, Environment); 3] {
    [
        (host_label(), Environment::Host),
        (
            tr("agents.settings.wsl_default"),
            Environment::Wsl { distro: None },
        ),
        (
            tr("agents.settings.wsl_named"),
            Environment::Wsl {
                distro: Some(String::new()),
            },
        ),
    ]
}

fn environment_kind(environment: &Environment) -> u8 {
    match environment {
        Environment::Host => 0,
        Environment::Wsl { distro: None } => 1,
        Environment::Wsl { distro: Some(_) } => 2,
    }
}

fn same_environment_kind(left: &Environment, right: &Environment) -> bool {
    environment_kind(left) == environment_kind(right)
}

fn available_environments(windows: bool) -> impl Iterator<Item = (String, Environment)> {
    environment_choices()
        .into_iter()
        .filter(move |(_, environment)| windows || matches!(environment, Environment::Host))
}

fn output_choices() -> [(String, OutputFormat); 4] {
    [
        (
            tr("agents.settings.output_claude"),
            OutputFormat::ClaudeStreamJson,
        ),
        (
            tr("agents.settings.output_copilot"),
            OutputFormat::CopilotJsonl,
        ),
        (tr("agents.settings.output_acp"), OutputFormat::Acp),
        (tr("agents.settings.output_text"), OutputFormat::Text),
    ]
}

fn back_row(title: String, cx: &mut Context<AgentsSettings>) -> Stateful<Div> {
    h_flex()
        .id("agents-back")
        .w_full()
        .px(px(PAGE_PADDING))
        .pt(px(12.))
        .pb(px(8.))
        .gap(px(6.))
        .items_center()
        .cursor_pointer()
        .text_size(px(15.))
        .font_weight(FontWeight::BOLD)
        .child(icon(IconName::ArrowLeft, 16., theme::text()))
        .child(div().truncate().child(title))
        .on_click(cx.listener(|this, _, _, cx| this.go_back(cx)))
}

fn form(children: impl IntoIterator<Item = AnyElement>) -> Div {
    v_flex()
        .w_full()
        .px(px(PAGE_PADDING))
        .pb(px(16.))
        .gap(px(12.))
        .children(children)
}

impl AgentsSettings {
    pub(super) fn agent_page(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Div {
        let (Some(form_state), Some(profile)) = (&self.agent_form, self.current_agent(cx)) else {
            return div();
        };
        let problems = self.runs.read(cx).settings().validate();
        let this = cx.entity();
        let environment_entries: Vec<MenuEntry> = available_environments(cfg!(windows))
            .map(|(label, environment)| {
                let this = this.clone();
                let selected = same_environment_kind(&environment, &profile.environment);
                let choose: Choice = Rc::new(move |window, cx| {
                    let environment = environment.clone();
                    this.update(cx, |this, cx| this.set_environment(environment, window, cx))
                });
                MenuEntry {
                    label: label.to_owned(),
                    selected,
                    choose,
                }
            })
            .collect();
        let environment_label = environment_choices()
            .into_iter()
            .find(|(_, environment)| same_environment_kind(environment, &profile.environment))
            .map_or(host_label(), |(label, _)| label);
        let output_entries: Vec<MenuEntry> = output_choices()
            .into_iter()
            .map(|(label, output)| {
                let this = this.clone();
                let choose: Choice =
                    Rc::new(move |_, cx| this.update(cx, |this, cx| this.set_output(output, cx)));
                MenuEntry {
                    label: label.to_owned(),
                    selected: output == profile.output,
                    choose,
                }
            })
            .collect();
        let output_label = output_choices()
            .into_iter()
            .find(|(_, output)| *output == profile.output)
            .map_or(String::new(), |(label, _)| label);
        let command_problem = command_problem(&problems, &profile.id, &profile.command);
        let open_problem =
            placeholder_problem(&problems, &profile.id, &profile.open_session_command);
        let named_distro = matches!(profile.environment, Environment::Wsl { distro: Some(_) });
        let chat = profile.is_chat();
        let acp = !chat && profile.output == OutputFormat::Acp;
        let status = match &self.probe {
            Probe::Idle => None,
            Probe::Running => Some((
                if chat {
                    tr("agents.settings.loading_models")
                } else {
                    tr("agents.settings.testing")
                },
                theme::text_muted(),
            )),
            Probe::Found(line) => Some((
                if chat {
                    line.clone()
                } else {
                    tr_with("agents.settings.found", &[("line", line.as_str())])
                },
                theme::green(),
            )),
            Probe::Missing(error) => Some((error.clone(), theme::red_soft())),
        };
        let shows_base = matches!(profile.backend, AgentBackend::OpenAi { .. });
        let key_saved = match &profile.backend {
            AgentBackend::OpenAi { api_key, .. } | AgentBackend::Anthropic { api_key, .. } => {
                !api_key.is_empty()
            }
            AgentBackend::Command => false,
        };
        // The key was entered for another address, so it is not used for this one.
        let key_left_behind = !key_saved && !form_state.key_home.key.is_empty();
        let model_problem = problems.iter().find_map(|problem| match problem {
            agents::SettingsProblem::EmptyModel { agent_id } if agent_id == &profile.id => {
                Some(tr("agents.settings.choose_model"))
            }
            _ => None,
        });
        let current_model = form_state.model.read(cx).value().trim().to_owned();
        let mut model_names = self.models.clone();
        if !current_model.is_empty() && !model_names.iter().any(|name| name == &current_model) {
            model_names.insert(0, current_model.clone());
        }
        let model_entries: Vec<MenuEntry> = model_names
            .iter()
            .map(|name| {
                let this = this.clone();
                let label = name.clone();
                let chosen = label.clone();
                let selected = label == current_model;
                let choose: Choice = Rc::new(move |window, cx| {
                    let name = chosen.clone();
                    this.update(cx, |this, cx| this.set_model(name, window, cx))
                });
                MenuEntry {
                    label,
                    selected,
                    choose,
                }
            })
            .collect();
        let model_label = if current_model.is_empty() {
            tr("agents.settings.choose_model")
        } else {
            current_model
        };
        let test_this = this.clone();
        let delete_this = this.clone();
        v_flex()
            .w_full()
            .child(back_row(profile.name.clone(), cx))
            .child(form([
                field(
                    tr("agents.settings.name"),
                    text_field(&form_state.name, false, false, cx),
                    None,
                    None,
                )
                .into_any_element(),
                div()
                    .w_full()
                    .when(chat && shows_base, |slot| {
                        slot.child(field(
                            tr("agents.settings.base_url"),
                            text_field(&form_state.base_url, true, false, cx),
                            Some(hint(tr("agents.settings.base_url_hint"))),
                            None,
                        ))
                    })
                    .into_any_element(),
                div()
                    .w_full()
                    .when(chat && !model_entries.is_empty(), |slot| {
                        slot.child(field(
                            tr("agents.settings.installed_models"),
                            dropdown("agent-model", model_label, model_entries),
                            Some(hint(tr("agents.settings.installed_models_hint"))),
                            None,
                        ))
                    })
                    .into_any_element(),
                div()
                    .w_full()
                    .when(chat, |slot| {
                        slot.child(field(
                            tr("agents.settings.model"),
                            text_field(&form_state.model, true, model_problem.is_some(), cx),
                            Some(hint(tr("agents.settings.model_hint"))),
                            model_problem.clone(),
                        ))
                    })
                    .into_any_element(),
                div()
                    .w_full()
                    .when(chat, |slot| {
                        slot.child(field(
                            tr("agents.settings.api_key"),
                            text_field(&form_state.api_key, true, key_left_behind, cx),
                            Some(hint(if key_saved {
                                tr("agents.settings.api_key_saved")
                            } else {
                                tr("agents.settings.api_key_stored")
                            })),
                            key_left_behind.then(|| tr("agents.settings.api_key_other_address")),
                        ))
                    })
                    .into_any_element(),
                div()
                    .w_full()
                    .when(!chat, |slot| {
                        slot.child(field(
                            tr("agents.settings.runs_in"),
                            dropdown(
                                "agent-environment",
                                environment_label.to_owned(),
                                environment_entries,
                            ),
                            Some(hint(tr("agents.settings.runs_in_hint"))),
                            None,
                        ))
                    })
                    .into_any_element(),
                div()
                    .w_full()
                    .when(!chat && named_distro, |slot| {
                        slot.child(field(
                            tr("agents.settings.distro_name"),
                            text_field(&form_state.distro, false, false, cx),
                            None,
                            None,
                        ))
                    })
                    .into_any_element(),
                div()
                    .w_full()
                    .when(!chat, |slot| {
                        slot.child(field(
                            tr("agents.settings.command"),
                            text_field(&form_state.command, true, command_problem.is_some(), cx),
                            Some(hint(if profile.output == OutputFormat::Acp {
                                tr("agents.settings.command_hint_acp")
                            } else {
                                tr("agents.settings.command_hint")
                            })),
                            command_problem,
                        ))
                    })
                    .into_any_element(),
                div()
                    .w_full()
                    .when(
                        !chat && agents::answers_without_tool_limit(&profile.command),
                        |slot| slot.child(warning(tr("agents.settings.answer_without_tool_limit"))),
                    )
                    .into_any_element(),
                div()
                    .w_full()
                    .when(!chat, |slot| {
                        slot.child(field(
                            tr("agents.settings.output"),
                            dropdown("agent-output", output_label.to_owned(), output_entries),
                            Some(hint(tr("agents.settings.output_hint"))),
                            None,
                        ))
                    })
                    .into_any_element(),
                div()
                    .w_full()
                    .when(acp, |slot| {
                        slot.child(teams_tools_toggle(profile.uses_teams_mcp(), this.clone()))
                    })
                    .when(!chat && !acp, |slot| {
                        slot.child(field(
                            tr("agents.settings.mcp_flag"),
                            text_field(&form_state.mcp_flag, true, false, cx),
                            Some(hint(tr("agents.settings.mcp_flag_hint"))),
                            None,
                        ))
                    })
                    .into_any_element(),
                div()
                    .w_full()
                    .when(!chat, |slot| {
                        slot.child(field(
                            tr("agents.run.open_session"),
                            text_field(&form_state.open_session, true, open_problem.is_some(), cx),
                            Some(hint(tr("agents.settings.open_session_hint"))),
                            open_problem,
                        ))
                    })
                    .into_any_element(),
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .items_center()
                    .child(
                        raised_button("agent-test", tr("agents.settings.test")).on_click(
                            move |_, _, cx| test_this.update(cx, |this, cx| this.test_agent(cx)),
                        ),
                    )
                    // Wraps: it can say why something failed, which nothing else shows.
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .debug_selector(|| "agent-form/status".into())
                            .text_size(theme::text_small())
                            .children(
                                status.map(|(text, color)| div().text_color(color).child(text)),
                            ),
                    )
                    .child(
                        div()
                            .id("agent-delete")
                            .flex_none()
                            .cursor_pointer()
                            .text_size(theme::text_label())
                            .text_color(theme::red_soft())
                            .child(tr("common.delete"))
                            .on_click(move |_, _, cx| {
                                delete_this.update(cx, |this, cx| this.delete_agent(cx))
                            }),
                    )
                    .into_any_element(),
            ]))
    }

    pub(super) fn action_page(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(form_state) = &self.action_form else {
            return div();
        };
        let settings = self.runs.read(cx).settings().clone();
        let Some(action) = settings
            .actions
            .iter()
            .find(|action| action.id == form_state.id)
            .cloned()
        else {
            return div();
        };
        let problems = settings.validate();
        let this = cx.entity();
        let agent_entries: Vec<MenuEntry> = settings
            .agents
            .iter()
            .map(|agent| {
                let (this, agent_id) = (this.clone(), agent.id.clone());
                let selected = agent.id == action.agent_id;
                let choose: Choice = Rc::new(move |_, cx| {
                    let agent_id = agent_id.clone();
                    this.update(cx, |this, cx| this.set_action_agent(agent_id, cx))
                });
                MenuEntry {
                    label: agent.name.clone(),
                    selected,
                    choose,
                }
            })
            .collect();
        let agent_label = settings
            .agents
            .iter()
            .find(|agent| agent.id == action.agent_id)
            .map_or(tr("agents.settings.choose_agent"), |agent| {
                agent.name.clone()
            });
        let agent_problem = agent_problem(&problems, &action.id);
        let prompt_problem = placeholder_problem(&problems, &action.id, &action.prompt_template);
        let args_problem = placeholder_problem(&problems, &action.id, &action.extra_args);
        let chips =
            h_flex()
                .w_full()
                .flex_wrap()
                .gap(px(4.))
                .children(PLACEHOLDER_CHIPS.iter().map(|placeholder| {
                    let this = this.clone();
                    div()
                        .id(*placeholder)
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .bg(theme::row_hover())
                        .hover(|chip| chip.bg(theme::surface_raised()))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(theme::text_caption())
                        .text_color(theme::accent_text())
                        .child(format!("{{{placeholder}}}"))
                        .on_click(move |_, window, cx| {
                            this.update(cx, |this, cx| {
                                this.insert_placeholder(placeholder, window, cx)
                            })
                        })
                }));
        let ask = action.ask_extra_instructions;
        let (ask_this, delete_this) = (this.clone(), this.clone());
        v_flex()
            .w_full()
            .child(back_row(super::display_action_label(&action.label), cx))
            .child(form([
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .items_start()
                    .child(
                        field(
                            tr("agents.settings.label"),
                            text_field(&form_state.label, false, false, cx),
                            None,
                            None,
                        )
                        .flex_1()
                        .min_w(px(0.)),
                    )
                    .child(
                        field(
                            tr("agents.settings.agent"),
                            dropdown("action-agent", agent_label, agent_entries),
                            None,
                            agent_problem,
                        )
                        .flex_1()
                        .min_w(px(0.)),
                    )
                    .into_any_element(),
                field(
                    tr("agents.start.working_dir"),
                    text_field(&form_state.working_dir, true, false, cx),
                    Some(hint(tr("agents.settings.working_dir_hint"))),
                    None,
                )
                .into_any_element(),
                field(
                    tr("agents.settings.prompt"),
                    boxed(
                        Textarea::new(&form_state.prompt)
                            .appearance(false)
                            .bordered(false),
                        prompt_problem.is_some(),
                        cx,
                    ),
                    Some(chips.into_any_element()),
                    prompt_problem,
                )
                .into_any_element(),
                h_flex()
                    .id("action-ask-extra")
                    .w_full()
                    .gap(px(12.))
                    .items_center()
                    .cursor_pointer()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(theme::text_body())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(tr("agents.settings.ask_extra")),
                            )
                            .child(
                                div()
                                    .text_size(theme::text_small())
                                    .text_color(theme::text_muted())
                                    .child(tr("agents.settings.ask_extra_detail")),
                            ),
                    )
                    .child(switch(ask))
                    .on_click(move |_, _, cx| {
                        ask_this.update(cx, |this, cx| this.set_ask_extra(!ask, cx))
                    })
                    .into_any_element(),
                field(
                    tr("agents.settings.extra_args"),
                    text_field(&form_state.extra_args, true, args_problem.is_some(), cx),
                    Some(hint(tr("agents.settings.extra_args_hint"))),
                    args_problem,
                )
                .into_any_element(),
                h_flex()
                    .w_full()
                    .justify_end()
                    .child(
                        div()
                            .id("action-delete")
                            .cursor_pointer()
                            .text_size(theme::text_label())
                            .text_color(theme::red_soft())
                            .child(tr("common.delete"))
                            .on_click(move |_, _, cx| {
                                delete_this.update(cx, |this, cx| this.delete_action(cx))
                            }),
                    )
                    .into_any_element(),
            ]))
    }

    pub(super) fn folder_page(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(form_state) = &self.folder_form else {
            return div();
        };
        let adding = form_state.original.is_none();
        let empty = form_state.path.read(cx).value().trim().is_empty();
        let save_this = cx.entity();
        v_flex()
            .w_full()
            .child(back_row(tr("agents.settings.session_folder"), cx))
            .child(form([
                field(
                    tr("agents.settings.session_folder"),
                    text_field(&form_state.path, true, false, cx),
                    Some(hint(tr("agents.settings.session_folder_hint"))),
                    None,
                )
                .into_any_element(),
                h_flex()
                    .w_full()
                    .justify_end()
                    .child(
                        Button::new("session-folder-save")
                            .primary()
                            .label(if adding {
                                tr("common.add")
                            } else {
                                tr("common.save")
                            })
                            .disabled(empty)
                            .on_click(move |_, _, cx| {
                                save_this.update(cx, |this, cx| this.save_folder(cx))
                            }),
                    )
                    .into_any_element(),
            ]))
    }
}

pub(super) fn agents_chat_toggle(shown: bool, settings: Entity<AgentsSettings>) -> Stateful<Div> {
    let switch_settings = settings.clone();
    h_flex()
        .id("show-agents-instead-of-copilot")
        .w_full()
        .px(px(PAGE_PADDING))
        .pt(px(16.))
        .gap(px(12.))
        .items_center()
        .cursor_pointer()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr("agents.settings.show_agents")),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme::text_muted())
                        .child(tr("agents.settings.show_agents_detail")),
                ),
        )
        .child(
            div()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    Switch::new("show-agents-instead-of-copilot-switch")
                        .checked(shown)
                        .accessibility_label(tr("agents.settings.show_agents"))
                        .on_click(move |checked, _, cx| {
                            let checked = *checked;
                            switch_settings.update(cx, |this, cx| {
                                this.set_show_agents_instead_of_copilot(checked, cx)
                            })
                        }),
                ),
        )
        .on_click(move |_, _, cx| {
            settings.update(cx, |this, cx| {
                this.set_show_agents_instead_of_copilot(!shown, cx)
            })
        })
}

fn teams_tools_toggle(on: bool, settings: Entity<AgentsSettings>) -> Stateful<Div> {
    let switch_settings = settings.clone();
    h_flex()
        .id("acp-teams-tools")
        .w_full()
        .gap(px(12.))
        .items_center()
        .cursor_pointer()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr("agents.settings.teams_tools")),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme::text_muted())
                        .child(tr("agents.settings.teams_tools_detail")),
                ),
        )
        .child(
            // The switch is what the keyboard reaches. A click on it is its own, not the row's.
            div()
                .debug_selector(|| "agent-form/teams-tools-switch".into())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    Switch::new("acp-teams-tools-switch")
                        .checked(on)
                        .accessibility_label(tr("agents.settings.teams_tools"))
                        .on_click(move |checked, _, cx| {
                            let checked = *checked;
                            switch_settings
                                .update(cx, |this, cx| this.set_acp_teams_tools(checked, cx))
                        }),
                ),
        )
        .on_click(move |_, _, cx| settings.update(cx, |this, cx| this.set_acp_teams_tools(!on, cx)))
}

pub(super) fn resume_toggle(resume: bool, settings: Entity<AgentsSettings>) -> Stateful<Div> {
    h_flex()
        .id("resume-interrupted-runs")
        .w_full()
        .px(px(PAGE_PADDING))
        .pt(px(16.))
        .gap(px(12.))
        .items_center()
        .cursor_pointer()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(theme::text_body())
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr("agents.settings.resume")),
                )
                .child(
                    div()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(tr("agents.settings.resume_detail")),
                ),
        )
        .child(switch(resume))
        .on_click(move |_, _, cx| {
            settings.update(cx, |this, cx| this.set_resume_interrupted_runs(!resume, cx))
        })
}

#[cfg(test)]
mod tests {
    use agents::Environment;

    use super::{available_environments, same_environment_kind};

    #[test]
    fn agent_environment_picker_offers_wsl_only_on_windows() {
        let environments = |windows| {
            available_environments(windows)
                .map(|(_, environment)| environment)
                .collect::<Vec<_>>()
        };
        assert_eq!(environments(false), [Environment::Host]);
        assert_eq!(
            environments(true),
            [
                Environment::Host,
                Environment::Wsl { distro: None },
                Environment::Wsl {
                    distro: Some(String::new()),
                },
            ]
        );
    }

    #[test]
    fn environments_compare_by_kind_not_distro_name() {
        let named = |name: &str| Environment::Wsl {
            distro: Some(name.to_owned()),
        };
        assert!(same_environment_kind(&named("Ubuntu"), &named("Debian")));
        assert!(!same_environment_kind(
            &named("Ubuntu"),
            &Environment::Wsl { distro: None }
        ));
        assert!(!same_environment_kind(&Environment::Host, &named("Ubuntu")));
        assert!(same_environment_kind(
            &Environment::Host,
            &Environment::Host
        ));
    }
}
