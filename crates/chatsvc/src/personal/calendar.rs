//! Personal calendar and files: prefer supported Graph consumer scopes; Teams Free meeting
//! join metadata needs a separate web trace (ADR 0027).

use super::protocol::{PersonalOperation, PersonalProtocol, Result};

/// Delegated Graph scopes that are candidates for personal Outlook / OneDrive once consent is
/// verified on a consumer registration. Prefer the narrowest scope that works.
pub const GRAPH_CALENDAR_READ: &str = "Calendars.Read";
pub const GRAPH_CALENDAR_READ_WRITE: &str = "Calendars.ReadWrite";
pub const GRAPH_FILES_READ: &str = "Files.Read";
pub const GRAPH_FILES_READ_WRITE: &str = "Files.ReadWrite";

/// Outlook calendar list via Graph is allowed to be attempted after research confirms consumer
/// consent works without a problematic first-party app. Meeting creation for Teams Free is not.
pub fn ensure_calendar_view(protocol: &PersonalProtocol) -> Result<()> {
    protocol.ensure_researched(PersonalOperation::CalendarView)
}

pub fn ensure_meeting_create(protocol: &PersonalProtocol) -> Result<()> {
    protocol.ensure_researched(PersonalOperation::CreateMeeting)
}

pub fn meeting_create_is_graph_only() -> bool {
    // False until a capture proves Graph alone yields a joinable personal Teams meeting.
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meeting_create_stays_blocked() {
        assert!(ensure_meeting_create(&PersonalProtocol::new()).is_err());
        assert!(!meeting_create_is_graph_only());
    }

    #[test]
    fn graph_scopes_stay_narrow() {
        assert!(!GRAPH_FILES_READ.contains("Files.ReadWrite.All"));
        assert!(ensure_calendar_view(&PersonalProtocol::new()).is_err());
    }
}
