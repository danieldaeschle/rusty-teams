use std::rc::Rc;

use agents::{AgentBackend, Environment, OutputFormat};
use app_ui_kit::spoken::{SpokenControl as _, joined, read_heading, read_news, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputState, Textarea},
    menu::{DropdownMenu as _, PopupMenuItem},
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

/// What is drawn around the control is read with it: its label, its hint and what is wrong.
fn field(
    label: String,
    control: impl IntoElement,
    hint: Option<AnyElement>,
    problem: Option<String>,
) -> Stateful<Div> {
    v_flex()
        .id(SharedString::from(label.clone()))
        .group_named(label.clone())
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
            read_news("problem", problem)
                .text_size(theme::text_small())
                .text_color(theme::red_soft())
        }))
}

fn text_setting(
    label: String,
    state: &Entity<InputState>,
    is_code: bool,
    explanation: Option<String>,
    problem: Option<String>,
    cx: &App,
) -> Stateful<Div> {
    let input = text_field(&label, state, is_code, problem.is_some(), cx);
    field(label, input, explanation.map(hint), problem)
}

fn hint(text: String) -> AnyElement {
    read_text("hint", text)
        .text_size(theme::text_caption())
        .text_color(theme::text_faint())
        .into_any_element()
}

fn warning(text: String) -> AnyElement {
    read_news("warning", text)
        .text_size(theme::text_small())
        .text_color(theme::amber())
        .into_any_element()
}

fn delete_button(id: &'static str) -> Stateful<Div> {
    let label = tr("common.delete");
    div()
        .id(id)
        .button_named(label.clone())
        .cursor_pointer()
        .text_size(theme::text_label())
        .text_color(theme::red_soft())
        .child(label)
}

/// The whole row is the switch, with its texts as name and description.
fn switch_row(id: &'static str, title: String, detail: String, on: bool) -> Stateful<Div> {
    h_flex()
        .id(id)
        .role(Role::Switch)
        .aria_label(title.clone())
        .aria_description(detail.clone())
        .aria_toggled(on.into())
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
                        .child(title),
                )
                .child(
                    div()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(detail),
                ),
        )
        .child(switch(on))
}

fn raised_button(id: &'static str, label: String) -> Stateful<Div> {
    h_flex()
        .id(id)
        .button_named(label.clone())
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
        (
            tr("agents.settings.output_opencode"),
            OutputFormat::OpenCodeJsonl,
        ),
        (tr("agents.settings.output_text"), OutputFormat::Text),
    ]
}

fn back_row(title: String, cx: &mut Context<AgentsSettings>) -> Stateful<Div> {
    let this = cx.entity();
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
        .child(
            div()
                .id("agents-back-button")
                .button_named(joined([
                    tr("conversation.details.back"),
                    tr("settings.nav.agents"),
                ]))
                .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                    this.update(cx, |this, cx| this.go_back(cx))
                })
                .child(icon(IconName::ArrowLeft, 16., theme::text())),
        )
        .child(read_heading("agents-back-title", title).truncate())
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
        let key_saved = !profile.api_key().is_empty() || !profile.key_id.is_empty();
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
        let asked = self.results_asked;
        let test_this = this.clone();
        let delete_this = this.clone();
        v_flex()
            .w_full()
            .child(back_row(profile.name.clone(), cx))
            .child(form([
                text_setting(
                    tr("agents.settings.name"),
                    &form_state.name,
                    false,
                    None,
                    None,
                    cx,
                )
                .into_any_element(),
                div()
                    .w_full()
                    .when(chat && shows_base, |slot| {
                        slot.child(text_setting(
                            tr("agents.settings.base_url"),
                            &form_state.base_url,
                            true,
                            Some(tr("agents.settings.base_url_hint")),
                            None,
                            cx,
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
                        slot.child(text_setting(
                            tr("agents.settings.model"),
                            &form_state.model,
                            true,
                            Some(tr("agents.settings.model_hint")),
                            model_problem,
                            cx,
                        ))
                    })
                    .into_any_element(),
                div()
                    .w_full()
                    .when(chat, |slot| {
                        slot.child(text_setting(
                            tr("agents.settings.api_key"),
                            &form_state.api_key,
                            true,
                            Some(if key_saved {
                                tr("agents.settings.api_key_saved")
                            } else {
                                tr("agents.settings.api_key_stored")
                            }),
                            None,
                            cx,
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
                        slot.child(text_setting(
                            tr("agents.settings.distro_name"),
                            &form_state.distro,
                            false,
                            None,
                            None,
                            cx,
                        ))
                    })
                    .into_any_element(),
                div()
                    .w_full()
                    .when(!chat, |slot| {
                        slot.child(text_setting(
                            tr("agents.settings.command"),
                            &form_state.command,
                            true,
                            Some(tr("agents.settings.command_hint")),
                            command_problem,
                            cx,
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
                    .when(!chat, |slot| {
                        slot.child(text_setting(
                            tr("agents.settings.mcp_flag"),
                            &form_state.mcp_flag,
                            true,
                            Some(tr("agents.settings.mcp_flag_hint")),
                            None,
                            cx,
                        ))
                    })
                    .into_any_element(),
                div()
                    .w_full()
                    .when(!chat, |slot| {
                        slot.child(text_setting(
                            tr("agents.run.open_session"),
                            &form_state.open_session,
                            true,
                            Some(tr("agents.settings.open_session_hint")),
                            open_problem,
                            cx,
                        ))
                    })
                    .into_any_element(),
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .items_center()
                    .child(
                        raised_button("agent-test", tr("agents.settings.test")).on_press(
                            move |_, _, cx| test_this.update(cx, |this, cx| this.test_agent(cx)),
                        ),
                    )
                    .children(status.map(|(text, color)| {
                        read_text(("agent-status", asked), text)
                            .when(asked > 0, |status| status.aria_live_polite())
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(theme::text_small())
                            .text_color(color)
                    }))
                    .child(div().flex_1())
                    .child(delete_button("agent-delete").on_press(move |_, _, cx| {
                        delete_this.update(cx, |this, cx| this.delete_agent(cx))
                    }))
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
                        .button_named(format!("{{{placeholder}}}"))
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
                        .on_press(move |_, window, cx| {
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
                        text_setting(
                            tr("agents.settings.label"),
                            &form_state.label,
                            false,
                            None,
                            None,
                            cx,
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
                text_setting(
                    tr("agents.start.working_dir"),
                    &form_state.working_dir,
                    true,
                    Some(tr("agents.settings.working_dir_hint")),
                    None,
                    cx,
                )
                .into_any_element(),
                field(
                    tr("agents.settings.prompt"),
                    boxed(
                        Textarea::new(&form_state.prompt)
                            .aria_label(tr("agents.settings.prompt"))
                            .appearance(false)
                            .bordered(false),
                        prompt_problem.is_some(),
                        cx,
                    ),
                    Some(chips.into_any_element()),
                    prompt_problem,
                )
                .into_any_element(),
                switch_row(
                    "action-ask-extra",
                    tr("agents.settings.ask_extra"),
                    tr("agents.settings.ask_extra_detail"),
                    ask,
                )
                .on_press(move |_, _, cx| {
                    ask_this.update(cx, |this, cx| this.set_ask_extra(!ask, cx))
                })
                .into_any_element(),
                text_setting(
                    tr("agents.settings.extra_args"),
                    &form_state.extra_args,
                    true,
                    Some(tr("agents.settings.extra_args_hint")),
                    args_problem,
                    cx,
                )
                .into_any_element(),
                h_flex()
                    .w_full()
                    .justify_end()
                    .child(delete_button("action-delete").on_press(move |_, _, cx| {
                        delete_this.update(cx, |this, cx| this.delete_action(cx))
                    }))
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
                text_setting(
                    tr("agents.settings.session_folder"),
                    &form_state.path,
                    true,
                    Some(tr("agents.settings.session_folder_hint")),
                    None,
                    cx,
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

pub(super) fn resume_toggle(resume: bool, settings: Entity<AgentsSettings>) -> Stateful<Div> {
    switch_row(
        "resume-interrupted-runs",
        tr("agents.settings.resume"),
        tr("agents.settings.resume_detail"),
        resume,
    )
    .px(px(PAGE_PADDING))
    .pt(px(16.))
    .on_press(move |_, _, cx| {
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
