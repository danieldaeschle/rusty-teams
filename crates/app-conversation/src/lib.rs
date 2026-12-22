//! The open chat or channel: messages, posts, reactions, proposals, side tabs and the popped-out window.

pub mod agent_direct;
pub mod find_in_chat;
pub mod inline_video;
pub mod views;

pub use app_agents::agents;
use app_agents_state::{activity_center, agent_api};
use app_base::{
    channel_files, demo_library, demo_recap, diagnostics, downloads, emoticons, format, fuzzy,
    read_state, recap, remote_image, runtime, theme, translation,
};
use app_ui_kit::render;
use app_viewers::video_player;
use app_widgets::{i18n, window_corners};
use state::{
    activity, app_state, backend, call, card_state, channel_menu, chat_members,
    chat_settings_actions, data, default_reactions, demo, emoji, forward_selection,
    image_view_gallery, importance, local_previews, message_actions, notice, outbox, pending_rows,
    people, post_follow, reaction_model, restorable_deletes, rows, scheduled, scheduled_rows,
    share_outlook, sidebar_model, typing,
};
