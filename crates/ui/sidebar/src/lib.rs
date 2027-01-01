//! The rail, the chat and channel list, the activity panel and the status menu.

mod all_teams;
pub mod channel_filter;
pub mod chat_filter;
pub mod views;

pub use app_agents::agents;
use app_agents_state::{activity_center, agent_api};
use app_base::{downloads, format, runtime, updater};
use app_ui_kit::{appearance, emoticons, theme, window_corners};
use app_widgets::{active_appearance, active_locale, i18n};
#[cfg(test)]
use state::typing;
use state::{
    activity, app_state, backend, channel_menu, chat_actions, create_team, data, demo, emoji,
    local_previews, notice, notify, own_status, people, quick_view_display, reaction_model, rows,
    settings_section, sidebar_model, team_admin,
};
