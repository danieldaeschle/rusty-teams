pub mod announcement_banner;
pub mod attachment_tray;
pub mod composer;
pub mod drive_entry;
pub mod emoji_popup;
pub mod format_toolbar;
pub mod fun_picker;
pub mod link_preview;
pub mod org_emoji;
pub mod skin_tone_choices;
mod sticker_editor;

pub(crate) use app_people::views::{
    add_people_dialog, channel_admin_dialogs, chat_menu, new_chat, new_meeting_dialog,
    notifications_dialog, share_contact_dialog,
};
pub(crate) use app_ui_kit::{draft_style, file_badge, image_memory, submitted_text, widgets};
#[cfg(test)]
pub(crate) use app_widgets::views::proposal_parts;
pub(crate) use app_widgets::views::{actions, app_hooks, avatar, shortcuts, title_bar};
