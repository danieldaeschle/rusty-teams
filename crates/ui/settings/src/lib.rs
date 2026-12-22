//! The settings dialog.

#[cfg(target_os = "linux")]
pub mod linux_install;
pub mod linux_update;
pub mod quit_confirm;
pub mod reopen_view;
pub mod settings;
pub mod views;

pub use app_agents::agents;
use app_agents_state::agent_api;
use app_base::{format, fuzzy, runtime, updater};
pub use app_notify::notify;
use app_ui_kit::{appearance, theme, window_corners};
use app_widgets::{active_appearance, active_locale, i18n, loaded_accounts, main_window};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use state::external_browser;
use state::{
    app_state, call, chat_settings_actions, data, google_oauth_client, presence_follow,
    settings_section, spellcheck,
};
