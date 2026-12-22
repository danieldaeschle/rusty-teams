pub mod calendar_date_picker;
pub mod calendar_event_dialog;
pub mod calendar_mini_month;
pub mod calendar_month;
pub mod calendar_picker;
pub mod calendar_view;
pub mod meeting_proposal_card;
pub mod rsvp_menu;

pub(crate) use app_people::views::{forward_meeting_dialog, join_dialog, new_meeting_dialog};
pub(crate) use app_ui_kit::{scroll_edge, widgets};
pub(crate) use app_widgets::views::{avatar, image_memory, proposal_parts};
