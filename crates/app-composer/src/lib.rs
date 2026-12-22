//! The message composer with its toolbars, pickers and attachments.

pub mod gifs;
pub mod views;

use app_base::{
    emoticons, format, inline_image, remote_image, runtime, schedule_time, stickers, theme,
};
use app_widgets::{active_locale, i18n, window_corners};
#[cfg(test)]
use state::agent_api;
use state::{
    agents, app_state, backend, banner_image, card_state, data, delivery_options, demo, emoji,
    importance, local_previews, notice, outgoing, rows, scheduled_rows, spellcheck,
    stored_outgoing, typing,
};
