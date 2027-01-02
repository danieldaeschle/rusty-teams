pub mod app_page;
pub mod document_page;
pub mod image_menu;
pub mod image_viewer;
pub mod image_viewer_host;
pub mod lightbox;
pub mod text_viewer;
pub mod video_viewer;
pub mod web_board;
mod window_drag;

pub(crate) use app_ui_kit::{file_badge, image_memory, widgets};
pub(crate) use app_widgets::views::{avatar, shortcuts, title_bar};
