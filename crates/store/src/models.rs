use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};

pub const BOT_MRI_PREFIX: &str = "28:";
pub const UNKNOWN_USER_NAME: &str = "Unknown User";

/// The services put `orgid:<id>` where a name belongs when they could not look the person up.
pub const UNRESOLVED_NAME_PREFIX: &str = "orgid:";

/// The name the services sent, unless it is only the id of the person.
pub fn resolved_name(name: Option<String>) -> Option<String> {
    name.filter(|name| !name.trim_start().starts_with(UNRESOLVED_NAME_PREFIX))
}

pub fn is_bot_id(user_id: &str) -> bool {
    user_id.starts_with(BOT_MRI_PREFIX)
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct MemberRecord {
    pub user_id: Option<String>,
    pub display_name: String,
}

impl MemberRecord {
    pub fn is_bot(&self) -> bool {
        self.user_id.as_deref().is_some_and(is_bot_id)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChatRecord {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub member_summary: String,
    pub last_message_at: Option<DateTime<Utc>>,
    pub preview_at: Option<DateTime<Utc>>,
    pub last_read_at: Option<DateTime<Utc>>,
    pub unread: bool,
    pub muted: bool,
    pub members: Vec<MemberRecord>,
    /// Agents and bots in the chat, kept beside the people so counts, titles,
    /// presence and read receipts only ever see people. A 1:1 bot chat keeps its
    /// bot in `members`, as before.
    pub bots: Vec<MemberRecord>,
    pub last_message_preview: Option<String>,
    pub last_message_sender_id: Option<String>,
    pub last_message_sender_name: Option<String>,
    pub last_message_deleted: bool,
    pub last_event_system: bool,
    pub keeps_stored_preview: bool,
    pub without_last_message: bool,
    /// Not stored: the listed last message does not move the chat (a departure, a removal, a rename,
    /// an app install), so a stored chat keeps its time.
    pub keeps_stored_time: bool,
    /// The group chat's own picture; `None` draws its members' faces.
    pub picture_url: Option<String>,
    /// Not stored: whether `picture_url` came from a source that says so, so `None` clears the stored picture.
    pub picture_known: bool,
    /// Whether a message can have a thread in this chat. `None`: the source does not say, and what
    /// is stored stays.
    pub threaded: Option<bool>,
    /// Whether the chat waits for the account to accept or block it. `None`: the source does not say,
    /// and what is stored stays.
    pub request: Option<bool>,
    /// Whether the account may write here. `None`: the source does not say, and what is stored stays.
    pub writing: Option<ChatWriting>,
    /// How a meeting chat is answered; written with the muted state only.
    pub meeting_answer: Option<MeetingAnswer>,
    /// Not stored: `last_read_at` and `unread` are the server's read state, so they replace the
    /// stored ones; no `last_read_at` then means never read. Without it the later of the stored
    /// and the given read time counts.
    pub read_from_server: bool,
    /// Not stored: the user marked the chat as unread, here or on another device.
    pub marked_unread: bool,
    /// Not stored: when that mark was last set or removed.
    pub mark_changed_at: Option<DateTime<Utc>>,
}

impl ChatRecord {
    pub fn display_title(&self) -> String {
        if !self.title.trim().is_empty() {
            self.title.clone()
        } else if !self.member_summary.trim().is_empty() {
            self.member_summary.clone()
        } else {
            "Chat".to_owned()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AvatarRecord {
    pub user_id: String,
    pub bytes: Option<Vec<u8>>,
    pub content_type: String,
    pub fetched_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FolderRecord {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub expanded: bool,
    pub sort_type: Option<String>,
    pub unread_only: bool,
    pub conversation_ids: Vec<String>,
    pub emoji: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TeamRecord {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChannelReadState {
    pub channel_id: String,
    pub unread: bool,
    pub last_message_at: Option<DateTime<Utc>>,
    pub read_until: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChannelRecord {
    pub id: String,
    pub team_id: String,
    pub name: String,
    pub membership_type: Option<String>,
    pub last_message_at: Option<DateTime<Utc>>,
    pub unread: bool,
}

/// A cached "Recording is ready" event: one finished recording of a meeting chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedRecording {
    pub message_id: String,
    /// When the recording became ready, about when it stopped.
    pub created_at: DateTime<Utc>,
    pub url: String,
    pub name: Option<String>,
    pub duration_seconds: Option<u64>,
    /// When it began, from the cached start event of the same call.
    pub began_at: Option<DateTime<Utc>>,
    /// Who organized the meeting. Only they can delete it.
    pub organizer_id: Option<String>,
}

impl SavedRecording {
    /// Without a start event: the ready time minus the length, or the ready time when Teams gave
    /// no length. That is up to some minutes late, as Teams tells of it after the recording ended.
    pub fn estimated_start(&self) -> DateTime<Utc> {
        self.duration_seconds
            .and_then(|seconds| i64::try_from(seconds).ok())
            .and_then(chrono::Duration::try_seconds)
            .and_then(|length| self.created_at.checked_sub_signed(length))
            .unwrap_or(self.created_at)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct MessageRecord {
    pub conversation_id: String,
    pub message_id: String,
    pub reply_to_id: Option<String>,
    pub sender_id: Option<String>,
    pub sender_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub edited_at: Option<DateTime<Utc>>,
    pub deleted: bool,
    pub body_html: String,
    pub attachments_json: String,
    pub reactions_json: String,
    pub mentions_json: String,
    pub sender_application_id: Option<String>,
    pub links_json: String,
    pub subject: Option<String>,
    pub call_event_json: Option<String>,
    pub importance: MessageImportance,
    /// Set on a message that arrives with word that it was also sent to the chat. Not set on a
    /// record read back: [`crate::Store::shared_reply_ids`] has them.
    pub shared_in_main: bool,
}

impl MessageRecord {
    /// Whether this copy is a later version of the same message than `other`: edited later, or
    /// deleted while `other` is not. As the store's upsert orders them (`keep_newer`).
    pub fn newer_than(&self, other: &MessageRecord) -> bool {
        (self.deleted && !other.deleted) || self.edited_at > other.edited_at
    }
}

/// What tells an edited or deleted message from the copy known before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageVersion {
    pub created_at: DateTime<Utc>,
    pub edited_at: Option<DateTime<Utc>>,
    pub deleted: bool,
}

/// Graph `chatMessage.importance`; chatsvc keeps the same value in the message property `importance`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum MessageImportance {
    #[default]
    Normal,
    High,
    Urgent,
}

impl MessageImportance {
    pub fn from_graph(value: &str) -> MessageImportance {
        match value.trim().to_ascii_lowercase().as_str() {
            "high" => MessageImportance::High,
            "urgent" => MessageImportance::Urgent,
            _ => MessageImportance::Normal,
        }
    }

    pub fn graph_value(self) -> &'static str {
        match self {
            MessageImportance::Normal => "normal",
            MessageImportance::High => "high",
            MessageImportance::Urgent => "urgent",
        }
    }

    pub fn stored(self) -> Option<&'static str> {
        (self != MessageImportance::Normal).then(|| self.graph_value())
    }

    pub fn from_stored(value: Option<&str>) -> MessageImportance {
        value.map_or(MessageImportance::Normal, MessageImportance::from_graph)
    }

    pub fn is_marked(self) -> bool {
        self != MessageImportance::Normal
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RecentScope {
    pub conversation_id: String,
    pub after: DateTime<Utc>,
}

/// A local "Remind me" on one message. `notified` is set once the reminder has come due and shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReminderRecord {
    pub conversation_id: String,
    pub message_id: String,
    /// The channel post a reply belongs to; `None` for chat messages and posts.
    pub root_id: Option<String>,
    pub author_id: Option<String>,
    pub author_name: Option<String>,
    pub preview: String,
    pub remind_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub notified: bool,
}

/// The last read position of one conversation member, as chatsvc reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadHorizonRecord {
    pub member_id: String,
    pub read_until: DateTime<Utc>,
    pub read_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SyncState {
    pub newest_seen: Option<DateTime<Utc>>,
    pub oldest_loaded: Option<DateTime<Utc>>,
    pub has_more: bool,
    pub older_cursor: Option<String>,
    pub delta_link: Option<String>,
}

impl Default for SyncState {
    fn default() -> Self {
        SyncState {
            newest_seen: None,
            oldest_loaded: None,
            has_more: true,
            older_cursor: None,
            delta_link: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SidebarTeam {
    pub team: TeamRecord,
    pub channels: Vec<ChannelRecord>,
    pub hidden: bool,
    pub rights: TeamRights,
    pub hidden_channel_ids: Vec<String>,
    pub threaded_channel_ids: Vec<String>,
    pub notifications: HashMap<String, ChannelNotifications>,
    pub mentions: HashMap<String, ChannelMentions>,
    pub access: HashMap<String, ChannelAccess>,
}

impl SidebarTeam {
    pub fn channel_access(&self, channel_id: &str) -> ChannelAccess {
        self.access.get(channel_id).copied().unwrap_or_default()
    }

    pub fn channel_notifications(&self, channel_id: &str) -> ChannelNotifications {
        self.notifications
            .get(channel_id)
            .copied()
            .unwrap_or_default()
    }

    pub fn channel_mentions(&self, channel_id: &str) -> ChannelMentions {
        self.mentions.get(channel_id).copied().unwrap_or_default()
    }
}

/// Unread @mentions of one channel: personal (person or tag), @channel, @team.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChannelMentions {
    pub personal: u32,
    pub channel: u32,
    pub team: u32,
}

impl ChannelMentions {
    pub fn is_empty(&self) -> bool {
        *self == ChannelMentions::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChannelNotificationLevel {
    BannerAndFeed,
    #[default]
    Feed,
    Off,
}

impl ChannelNotificationLevel {
    pub fn key(self) -> &'static str {
        match self {
            ChannelNotificationLevel::BannerAndFeed => "banner",
            ChannelNotificationLevel::Feed => "feed",
            ChannelNotificationLevel::Off => "off",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key {
            "banner" => ChannelNotificationLevel::BannerAndFeed,
            "off" => ChannelNotificationLevel::Off,
            _ => ChannelNotificationLevel::Feed,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChannelNotifications {
    pub level: ChannelNotificationLevel,
    pub include_replies: bool,
}

impl ChannelNotifications {
    /// A channel that is off does not tell about replies either.
    pub fn with_level(self, level: ChannelNotificationLevel) -> Self {
        ChannelNotifications {
            level,
            include_replies: self.include_replies && level != ChannelNotificationLevel::Off,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelTabRecord {
    pub tab_id: String,
    pub name: String,
    pub definition_id: String,
    pub open_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelLayoutRecord {
    pub channel_id: String,
    pub general: bool,
    pub hidden: bool,
    pub tabs: Vec<ChannelTabRecord>,
    pub notifications: ChannelNotifications,
    pub substrate_group_id: Option<String>,
    pub threaded: bool,
    pub external_members: bool,
    pub access: ChannelAccess,
}

/// Why nobody, or not this user, can write in a channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelLock {
    TeamArchived,
    ChannelArchived,
    Muted,
    Moderated,
}

/// Which rule of the account a meeting chat follows for notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeetingAnswer {
    Accepted,
    /// Tentative or not answered.
    Open,
    /// Declined, or only followed: no notifications.
    NotComing,
    /// The chat itself is unmuted, or it is my own meeting: always notifications.
    Unmuted,
}

impl MeetingAnswer {
    pub fn key(self) -> &'static str {
        match self {
            MeetingAnswer::Accepted => "accepted",
            MeetingAnswer::Open => "open",
            MeetingAnswer::NotComing => "not_coming",
            MeetingAnswer::Unmuted => "unmuted",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        [
            MeetingAnswer::Accepted,
            MeetingAnswer::Open,
            MeetingAnswer::NotComing,
            MeetingAnswer::Unmuted,
        ]
        .into_iter()
        .find(|answer| answer.key() == key)
    }
}

/// The muted state of one chat as the server lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutedState {
    pub chat_id: String,
    pub muted: bool,
    pub meeting_answer: Option<MeetingAnswer>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatWriting {
    Open,
    /// The chat of the meeting is off.
    Off,
    /// Only while the meeting runs.
    DuringMeeting,
    NotMember,
}

impl ChatWriting {
    pub fn key(self) -> &'static str {
        match self {
            ChatWriting::Open => "open",
            ChatWriting::Off => "off",
            ChatWriting::DuringMeeting => "during_meeting",
            ChatWriting::NotMember => "not_member",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        [
            ChatWriting::Open,
            ChatWriting::Off,
            ChatWriting::DuringMeeting,
            ChatWriting::NotMember,
        ]
        .into_iter()
        .find(|writing| writing.key() == key)
    }
}

impl ChannelLock {
    pub(crate) fn key(self) -> &'static str {
        match self {
            ChannelLock::TeamArchived => "team_archived",
            ChannelLock::ChannelArchived => "channel_archived",
            ChannelLock::Muted => "muted",
            ChannelLock::Moderated => "moderated",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        [
            ChannelLock::TeamArchived,
            ChannelLock::ChannelArchived,
            ChannelLock::Muted,
            ChannelLock::Moderated,
        ]
        .into_iter()
        .find(|lock| lock.key() == key)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChannelAccess {
    pub can_leave: bool,
    /// May add, rename and remove tabs.
    pub change_tabs: bool,
    pub post_lock: Option<ChannelLock>,
    pub reply_lock: Option<ChannelLock>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TeamRights {
    pub owner: bool,
    pub add_channel: bool,
    pub add_private_channel: bool,
    pub add_shared_channel: bool,
    pub edit_channel: bool,
    pub delete_channel: bool,
    pub leave: bool,
    pub add_workflow: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamLayoutRecord {
    pub team_id: String,
    /// Its label forbids copying. Kept beside the table, see `copy_restriction` in the core.
    pub copy_blocked: bool,
    pub hidden: bool,
    pub rights: TeamRights,
    pub channels: Vec<ChannelLayoutRecord>,
}

/// Everything the sidebar renders: chats by last message (newest first), teams in the user's Teams order (alphabetical without one), General first, then channels by name.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Sidebar {
    pub chats: Vec<ChatRecord>,
    pub teams: Vec<SidebarTeam>,
}

impl Sidebar {
    /// Every channel once: a shared channel is listed under several teams, and counts under the
    /// first one that is not hidden.
    pub fn channels_once(&self) -> impl Iterator<Item = (&SidebarTeam, &ChannelRecord)> {
        let mut seen = HashSet::new();
        let shown = self.teams.iter().filter(|team| !team.hidden);
        let hidden = self.teams.iter().filter(|team| team.hidden);
        (shown.chain(hidden))
            .flat_map(|team| team.channels.iter().map(move |channel| (team, channel)))
            .filter(move |(_, channel)| seen.insert(channel.id.as_str()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChatPreview<'a> {
    pub text: Option<&'a str>,
    pub sender_id: Option<&'a str>,
    pub sender_name: Option<&'a str>,
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImageRecord {
    pub key: String,
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub fetched_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub conversation_id: String,
    pub message_id: String,
    pub sender_id: Option<String>,
    pub sender_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationHit {
    pub conversation_id: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActivityRecord {
    pub id: i64,
    pub conversation_id: String,
    pub kind: String,
    pub message_id: String,
    pub actors_json: String,
    pub preview: String,
    pub glyphs: String,
    pub count: u32,
    pub updated_at: DateTime<Utc>,
    pub read: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentImage {
    pub name: String,
    pub format: String,
    pub bytes: Vec<u8>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxTarget {
    Flat,
    Post,
    Thread,
}

impl OutboxTarget {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            OutboxTarget::Flat => "flat",
            OutboxTarget::Post => "post",
            OutboxTarget::Thread => "thread",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "flat" => Some(OutboxTarget::Flat),
            "post" => Some(OutboxTarget::Post),
            "thread" => Some(OutboxTarget::Thread),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxState {
    Sending,
    Failed,
}

impl OutboxState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            OutboxState::Sending => "sending",
            OutboxState::Failed => "failed",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "sending" => Some(OutboxState::Sending),
            "failed" => Some(OutboxState::Failed),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxRecord {
    pub id: String,
    pub conversation_id: String,
    pub target: OutboxTarget,
    pub thread_root_id: Option<String>,
    pub payload: String,
    pub images: Vec<AttachmentImage>,
    pub state: OutboxState,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftRecord {
    pub conversation_id: String,
    pub payload: String,
    pub preview: String,
    pub images: Vec<AttachmentImage>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProposalMention {
    pub user_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProposalRecord {
    pub id: String,
    pub conversation_id: String,
    pub reply_to_message_id: Option<String>,
    pub subject: Option<String>,
    pub text: String,
    /// When Teams should send it; None sends as soon as the user accepts.
    pub send_at: Option<DateTime<Utc>>,
    /// The message to forward, by conversation and message id. The text is the comment to it.
    pub forward: Option<(String, String)>,
    /// Multi-message draft (1..=3 messages) sent one by one with typing pauses.
    pub messages: Vec<String>,
    pub importance: MessageImportance,
    pub gif: Option<GifRecord>,
    pub mentions: Vec<AgentProposalMention>,
    pub images: Vec<AttachmentImage>,
    pub agent: Option<String>,
    pub writer: Option<String>,
    pub session_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub state: String,
    pub resolved_at: Option<DateTime<Utc>>,
}

/// A GIF of the picker. A message only has its address.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GifRecord {
    pub url: String,
    pub title: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentMeetingRecord {
    pub id: String,
    pub subject: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub attendees: Vec<String>,
    pub description: String,
    pub agent: Option<String>,
    pub session_id: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentReactionRecord {
    pub id: String,
    pub conversation_id: String,
    pub message_id: String,
    /// Empty for an edit or a delete.
    pub emoji: String,
    pub agent: Option<String>,
    pub writer: Option<String>,
    pub session_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub state: String,
    pub resolved_at: Option<DateTime<Utc>>,
    /// "react", "unreact", "edit" or "delete".
    pub action: String,
    /// The new text of an edit.
    pub text: Option<String>,
    pub mentions: Vec<AgentProposalMention>,
}
