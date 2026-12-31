//! The agent menu of the message toolbar's robot button, shared with the composer's robot button.

use std::rc::Rc;

use app_ui_kit::spoken::joined;
use app_ui_kit::theme;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    h_flex,
    menu::{PopupMenu, PopupMenuItem},
};
use gpui_kit::*;

use crate::i18n::tr;

const DELEGATE_ITEM_WIDTH: f32 = 188.;
const DELEGATE_AGENT_SIZE: f32 = 11.;

pub type Action = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone)]
pub struct DelegateEntry {
    pub label: String,
    pub agent_name: String,
    pub action: Action,
}

/// The agent actions of `entries`, then "Manage actions" when `manage_agents` is given.
pub fn delegate_entries(
    popup: PopupMenu,
    entries: &[DelegateEntry],
    manage_agents: Option<Action>,
) -> PopupMenu {
    let mut popup = popup;
    for entry in entries {
        popup = popup.item(delegate_item(entry));
    }
    if let Some(manage_agents) = manage_agents {
        popup = popup.separator().item(
            PopupMenuItem::element(|_, _| {
                div()
                    .text_color(theme::text_muted())
                    .child(tr("message_menu.manage_actions"))
            })
            .aria_label(tr("message_menu.manage_actions"))
            .on_click(move |_, window, cx| manage_agents(window, cx)),
        );
    }
    popup
}

fn delegate_item(entry: &DelegateEntry) -> PopupMenuItem {
    let (label, agent_name, action) = (
        entry.label.clone(),
        entry.agent_name.clone(),
        entry.action.clone(),
    );
    let spoken = joined([label.clone(), agent_name.clone()]);
    PopupMenuItem::element(move |_, _| {
        h_flex()
            .w(px(DELEGATE_ITEM_WIDTH))
            .gap(px(12.))
            .items_center()
            .justify_between()
            .child(div().flex_1().min_w_0().truncate().child(label.clone()))
            .child(
                div()
                    .flex_none()
                    .text_size(px(DELEGATE_AGENT_SIZE))
                    .text_color(theme::text_faint())
                    .child(agent_name.clone()),
            )
    })
    .aria_label(spoken)
    .icon(IconName::Bot)
    .on_click(move |_, window, cx| action(window, cx))
}
