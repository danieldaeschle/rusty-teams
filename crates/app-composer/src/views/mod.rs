pub mod announcement_banner;
pub mod attachment_tray;
pub mod composer;
pub mod format_toolbar;
pub mod fun_picker;
pub mod link_preview;

pub(crate) use app_people::views::{add_people_dialog, chat_menu, new_chat, new_meeting_dialog};
pub(crate) use app_ui_kit::{draft_style, widgets};
#[cfg(test)]
pub(crate) use app_widgets::views::proposal_parts;
pub(crate) use app_widgets::views::{
    actions, avatar, drive_entry, emoji_popup, file_badge, image_memory, shortcuts,
    skin_tone_choices, submitted_text, title_bar,
};
