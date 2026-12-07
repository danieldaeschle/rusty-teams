//! Personal Teams Free protocol adapter (ADR 0031 / #169).
//!
//! Hosts and paths come from a sanitised `teams.live.com` capture in
//! `docs/research/internal-endpoints.md`. List/read/send are researched; other
//! operations still return [`PersonalError::NotResearched`].

pub mod calendar;
pub mod calling;
pub mod chat;
mod cookie_fetch;
pub mod hosts;
pub mod people;
pub mod presence;
mod protocol;
pub mod read_horizon;

pub use chat::{
    ChatParityStage, PersonalMessages, chat_ids_from_updates, delete_message, edit_html,
    ensure_stage, fetch_messages, fetch_updates, messages, native_messages_from_list,
    post_html_message, post_html_message_with_properties, set_reaction, sync_token_from_updates,
    undelete_message, unset_reaction,
};
pub use cookie_fetch::PersonalCookieTransport;
pub use hosts::{
    CHATSVC_CONVERSATIONS, CSA_UPDATES, CSA_UPDATES_BASE, NOTES_CONVERSATION_ID,
    PEOPLE_SEARCH_USERS, PERSONAL_ORIGIN, conversation_properties_url, csa_updates_url,
    messages_url, notes_messages_url,
};
pub use people::{PersonalPerson, search_people};
pub use presence::{
    CONSUMER_CLIENT_TYPE, CONSUMER_CLIENT_TYPE_HEADER, PERSONAL_PRESENCE_URL, mri_for_user_id,
    presences,
};
pub use protocol::{PersonalError, PersonalOperation, PersonalProtocol, Result};
pub use read_horizon::set_read_horizon;
