pub mod attachments;
pub(crate) mod bot_feedback;
#[cfg(test)]
mod bottom_scroller_tests;
pub mod call_card;
pub mod call_controls;
pub mod call_notice;
pub mod call_people;
pub mod chat_members;
pub mod chat_pop_out;
pub mod chat_tab_dialog;
pub mod conversation;
pub mod cross_post;
pub mod customize_reactions;
pub mod email_post;
pub mod find_panel;
pub mod forward_dialog;
pub mod group_name;
pub mod group_picture;
pub mod jumbo_emoji;
pub mod jump_highlight;
pub mod meeting_picker;
pub mod message_actions;
pub mod message_appear;
pub mod message_context_menu;
pub mod message_keys;
mod message_picture;
pub mod message_row;
pub mod pin_banner;
pub mod policy_dialog;
pub mod post_card;
pub mod post_fold;
pub mod proposal_card;
pub mod quick_view_pane;
pub mod reaction_picker;
pub mod reaction_pills;
pub mod recap_tab;
pub mod reminder_time_dialog;
pub mod report_dialog;
pub mod scheduled_toolbar;
pub mod shared_tab;
mod spoken;
pub mod tab_app_dialog;
pub mod thread_post;
pub mod toolbar_placement;
pub mod translation_line;
pub mod voice_note;

pub(crate) use app_cards::views::adaptive_card;
pub(crate) use app_composer::views::{
    announcement_banner, attachment_tray, composer, drive_entry, emoji_popup, link_preview,
    org_emoji, skin_tone_choices,
};
pub(crate) use app_people::views::{
    add_people_dialog, channel_admin_dialogs, channel_menu, chat_menu, chat_target, new_chat,
    new_meeting_dialog, profile_card, switcher,
};
pub(crate) use app_ui_kit::{
    channel_tabs, file_badge, image_memory, reaction_proposal_pill, scroll_edge, widgets,
};
pub(crate) use app_viewers::views::{image_menu, image_viewer_host, text_viewer};
pub(crate) use app_widgets::views::{app_hooks, avatar, change_card, proposal_parts, shortcuts};
