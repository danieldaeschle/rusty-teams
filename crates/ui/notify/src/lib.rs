//! Notifications: the center that decides, and the toasts and call cards it draws.

pub mod notify;
pub mod views;

use app_agents_state::{activity_center, agent_api, agents};
use app_base::{app_name, autostart, format, runtime};
use app_desktop::single_instance;
use app_ui_kit::{appearance, emoticons, theme};
use app_widgets::{active_appearance, active_locale, i18n, main_window};
use state::{
    app_state, call, data, emoji, local_previews, org_watch, outbox, outgoing, own_status, rows,
    settings_section, sidebar_model, stored_outgoing,
};
