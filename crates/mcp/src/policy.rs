use crate::hub::ReviewedChange;
use std::collections::BTreeSet;

pub const DEFAULT_PORT: u16 = 40615;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Access {
    #[default]
    None,
    Selected(BTreeSet<String>),
    All,
}

impl Access {
    pub fn allows(&self, conversation_id: &str) -> bool {
        match self {
            Access::None => false,
            Access::Selected(ids) => ids.contains(conversation_id),
            Access::All => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationKind {
    Chat,
    Meeting,
    Channel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPolicy {
    pub enabled: bool,
    pub port: u16,
    pub chats: Access,
    pub channels: Access,
    pub write: bool,
    pub review: bool,
    pub send_local_attachments: bool,
    /// Canonical paths captured by the folder picker, never resolved again at send time.
    pub attachment_folders: BTreeSet<String>,
    pub calendar: bool,
    pub calendar_details: bool,
    pub transcripts: bool,
    pub meetings: bool,
    /// Pin, mute and hide conversations: changes only the user's own list.
    pub organize: bool,
    /// Rename group chats, change their members and leave them. Always with a review.
    pub manage: bool,
    /// Set the user's own status. Always with a review.
    pub status: bool,
    /// See the call list and the running call, hang up, turn the microphone and camera off, open
    /// the screen before a meeting. Starting a call, and what others notice in one, such as the
    /// microphone or the camera on, always has a review.
    pub calls: bool,
    /// See the agents, their runs and what they answered, and stop a run.
    pub runs: bool,
    /// Read and change the settings of the app on this device.
    pub settings: bool,
    /// Optional exact hostname for a user's own reverse proxy (#690).
    pub allowed_host: Option<String>,
    /// Conversations with a running write window: readable and writable while it lasts.
    pub granted: BTreeSet<String>,
    /// Teams forbids copying out of these, so agents do not read them, whatever else is allowed.
    pub copy_blocked: BTreeSet<String>,
}

impl Default for AgentPolicy {
    fn default() -> Self {
        AgentPolicy {
            enabled: false,
            port: DEFAULT_PORT,
            chats: Access::None,
            channels: Access::None,
            write: false,
            review: true,
            send_local_attachments: false,
            attachment_folders: BTreeSet::new(),
            calendar: false,
            calendar_details: false,
            transcripts: false,
            meetings: false,
            organize: false,
            manage: false,
            status: false,
            calls: false,
            runs: false,
            settings: false,
            allowed_host: None,
            granted: BTreeSet::new(),
            copy_blocked: BTreeSet::new(),
        }
    }
}

/// Strips an optional `http://` or `https://` scheme and trailing slash from a reverse-proxy
/// hostname, lowercasing the result. Rejects wildcards, paths, query/fragment, userinfo, and spaces.
pub fn normalize_allowed_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let without_scheme = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .unwrap_or(&lower);
    let host = without_scheme.trim_end_matches('/');
    if host.contains(['*', '/', '?', '#', '@']) {
        return None;
    }
    let authority = host.parse::<axum::http::uri::Authority>().ok()?;
    let port_is_valid =
        authority.host() == host || authority.port_u16().is_some_and(|port| port > 0);
    (!authority.host().is_empty() && port_is_valid).then(|| host.to_owned())
}

pub(crate) fn sensitive(path: &std::path::Path) -> bool {
    use std::path::Component;
    path.components().any(|part| match part {
        Component::ParentDir => true,
        Component::Normal(name) => {
            let name = name.to_string_lossy().to_lowercase();
            name.starts_with('.')
                || matches!(
                    name.as_str(),
                    "keychains"
                        | "keychain"
                        | "credentials"
                        | "id_rsa"
                        | "id_ed25519"
                        | "id_ed25519_sk"
                        | "id_ecdsa"
                        | "id_ecdsa_sk"
                        | "id_dsa"
                        | "id_xmss"
                )
                || [
                    ".keychain",
                    ".keychain-db",
                    ".pem",
                    ".p12",
                    ".pfx",
                    ".key",
                    ".ppk",
                ]
                .iter()
                .any(|suffix| name.ends_with(suffix))
        }
        _ => false,
    })
}

impl AgentPolicy {
    /// The path comes from the open handle that supplied the bytes. Compare components
    /// so a sibling like "reports-old" cannot match "reports".
    pub(crate) fn allows_attachment(&self, path: &str) -> bool {
        let path = std::path::Path::new(path);
        self.send_local_attachments
            && path.is_absolute()
            && !sensitive(path)
            && self.attachment_folders.iter().any(|folder| {
                let folder = std::path::Path::new(folder);
                folder.parent().is_some() && path.parent().is_some_and(|p| p.starts_with(folder))
            })
    }

    /// Allow only the folder selected by the user. If it was a link, show and save its
    /// target so redirecting that link later cannot grant another directory.
    pub fn attachment_folder(path: &std::path::Path) -> Option<String> {
        if !crate::tools::is_on_local_drive(path) {
            return None;
        }
        let real = path.canonicalize().ok()?;
        let shown = real.to_str()?;
        if !crate::tools::is_on_local_drive(&real)
            || !real.is_dir()
            || real.parent().is_none()
            || sensitive(&real)
            || !crate::tools::visible_folders(&real)
            || crate::without_hidden_characters(shown) != shown
        {
            return None;
        }
        Some(shown.strip_prefix(r"\\?\").unwrap_or(shown).to_owned())
    }

    pub fn access(&self, kind: ConversationKind) -> &Access {
        match kind {
            ConversationKind::Chat | ConversationKind::Meeting => &self.chats,
            ConversationKind::Channel => &self.channels,
        }
    }

    pub fn can_read(&self, kind: ConversationKind, conversation_id: &str) -> bool {
        self.enabled
            && !self.copy_blocked.contains(conversation_id)
            && (self.access(kind).allows(conversation_id) || self.granted.contains(conversation_id))
    }

    pub fn can_write(&self, kind: ConversationKind, conversation_id: &str) -> bool {
        self.can_read(kind, conversation_id)
            && (self.write || self.granted.contains(conversation_id))
    }

    /// Whether the user may still accept this change.
    pub fn can_change(&self, change: &ReviewedChange, conversation_id: &str) -> bool {
        match change {
            ReviewedChange::Respond(_)
            | ReviewedChange::DeleteMeeting { .. }
            | ReviewedChange::EditMeeting(_)
            | ReviewedChange::SetMeetingOptions { .. }
            | ReviewedChange::ForwardMeeting(_) => self.can_organize_meetings(),
            ReviewedChange::Call { .. } => {
                self.calls && self.can_read(ConversationKind::Chat, conversation_id)
            }
            ReviewedChange::CallShare { .. }
            | ReviewedChange::CallParticipants { .. }
            | ReviewedChange::CallTransfer { .. }
            | ReviewedChange::CallSet { .. }
            | ReviewedChange::CallAccept { .. }
            | ReviewedChange::CallReact { .. }
            | ReviewedChange::CallEnd { .. } => self.enabled && self.calls,
            ReviewedChange::AddFiles { channel_id, .. } => {
                self.can_write(ConversationKind::Channel, channel_id)
            }
            ReviewedChange::RestoreMessage {
                conversation_id,
                channel,
                ..
            } => {
                let kind = match channel {
                    Some(_) => ConversationKind::Channel,
                    None => ConversationKind::Chat,
                };
                self.can_write(kind, conversation_id)
            }
            ReviewedChange::DeleteRecording {
                conversation_id,
                channel,
                ..
            } => {
                let kind = match channel {
                    Some(_) => ConversationKind::Channel,
                    None => ConversationKind::Chat,
                };
                self.can_organize_meetings() && self.can_read(kind, conversation_id)
            }
            ReviewedChange::NewChat { .. } => self.enabled && self.manage,
            change if change.is_personal() => self.enabled && self.status,
            _ => self.can_manage(ConversationKind::Chat, conversation_id),
        }
    }

    pub fn can_propose_changes(&self) -> bool {
        self.enabled && (self.manage || self.status || self.meetings || self.calls || self.write)
    }

    pub fn can_manage(&self, kind: ConversationKind, conversation_id: &str) -> bool {
        self.manage && self.can_read(kind, conversation_id)
    }

    pub fn can_organize_meetings(&self) -> bool {
        self.enabled && self.meetings
    }

    pub fn can_read_any_kind(&self, conversation_id: &str) -> bool {
        self.enabled
            && !self.copy_blocked.contains(conversation_id)
            && (self.chats.allows(conversation_id)
                || self.channels.allows(conversation_id)
                || self.granted.contains(conversation_id))
    }

    pub fn readable_ids<'a>(
        &self,
        kind: ConversationKind,
        conversation_ids: impl IntoIterator<Item = &'a str>,
    ) -> Vec<String> {
        conversation_ids
            .into_iter()
            .filter(|conversation_id| self.can_read(kind, conversation_id))
            .map(str::to_owned)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected(ids: &[&str]) -> Access {
        Access::Selected(ids.iter().map(|id| (*id).to_owned()).collect())
    }

    fn policy(chats: Access, channels: Access, write: bool) -> AgentPolicy {
        AgentPolicy {
            enabled: true,
            chats,
            channels,
            write,
            ..AgentPolicy::default()
        }
    }

    #[test]
    fn a_write_window_opens_one_conversation_for_reading_and_writing() {
        let mut policy = policy(Access::None, Access::None, false);
        policy.granted.insert("c1".to_owned());
        assert!(policy.can_read(ConversationKind::Chat, "c1"));
        assert!(policy.can_write(ConversationKind::Channel, "c1"));
        assert!(policy.can_read_any_kind("c1"));
        assert!(!policy.can_read(ConversationKind::Chat, "c2"));
        policy.enabled = false;
        assert!(!policy.can_write(ConversationKind::Chat, "c1"));
    }

    #[test]
    fn read_and_write_follow_scope_and_flags() {
        use ConversationKind::{Channel, Chat, Meeting};
        let cases = [
            (
                policy(Access::None, Access::None, true),
                Chat,
                "a",
                false,
                false,
            ),
            (
                policy(Access::All, Access::None, false),
                Chat,
                "a",
                true,
                false,
            ),
            (
                policy(Access::All, Access::None, true),
                Chat,
                "a",
                true,
                true,
            ),
            (
                policy(selected(&["a"]), Access::None, true),
                Chat,
                "a",
                true,
                true,
            ),
            (
                policy(selected(&["a"]), Access::None, true),
                Chat,
                "b",
                false,
                false,
            ),
            (
                policy(selected(&["a"]), Access::None, true),
                Meeting,
                "a",
                true,
                true,
            ),
            (
                policy(selected(&["a"]), Access::None, true),
                Channel,
                "a",
                false,
                false,
            ),
            (
                policy(Access::None, Access::All, true),
                Channel,
                "a",
                true,
                true,
            ),
            (
                policy(Access::All, selected(&["c"]), false),
                Channel,
                "d",
                false,
                false,
            ),
        ];
        for (policy, kind, id, read, write) in cases {
            assert_eq!(policy.can_read(kind, id), read, "{kind:?} {id}");
            assert_eq!(policy.can_write(kind, id), write, "{kind:?} {id}");
        }
    }

    #[test]
    fn disabled_policy_allows_nothing() {
        let policy = AgentPolicy {
            enabled: false,
            chats: Access::All,
            channels: Access::All,
            write: true,
            ..AgentPolicy::default()
        };
        assert!(!policy.can_read(ConversationKind::Chat, "a"));
        assert!(!policy.can_write(ConversationKind::Channel, "a"));
    }

    #[test]
    fn default_is_closed() {
        let policy = AgentPolicy::default();
        assert_eq!(policy.port, DEFAULT_PORT);
        assert!(
            !policy.enabled
                && !policy.write
                && policy.review
                && !policy.calendar
                && !policy.calendar_details
                && !policy.transcripts
                && !policy.organize
                && !policy.manage
                && !policy.status
                && !policy.calls
                && !policy.runs
                && !policy.settings
        );
        assert_eq!(policy.chats, Access::None);
        assert_eq!(policy.channels, Access::None);
    }

    #[test]
    fn readable_ids_keeps_only_allowed() {
        let policy = policy(selected(&["a", "c"]), Access::None, false);
        assert_eq!(
            policy.readable_ids(ConversationKind::Chat, ["a", "b", "c"]),
            ["a", "c"]
        );
    }

    #[test]
    fn normalize_allowed_host_cleans_and_rejects_invalid_values() {
        assert_eq!(
            normalize_allowed_host("HTTPS://Teams.Example.com/"),
            Some("teams.example.com".to_owned())
        );
        assert_eq!(
            normalize_allowed_host("teams.example.com:8443"),
            Some("teams.example.com:8443".to_owned())
        );
        assert_eq!(normalize_allowed_host(""), None);
        assert_eq!(normalize_allowed_host("*.example.com"), None);
        assert_eq!(
            normalize_allowed_host("https://teams.example.com/mcp"),
            None
        );
        assert_eq!(normalize_allowed_host("user@teams.example.com"), None);
        assert_eq!(normalize_allowed_host("teams.example.com?a=1"), None);
        for port in ["abc", "99999", "0", ""] {
            assert_eq!(
                normalize_allowed_host(&format!("teams.example.com:{port}")),
                None
            );
        }
        assert_eq!(normalize_allowed_host("two hosts"), None);
    }
}
