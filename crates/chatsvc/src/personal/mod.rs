//! Personal Teams Free protocol adapter (ADR 0031 / #169).
//!
//! Hosts and paths come from a sanitised `teams.live.com` capture in
//! `docs/research/internal-endpoints.md`. List/read/send and inline images and files are researched; other
//! operations still return [`PersonalError::NotResearched`].

mod calendar;
pub mod calling;
pub mod chat;
mod cookie_fetch;
pub mod files;
pub mod hosts;
pub mod media;
mod own_status;
pub mod people;
pub mod presence;
mod protocol;
pub mod read_horizon;

pub use calendar::calendar_view;
pub use chat::{
    ChatParityStage, MessagesPage, PersonalMessages, chat_ids_from_updates, delete_message,
    edit_html, edit_html_with_quotes, ensure_stage, fetch_conversations_page, fetch_folders,
    fetch_messages, fetch_messages_page, fetch_thread, fetch_updates, messages,
    native_messages_from_list, parse_conversations_page, post_html_message_with_properties,
    set_reaction, sync_token_from_updates, undelete_message, unset_reaction,
};
pub(crate) use cookie_fetch::PERSONAL_COOKIE_FETCH;
pub use cookie_fetch::PersonalCookieTransport;
pub use files::{
    PersonalFile, PersonalShareLink, delete_file, goes_in_one_request, share_file, upload_file,
};
pub use hosts::{
    CHATSVC_CONVERSATIONS, CHATSVC_THREADS, CHATSVC_USER_PROPERTIES, CSA_FOLDERS_URL, CSA_UPDATES,
    CSA_UPDATES_BASE, NOTES_CONVERSATION_ID, PEOPLE_SEARCH_USERS, PERSONAL_ORIGIN,
    activity_feed_url, conversation_properties_url, conversations_backward_url,
    conversations_page_url, csa_updates_url, messages_url, thread_url,
};
pub use media::{
    download_avatar, download_file, download_image, fetch_display_name, personal_avatar_url,
    personal_content_download_url, personal_file_url, personal_image_url, upload_clip,
    upload_image, upload_voice,
};
pub use own_status::{own_status, presence_service, presence_service_with};
pub use people::{PersonalPerson, search_people};
pub use presence::{
    CONSUMER_CLIENT_TYPE, CONSUMER_CLIENT_TYPE_HEADER, PERSONAL_PRESENCE_URL, mri_for_user_id,
    presences, remember_mri,
};
pub use protocol::{PersonalError, PersonalOperation, PersonalProtocol, Result};
pub use read_horizon::{set_read_bookmark, set_read_horizon};
