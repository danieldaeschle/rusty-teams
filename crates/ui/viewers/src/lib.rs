//! Image, video and text viewer, the video player and Mermaid diagrams.

pub mod mermaid;
pub mod video_player;
pub mod views;
pub mod web_embed;

use app_base::{downloads, image_clipboard, image_view_math, runtime};
#[cfg(test)]
use app_demo::demo_clip;
use app_ui_kit::{theme, window_corners};
use app_widgets::i18n;
use state::{
    account_context, app_state, backend, channel_files, data, demo, documents, image_view_gallery,
    notice,
};
