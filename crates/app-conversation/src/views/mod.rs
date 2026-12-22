pub mod attachments;
pub mod call_card;
pub mod call_controls;
pub mod call_notice;
pub mod chat_pop_out;
pub mod conversation;
pub mod customize_reactions;
pub mod find_panel;
pub mod forward_dialog;
pub mod message_actions;
pub mod message_appear;
pub mod message_context_menu;
pub mod message_row;
pub mod pin_banner;
pub mod post_card;
pub mod proposal_card;
pub mod quick_view_pane;
pub mod reaction_picker;
pub mod reaction_pills;
pub mod recap_tab;
pub mod scheduled_toolbar;
pub mod shared_tab;
pub mod translation_line;

pub(crate) use app_cards::views::adaptive_card;
pub(crate) use app_composer::views::{
    announcement_banner, attachment_tray, composer, link_preview,
};
pub(crate) use app_people::views::{
    add_people_dialog, channel_menu, chat_members, chat_menu, group_name, group_picture, new_chat,
    new_meeting_dialog, profile_card, switcher,
};
pub(crate) use app_ui_kit::{channel_tabs, reaction_proposal_pill, scroll_edge, widgets};
pub(crate) use app_viewers::views::{image_menu, image_viewer_host, text_viewer};
pub(crate) use app_widgets::views::{
    app_hooks, avatar, drive_entry, file_badge, image_memory, jumbo_emoji, proposal_parts,
    shortcuts, skin_tone_choices, toolbar_placement,
};
