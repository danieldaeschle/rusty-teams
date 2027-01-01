pub mod add_people_dialog;
pub mod channel_admin_dialogs;
pub mod channel_email_dialog;
pub mod channel_menu;
pub mod channel_share_dialog;
pub mod chat_menu;
pub mod chat_target;
pub mod citation_card;
pub mod contact_categories;
pub mod contact_dialog;
pub mod contacts_view;
mod meeting_option_picks;
pub mod meeting_print;
pub mod new_chat;
pub mod new_meeting_dialog;
pub mod notifications_dialog;
pub mod organization_view;
pub mod out_of_office_dialog;
pub mod profile_card;
pub mod room_field;
pub mod scheduler;
mod search_operators;
pub mod search_page;
mod search_page_filters;
mod search_page_images;
pub mod series_field;
pub mod share_contact_dialog;
pub mod switcher;
mod switcher_meetings;
mod switcher_parts;
mod switcher_people;
mod switcher_rows;
pub mod switcher_server;
pub mod workflows_dialog;

pub(crate) use app_ui_kit::{image_memory, widgets};
pub(crate) use app_widgets::views::{
    app_hooks, avatar, label_reason_dialog, meeting_options, proposal_parts, shortcuts,
};
