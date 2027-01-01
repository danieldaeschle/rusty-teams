//! The open chat or channel: messages, posts, reactions, proposals, side tabs and the popped-out window.

pub mod agent_direct;
mod attendance_report;
pub mod find_in_chat;
mod folder_upload;
pub mod inline_video;
pub mod office_files;
pub mod read_state;
pub mod recap;
pub mod views;

pub use app_agents::agents;
use app_agents_state::{activity_center, agent_api};
use app_base::{avatar_image, diagnostics, downloads, format, fuzzy, runtime};
use app_demo::{demo_library, demo_recap};
use app_ui_kit::{emoticons, render, theme, window_corners};
use app_viewers::video_player;
use app_widgets::{active_locale, i18n};
use state::{
    activity, app_state, backend, bot_feedback, call, card_state, channel_files, channel_menu,
    chat_actions, chat_members, chat_settings_actions, data, default_reactions, delivery_options,
    demo, documents, emoji, forward_selection, image_view_gallery, importance, local_previews,
    message_actions, notice, outbox, outgoing, pending_rows, people, post_follow, reaction_model,
    reminders, remote_image, restorable_deletes, rows, scheduled, scheduled_rows, share_outlook,
    sidebar_model, stored_outgoing, team_admin, translation, typing,
};
