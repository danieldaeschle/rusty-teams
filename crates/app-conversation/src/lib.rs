//! The open chat or channel: messages, posts, reactions, proposals, side tabs and the popped-out window.

pub mod agent_direct;
pub mod find_in_chat;
pub mod inline_video;
pub mod views;

pub use app_agents::agents;
use app_viewers::video_player;
use app_widgets::{i18n, window_corners};
pub use state::*;
