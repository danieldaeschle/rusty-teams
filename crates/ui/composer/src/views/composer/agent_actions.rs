//! The robot button of the composer: the agent actions of the message toolbar, run on the draft.

use std::rc::Rc;

use agents::{AgentAction, AgentSettings};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::*;

use super::rewrite::COPILOT_NAME;
use super::{COMPOSER_BUTTON_SIZE, COMPOSER_ICON_SIZE, Composer};
use crate::i18n::tr;
use crate::theme;
use crate::views::widgets::icon;
use app_widgets::views::delegate_menu::{Action, DelegateEntry, delegate_entries};

pub const AGENT_ACTIONS_BUTTON_TAG: &str = "composer/actions/agents";
const BUTTON_LABEL: &str = "composer.rewrite.agent_actions";

/// The actions the composer offers. Ones that ask for extra instructions (Build this) need a
/// dialog the composer does not have, so they stay in the message toolbar.
fn menu_actions(settings: &AgentSettings) -> impl Iterator<Item = &AgentAction> {
    settings
        .actions
        .iter()
        .filter(|action| !action.ask_extra_instructions)
}

/// Id, label and writer name of each action, in menu order. The menu renders from this one list
/// so a label can never open another action.
fn menu_entries(settings: &AgentSettings) -> Vec<(String, String, String)> {
    menu_actions(settings)
        .map(|action| {
            let writer = crate::agents::draft_action::draft_writer(settings, action)
                .map(|profile| profile.name.clone())
                .unwrap_or_else(|| COPILOT_NAME.to_owned());
            (
                action.id.clone(),
                crate::agents::display_action_label(&action.label),
                writer,
            )
        })
        .collect()
}

/// Label and writer name of each action, in menu order.
#[cfg(test)]
fn menu_names(settings: &AgentSettings) -> Vec<(String, String)> {
    menu_entries(settings)
        .into_iter()
        .map(|(_, label, writer)| (label, writer))
        .collect()
}

impl Composer {
    pub(super) fn render_agent_actions_button(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if self.editing.is_some() || !self.rewrite_button_fits() || !self.rewrite_available(cx) {
            return None;
        }
        // Agents read the home org's chats only.
        if self.app.read(cx).orgs.active_guest().is_some() {
            return None;
        }
        let settings = crate::agents::runs_handle(cx)?.read(cx).settings().clone();
        if menu_entries(&settings).is_empty() {
            return None;
        }
        let composer = cx.entity().downgrade();
        let entries: Vec<DelegateEntry> = menu_entries(&settings)
            .into_iter()
            .map(|(action_id, label, agent_name)| {
                let composer = composer.clone();
                DelegateEntry {
                    label,
                    agent_name,
                    action: Rc::new(move |window, cx| {
                        composer
                            .update(cx, |this, cx| {
                                this.request_agent_action(&action_id, window, cx)
                            })
                            .ok();
                    }),
                }
            })
            .collect();
        let manage: Action = Rc::new(|_, cx| crate::agents::open_settings(cx));
        Some(
            div()
                .id(AGENT_ACTIONS_BUTTON_TAG)
                .debug_selector(|| AGENT_ACTIONS_BUTTON_TAG.into())
                .child(
                    Button::new("composer-agent-actions")
                        .child(icon(IconName::Bot, COMPOSER_ICON_SIZE, theme::text_muted()))
                        .ghost()
                        .size(px(COMPOSER_BUTTON_SIZE))
                        .accessibility_label(tr(BUTTON_LABEL))
                        .tooltip(tr(BUTTON_LABEL))
                        .dropdown_menu_with_anchor(Anchor::BottomRight, move |popup, _, _| {
                            delegate_entries(popup, &entries, Some(manage.clone()))
                        }),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use agents::{AgentAction, AgentBackend, AgentProfile, AgentSettings};

    use super::{menu_entries, menu_names};

    fn chat_profile(id: &str, name: &str) -> AgentProfile {
        AgentProfile {
            id: id.to_owned(),
            name: name.to_owned(),
            backend: AgentBackend::Anthropic {
                model: "model".to_owned(),
                api_key: String::new(),
            },
            ..AgentProfile::default()
        }
    }

    fn action(label: &str, agent_id: &str) -> AgentAction {
        AgentAction {
            id: label.to_lowercase(),
            label: label.to_owned(),
            agent_id: agent_id.to_owned(),
            ..AgentAction::default()
        }
    }

    #[test]
    fn each_menu_entry_keeps_its_own_action_id_around_a_dropped_action() {
        let mut middle = AgentAction::build_this("claude");
        middle.id = "middle".to_owned();
        let mut first = AgentAction::answer_this("claude");
        first.id = "first".to_owned();
        let mut last = AgentAction::answer_this("claude");
        (last.id, last.label) = ("last".to_owned(), "Last one".to_owned());
        let settings = AgentSettings {
            actions: vec![first, middle, last],
            ..AgentSettings::default()
        };
        let entries: Vec<_> = menu_entries(&settings)
            .into_iter()
            .map(|(id, label, _)| (id, label))
            .collect();
        assert_eq!(
            entries,
            [
                ("first".to_owned(), "Answer this".to_owned()),
                ("last".to_owned(), "Last one".to_owned())
            ]
        );
    }

    #[test]
    fn the_menu_drops_actions_that_ask_for_extra_instructions() {
        let settings = AgentSettings {
            actions: vec![
                AgentAction::answer_this("claude"),
                AgentAction::build_this("claude"),
            ],
            ..AgentSettings::default()
        };
        assert_eq!(
            menu_names(&settings),
            [("Answer this".to_owned(), "Copilot".to_owned())]
        );
    }

    #[test]
    fn a_command_agent_is_not_named_as_the_writer() {
        let command = AgentProfile {
            id: "cmd".to_owned(),
            name: "Shell".to_owned(),
            backend: AgentBackend::Command,
            ..AgentProfile::default()
        };
        let settings = AgentSettings {
            agents: vec![command],
            actions: vec![action("One", "cmd")],
            ..AgentSettings::default()
        };
        assert_eq!(
            menu_names(&settings),
            [("One".to_owned(), "Copilot".to_owned())]
        );
    }

    #[test]
    fn the_menu_names_the_chat_agent_then_write_with_then_copilot() {
        let mut settings = AgentSettings {
            agents: vec![chat_profile("a", "Alpha"), chat_profile("w", "Writer")],
            actions: vec![action("One", "a"), action("Two", "cli-agent")],
            ..AgentSettings::default()
        };
        assert_eq!(
            menu_names(&settings),
            [
                ("One".to_owned(), "Alpha".to_owned()),
                ("Two".to_owned(), "Copilot".to_owned())
            ]
        );
        settings.write_with = "w".to_owned();
        assert_eq!(
            menu_names(&settings),
            [
                ("One".to_owned(), "Alpha".to_owned()),
                ("Two".to_owned(), "Writer".to_owned())
            ]
        );
    }
}
