#[cfg(test)]
mod activity_key_tests;
#[cfg(test)]
mod activity_speech_tests;
pub mod add_team_members_dialog;
#[cfg(test)]
mod agent_cards_speech_tests;
#[cfg(test)]
mod agent_run_speech_tests;
#[cfg(test)]
mod agents_speech_tests;
#[cfg(test)]
mod all_teams_tests;
#[cfg(test)]
mod app_page_tests;
#[cfg(test)]
mod button_speech_tests;
#[cfg(test)]
mod calendar_speech_tests;
#[cfg(test)]
mod call_key_tests;
#[cfg(test)]
mod call_speech_tests;
#[cfg(test)]
mod calls_page_key_tests;
#[cfg(test)]
mod calls_page_speech_tests;
#[cfg(test)]
mod captions_settings_tests;
#[cfg(test)]
mod channel_archive_tests;
#[cfg(test)]
mod channel_email_tests;
#[cfg(test)]
mod channel_moderators_tests;
#[cfg(test)]
mod channel_share_tests;
#[cfg(test)]
mod chat_apps_tests;
#[cfg(test)]
mod chat_list_menu_key_tests;
#[cfg(test)]
mod chat_list_menu_tests;
#[cfg(test)]
mod chat_list_speech_tests;
#[cfg(test)]
mod chat_tab_tests;
pub mod cold_start_email;
pub mod connection_banner;
#[cfg(test)]
mod contacts_key_tests;
#[cfg(test)]
mod contacts_tests;
#[cfg(test)]
mod create_channel_dialog_tests;
#[cfg(test)]
mod dialog_enter_tests;
#[cfg(test)]
mod dialog_speech_tests;
#[cfg(test)]
mod downloads_speech_tests;
#[cfg(test)]
mod file_picker_key_tests;
#[cfg(test)]
mod find_speech_tests;
#[cfg(test)]
mod form_speech_tests;
#[cfg(test)]
mod group_picture_tests;
#[cfg(test)]
mod held_enter_tests;
pub mod join_team_page;
pub mod manage_channel_page;
mod manage_team_channels;
pub mod manage_team_page;
mod manage_team_requests;
mod manage_team_settings;
mod manage_team_tags;
#[cfg(test)]
mod manage_team_tags_tests;
#[cfg(test)]
mod meet_page_tests;
#[cfg(test)]
mod meeting_card_speech_tests;
#[cfg(test)]
mod meeting_recap_file_tests;
#[cfg(test)]
mod meeting_recap_save_tests;
#[cfg(test)]
mod meeting_recap_speech_tests;
#[cfg(test)]
mod menu_speech_tests;
#[cfg(test)]
mod message_context_menu_tests;
#[cfg(test)]
mod message_inside_tests;
#[cfg(test)]
mod message_key_tests;
#[cfg(test)]
mod message_speech_tests;
#[cfg(test)]
mod named_popover_tests;
#[cfg(test)]
mod notice_speech_tests;
pub mod notice_toast;
#[cfg(test)]
mod notifications_dialog_tests;
#[cfg(test)]
mod org_emoji_tests;
#[cfg(test)]
mod overlay_focus_tests;
mod page_news;
#[cfg(test)]
mod people_speech_tests;
#[cfg(test)]
mod person_color_tests;
#[cfg(test)]
mod popup_tooltip_tests;
#[cfg(test)]
mod profile_hint_tests;
#[cfg(test)]
mod quick_views_speech_tests;
#[cfg(test)]
mod rail_key_tests;
#[cfg(test)]
mod search_speech_tests;
#[cfg(test)]
mod settings_speech_tests;
#[cfg(test)]
mod share_panel_key_tests;
#[cfg(test)]
mod shared_key_tests;
#[cfg(test)]
mod shared_speech_tests;
pub mod shell;
pub mod shortcuts_dialog;
#[cfg(test)]
mod shortcuts_tests;
#[cfg(test)]
mod slider_key_tests;
pub mod splash;
#[cfg(test)]
mod status_mention_tests;
#[cfg(test)]
mod tab_app_tests;
#[cfg(test)]
mod tab_stop_tests;
mod tag_dialog;
#[cfg(test)]
mod team_page_speech_tests;
#[cfg(test)]
mod toast_speech_tests;
#[cfg(test)]
mod workflows_dialog_tests;

#[cfg(test)]
pub(crate) use app_calendar::views::calendar_picker;
pub(crate) use app_calendar::views::{calendar_event_dialog, calendar_view, meet_page};
#[cfg(test)]
pub(crate) use app_call::views::{
    call_banner, call_health, call_mic_meter, call_share_prompt, call_speaker, call_transcript,
    call_view, call_window, presenter_mode, share_camera, share_panel,
};
pub(crate) use app_call::views::{call_breakout, call_pop_out, calls_page};
pub(crate) use app_cards::views::dialog_overlay;
pub(crate) use app_composer::views::composer;
pub(crate) use app_conversation::views::{
    call_controls, chat_pop_out, conversation, forward_dialog, group_picture, quick_view_pane,
};
#[cfg(test)]
pub(crate) use app_conversation::views::{
    call_notice, call_people, find_panel, group_name, jump_highlight, message_actions,
    message_context_menu, message_row, pin_banner, post_card, proposal_card, recap_tab,
    thread_post,
};
#[cfg(test)]
pub(crate) use app_people::views::new_chat;
pub(crate) use app_people::views::{
    citation_card, contacts_view, organization_view, profile_card, search_page, switcher,
};
#[cfg(test)]
pub(crate) use app_sidebar::views::org_activity;
pub(crate) use app_sidebar::views::{
    activity_panel, all_teams_view, downloads_dialog, rail, sidebar, status_menu,
    status_message_dialog, window_zoom,
};
pub(crate) use app_ui_kit::widgets;
#[cfg(test)]
pub(crate) use app_ui_kit::{reaction_proposal_pill, settings_rows};
pub(crate) use app_viewers::views::{app_page, document_page, image_viewer, lightbox, text_viewer};
pub(crate) use app_widgets::views::{
    actions, app_hooks, avatar, custom_keys, shortcuts, title_bar,
};
