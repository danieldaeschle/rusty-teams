//! Image, video and text viewer, the video player and Mermaid diagrams.

pub mod mermaid;
pub mod video_player;
pub mod views;

#[cfg(test)]
use app_base::demo_clip;
use app_base::{channel_files, downloads, image_clipboard, image_view_math, runtime, theme};
use app_widgets::{i18n, window_corners};
use state::{app_state, backend, data, demo, image_view_gallery, notice};
