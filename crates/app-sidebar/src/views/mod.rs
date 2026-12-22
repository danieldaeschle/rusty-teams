pub mod activity_panel;
pub mod downloads_dialog;
pub mod last_views;
pub mod rail;
pub mod sidebar;
pub mod status_menu;
pub mod status_message_dialog;
pub mod window_zoom;

pub(crate) use app_people::views::{
    channel_menu, chat_menu, create_channel_dialog, profile_card, section_dialog,
};
pub(crate) use app_ui_kit::{scroll_edge, widgets};
pub(crate) use app_widgets::views::{app_hooks, avatar, image_memory, shortcuts};
