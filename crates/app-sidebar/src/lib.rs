//! The rail, the chat and channel list, the activity panel and the status menu.

pub mod channel_filter;
pub mod chat_filter;
pub mod views;

pub use app_agents::agents;
use app_widgets::{active_appearance, i18n, window_corners};
pub use state::*;
