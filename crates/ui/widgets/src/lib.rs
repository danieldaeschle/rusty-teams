//! Pieces that several features draw or bind and that read `AppState`. Widgets without it live in `app-ui-kit`.

pub mod active_appearance;
pub mod active_locale;
pub mod i18n;
pub mod keyboard_layout;
pub mod main_window;
pub mod nav_history;
pub mod search_filters;
pub mod views;

use app_agents_state::{activity_center, agent_api};
use app_base::{avatar_image, format, updater, user_activity};
use app_ui_kit::{appearance, theme, zoom};
use state::{app_state, call, card_state, chat_list_width, data, sidebar_model};
