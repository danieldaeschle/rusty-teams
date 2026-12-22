//! Pieces that several features draw or bind and that read `AppState`. Widgets without it live in `app-ui-kit`.

pub mod active_appearance;
pub mod active_locale;
pub mod i18n;
pub mod keyboard_layout;
pub mod main_window;
pub mod views;
pub mod window_corners;

use app_agents_state::{activity_center, agent_api};
use app_base::{appearance, avatar_image, emoticons, format, theme, updater, user_activity, zoom};
use state::{app_state, call, card_state, chat_list_width, data, emoji, notice, sidebar_model};
