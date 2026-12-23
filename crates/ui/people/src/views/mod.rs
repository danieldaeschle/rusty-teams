pub mod add_people_dialog;
pub mod channel_admin_dialogs;
pub mod channel_menu;
pub mod chat_menu;
pub mod new_chat;
pub mod new_meeting_dialog;
pub mod out_of_office_dialog;
pub mod profile_card;
pub mod room_field;
pub mod switcher;
mod switcher_people;
mod switcher_rows;
pub mod switcher_server;
mod switcher_start;
mod switcher_start_rows;

pub(crate) use app_ui_kit::widgets;
pub(crate) use app_widgets::views::{app_hooks, avatar, proposal_parts, shortcuts};
