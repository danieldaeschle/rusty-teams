//! Product surfaces allowed for the active Teams context (ADR 0031 / #169).

use crate::account_context::TeamsContext;

/// Capability gates for UI, MCP and backend loops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub context: TeamsContext,
    pub teams_and_channels: bool,
    pub guest_orgs: bool,
    pub org_chart: bool,
    pub work_presence: bool,
    pub personal_chat: bool,
    pub personal_onedrive_graph: bool,
    pub personal_calling: bool,
    pub mcp_agents: bool,
}

impl Capabilities {
    pub fn for_context(context: TeamsContext) -> Self {
        match context {
            TeamsContext::Work => Self {
                context,
                teams_and_channels: true,
                guest_orgs: true,
                org_chart: true,
                work_presence: true,
                personal_chat: false,
                personal_onedrive_graph: false,
                personal_calling: false,
                mcp_agents: true,
            },
            // Personal product path: work-only chrome stays off. Chat list/read/send are
            // capture-proven, so agents get the chats too. Calling stays gated.
            TeamsContext::Personal => Self {
                context,
                teams_and_channels: false,
                guest_orgs: false,
                org_chart: false,
                work_presence: false,
                personal_chat: true,
                personal_onedrive_graph: false,
                personal_calling: false,
                mcp_agents: true,
            },
        }
    }

    pub fn work() -> Self {
        Self::for_context(TeamsContext::Work)
    }

    pub fn personal() -> Self {
        Self::for_context(TeamsContext::Personal)
    }

    /// The calendar of Teams Free is shown and its meetings can be joined. Creating, answering
    /// and changing them comes once the requests are known.
    pub fn changes_calendar(self) -> bool {
        self.context == TeamsContext::Work
    }

    pub fn calls(self) -> bool {
        self.context == TeamsContext::Work || self.personal_calling
    }

    /// A work account joins from its calendar.
    pub fn meet_page(self) -> bool {
        self.context == TeamsContext::Personal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personal_hides_work_only_surfaces() {
        let caps = Capabilities::personal();
        assert!(!caps.teams_and_channels);
        assert!(!caps.guest_orgs);
        assert!(caps.mcp_agents);
        assert!(caps.personal_chat);
        assert!(!caps.changes_calendar());
        assert!(!caps.calls());
        assert!(caps.meet_page());
    }

    #[test]
    fn work_keeps_existing_surfaces() {
        let caps = Capabilities::work();
        assert!(caps.teams_and_channels);
        assert!(caps.mcp_agents);
        assert!(caps.changes_calendar());
        assert!(caps.calls());
        assert!(!caps.meet_page());
    }
}
