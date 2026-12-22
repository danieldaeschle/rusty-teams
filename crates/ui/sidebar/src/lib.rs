//! The rail, the chat and channel list, the activity panel and the status menu.

pub mod channel_filter;
pub mod chat_filter;
pub mod views;

pub use app_agents::agents;
use app_agents_state::{activity_center, agent_api};
use app_base::{downloads, format, updater};
use app_ui_kit::{appearance, emoticons, theme, window_corners};
use app_widgets::{active_appearance, i18n, loaded_accounts};
use state::{
    activity, app_state, channel_menu, chat_actions, data, local_previews, notice, notify,
    own_status, people, reaction_model, rows, settings_section, sidebar_model, team_admin,
};
#[cfg(test)]
use state::{demo, typing};
