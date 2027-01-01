//! The message composer with its toolbars, pickers and attachments.

pub mod gifs;
mod sticker_picture;
pub mod views;

#[cfg(test)]
use app_agents_state::agent_api;
use app_agents_state::agents;
use app_base::{format, inline_image, runtime, schedule_time};
use app_ui_kit::{emoticons, theme, window_corners};
use app_widgets::{active_locale, i18n};
use state::{
    app_commands, app_state, backend, banner_image, call, card_state, chat_members, data,
    delivery_options, demo, emoji, importance, local_previews, outbox, outgoing, pending_rows,
    remote_image, rows, scheduled_rows, spellcheck, stickers, stored_outgoing, typing,
};
