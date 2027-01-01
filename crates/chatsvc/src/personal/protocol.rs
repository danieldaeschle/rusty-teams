//! Operation surface for personal Teams Free. Paths come from a sanitised capture.

use std::fmt;

/// One personal-client capability that must match the consumer web client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersonalOperation {
    ListConversations,
    ReadMessages,
    SendMessage,
    SearchPeople,
    EditMessage,
    DeleteMessage,
    React,
    Typing,
    ReadReceipts,
    Presence,
    RealtimeConnect,
    UploadDocument,
    UploadChatMedia,
    CalendarView,
    CreateMeeting,
    CallSignalling,
}

impl PersonalOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ListConversations => "list_conversations",
            Self::ReadMessages => "read_messages",
            Self::SendMessage => "send_message",
            Self::SearchPeople => "search_people",
            Self::EditMessage => "edit_message",
            Self::DeleteMessage => "delete_message",
            Self::React => "react",
            Self::Typing => "typing",
            Self::ReadReceipts => "read_receipts",
            Self::Presence => "presence",
            Self::RealtimeConnect => "realtime_connect",
            Self::UploadDocument => "upload_document",
            Self::UploadChatMedia => "upload_chat_media",
            Self::CalendarView => "calendar_view",
            Self::CreateMeeting => "create_meeting",
            Self::CallSignalling => "call_signalling",
        }
    }

    /// True when a sanitised capture documented host, method and (for reads) JSON shape.
    pub fn is_researched(self) -> bool {
        matches!(
            self,
            Self::ListConversations
                | Self::ReadMessages
                | Self::SendMessage
                | Self::SearchPeople
                | Self::EditMessage
                | Self::DeleteMessage
                | Self::React
                | Self::ReadReceipts
                | Self::Presence
                | Self::RealtimeConnect
                | Self::UploadChatMedia
                | Self::UploadDocument
                | Self::CalendarView
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersonalError {
    /// No live capture has documented this route yet.
    NotResearched(PersonalOperation),
    /// The parity stage lists no operations, so it cannot be treated as researched.
    StageEmpty,
}

impl fmt::Display for PersonalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotResearched(operation) => write!(
                formatter,
                "personal Teams operation `{}` is not researched yet; capture teams.live.com first",
                operation.as_str()
            ),
            Self::StageEmpty => write!(
                formatter,
                "personal chat stage has no operations to check yet"
            ),
        }
    }
}

impl std::error::Error for PersonalError {}

pub type Result<T> = std::result::Result<T, PersonalError>;

/// Adapter boundary between consumer wire formats and shared domain models.
#[derive(Debug, Default, Clone)]
pub struct PersonalProtocol;

impl PersonalProtocol {
    pub fn new() -> Self {
        Self
    }

    /// Page-fetch only (ADR 0031). Native HTTP must not call this path.
    pub fn requires_page_fetch(&self) -> bool {
        true
    }

    pub fn ensure_researched(&self, operation: PersonalOperation) -> Result<()> {
        if operation.is_researched() {
            Ok(())
        } else {
            Err(PersonalError::NotResearched(operation))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn researched_ops_pass() {
        let protocol = PersonalProtocol::new();
        assert!(protocol.requires_page_fetch());
        for operation in [
            PersonalOperation::ListConversations,
            PersonalOperation::ReadMessages,
            PersonalOperation::SendMessage,
            PersonalOperation::SearchPeople,
            PersonalOperation::EditMessage,
            PersonalOperation::DeleteMessage,
            PersonalOperation::React,
            PersonalOperation::ReadReceipts,
            PersonalOperation::Presence,
            PersonalOperation::RealtimeConnect,
            PersonalOperation::UploadChatMedia,
            PersonalOperation::CalendarView,
        ] {
            assert!(protocol.ensure_researched(operation).is_ok());
        }
    }

    #[test]
    fn unresearched_ops_stay_blocked() {
        let protocol = PersonalProtocol::new();
        assert_eq!(
            protocol.ensure_researched(PersonalOperation::CallSignalling),
            Err(PersonalError::NotResearched(
                PersonalOperation::CallSignalling
            ))
        );
    }
}
