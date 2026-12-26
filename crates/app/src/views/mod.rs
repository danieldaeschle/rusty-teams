#[cfg(test)]
mod account_tabs_tests;
pub mod cold_start_email;
pub mod connection_banner;
pub mod manage_team_page;
#[cfg(test)]
mod message_context_menu_tests;
pub mod notice_toast;
#[cfg(test)]
mod popup_tooltip_tests;
pub mod shell;
pub mod shortcuts_dialog;
#[cfg(test)]
mod shortcuts_tests;
pub mod splash;

#[cfg(test)]
pub(crate) use app_calendar::views::calendar_picker;
pub(crate) use app_calendar::views::{calendar_event_dialog, calendar_view};
#[cfg(test)]
pub(crate) use app_call::views::{call_mic_meter, call_transcript, call_view, call_window};
pub(crate) use app_call::views::{call_pop_out, calls_page};
pub(crate) use app_cards::views::dialog_overlay;
pub(crate) use app_composer::views::composer;
#[cfg(test)]
pub(crate) use app_conversation::views::{
    call_controls, find_panel, group_name, group_picture, message_actions, message_context_menu,
    message_row, pin_banner, post_card, proposal_card, recap_tab,
};
pub(crate) use app_conversation::views::{
    chat_pop_out, conversation, forward_dialog, quick_view_pane,
};
#[cfg(test)]
pub(crate) use app_people::views::new_chat;
pub(crate) use app_people::views::{profile_card, switcher};
pub(crate) use app_sidebar::views::{
    activity_panel, downloads_dialog, rail, sidebar, status_menu, status_message_dialog,
    window_zoom,
};
pub(crate) use app_ui_kit::widgets;
#[cfg(test)]
pub(crate) use app_ui_kit::{reaction_proposal_pill, settings_rows};
pub(crate) use app_viewers::views::{image_viewer, lightbox, text_viewer};
pub(crate) use app_widgets::loaded_accounts::{
    ACCOUNT_TABS_FLAG, EXPANDED_TABS_FLAG, enable_account_tabs, enable_expanded_tabs,
};
pub(crate) use app_widgets::views::{
    account_tabs, actions, app_hooks, avatar, shortcuts, title_bar,
};
