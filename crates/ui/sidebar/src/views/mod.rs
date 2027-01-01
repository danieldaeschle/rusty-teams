mod activity_menu;
pub mod activity_panel;
mod all_teams_activity;
mod all_teams_invites;
pub mod all_teams_view;
mod app_tile;
pub mod create_channel_dialog;
pub mod create_team_dialog;
pub mod downloads_dialog;
pub mod last_views;
mod leave_team_dialog;
pub mod more_apps;
pub mod org_activity;
pub mod rail;
pub mod section_dialog;
mod section_icon;
pub mod sidebar;
pub mod status_menu;
pub mod status_message_dialog;
pub mod team_dialogs;
pub mod window_zoom;

pub(crate) use app_people::views::{
    channel_menu, channel_share_dialog, chat_menu, out_of_office_dialog, profile_card,
};
pub(crate) use app_ui_kit::{image_memory, scroll_edge, widgets};
pub(crate) use app_widgets::views::{app_hooks, avatar, shortcuts};
