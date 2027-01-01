pub mod add_person_calendar;
pub mod calendar_agenda;
pub mod calendar_date_picker;
pub mod calendar_event_dialog;
pub mod calendar_filter;
pub mod calendar_month;
pub mod calendar_picker;
pub mod calendar_view;
pub mod forward_meeting_dialog;
pub mod join_dialog;
pub mod meet_page;
pub mod meeting_options_dialog;
pub mod meeting_proposal_card;
pub mod people_group_dialogs;
pub mod person_color_dialog;
pub mod propose_time_dialog;
pub mod rsvp_menu;
mod spoken_event;

pub(crate) use app_people::views::{meeting_print, new_chat, new_meeting_dialog};
pub(crate) use app_ui_kit::{image_memory, scroll_edge, widgets};
pub(crate) use app_widgets::views::{
    avatar, label_reason_dialog, meeting_options, proposal_parts, shortcuts,
};
