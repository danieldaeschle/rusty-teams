use std::collections::BTreeMap;
use std::future::Future;
use std::ops::Range;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::Serialize;
use store::{MessageRecord, SavedRecording, Store};

use crate::hub::{ProposalMention, ReviewedChange};
use crate::policy::ConversationKind;

pub type SourceFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, SourceError>> + Send + 'a>>;

#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error("rusty-teams is not connected to Teams")]
    NotConnected,
    #[error("{0} is not supported by this build")]
    Unsupported(&'static str),
    #[error("{0}")]
    Failed(String),
    /// What was asked for does not exist, so asking again does not help.
    #[error("{0}")]
    Argument(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageTranslation {
    pub language: String,
    /// None when there is nothing to translate, such as a message in that language already.
    pub html: Option<String>,
    pub subject: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PresenceInfo {
    pub user_id: String,
    pub availability: String,
    pub activity: Option<String>,
}

/// A calendar of the Outlook mailbox besides the user's own, or one of a group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CalendarInfo {
    pub id: String,
    pub title: String,
    /// `mailbox`, `shared` or `group`.
    pub kind: &'static str,
    /// Its events are in the calendar of the app.
    pub shown: bool,
}

/// What the profile card of a person shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PersonDetails {
    pub email: Option<String>,
    pub job_title: Option<String>,
    pub department: Option<String>,
    pub company: Option<String>,
    pub office: Option<String>,
    pub work_phones: Vec<String>,
    pub mobile_phone: Option<String>,
    pub manager: Option<String>,
    pub time_zone: Option<String>,
    pub status_message: Option<String>,
    /// The automatic reply, empty when it has no text.
    pub out_of_office: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Meeting {
    pub title: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub all_day: bool,
    pub organizer: Option<String>,
    pub join_url: Option<String>,
    pub meeting_chat_id: Option<String>,
    /// Set by `list_meetings` from the cached meeting chat; null when it did not check.
    pub has_transcript: Option<bool>,
    /// The newest finished recording of this occurrence, for `get_transcript`.
    pub recording_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ical_uid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series_master_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_series_master: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancelled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_as: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sensitivity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attendees: Vec<MeetingAttendee>,
    /// The Teams options of a meeting the user organizes, by the names in [`MEETING_OPTIONS`].
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, String>,
}

const ON_OFF: &[&str] = &["on", "off"];
/// What `meeting set --option` can change, with the values each one takes.
pub const MEETING_OPTIONS: [(&str, &[&str]); 7] = [
    (
        "lobby",
        &[
            "everyone",
            "trusted",
            "org",
            "org-no-guests",
            "invited",
            "me",
        ],
    ),
    ("present", &["everyone", "org", "me"]),
    ("chat", &["on", "meeting", "off"]),
    ("mic", ON_OFF),
    ("camera", ON_OFF),
    ("reactions", ON_OFF),
    ("record", ON_OFF),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MeetingAttendee {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    pub response: String,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BusySlot {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PersonAvailability {
    pub email: String,
    pub busy: Vec<BusySlot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingDraft {
    pub subject: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub attendees: Vec<String>,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CreatedMeeting {
    pub join_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TranscriptTurn {
    pub speaker: String,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Transcript {
    /// The link of the recording the transcript belongs to, when the source knows it.
    pub recording_url: Option<String>,
    pub recording_name: Option<String>,
    pub created_at: Option<String>,
    pub turns: Vec<TranscriptTurn>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageKind {
    Inline,
    Gif,
    Sticker,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImageInfo {
    pub image_id: String,
    pub kind: ImageKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReactionInfo {
    pub emoji: String,
    pub count: usize,
    pub mine: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MentionInfo {
    pub name: String,
    pub user_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileInfo {
    /// For `get_file`; none when the entry is no file that can be fetched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    pub name: String,
    pub size: Option<u64>,
    #[serde(rename = "type")]
    pub file_type: Option<String>,
    pub link: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QuoteInfo {
    pub message_id: String,
    pub sender: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ForwardedInfo {
    pub message_id: String,
    pub conversation_id: Option<String>,
    pub sender: Option<String>,
    pub sender_id: Option<String>,
    pub time: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkInfo {
    pub url: String,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReceiptReaderInfo {
    pub name: String,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ReadReceiptInfo {
    Sent,
    Read {
        readers: Vec<ReceiptReaderInfo>,
        total_others: usize,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageExtras {
    pub text: String,
    pub images: Vec<ImageInfo>,
    pub reactions: Vec<ReactionInfo>,
    pub mentions: Vec<MentionInfo>,
    pub files: Vec<FileInfo>,
    pub quote: Option<QuoteInfo>,
    pub forwarded: Vec<ForwardedInfo>,
    pub cards: Vec<String>,
    pub links: Vec<LinkInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedImage {
    pub bytes: Vec<u8>,
    pub mime_type: String,
    pub kind: ImageKind,
    pub alt: Option<String>,
    pub width: u32,
    pub height: u32,
}

/// A file of a message that `get_file` saved on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedFile {
    pub path: PathBuf,
    pub size: u64,
    /// The content of a small text file.
    pub text: Option<String>,
    pub picture: Option<FilePicture>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePicture {
    pub bytes: Vec<u8>,
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
}

/// A person found by email address in the directory or, for other organizations, as External.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryPerson {
    pub user_id: String,
    pub name: String,
}

/// A message the user saved for later. `preview` is what Teams keeps of it in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedInfo {
    pub conversation_id: String,
    pub message_id: String,
    pub root_id: String,
    pub sender: Option<String>,
    pub sender_id: Option<String>,
    pub preview: String,
    pub saved_at: DateTime<Utc>,
}

/// A message Teams sends later for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledInfo {
    pub id: String,
    pub conversation_id: String,
    /// Only in channels, for an answer in a thread.
    pub thread_root_id: Option<String>,
    pub text: String,
    pub send_at: DateTime<Utc>,
    /// What Teams says when it did not go out at its time.
    pub delivery_state: Option<String>,
}

/// An entry of the user's call list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CallInfo {
    pub id: String,
    pub started_at: DateTime<Utc>,
    pub duration_seconds: Option<i64>,
    pub incoming: bool,
    /// accepted, missed or declined.
    pub outcome: &'static str,
    pub meeting: bool,
    pub person_id: Option<String>,
    pub person: Option<String>,
    pub conversation_id: Option<String>,
}

/// A meeting in the calendar that can be answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invitation {
    pub title: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub all_day: bool,
    /// The user organizes it, so there is nobody to answer.
    pub own: bool,
    pub cancelled: bool,
    /// It has a Teams link, so it has options.
    pub online: bool,
    /// Not an appointment of the user alone: deleting it as the organizer cancels it for others.
    pub meeting: bool,
}

/// Somebody who was in a meeting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AttendanceInfo {
    pub name: String,
    pub joined_at: Option<DateTime<Utc>>,
    pub left_at: Option<DateTime<Utc>>,
    pub duration_seconds: u64,
}

/// The automatic replies as they are set now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AbsenceInfo {
    pub enabled: bool,
    pub reply: String,
    /// None: nobody outside the organization gets a reply.
    pub external_reply: Option<String>,
    /// Both None without a time window.
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
}

/// An entry of the user's Activity: somebody mentioned them, reacted, called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityInfo {
    pub id: String,
    pub kind: &'static str,
    /// Empty when it is about no conversation, as from an app.
    pub conversation_id: String,
    pub message_id: String,
    pub sender: Option<String>,
    pub sender_id: Option<String>,
    pub preview: String,
    pub emojis: Vec<String>,
    /// How many of the same it stands for.
    pub count: u32,
    pub time: DateTime<Utc>,
    pub read: bool,
}

/// What the user typed in a conversation and did not send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftInfo {
    pub text: String,
    pub updated_at: DateTime<Utc>,
    /// It has pictures, files, a quote or a subject, which a new text would take away.
    pub has_more: bool,
}

/// A change of the user's own chat list. Nobody else notices it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListChange {
    Pinned(bool),
    Muted(bool),
    Hidden(bool),
    /// On works for channels only: in a chat the others would see it.
    Read(bool),
    /// Into a section, or out of the one the user made.
    Folder(Option<String>),
}

/// A change of the sections the user made in the own chat list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderEdit {
    Create {
        title: String,
    },
    Rename {
        folder_id: String,
        title: String,
    },
    /// To where the target section stands now.
    Move {
        folder_id: String,
        target_folder_id: String,
    },
    Delete {
        folder_id: String,
    },
}

pub trait TeamsSource: Send + Sync + 'static {
    fn store(&self) -> Result<Arc<Store>, SourceError>;

    fn me_id(&self) -> Option<String>;

    /// Whether the app has a session with Teams, so more than the stored messages can be read.
    fn connected(&self) -> bool {
        true
    }

    fn presences<'a>(&'a self, people: &'a [String]) -> SourceFuture<'a, Vec<PresenceInfo>>;

    fn person<'a>(&'a self, _user_id: &'a str) -> SourceFuture<'a, PersonDetails> {
        Box::pin(async { Err(SourceError::Unsupported("profiles")) })
    }

    fn message_extras(&self, message: &MessageRecord, my_user_id: Option<&str>) -> MessageExtras;

    /// Best-effort refresh of read receipts for a chat before `read_messages` inspects them.
    /// Channels, disabled receipts, and offline builds keep cached state.
    /// Whether the account shows read receipts at all. Off means that others see none of the user
    /// and the user none of them.
    fn receipts_shown(&self) -> bool {
        true
    }

    fn refresh_receipts<'a>(&'a self, _conversation_id: &'a str) -> SourceFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    /// Read receipt state of one cached message, if known (own messages in chats only).
    fn read_receipt(&self, _message: &MessageRecord) -> Option<ReadReceiptInfo> {
        None
    }

    fn image<'a>(
        &'a self,
        message: &'a MessageRecord,
        image_id: &'a str,
        max_edge: u32,
    ) -> SourceFuture<'a, EncodedImage>;

    /// Downloads a file of `message` into a folder of the app. A picture also comes back itself,
    /// scaled down to `max_edge`.
    fn file<'a>(
        &'a self,
        _message: &'a MessageRecord,
        _file_id: &'a str,
        _max_edge: u32,
    ) -> SourceFuture<'a, SavedFile> {
        Box::pin(async { Err(SourceError::Unsupported("get_file")) })
    }

    /// Saves a picture of `message` as it was sent, not scaled down, and as `file` does.
    fn picture_file<'a>(
        &'a self,
        _message: &'a MessageRecord,
        _image_id: &'a str,
    ) -> SourceFuture<'a, SavedFile> {
        Box::pin(async { Err(SourceError::Unsupported("saving a picture")) })
    }

    fn reaction_supported(&self, emoji: &str) -> bool;

    fn image_dimensions(&self, bytes: &[u8]) -> Option<(u32, u32)>;

    fn rendered_text(&self, markdown: &str) -> String;

    /// Per name: the `@name` spans (in rendered text offsets) where a mention may sit.
    fn plain_mention_spans(
        &self,
        markdown: &str,
        names: &[String],
        ignore_case: bool,
    ) -> Vec<Vec<std::ops::Range<usize>>>;

    /// Fetches the newest messages of every conversation, and fails if one could not be fetched.
    fn refresh_recent(&self, conversation_ids: Vec<String>) -> SourceFuture<'_, ()>;

    /// Whether older messages than the stored ones can be loaded at all.
    fn loads_older(&self) -> bool {
        true
    }

    /// Loads the next older page of a conversation into the store, as scrolling up does.
    fn load_older(&self, conversation_id: String) -> SourceFuture<'_, ()>;

    /// The meetings that overlap `start..end`, including one that began before `start` or ends
    /// after `end`, as the Teams calendar view returns them. `list_meetings` relies on this to see
    /// the neighbours of a listed meeting.
    fn calendar(
        &self,
        _start: DateTime<Utc>,
        _end: DateTime<Utc>,
        _include_details: bool,
    ) -> SourceFuture<'_, Vec<Meeting>> {
        Box::pin(async { Err(SourceError::Unsupported("calendar")) })
    }

    /// [`TeamsSource::calendar`] with details, but complete ones only for the meetings at these
    /// positions: they cost a request each.
    fn calendar_page(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        _detailed: Range<usize>,
    ) -> SourceFuture<'_, Vec<Meeting>> {
        self.calendar(start, end, true)
    }

    fn transcript<'a>(&'a self, _meeting_chat_id: &'a str) -> SourceFuture<'a, Transcript> {
        Box::pin(async { Err(SourceError::Unsupported("transcript")) })
    }

    /// The transcript of one recording of the meeting chat, when it has several.
    fn recording_transcript<'a>(
        &'a self,
        _meeting_chat_id: &'a str,
        _recording: SavedRecording,
    ) -> SourceFuture<'a, Transcript> {
        Box::pin(async { Err(SourceError::Unsupported("transcript")) })
    }

    fn availability(
        &self,
        _emails: Vec<String>,
        _start: DateTime<Utc>,
        _end: DateTime<Utc>,
    ) -> SourceFuture<'_, Vec<PersonAvailability>> {
        Box::pin(async { Err(SourceError::Unsupported("availability")) })
    }

    /// The GIFs the picker of the message box finds.
    fn gifs(&self, _query: String) -> SourceFuture<'_, Vec<store::GifRecord>> {
        Box::pin(async { Err(SourceError::Unsupported("gifs")) })
    }

    fn create_meeting(&self, _draft: MeetingDraft) -> SourceFuture<'_, CreatedMeeting> {
        Box::pin(async { Err(SourceError::Unsupported("create_meeting")) })
    }

    /// The person with exactly this email address, as the New chat search finds them.
    fn person_by_email<'a>(&'a self, _email: &'a str) -> SourceFuture<'a, Option<DirectoryPerson>> {
        Box::pin(async { Err(SourceError::Unsupported("person_by_email")) })
    }

    /// The messages the user saved, newest first, of all conversations.
    fn saved_messages(&self) -> SourceFuture<'_, Vec<SavedInfo>> {
        Box::pin(async { Err(SourceError::Unsupported("reading saved messages")) })
    }

    fn scheduled_messages(&self) -> SourceFuture<'_, Vec<ScheduledInfo>> {
        Box::pin(async { Err(SourceError::Unsupported("reading scheduled messages")) })
    }

    /// The ids of the messages pinned in a conversation. Loads those that are not stored yet.
    fn pinned_messages<'a>(&'a self, _conversation_id: &'a str) -> SourceFuture<'a, Vec<String>> {
        Box::pin(async { Err(SourceError::Unsupported("reading pinned messages")) })
    }

    /// `root_id` is the first message of the thread, only in channels.
    fn set_saved<'a>(
        &'a self,
        _conversation_id: &'a str,
        _message_id: &'a str,
        _root_id: Option<&'a str>,
        _saved: bool,
    ) -> SourceFuture<'a, ()> {
        Box::pin(async { Err(SourceError::Unsupported("saving messages")) })
    }

    /// The user hears of new replies to this post in a channel.
    fn set_post_followed<'a>(
        &'a self,
        _channel_id: &'a str,
        _post_id: &'a str,
        _followed: bool,
    ) -> SourceFuture<'a, ()> {
        Box::pin(async { Err(SourceError::Unsupported("following posts")) })
    }

    /// `language`: a code, or None for the one the user set.
    fn translate_message<'a>(
        &'a self,
        _conversation_id: &'a str,
        _message_id: &'a str,
        _language: Option<&'a str>,
    ) -> SourceFuture<'a, MessageTranslation> {
        Box::pin(async { Err(SourceError::Unsupported("translating messages")) })
    }

    /// Saves a recording in a folder of the app. Whoever asked for it removes it.
    fn recording_file(&self, _recording: SavedRecording) -> SourceFuture<'_, SavedFile> {
        Box::pin(async { Err(SourceError::Unsupported("saving recordings")) })
    }

    /// The link that opens this message in Teams.
    fn message_link<'a>(
        &'a self,
        _conversation_id: &'a str,
        _message_id: &'a str,
    ) -> SourceFuture<'a, String> {
        Box::pin(async { Err(SourceError::Unsupported("message links")) })
    }

    fn edit_folders(&self, _edit: FolderEdit) -> SourceFuture<'_, ()> {
        Box::pin(async { Err(SourceError::Unsupported("changing sections")) })
    }

    fn change_list<'a>(
        &'a self,
        _conversation_id: &'a str,
        _kind: ConversationKind,
        _change: ListChange,
    ) -> SourceFuture<'a, ()> {
        Box::pin(async { Err(SourceError::Unsupported("changing the chat list")) })
    }

    fn set_team_shown<'a>(&'a self, _team_id: &'a str, _shown: bool) -> SourceFuture<'a, ()> {
        Box::pin(async { Err(SourceError::Unsupported("changing the chat list")) })
    }

    /// Newest first, as the app last got it.
    fn activity(&self) -> Result<Vec<ActivityInfo>, SourceError> {
        Err(SourceError::Unsupported("the activity"))
    }

    fn mark_activity_read<'a>(&'a self, _id: &'a str) -> SourceFuture<'a, ()> {
        Box::pin(async { Err(SourceError::Unsupported("the activity")) })
    }

    /// The chat counts as unread from the message of this time on.
    fn mark_unread_from<'a>(
        &'a self,
        _conversation_id: &'a str,
        _time: DateTime<Utc>,
    ) -> SourceFuture<'a, ()> {
        Box::pin(async { Err(SourceError::Unsupported("marking as unread")) })
    }

    /// Who was in the newest meeting of this chat. None when Teams gives no report, as to anybody
    /// but the organizer.
    fn attendance<'a>(
        &'a self,
        _meeting_chat_id: &'a str,
    ) -> SourceFuture<'a, Option<Vec<AttendanceInfo>>> {
        Box::pin(async { Err(SourceError::Unsupported("attendance reports")) })
    }

    /// The newest first.
    fn call_log(&self) -> SourceFuture<'_, Vec<CallInfo>> {
        Box::pin(async { Err(SourceError::Unsupported("the call list")) })
    }

    fn calendars(&self) -> Result<Vec<CalendarInfo>, SourceError> {
        Err(SourceError::Unsupported("calendars"))
    }

    /// The meetings of one of `calendars`, without details.
    fn other_calendar<'a>(
        &'a self,
        _calendar_id: &'a str,
        _start: DateTime<Utc>,
        _end: DateTime<Utc>,
    ) -> SourceFuture<'a, Vec<Meeting>> {
        Box::pin(async { Err(SourceError::Unsupported("calendars")) })
    }

    /// The colors of a meeting in the user's own calendar. Nobody else sees them.
    fn set_categories<'a>(
        &'a self,
        _meeting_id: &'a str,
        _names: Vec<String>,
    ) -> SourceFuture<'a, ()> {
        Box::pin(async { Err(SourceError::Unsupported("categories")) })
    }

    /// The same meeting with its details, as `calendar` gives it.
    fn meeting<'a>(&'a self, _meeting_id: &'a str) -> SourceFuture<'a, Option<Meeting>> {
        Box::pin(async { Err(SourceError::Unsupported("calendar")) })
    }

    /// The meeting with this id from `calendar`, of yesterday or the next two months.
    fn invitation<'a>(&'a self, _meeting_id: &'a str) -> SourceFuture<'a, Option<Invitation>> {
        Box::pin(async { Err(SourceError::Unsupported("answering invitations")) })
    }

    fn absence(&self) -> SourceFuture<'_, AbsenceInfo> {
        Box::pin(async { Err(SourceError::Unsupported("automatic replies")) })
    }

    /// Runs a change the user accepted.
    fn change_chat<'a>(
        &'a self,
        _conversation_id: &'a str,
        _change: ReviewedChange,
    ) -> SourceFuture<'a, ()> {
        Box::pin(async { Err(SourceError::Unsupported("changing chats")) })
    }

    fn draft(&self, _conversation_id: &str) -> Result<Option<DraftInfo>, SourceError> {
        Err(SourceError::Unsupported("drafts"))
    }

    /// Puts Markdown in place of the draft, or removes the draft.
    fn replace_draft(
        &self,
        _conversation_id: &str,
        _text: Option<(&str, &[ProposalMention])>,
    ) -> Result<(), SourceError> {
        Err(SourceError::Unsupported("drafts"))
    }
}
