use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use rmcp::schemars;
use serde::Serialize;
use store::{
    AgentMeetingRecord, AgentProposalMention, AgentProposalRecord, AgentReactionRecord,
    AttachmentImage, Store,
};
use store::{GifRecord, MessageImportance};
use subtle::ConstantTimeEq;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{Notify, Semaphore, oneshot};

use crate::outcomes::{OutcomeKind, Outcomes, UnseenOutcome};
use crate::policy::{Access, AgentPolicy, ConversationKind};
use crate::source::{MeetingDraft, ReactionInfo};

const EVENT_CAPACITY: usize = 1000;
const CAPTION_CAPACITY: usize = 2000;
const PENDING_STATE: &str = "pending";
/// Written, but not accepted yet: a restart does not bring it back.
const STORED_STATE: &str = "stored";
const PROPOSAL_PERMITS: usize = 4;
const MAX_PENDING_MEETINGS: usize = 5;
const MAX_FOUND_GIFS: usize = 500;
const MAX_PENDING_CHANGES: usize = 5;
const APP_ANSWER: Duration = Duration::from_secs(5);
pub const MIN_WAKEUP_DELAY: Duration = Duration::from_secs(60);
pub const MAX_WAKEUP_DELAY: Duration = Duration::from_secs(24 * 60 * 60);
const FREE_WRITING_KEY: &str = "mcp.free_writing";
const REVISIONS_KEY: &str = "mcp.revisions";
const OUTCOMES_KEY: &str = "mcp.unseen_outcomes";
const NOT_AN_APP_SESSION: &str = "no wake-up was scheduled: this call doesn't come from a session rusty-teams can wake. If your client has its own scheduling, use that; otherwise finish now, or tell the user what to check later";
const CANNOT_BE_WOKEN: &str = "no wake-up was scheduled: this session can't be woken, because the agent's command in rusty-teams has no \"--session-id {session_id}\" to resume with. Don't wait for one: finish now, or tell the user what to check later";

/// A session rusty-teams started.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppSession {
    /// The agent launched in it (claude, codex, copilot), if known.
    pub agent: Option<String>,
    pub can_be_woken: bool,
}

/// A run started by rusty-teams that asks to be resumed later with `prompt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wakeup {
    pub session_id: String,
    pub due_at: DateTime<Utc>,
    pub prompt: String,
    pub reason: String,
}

/// A run that asks to be resumed with `prompt` when nobody else writes in a
/// conversation for `after_seconds`, counted from the user's latest message there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowUp {
    pub session_id: String,
    pub conversation_id: String,
    pub after_seconds: u64,
    /// The silence counts from here: a later message of anybody else is a reply.
    pub base_at: DateTime<Utc>,
    pub due_at: DateTime<Utc>,
    pub prompt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct ProposalMention {
    pub user_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalFile {
    pub name: String,
    /// Where the app read it. None when the agent sent the bytes itself.
    pub path: Option<String>,
    pub bytes: Arc<Vec<u8>>,
}

// The proposal's attachment rows already hold named blobs and are swept on resolution.
const FILE_FORMAT: &str = "application/octet-stream";
const UPLOAD_RUNNING: &str = "your previous message in this conversation is still uploading; follow it with wait_for_event and write this one again after proposal_resolved. After proposal_held it waits for the user, and a new message would replace it";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalImage {
    pub name: String,
    pub mime_type: String,
    /// Where the app read it. None when the agent sent the bytes itself.
    pub path: Option<String>,
    pub bytes: Arc<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreeWritingAsk {
    pub minutes: u32,
    pub reason: String,
}

/// The user asked the agent to change a draft; shown until the next draft arrives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct Revision {
    pub proposal_id: String,
    pub conversation_id: String,
    pub original_text: String,
    #[serde(default)]
    pub mentions: Vec<ProposalMention>,
    /// The names of its files. The files stay with its other attachments.
    #[serde(default)]
    pub files: Vec<String>,
    pub feedback: String,
    pub agent: Option<String>,
    pub session_id: Option<String>,
    #[serde(default)]
    pub writer: Option<String>,
    #[serde(default)]
    pub reply_to_message_id: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
    /// `high` or `urgent`, as Teams names them.
    #[serde(default)]
    pub importance: Option<String>,
    #[serde(default)]
    pub gif: Option<GifRecord>,
    /// The scheduled send the draft asked for, so the rewrite can keep it.
    #[serde(default)]
    pub send_at: Option<DateTime<Utc>>,
    pub asked_at: DateTime<Utc>,
    /// The feedback reached a session rusty-teams started; not sent again after a restart.
    #[serde(default)]
    pub delivered: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct FreeWriting {
    pub until: DateTime<Utc>,
    pub agent: Option<String>,
    #[serde(default)]
    pub holder: Option<String>,
    #[serde(default)]
    pub from_user: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    pub id: String,
    pub conversation_id: String,
    pub reply_to_message_id: Option<String>,
    pub subject: Option<String>,
    pub text: String,
    /// When Teams should send it; None sends as soon as the user accepts.
    pub send_at: Option<DateTime<Utc>>,
    /// The message this forwards; the text is the comment to it.
    pub forward: Option<ForwardedFrom>,
    /// Multi-message draft (1..=3 messages) sent one by one with typing pauses.
    pub messages: Vec<String>,
    pub importance: MessageImportance,
    pub gif: Option<GifRecord>,
    pub mentions: Vec<ProposalMention>,
    pub images: Vec<ProposalImage>,
    pub files: Vec<ProposalFile>,
    pub free_writing_ask: Option<FreeWritingAsk>,
    pub agent: Option<String>,
    /// Who may write on in a granted window: the verified app session or the MCP connection.
    pub writer: Option<String>,
    pub session_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub direct: bool,
}

/// The message a draft forwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardedFrom {
    pub conversation_id: String,
    pub message_id: String,
}

impl Proposal {
    fn local_paths(&self) -> impl Iterator<Item = &str> {
        self.files
            .iter()
            .filter_map(|file| file.path.as_deref())
            .chain(self.images.iter().filter_map(|image| image.path.as_deref()))
    }

    fn may_skip_review(&self, state: &HubState, policy: &AgentPolicy) -> bool {
        !needs_review(state, &self.conversation_id, self.writer.as_deref())
            && self.goes_out_within_the_window(state)
            && self
                .local_paths()
                .all(|path| policy.allows_attachment(path))
    }

    /// A time window does not cover a message Teams sends after its end.
    fn goes_out_within_the_window(&self, state: &HubState) -> bool {
        let Some(send_at) = self.send_at.filter(|_| state.policy.review) else {
            return true;
        };
        state
            .free_writing
            .get(&self.conversation_id)
            .is_some_and(|window| send_at <= window.until)
    }

    /// It has something the compose box cannot hold, a time or a forwarded message. So it cannot
    /// be edited there, and it stays a draft until Teams has taken it.
    pub fn goes_as_it_is(&self) -> bool {
        self.send_at.is_some() || self.forward.is_some() || !self.messages.is_empty()
    }

    /// The text, or the file names of a draft that only has files.
    pub fn summary(&self) -> String {
        if !self.text.is_empty() {
            return self.text.clone();
        }
        if self.files.is_empty() && self.gif.is_some() {
            return "GIF".to_owned();
        }
        let names: Vec<&str> = self.files.iter().map(|file| file.name.as_str()).collect();
        names.join(", ")
    }
}

impl Revision {
    /// As `Proposal::summary`.
    pub fn summary(&self) -> String {
        if self.original_text.is_empty() && self.files.is_empty() && self.gif.is_some() {
            "GIF".to_owned()
        } else if self.original_text.is_empty() {
            self.files.join(", ")
        } else {
            self.original_text.clone()
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct NewProposal {
    pub conversation_id: String,
    pub text: String,
    pub reply_to_message_id: Option<String>,
    pub subject: Option<String>,
    pub send_at: Option<DateTime<Utc>>,
    pub forward: Option<ForwardedFrom>,
    pub messages: Vec<String>,
    pub importance: MessageImportance,
    pub gif: Option<GifRecord>,
    pub mentions: Vec<ProposalMention>,
    pub images: Vec<ProposalImage>,
    pub files: Vec<ProposalFile>,
    pub free_writing_ask: Option<FreeWritingAsk>,
    pub agent: Option<String>,
    pub writer: Option<String>,
    pub session_id: Option<String>,
    pub direct: bool,
}

/// What an agent wants to do with one existing message. One per message is pending at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageAction {
    React {
        emoji: String,
    },
    Unreact {
        emoji: String,
    },
    Edit {
        text: String,
        mentions: Vec<ProposalMention>,
    },
    Delete,
}

impl Default for MessageAction {
    fn default() -> Self {
        MessageAction::React {
            emoji: String::new(),
        }
    }
}

impl MessageAction {
    pub fn name(&self) -> &'static str {
        match self {
            MessageAction::React { .. } => "react",
            MessageAction::Unreact { .. } => "unreact",
            MessageAction::Edit { .. } => "edit",
            MessageAction::Delete => "delete",
        }
    }

    pub fn emoji(&self) -> &str {
        match self {
            MessageAction::React { emoji } | MessageAction::Unreact { emoji } => emoji,
            MessageAction::Edit { .. } | MessageAction::Delete => "",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactionProposal {
    pub id: String,
    pub conversation_id: String,
    pub message_id: String,
    pub action: MessageAction,
    pub agent: Option<String>,
    pub writer: Option<String>,
    pub session_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub direct: bool,
}

#[derive(Debug, Clone, Default)]
pub struct NewReactionProposal {
    pub conversation_id: String,
    pub message_id: String,
    pub action: MessageAction,
    pub agent: Option<String>,
    pub writer: Option<String>,
    pub session_id: Option<String>,
    pub direct: bool,
}

/// A new chat an agent filled in: people, optional group name and message. The app asks the user
/// to open it in New chat; nothing is created or sent until the user presses Send there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewChatDraft {
    /// Answer with [`AgentHub::new_chat_answered`].
    pub id: String,
    pub people: Vec<DraftPerson>,
    pub topic: Option<String>,
    pub text: String,
    pub agent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DraftPerson {
    pub email: String,
    pub user_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingProposal {
    pub id: String,
    pub draft: MeetingDraft,
    pub agent: Option<String>,
    pub session_id: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// What `teams presence set` asks for. Absent parts stay as they are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatusChange {
    pub availability: Option<StatusChoice>,
    pub message: Option<String>,
    /// Today at the office, or remote.
    pub at_office: Option<bool>,
    /// For the availability and the message, from the moment the user accepts.
    pub for_seconds: Option<u64>,
}

/// What the command wants to know of the app or do in it. These run at once: they make the user
/// less visible in a call, open a screen where the user decides, or stay on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppRequest {
    /// The orgs of the account.
    Orgs,
    Quit,
    /// Restarts into an update that is ready, or looks for one.
    Update,
    /// Writes the files for a bug report and answers with their folder.
    Report,
    /// The running call, or null.
    Get,
    /// The screens and windows the running call can share, or null. `refresh` lists them anew,
    /// and `listed` in the answer changes when that is done.
    ShareSources {
        refresh: bool,
    },
    StopShare,
    /// The participants of the running call, or null.
    CallParticipants,
    /// Transfer candidates of the running call, or null.
    CallTransferCandidates,
    /// Reaction capability of the running call, or null.
    CallReactState,
    /// Audio and video devices on this computer.
    Devices,
    Leave,
    /// What the user can turn on in the running call, or null.
    CallSwitches,
    /// Captions are shown to the user only.
    QuietCall {
        mute: bool,
        camera_off: bool,
        lower_hand: bool,
        captions: Option<bool>,
        background: Option<BackgroundTarget>,
    },
    /// Refuses the call that rings.
    Decline,
    /// The call that rings, with its `ring_id`, or null.
    RingingCall,
    /// Opens the screen before a meeting, by its link or its chat.
    Join(String),
    /// Tells the user when somebody is available, or keeps them on speed dial. Both are kept only
    /// in the app.
    KeepPerson {
        user_id: String,
        name: String,
        followed: Option<bool>,
        speed_dial: Option<bool>,
    },
    /// The settings of this device, each with `key` and `value`.
    Settings,
    /// Answers null when there is no such setting, or it cannot have this value.
    SetSetting {
        key: String,
        value: String,
    },
    Agents,
    /// The runs of the agents, the newest first.
    Runs,
    /// Opens the dialog where the user starts an agent on a message. Answers null without such an
    /// action.
    AskToRun {
        action_id: String,
        conversation_id: String,
        message_id: String,
    },
    /// Answers null when there is no such run, or it is not running.
    StopRun(u64),
    /// Ticks one of the other calendars of the mailbox in the app's calendar, or unticks it.
    ShowCalendar {
        calendar_id: String,
        shown: bool,
    },
    /// Shows a conversation in the main window, at a message or at its end.
    Show {
        conversation_id: String,
        message_id: Option<String>,
    },
}

/// The running call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CallNow {
    pub title: String,
    pub state: &'static str,
    pub conversation_id: Option<String>,
    pub incoming: bool,
    pub muted: bool,
    pub camera_on: bool,
    pub sharing: bool,
    pub on_hold: bool,
    pub recording: bool,
    pub hand_raised: bool,
    pub captions: bool,
}

pub type AppAnswer = Result<serde_json::Value, String>;

/// A meeting of the user's calendar, as the card names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChosenMeeting {
    pub id: String,
    pub title: String,
    pub start: DateTime<Utc>,
}

/// What changes in a meeting the user organizes. Everybody invited hears of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingEdit {
    pub meeting: ChosenMeeting,
    pub title: Option<String>,
    /// The new start and end.
    pub time: Option<(DateTime<Utc>, DateTime<Utc>)>,
    pub invite: Vec<String>,
    pub location: Option<String>,
    pub description: Option<String>,
}

/// An invitation goes to more people. They get it as a mail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingForward {
    pub meeting: ChosenMeeting,
    pub to: Vec<String>,
    pub comment: String,
}

/// The answer to a meeting invitation. The organizer gets it as a mail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingResponse {
    pub meeting_id: String,
    pub title: String,
    pub start: DateTime<Utc>,
    pub answer: MeetingAnswer,
    pub comment: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MeetingAnswer {
    Yes,
    No,
    Maybe,
}

/// Automatic replies in Teams and Outlook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbsenceChange {
    pub reply: String,
    /// None: nobody outside the organization gets a reply.
    pub external_reply: Option<String>,
    /// None: until the user turns it off.
    pub window: Option<(DateTime<Utc>, DateTime<Utc>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StatusChoice {
    Available,
    Busy,
    Dnd,
    Brb,
    Away,
    Offline,
}

/// A change that others notice: of a group chat, or of the user's own status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewedChange {
    Rename(String),
    /// They do not see the earlier messages.
    AddPeople(Vec<ProposalMention>),
    RemovePeople(Vec<ProposalMention>),
    Leave,
    /// The messages so far are gone for the user only, for good.
    ClearHistory,
    /// For everybody in the chat.
    PinMessage {
        message_id: String,
        preview: String,
        pinned: bool,
    },
    /// An own message that was deleted in the last 24 hours. Everybody sees it again.
    RestoreMessage {
        conversation_id: String,
        message_id: String,
        sent_at: DateTime<Utc>,
        /// The name of the channel it is in. A channel shows no card, so this is then among the
        /// personal ones.
        channel: Option<String>,
    },
    /// Of a meeting the user organized. It is gone for everybody.
    DeleteRecording {
        conversation_id: String,
        /// The message that says the recording is ready.
        message_id: String,
        /// The file the user was asked about.
        url: String,
        name: Option<String>,
        start: DateTime<Utc>,
        /// As for [`Self::RestoreMessage`].
        channel: Option<String>,
    },
    /// A chat with one person, or a group.
    NewChat {
        people: Vec<ProposalMention>,
        title: Option<String>,
    },
    SetStatus(StatusChange),
    ResetStatus,
    SetAbsence(AbsenceChange),
    ClearAbsence,
    Respond(MeetingResponse),
    DeleteMeeting {
        meeting: ChosenMeeting,
        /// It is cancelled for everybody who is invited.
        cancels: bool,
    },
    ForwardMeeting(MeetingForward),
    EditMeeting(MeetingEdit),
    /// Names and values of [`crate::MEETING_OPTIONS`]. They hold for a whole series.
    SetMeetingOptions {
        meeting: ChosenMeeting,
        options: BTreeMap<String, String>,
    },
    /// Into the files of a channel. A channel shows no card, so this is among the personal ones.
    AddFiles {
        channel_id: String,
        channel: String,
        files: Vec<ProposalFile>,
    },
    /// Of the chat it waits in: its people ring.
    Call {
        video: bool,
    },
    /// Shares a screen or window in the active call; outdated if the call or the window changes.
    CallShare {
        call_id: u64,
        call_title: String,
        source_id: String,
        source_title: String,
        screen: bool,
        sound: bool,
    },
    /// Changes to the active call's participants; outdated if the call or people change.
    CallParticipants {
        call_id: u64,
        call_title: String,
        action: CallParticipantAction,
    },
    /// Transfers the active call to another person; outdated if the call or target changes.
    CallTransfer {
        call_id: u64,
        call_title: String,
        target: ProposalMention,
    },
    /// Turns these on in the active call; outdated if the call ends or cannot do it any more.
    CallSet {
        call_id: u64,
        call_title: String,
        mic: bool,
        camera: bool,
        hand: bool,
        /// False goes on with a held call.
        hold: Option<bool>,
        record: Option<RecordMode>,
        locked: Option<bool>,
        background: Option<BackgroundTarget>,
    },
    /// Answers the call that rings; outdated if it no longer rings.
    CallAccept {
        ring_id: u64,
        call_title: String,
        video: bool,
    },
    /// Sends a reaction in the active call; outdated if the call ends or changes.
    CallReact {
        call_id: u64,
        call_title: String,
        reaction: String,
    },
    /// Ends the active meeting for all participants; outdated if the call ends or loses permission.
    CallEnd {
        call_id: u64,
        call_title: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordMode {
    Off,
    Audio,
    Video,
    Transcript,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "path", rename_all = "snake_case")]
pub enum BackgroundTarget {
    None,
    Blur,
    Path(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallParticipantRole {
    Presenter,
    Attendee,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CallParticipantAction {
    Add {
        people: Vec<ProposalMention>,
    },
    Remove {
        people: Vec<ProposalMention>,
    },
    Set {
        people: Vec<ProposalMention>,
        everyone: bool,
        muted: Option<bool>,
        hand: Option<bool>,
        spotlight: Option<bool>,
        role: Option<CallParticipantRole>,
    },
    Admit {
        people: Vec<ProposalMention>,
        everyone: bool,
    },
    Deny {
        people: Vec<ProposalMention>,
    },
}

impl ReviewedChange {
    pub fn is_about_a_call(&self) -> bool {
        matches!(
            self,
            Self::Call { .. }
                | Self::CallShare { .. }
                | Self::CallParticipants { .. }
                | Self::CallTransfer { .. }
                | Self::CallSet { .. }
                | Self::CallAccept { .. }
                | Self::CallReact { .. }
                | Self::CallEnd { .. }
        )
    }

    /// It waits above the chat list, not in a chat.
    pub fn is_personal(&self) -> bool {
        !matches!(
            self,
            Self::Rename(_)
                | Self::AddPeople(_)
                | Self::RemovePeople(_)
                | Self::Leave
                | Self::ClearHistory
                | Self::PinMessage { .. }
                | Self::RestoreMessage { channel: None, .. }
                | Self::DeleteRecording { channel: None, .. }
                | Self::Call { .. }
        )
    }
}

/// Waits for the user. Not kept over a restart: whoever asked for it is told that it is open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeProposal {
    pub id: String,
    /// Empty when it is about no chat.
    pub conversation_id: String,
    pub change: ReviewedChange,
    pub agent: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeOutcome {
    Done,
    Discarded,
    Failed,
    Stale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MeetingOutcome {
    Created,
    Discarded,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaptionLine {
    #[serde(skip)]
    pub caption_id: String,
    pub speaker: String,
    pub text: String,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Sent,
    Edited,
    Discarded,
    Stale,
    Superseded,
    RevisionRequested,
}

impl Outcome {
    fn state(self) -> &'static str {
        match self {
            Outcome::Sent => "sent",
            Outcome::Edited => "edited",
            Outcome::Discarded => "discarded",
            Outcome::Stale => "stale",
            Outcome::Superseded => "superseded",
            Outcome::RevisionRequested => "revision_requested",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReactionOutcome {
    Accepted,
    Discarded,
    Stale,
    Superseded,
}

impl ReactionOutcome {
    fn state(self) -> &'static str {
        match self {
            ReactionOutcome::Accepted => "accepted",
            ReactionOutcome::Discarded => "discarded",
            ReactionOutcome::Stale => "stale",
            ReactionOutcome::Superseded => "superseded",
        }
    }
}

/// The name of an [`EventKind`], as `type` in JSON. An agent says by name which events it waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, schemars::JsonSchema)]
#[schemars(rename_all = "snake_case")]
pub enum EventName {
    NewMessage,
    UserTyping,
    UserSent,
    ProposalResolved,
    ReactionResolved,
    MessageChangeResolved,
    ReactionChanged,
    MessageBatch,
    ProposalHeld,
    FreeWritingChanged,
    MeetingResolved,
    ChangeResolved,
    MessageEdited,
    MessageDeleted,
    OwnMessage,
    LateMessage,
    ConnectionChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveConnection {
    Lost,
    /// It works again, and the app read the messages written meanwhile.
    Restored,
    /// Teams dropped updates while the connection stayed up. The app read their messages.
    MessagesMissed,
}

impl EventName {
    pub const ALL: [EventName; 17] = [
        EventName::NewMessage,
        EventName::UserTyping,
        EventName::UserSent,
        EventName::ProposalResolved,
        EventName::ReactionResolved,
        EventName::MessageChangeResolved,
        EventName::ReactionChanged,
        EventName::MessageBatch,
        EventName::ProposalHeld,
        EventName::FreeWritingChanged,
        EventName::MeetingResolved,
        EventName::ChangeResolved,
        EventName::MessageEdited,
        EventName::MessageDeleted,
        EventName::OwnMessage,
        EventName::LateMessage,
        EventName::ConnectionChanged,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            EventName::NewMessage => "new_message",
            EventName::UserTyping => "user_typing",
            EventName::UserSent => "user_sent",
            EventName::ProposalResolved => "proposal_resolved",
            EventName::ReactionResolved => "reaction_resolved",
            EventName::MessageChangeResolved => "message_change_resolved",
            EventName::ReactionChanged => "reaction_changed",
            EventName::MessageBatch => "message_batch",
            EventName::ProposalHeld => "proposal_held",
            EventName::FreeWritingChanged => "free_writing_changed",
            EventName::MeetingResolved => "meeting_resolved",
            EventName::ChangeResolved => "change_resolved",
            EventName::MessageEdited => "message_edited",
            EventName::MessageDeleted => "message_deleted",
            EventName::OwnMessage => "own_message",
            EventName::LateMessage => "late_message",
            EventName::ConnectionChanged => "connection_changed",
        }
    }

    /// The events a caller asked for. The error names all there are, for a caller that named none
    /// or an unknown one.
    pub fn parse_all(names: &[String]) -> Result<Vec<EventName>, String> {
        let there_are = || EventName::ALL.map(EventName::as_str).join(", ");
        if names.is_empty() {
            return Err(format!(
                "say which types of events to wait for, there are {}",
                there_are()
            ));
        }
        (names.iter())
            .map(|name| {
                (EventName::ALL.into_iter())
                    .find(|known| known.as_str() == name)
                    .ok_or_else(|| format!("unknown type {name}, there are {}", there_are()))
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    NewMessage {
        conversation_id: String,
        message_id: String,
        sender: Option<String>,
        preview: String,
    },
    UserTyping {
        conversation_id: String,
    },
    UserSent {
        conversation_id: String,
    },
    ProposalResolved {
        proposal_id: String,
        conversation_id: String,
        outcome: Outcome,
        #[serde(skip_serializing_if = "Option::is_none")]
        feedback: Option<String>,
    },
    MessageBatch {
        proposal_id: String,
        conversation_id: String,
        sent: Vec<String>,
        held: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    ReactionResolved {
        proposal_id: String,
        conversation_id: String,
        message_id: String,
        outcome: ReactionOutcome,
    },
    MessageChangeResolved {
        proposal_id: String,
        conversation_id: String,
        message_id: String,
        action: &'static str,
        outcome: ReactionOutcome,
    },
    ReactionChanged {
        conversation_id: String,
        message_id: String,
        reactions: Vec<ReactionInfo>,
    },
    MessageEdited {
        conversation_id: String,
        message_id: String,
        sender: Option<String>,
        own: bool,
        edited_at: DateTime<Utc>,
        preview: String,
    },
    MessageDeleted {
        conversation_id: String,
        message_id: String,
        sender: Option<String>,
        own: bool,
    },
    /// The user wrote it, here or in another Teams client.
    OwnMessage {
        conversation_id: String,
        message_id: String,
        sender: Option<String>,
        preview: String,
    },
    /// Stored only after a newer message of the conversation, for example after a lost connection.
    LateMessage {
        conversation_id: String,
        message_id: String,
        sender: Option<String>,
        own: bool,
        sent_at: DateTime<Utc>,
        preview: String,
    },
    ConnectionChanged {
        state: LiveConnection,
    },
    /// A message that was on its way out waits for the user after all.
    ProposalHeld {
        proposal_id: String,
        conversation_id: String,
    },
    FreeWritingChanged {
        conversation_id: String,
        until: Option<DateTime<Utc>>,
        #[serde(skip)]
        closes_access: bool,
    },
    MeetingResolved {
        proposal_id: String,
        outcome: MeetingOutcome,
        #[serde(skip_serializing_if = "Option::is_none")]
        join_url: Option<String>,
    },
    ChangeResolved {
        proposal_id: String,
        outcome: ChangeOutcome,
        #[serde(skip_serializing_if = "Option::is_none")]
        feedback: Option<String>,
    },
}

fn conversation_kind(store: &Store, conversation_id: &str) -> Result<Option<ConversationKind>, ()> {
    if let Some(chat) = store.chat(conversation_id).map_err(|_| ())? {
        return Ok(Some(if chat.kind.eq_ignore_ascii_case("meeting") {
            ConversationKind::Meeting
        } else {
            ConversationKind::Chat
        }));
    }
    if store.channel(conversation_id).map_err(|_| ())?.is_some() {
        return Ok(Some(ConversationKind::Channel));
    }
    Ok(None)
}

fn conversation_access(
    store: &Store,
    policy: &AgentPolicy,
    conversation_id: &str,
) -> Result<bool, ()> {
    if !policy.enabled {
        return Ok(false);
    }
    if policy.granted.contains(conversation_id) {
        return Ok(!policy.copy_blocked.contains(conversation_id));
    }
    Ok(match conversation_kind(store, conversation_id)? {
        Some(kind) => policy.can_read(kind, conversation_id),
        // Unresolved conversations fail closed rather than inheriting access from the other
        // conversation kind; explicit grants above remain effective.
        None => false,
    })
}

fn conversation_readable(store: &Store, policy: &AgentPolicy, conversation_id: &str) -> bool {
    conversation_access(store, policy, conversation_id).unwrap_or(false)
}

/// The kind that a Teams id tells by itself, for the first message of a conversation that is not
/// stored yet.
fn kind_of_id(conversation_id: &str) -> Option<ConversationKind> {
    if conversation_id.ends_with("@thread.tacv2") {
        Some(ConversationKind::Channel)
    } else if conversation_id.ends_with("@thread.v2")
        || conversation_id.ends_with("@unq.gbl.spaces")
    {
        Some(ConversationKind::Chat)
    } else {
        None
    }
}

/// Whether `wait_for_event` may tell about a conversation. One of an unknown kind has to be
/// selected itself, or readable both as a chat and as a channel.
fn events_readable(store: &Store, policy: &AgentPolicy, conversation_id: &str) -> bool {
    let Ok(stored) = conversation_kind(store, conversation_id) else {
        return false;
    };
    match stored.or_else(|| kind_of_id(conversation_id)) {
        Some(kind) => policy.can_read(kind, conversation_id),
        None => {
            let kinds = [ConversationKind::Chat, ConversationKind::Channel];
            let reads = |kind: &ConversationKind| policy.can_read(*kind, conversation_id);
            let selects = |kind: &ConversationKind| {
                reads(kind) && matches!(policy.access(*kind), Access::Selected(_))
            };
            kinds.iter().any(selects) || kinds.iter().all(reads)
        }
    }
}

impl EventKind {
    pub fn name(&self) -> EventName {
        match self {
            EventKind::NewMessage { .. } => EventName::NewMessage,
            EventKind::UserTyping { .. } => EventName::UserTyping,
            EventKind::UserSent { .. } => EventName::UserSent,
            EventKind::ProposalResolved { .. } => EventName::ProposalResolved,
            EventKind::ReactionResolved { .. } => EventName::ReactionResolved,
            EventKind::MessageChangeResolved { .. } => EventName::MessageChangeResolved,
            EventKind::ReactionChanged { .. } => EventName::ReactionChanged,
            EventKind::MessageBatch { .. } => EventName::MessageBatch,
            EventKind::ProposalHeld { .. } => EventName::ProposalHeld,
            EventKind::FreeWritingChanged { .. } => EventName::FreeWritingChanged,
            EventKind::MeetingResolved { .. } => EventName::MeetingResolved,
            EventKind::ChangeResolved { .. } => EventName::ChangeResolved,
            EventKind::MessageEdited { .. } => EventName::MessageEdited,
            EventKind::MessageDeleted { .. } => EventName::MessageDeleted,
            EventKind::OwnMessage { .. } => EventName::OwnMessage,
            EventKind::LateMessage { .. } => EventName::LateMessage,
            EventKind::ConnectionChanged { .. } => EventName::ConnectionChanged,
        }
    }

    /// Visibility for the `wait_for_event` tool. The notice that a user-granted write window
    /// closed still arrives when the access went with it.
    fn visible(&self, store: &Store, policy: &AgentPolicy) -> bool {
        match self {
            EventKind::MeetingResolved { .. } => policy.can_organize_meetings(),
            // The chat of the change is gone once the user left it.
            EventKind::ChangeResolved { .. } => policy.can_propose_changes(),
            EventKind::FreeWritingChanged {
                closes_access: true,
                ..
            }
            | EventKind::ConnectionChanged { .. } => policy.enabled,
            other => events_readable(store, policy, other.conversation_id()),
        }
    }

    /// Strict visibility for `events/poll`: known conversation kinds use their own permission.
    /// A store lookup error is returned as `Err` so the polling window stops before that event.
    fn visible_to_events(&self, store: &Store, policy: &AgentPolicy) -> Result<bool, ()> {
        match self {
            EventKind::MeetingResolved { .. } => Ok(policy.can_organize_meetings()),
            EventKind::ChangeResolved { .. } => Ok(policy.can_propose_changes()),
            EventKind::FreeWritingChanged {
                closes_access: true,
                ..
            }
            | EventKind::ConnectionChanged { .. } => Ok(policy.enabled),
            other => conversation_access(store, policy, other.conversation_id()),
        }
    }

    pub fn proposal_id(&self) -> Option<&str> {
        match self {
            EventKind::ProposalResolved { proposal_id, .. }
            | EventKind::MessageBatch { proposal_id, .. }
            | EventKind::ReactionResolved { proposal_id, .. }
            | EventKind::ChangeResolved { proposal_id, .. }
            | EventKind::MessageChangeResolved { proposal_id, .. } => Some(proposal_id),
            _ => None,
        }
    }

    pub fn conversation_id(&self) -> &str {
        match self {
            EventKind::MeetingResolved { .. }
            | EventKind::ChangeResolved { .. }
            | EventKind::ConnectionChanged { .. } => "",
            EventKind::NewMessage {
                conversation_id, ..
            }
            | EventKind::UserTyping { conversation_id }
            | EventKind::UserSent { conversation_id }
            | EventKind::ProposalResolved {
                conversation_id, ..
            }
            | EventKind::MessageBatch {
                conversation_id, ..
            }
            | EventKind::ProposalHeld {
                conversation_id, ..
            }
            | EventKind::ReactionResolved {
                conversation_id, ..
            }
            | EventKind::MessageChangeResolved {
                conversation_id, ..
            }
            | EventKind::ReactionChanged {
                conversation_id, ..
            }
            | EventKind::MessageEdited {
                conversation_id, ..
            }
            | EventKind::MessageDeleted {
                conversation_id, ..
            }
            | EventKind::OwnMessage {
                conversation_id, ..
            }
            | EventKind::LateMessage {
                conversation_id, ..
            }
            | EventKind::FreeWritingChanged {
                conversation_id, ..
            } => conversation_id,
        }
    }
    /// Conversation activity events that wait for `quiet_seconds` before being returned.
    pub(crate) fn defers_for_quiet(&self) -> bool {
        matches!(
            self,
            EventKind::NewMessage { .. }
                | EventKind::UserTyping { .. }
                | EventKind::UserSent { .. }
                | EventKind::MessageEdited { .. }
                | EventKind::OwnMessage { .. }
                | EventKind::LateMessage { .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Event {
    pub seq: u64,
    #[serde(flatten)]
    pub kind: EventKind,
    /// When the event was recorded, used by the MCP Events poll cursor.
    #[serde(skip)]
    pub at: DateTime<Utc>,
    /// Monotonic time the hub recorded the event, used for `quiet_seconds` waits.
    #[serde(skip)]
    pub(crate) received_at: tokio::time::Instant,
    /// Opaque per-event identifier for MCP Events occurrences; never derived from the sequence.
    #[serde(skip)]
    pub id: String,
}

/// Visibility of a hub event for the strict MCP Events feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EventVisibility {
    Visible,
    Hidden,
    /// The store lookup failed; the event must stay pending for an in-scope subscription.
    Unknown,
}

#[derive(Debug, Clone)]
pub(crate) struct ScannedEvent {
    pub event: Event,
    pub visibility: EventVisibility,
}

/// Whether the event may reach these writers: revision feedback only goes to the connection it
/// was addressed to, so another connection that can read the conversation cannot take over the work.
fn revision_addressed_to(event: &Event, state: &HubState, writers: Option<&[String]>) -> bool {
    let (
        EventKind::ProposalResolved {
            proposal_id,
            conversation_id,
            outcome: Outcome::RevisionRequested,
            ..
        },
        Some(writers),
    ) = (&event.kind, writers)
    else {
        return true;
    };
    state
        .revisions
        .get(conversation_id)
        .is_some_and(|revision| {
            revision.proposal_id == *proposal_id
                && revision
                    .writer
                    .as_ref()
                    .is_some_and(|writer| writers.contains(writer))
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiEvent {
    ProposalChanged(Proposal),
    ProposalStale(Proposal),
    ProposalRemoved {
        conversation_id: String,
    },
    ReactionProposalChanged(ReactionProposal),
    ReactionProposalRemoved {
        conversation_id: String,
        message_id: String,
    },
    MeetingProposalsChanged,
    ChangeProposalsChanged,
    WakeupScheduled(Wakeup),
    FollowUpScheduled(FollowUp),
    /// A message landed in a conversation; follow-ups there count from the
    /// user's own messages and drop when anybody else writes.
    MessageArrived {
        conversation_id: String,
        sender_is_me: bool,
        created_at: DateTime<Utc>,
    },
    RevisionRequested(Revision),
    AgentListening {
        conversation_id: String,
    },
    NewChatDrafted(NewChatDraft),
    /// The command wrote or removed what the user typed in a conversation.
    TypedDraftChanged,
    /// Answer with [`AgentHub::app_answered`].
    AppAsked {
        id: u64,
        request: AppRequest,
    },
}

#[derive(Default)]
struct HubState {
    store: Option<Arc<Store>>,
    policy: AgentPolicy,
    pending: HashMap<String, Proposal>,
    /// The pending draft of a conversation whose files are on their way up, by proposal id.
    uploading: HashMap<String, String>,
    pending_reactions: HashMap<(String, String), ReactionProposal>,
    executing_reactions: HashSet<String>,
    /// What GIF searches found, by address.
    found_gifs: HashMap<String, GifRecord>,
    events: VecDeque<Event>,
    last_seq: u64,
    captions: HashMap<String, VecDeque<(u64, CaptionLine)>>,
    free_writing: HashMap<String, FreeWriting>,
    pending_meetings: Vec<MeetingProposal>,
    pending_changes: Vec<ChangeProposal>,
    /// draft_new_chat calls waiting for the app to offer the draft or say why it did not.
    new_chat_answers: HashMap<String, oneshot::Sender<Result<(), String>>>,
    app_answers: HashMap<u64, oneshot::Sender<AppAnswer>>,
    app_asked: u64,
    app_sessions: HashMap<String, AppSession>,
    session_tokens: HashMap<String, String>,
    revisions: HashMap<String, Revision>,
    outcomes: Outcomes,
    /// The latest accepted messages, oldest first.
    deliveries: VecDeque<Delivery>,
}

/// What became of an accepted message after it went to the outbox.
struct Delivery {
    proposal_id: String,
    outbox_id: String,
    result: Option<DeliveryResult>,
    // Only for the local settings view. Never put these paths in MCP events or on the wire.
    local_attachments: Option<(String, Vec<String>)>,
}

/// The id Teams gave the message, when it told one, or why it was not sent.
pub type DeliveryResult = Result<Option<String>, String>;

const DELIVERIES_KEPT: usize = 100;
/// For everything a person would have to confirm or look at.
pub const NO_WINDOW: &str =
    "Rusty Teams runs without a window, so nobody can confirm or see this there";

pub struct AgentHub {
    state: Mutex<HubState>,
    wake: Notify,
    proposal_permits: Arc<Semaphore>,
    /// Held while older messages load.
    older_loads: Arc<tokio::sync::Mutex<()>>,
    store: Arc<Store>,
    ui: UnboundedSender<UiEvent>,
    headless: std::sync::atomic::AtomicBool,
    sign_in_needed: std::sync::atomic::AtomicBool,
    /// Identifies this process's event sequence so cursors from an earlier run are detected.
    epoch: String,
    /// Whether the app read the chat list since it started and since the live updates last broke
    /// off. Before that it does not know what was written meanwhile.
    chat_list_read: tokio::sync::watch::Sender<bool>,
    started: Instant,
}

/// How long after the start somebody waits for the first chat list. Without a network it may never
/// come, and the stored messages must not be held back each time.
const FIRST_LIST_LIMIT: Duration = Duration::from_secs(30);

impl AgentHub {
    pub fn new(store: Arc<Store>, policy: AgentPolicy, ui: UnboundedSender<UiEvent>) -> Arc<Self> {
        Arc::new(AgentHub {
            state: Mutex::new(HubState {
                store: Some(store.clone()),
                policy,
                ..HubState::default()
            }),
            wake: Notify::new(),
            proposal_permits: Arc::new(Semaphore::new(PROPOSAL_PERMITS)),
            older_loads: Arc::default(),
            store,
            ui,
            headless: std::sync::atomic::AtomicBool::new(false),
            sign_in_needed: std::sync::atomic::AtomicBool::new(false),
            epoch: uuid::Uuid::new_v4().simple().to_string(),
            chat_list_read: tokio::sync::watch::Sender::new(false),
            started: Instant::now(),
        })
    }

    pub fn set_chat_list_read(&self, read: bool) {
        self.chat_list_read.send_replace(read);
    }

    /// Waits until the chat list was read. False when that takes longer than `limit`, does not work
    /// soon after the start, or Teams wants a new sign-in.
    pub(crate) async fn chat_list_ready(&self, limit: Duration) -> bool {
        if self.sign_in_needed() {
            return false;
        }
        let limit = limit.min(FIRST_LIST_LIMIT.saturating_sub(self.started.elapsed()));
        let mut read = self.chat_list_read.subscribe();
        let ready = tokio::time::timeout(limit, read.wait_for(|read| *read)).await;
        matches!(ready, Ok(Ok(_)))
    }

    pub fn set_headless(&self, headless: bool) {
        self.headless
            .store(headless, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn set_sign_in_needed(&self, needed: bool) {
        self.sign_in_needed
            .store(needed, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn sign_in_needed(&self) -> bool {
        self.sign_in_needed
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn is_headless(&self) -> bool {
        self.headless.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Keeps what a search found, so a message can name one of them by its address.
    pub(crate) fn found_gifs(&self, gifs: &[GifRecord]) {
        let known = &mut self.lock().found_gifs;
        if known.len() > MAX_FOUND_GIFS {
            known.clear();
        }
        known.extend(gifs.iter().map(|gif| (gif.url.clone(), gif.clone())));
    }

    pub(crate) fn found_gif(&self, url: &str) -> Option<GifRecord> {
        self.lock().found_gifs.get(url).cloned()
    }

    pub fn proposal_permits(&self) -> Arc<Semaphore> {
        self.proposal_permits.clone()
    }

    pub(crate) fn older_loads(&self) -> &Arc<tokio::sync::Mutex<()>> {
        &self.older_loads
    }

    /// The credential a run the app starts presents instead of the global token; it proves its session.
    pub fn session_token(&self, session_id: &str) -> String {
        let mut state = self.lock();
        if let Some(token) = state
            .session_tokens
            .iter()
            .find_map(|(token, session)| (session == session_id).then(|| token.clone()))
        {
            return token;
        }
        let token = crate::settings::random_token();
        state
            .session_tokens
            .insert(token.clone(), session_id.to_owned());
        token
    }

    /// A CLI that names its session itself keeps its credential under the new id.
    pub fn rename_session_tokens(&self, from: &str, to: &str) {
        for session in self.lock().session_tokens.values_mut() {
            if session == from {
                *session = to.to_owned();
            }
        }
    }

    pub fn revoke_session_token(&self, session_id: &str) {
        self.lock()
            .session_tokens
            .retain(|_, session| session != session_id);
    }

    pub fn clear_session_tokens(&self) {
        self.lock().session_tokens.clear();
    }

    pub(crate) fn authenticate_session(&self, presented: &str) -> Option<String> {
        self.lock()
            .session_tokens
            .iter()
            .find_map(|(token, session)| {
                bool::from(presented.as_bytes().ct_eq(token.as_bytes())).then(|| session.clone())
            })
    }

    /// The identity a granted window is bound to: a session rusty-teams started, else this connection.
    pub fn writer_identity(&self, session_id: Option<&str>, connection_id: &str) -> String {
        match session_id.filter(|session_id| self.lock().app_sessions.contains_key(*session_id)) {
            Some(session_id) => format!("session:{session_id}"),
            None => format!("connection:{connection_id}"),
        }
    }

    /// The sessions rusty-teams started, by session id.
    pub fn set_app_sessions(&self, sessions: HashMap<String, AppSession>) {
        self.lock().app_sessions = sessions;
    }

    /// Who a window granted on this draft belongs to; a draft restored after a restart keeps only its app session.
    pub fn grant_holder(&self, proposal: &Proposal) -> Option<String> {
        proposal.writer.clone().or_else(|| {
            let session_id = proposal.session_id.as_deref()?;
            self.lock()
                .app_sessions
                .contains_key(session_id)
                .then(|| format!("session:{session_id}"))
        })
    }

    pub fn app_session_agent(&self, session_id: &str) -> Option<String> {
        self.lock().app_sessions.get(session_id)?.agent.clone()
    }

    pub(crate) fn typed_draft_changed(&self) {
        let _ = self.ui.send(UiEvent::TypedDraftChanged);
    }

    pub fn schedule_wakeup(
        &self,
        session_id: &str,
        delay: Duration,
        prompt: &str,
        reason: &str,
    ) -> Result<Wakeup, String> {
        self.ensure_can_be_woken(session_id)?;
        let delay = delay.clamp(MIN_WAKEUP_DELAY, MAX_WAKEUP_DELAY);
        let wakeup = Wakeup {
            session_id: session_id.to_owned(),
            due_at: Utc::now() + chrono::Duration::from_std(delay).unwrap_or_default(),
            prompt: prompt.to_owned(),
            reason: reason.to_owned(),
        };
        let _ = self.ui.send(UiEvent::WakeupScheduled(wakeup.clone()));
        Ok(wakeup)
    }

    /// `unanswered_since`: the time of the user's message when it is the last one there.
    pub fn follow_up(
        &self,
        session_id: &str,
        conversation_id: &str,
        unanswered_since: Option<DateTime<Utc>>,
        after: Duration,
        prompt: &str,
    ) -> Result<FollowUp, String> {
        self.ensure_can_be_woken(session_id).map_err(|error| {
            error.replace("no wake-up was scheduled", "no follow-up was scheduled")
        })?;
        if !self.conversation_authorized(conversation_id) {
            return Err(
                "no follow-up was scheduled: this conversation is not one the agent may read"
                    .to_owned(),
            );
        }
        let after = after.clamp(MIN_WAKEUP_DELAY, MAX_WAKEUP_DELAY);
        let after_chrono = chrono::Duration::from_std(after).unwrap_or_default();
        let now = Utc::now();
        let base_at = unanswered_since.unwrap_or(now);
        // A chat that is silent for long already must not resume the session in the same breath.
        let due_at = (base_at + after_chrono)
            .max(now + chrono::Duration::from_std(MIN_WAKEUP_DELAY).unwrap_or_default());
        let follow_up = FollowUp {
            session_id: session_id.to_owned(),
            conversation_id: conversation_id.to_owned(),
            after_seconds: after.as_secs(),
            base_at,
            due_at,
            prompt: prompt.to_owned(),
        };
        let _ = self.ui.send(UiEvent::FollowUpScheduled(follow_up.clone()));
        Ok(follow_up)
    }

    fn ensure_can_be_woken(&self, session_id: &str) -> Result<(), String> {
        match self.lock().app_sessions.get(session_id) {
            None => Err(NOT_AN_APP_SESSION.to_owned()),
            Some(session) if !session.can_be_woken => Err(CANNOT_BE_WOKEN.to_owned()),
            Some(_) => Ok(()),
        }
    }

    pub fn set_policy(&self, mut policy: AgentPolicy) {
        policy.granted.clear();
        policy.copy_blocked.clear();
        self.lock().policy = policy;
    }

    /// The saved policy plus the conversations with a running write window.
    /// What the user set in Settings > MCP and CLI, without write windows; the one to show and to save.
    pub fn saved_policy(&self) -> AgentPolicy {
        self.lock().policy.clone()
    }

    pub fn policy(&self) -> AgentPolicy {
        effective_policy(&self.lock())
    }

    pub fn free_writing_grants(&self) -> Vec<(String, FreeWriting)> {
        let now = Utc::now();
        self.lock()
            .free_writing
            .iter()
            .filter(|(_, grant)| grant.until > now)
            .map(|(conversation_id, grant)| (conversation_id.clone(), grant.clone()))
            .collect()
    }

    fn save_free_writing(&self, state: &HubState) {
        let Ok(json) = serde_json::to_string(&state.free_writing) else {
            return;
        };
        if let Err(error) = self.store.set_meta(FREE_WRITING_KEY, &json) {
            eprintln!("mcp: could not store write windows: {error}");
        }
    }

    fn save_revisions(&self, state: &HubState) {
        let Ok(json) = serde_json::to_string(&state.revisions) else {
            return;
        };
        if let Err(error) = self.store.set_meta(REVISIONS_KEY, &json) {
            eprintln!("mcp: could not store requested changes: {error}");
        }
    }

    fn restore_revisions(&self, state: &mut HubState) {
        state.revisions = self
            .store
            .meta(REVISIONS_KEY)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        for revision in state
            .revisions
            .values()
            .filter(|revision| !revision.delivered)
        {
            let _ = self.ui.send(UiEvent::RevisionRequested(revision.clone()));
        }
    }

    fn save_outcomes(&self, state: &HubState) {
        let Ok(json) = serde_json::to_string(state.outcomes.unseen()) else {
            return;
        };
        if let Err(error) = self.store.set_meta(OUTCOMES_KEY, &json) {
            eprintln!("mcp: could not store unseen outcomes: {error}");
        }
    }

    fn restore_outcomes(&self, state: &mut HubState) {
        let unseen: Vec<UnseenOutcome> = self
            .store
            .meta(OUTCOMES_KEY)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        state.outcomes.restore(unseen);
    }

    fn restore_free_writing(&self, state: &mut HubState) {
        let now = Utc::now();
        let saved: HashMap<String, FreeWriting> = self
            .store
            .meta(FREE_WRITING_KEY)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        state.free_writing = saved
            .into_iter()
            .filter(|(_, grant)| grant.until > now && restorable(grant))
            .collect();
    }

    /// Until when one of these writers may write in the conversation without review.
    pub fn free_until_for(
        &self,
        conversation_id: &str,
        writers: &[String],
    ) -> Option<DateTime<Utc>> {
        self.free_writing(conversation_id)
            .filter(|grant| {
                grant
                    .holder
                    .as_ref()
                    .is_none_or(|holder| writers.contains(holder))
            })
            .map(|grant| grant.until)
    }

    pub fn free_writing(&self, conversation_id: &str) -> Option<FreeWriting> {
        self.lock()
            .free_writing
            .get(conversation_id)
            .filter(|grant| grant.until > Utc::now())
            .cloned()
    }

    pub fn grant_free_writing(
        &self,
        conversation_id: &str,
        until: DateTime<Utc>,
        holder: Option<String>,
        agent: Option<String>,
        from_user: bool,
    ) {
        let mut state = self.lock();
        state.free_writing.insert(
            conversation_id.to_owned(),
            FreeWriting {
                until,
                agent,
                holder,
                from_user,
            },
        );
        self.save_free_writing(&state);
        push_event(
            &mut state,
            EventKind::FreeWritingChanged {
                conversation_id: conversation_id.to_owned(),
                until: Some(until),
                closes_access: false,
            },
        );
        drop(state);
        self.wake.notify_waiters();
    }

    pub fn stop_free_writing(&self, conversation_id: &str) {
        let mut state = self.lock();
        let Some(removed) = state.free_writing.remove(conversation_id) else {
            return;
        };
        self.save_free_writing(&state);
        let closes_access =
            removed.from_user && !events_readable(&self.store, &state.policy, conversation_id);
        push_event(
            &mut state,
            EventKind::FreeWritingChanged {
                conversation_id: conversation_id.to_owned(),
                until: None,
                closes_access,
            },
        );
        drop(state);
        self.wake.notify_waiters();
    }

    pub fn needs_review(&self, conversation_id: &str, writer: Option<&str>) -> bool {
        needs_review(&self.lock(), conversation_id, writer)
    }

    pub fn pending_proposal(&self, conversation_id: &str) -> Option<Proposal> {
        self.lock().pending.get(conversation_id).cloned()
    }

    pub fn pending_reactions(&self, conversation_id: &str) -> Vec<ReactionProposal> {
        self.lock()
            .pending_reactions
            .values()
            .filter(|reaction| reaction.conversation_id == conversation_id)
            .cloned()
            .collect()
    }

    pub fn conversations_with_pending_reactions(&self) -> Vec<String> {
        let mut conversations: Vec<String> = self
            .lock()
            .pending_reactions
            .values()
            .map(|reaction| reaction.conversation_id.clone())
            .collect();
        conversations.sort();
        conversations.dedup();
        conversations
    }

    pub fn restore_pending(&self) -> store::Result<()> {
        self.store.sweep_agent_proposal_images()?;
        let records = self.store.pending_agent_proposals()?;
        let reactions = self.store.pending_agent_reactions()?;
        let meetings = self.store.agent_meetings()?;
        let mut state = self.lock();
        self.restore_free_writing(&mut state);
        self.restore_revisions(&mut state);
        self.restore_outcomes(&mut state);
        state.pending_meetings = meetings.into_iter().map(meeting_from_record).collect();
        if !state.pending_meetings.is_empty() {
            let _ = self.ui.send(UiEvent::MeetingProposalsChanged);
        }
        for record in records {
            let proposal = proposal_from_record(record);
            let _ = self.ui.send(UiEvent::ProposalChanged(proposal.clone()));
            state
                .pending
                .insert(proposal.conversation_id.clone(), proposal);
        }
        for record in reactions {
            let reaction = reaction_from_record(record);
            let _ = self
                .ui
                .send(UiEvent::ReactionProposalChanged(reaction.clone()));
            state
                .pending_reactions
                .insert(reaction_key(&reaction), reaction);
        }
        Ok(())
    }

    pub fn add_proposal(&self, new: NewProposal) -> Result<Proposal, String> {
        let mut proposal = Proposal {
            id: uuid::Uuid::new_v4().to_string(),
            conversation_id: new.conversation_id,
            reply_to_message_id: new.reply_to_message_id,
            subject: new.subject,
            text: new.text,
            send_at: new.send_at,
            forward: new.forward,
            messages: new.messages,
            importance: new.importance,
            gif: new.gif,
            mentions: new.mentions,
            images: new.images,
            files: new.files,
            free_writing_ask: new.free_writing_ask,
            agent: new.agent,
            writer: new.writer,
            session_id: new.session_id,
            created_at: now_millis(),
            direct: new.direct,
        };
        if proposal.direct {
            let state = self.lock();
            proposal.direct = proposal.may_skip_review(&state, &effective_policy(&state));
        }
        if !proposal.direct && self.is_headless() {
            return Err(NO_WINDOW.to_owned());
        }
        if is_uploading(&self.lock(), &proposal.conversation_id) {
            return Err(UPLOAD_RUNNING.to_owned());
        }
        self.store_proposal(&proposal)?;
        self.accept_stored(proposal)
    }

    /// Without the hub's lock, so that large files do not block the window while they are stored.
    fn store_proposal(&self, proposal: &Proposal) -> Result<(), String> {
        self.store
            .insert_agent_proposal(&AgentProposalRecord {
                id: proposal.id.clone(),
                conversation_id: proposal.conversation_id.clone(),
                reply_to_message_id: proposal.reply_to_message_id.clone(),
                subject: proposal.subject.clone(),
                text: proposal.text.clone(),
                send_at: proposal.send_at,
                forward: (proposal.forward.as_ref())
                    .map(|from| (from.conversation_id.clone(), from.message_id.clone())),
                messages: proposal.messages.clone(),
                importance: proposal.importance,
                gif: proposal.gif.clone(),
                mentions: proposal
                    .mentions
                    .iter()
                    .map(|mention| AgentProposalMention {
                        user_id: mention.user_id.clone(),
                        name: mention.name.clone(),
                    })
                    .collect(),
                images: proposal
                    .images
                    .iter()
                    .map(|image| AttachmentImage {
                        name: image.path.as_ref().unwrap_or(&image.name).clone(),
                        format: image.mime_type.clone(),
                        bytes: image.bytes.to_vec(),
                        width: None,
                        height: None,
                    })
                    .chain(proposal.files.iter().map(|file| AttachmentImage {
                        name: file.path.as_ref().unwrap_or(&file.name).clone(),
                        format: FILE_FORMAT.to_owned(),
                        bytes: file.bytes.to_vec(),
                        width: None,
                        height: None,
                    }))
                    .collect(),
                agent: proposal.agent.clone(),
                session_id: proposal.session_id.clone(),
                writer: proposal.writer.clone(),
                created_at: proposal.created_at,
                state: STORED_STATE.to_owned(),
                resolved_at: None,
            })
            .map_err(|error| error.to_string())
    }

    fn accept_stored(&self, mut proposal: Proposal) -> Result<Proposal, String> {
        let mut state = self.lock();
        // The user may have taken the right away while the draft was prepared and stored.
        proposal.direct = proposal.direct && self.may_write_directly(&state, &proposal);
        if is_uploading(&state, &proposal.conversation_id) {
            drop(state);
            // Only frees the space of its files. The next start does it when this fails.
            let _ = self.store.set_agent_proposal_state(
                &proposal.id,
                Outcome::Superseded.state(),
                Some(now_millis()),
            );
            return Err(UPLOAD_RUNNING.to_owned());
        }
        self.store
            .set_agent_proposal_state(&proposal.id, PENDING_STATE, None)
            .map_err(|error| error.to_string())?;
        let new_writer = scoped_writer(
            &state,
            proposal.writer.as_deref(),
            proposal.session_id.as_deref(),
        );
        let replaced = state
            .revisions
            .get(&proposal.conversation_id)
            .and_then(|revision| {
                let old_writer = scoped_writer(
                    &state,
                    revision.writer.as_deref(),
                    revision.session_id.as_deref(),
                )?;
                (Some(&old_writer) != new_writer.as_ref()).then(|| (revision.clone(), old_writer))
            });
        self.withdraw_revision(&mut state, &proposal.conversation_id);
        if let Some((revision, old_writer)) = replaced {
            push_event(
                &mut state,
                EventKind::ProposalResolved {
                    proposal_id: revision.proposal_id.clone(),
                    conversation_id: revision.conversation_id.clone(),
                    outcome: Outcome::Superseded,
                    feedback: None,
                },
            );
            let seq = state.last_seq;
            state.outcomes.record(UnseenOutcome {
                seq,
                proposal_id: revision.proposal_id,
                conversation_id: revision.conversation_id,
                kind: OutcomeKind::Message,
                outcome: Outcome::Superseded.state().to_owned(),
                feedback: None,
                writer: Some(old_writer),
                agent: revision.agent,
                session_id: revision.session_id,
            });
            self.save_outcomes(&state);
        }
        if let Some(previous) = state
            .pending
            .insert(proposal.conversation_id.clone(), proposal.clone())
        {
            let same_writer = scoped_writer(
                &state,
                previous.writer.as_deref(),
                previous.session_id.as_deref(),
            ) == new_writer;
            self.finish(
                &mut state,
                &previous,
                Outcome::Superseded,
                None,
                same_writer,
            );
        }
        if proposal.direct && (!proposal.files.is_empty() || proposal.goes_as_it_is()) {
            // From now on, not only once the app starts the upload.
            state
                .uploading
                .insert(proposal.conversation_id.clone(), proposal.id.clone());
        }
        let _ = self.ui.send(UiEvent::ProposalChanged(proposal.clone()));
        drop(state);
        self.wake.notify_waiters();
        Ok(proposal)
    }

    pub fn may_upload(&self, proposal: &Proposal, target: store::OutboxTarget) -> bool {
        may_upload(&self.lock(), proposal, target)
    }

    pub fn may_continue_direct(&self, proposal: &Proposal, target: store::OutboxTarget) -> bool {
        if !proposal.direct {
            return true;
        }
        let state = self.lock();
        let kind = match target {
            store::OutboxTarget::Flat => crate::ConversationKind::Chat,
            store::OutboxTarget::Thread | store::OutboxTarget::Post => {
                crate::ConversationKind::Channel
            }
        };
        let conversation_id = &proposal.conversation_id;
        let policy = effective_policy(&state);
        policy.can_write(kind, conversation_id) && proposal.may_skip_review(&state, &policy)
    }

    /// Lets go of a draft that goes out without a review, as sent. Checked under the lock that
    /// also holds the rights: false when they are gone meanwhile, the draft then waits for the
    /// user.
    pub fn take_direct(&self, proposal: &Proposal, target: store::OutboxTarget) -> bool {
        let mut state = self.lock();
        if !may_upload(&state, proposal, target) {
            drop(state);
            self.hold(&proposal.id);
            return false;
        }
        let conversation_id = proposal.conversation_id.clone();
        let Some(current) = state.pending.remove(&conversation_id) else {
            return false;
        };
        state.uploading.remove(&conversation_id);
        self.finish(&mut state, &current, Outcome::Sent, None, false);
        let _ = self.ui.send(UiEvent::ProposalRemoved { conversation_id });
        drop(state);
        self.wake.notify_waiters();
        true
    }

    fn may_write_directly(&self, state: &HubState, proposal: &Proposal) -> bool {
        let conversation_id = &proposal.conversation_id;
        let policy = effective_policy(state);
        let kind = crate::tools::conversation_kind(&self.store, conversation_id);
        let can_write = match kind.ok().flatten() {
            Some(kind) => policy.can_write(kind, conversation_id),
            None => [
                crate::ConversationKind::Chat,
                crate::ConversationKind::Channel,
            ]
            .into_iter()
            .any(|kind| policy.can_write(kind, conversation_id)),
        };
        can_write && proposal.may_skip_review(state, &policy)
    }

    /// Keeps the draft in place until `queue_uploaded` or `hold`: a message the user writes
    /// meanwhile does not make it stale, and the agent has to wait with the next one.
    pub fn begin_upload(&self, proposal: &Proposal) -> bool {
        let mut state = self.lock();
        let conversation_id = &proposal.conversation_id;
        let current = state
            .pending
            .get(conversation_id)
            .is_some_and(|current| current.id == proposal.id);
        if current {
            state
                .uploading
                .insert(conversation_id.clone(), proposal.id.clone());
        }
        current
    }

    /// The draft waits for the user: it cannot go out on its own or its upload failed.
    pub fn hold(&self, proposal_id: &str) {
        let mut state = self.lock();
        let Some(proposal) = state
            .pending
            .values_mut()
            .find(|proposal| proposal.id == proposal_id)
        else {
            return;
        };
        let was_direct = std::mem::take(&mut proposal.direct);
        let conversation_id = proposal.conversation_id.clone();
        let was_uploading =
            state.uploading.remove(&conversation_id).as_deref() == Some(proposal_id);
        if was_direct || was_uploading {
            push_event(
                &mut state,
                EventKind::ProposalHeld {
                    proposal_id: proposal_id.to_owned(),
                    conversation_id,
                },
            );
            drop(state);
            self.wake.notify_waiters();
        }
    }

    /// An upload may finish after the user discarded the draft.
    pub fn queue_uploaded(
        &self,
        proposal: &Proposal,
        record: &store::OutboxRecord,
    ) -> store::Result<bool> {
        let mut state = self.lock();
        let conversation_id = &record.conversation_id;
        if conversation_id != &proposal.conversation_id
            || !may_upload(&state, proposal, record.target)
            || !self.store.queue_agent_proposal(&proposal.id, record)?
        {
            return Ok(false);
        }
        let current = state.pending.remove(conversation_id);
        state.uploading.remove(conversation_id);
        // `queue_agent_proposal` stored the sent state with the outbox row.
        self.announce(
            &mut state,
            current.as_ref().unwrap_or(proposal),
            Outcome::Sent,
            None,
            false,
        );
        let _ = self.ui.send(UiEvent::ProposalRemoved {
            conversation_id: conversation_id.clone(),
        });
        drop(state);
        self.wake.notify_waiters();
        Ok(true)
    }

    /// Ties an accepted draft to its outbox row. Comes before the draft is resolved.
    pub fn expect_delivery(&self, proposal_id: &str, outbox_id: &str) {
        let mut state = self.lock();
        if state.deliveries.len() == DELIVERIES_KEPT {
            state.deliveries.pop_front();
        }
        state.deliveries.push_back(Delivery {
            proposal_id: proposal_id.to_owned(),
            outbox_id: outbox_id.to_owned(),
            local_attachments: None,
            result: None,
        });
    }

    /// Recent confirmed sends by path, with the writer identity used by write windows.
    pub fn recent_attachment_sends(&self) -> Vec<(String, Vec<String>)> {
        self.lock()
            .deliveries
            .iter()
            .rev()
            .filter(|delivery| matches!(delivery.result, Some(Ok(_))))
            .filter_map(|delivery| delivery.local_attachments.clone())
            .take(5)
            .collect()
    }

    /// Does nothing for a message that no draft was tied to.
    pub fn settle_delivery(&self, outbox_id: &str, result: DeliveryResult) {
        let mut state = self.lock();
        let Some(delivery) = state
            .deliveries
            .iter_mut()
            .rev()
            .find(|delivery| delivery.outbox_id == outbox_id)
        else {
            return;
        };
        // The original send and outbox recovery can finish in either order.
        if result.is_err() && matches!(delivery.result, Some(Ok(_))) {
            return;
        }
        delivery.result = Some(result);
        drop(state);
        self.wake.notify_waiters();
    }

    /// Waits until Teams took or refused the message of an accepted draft. None when that is
    /// still open after `timeout`, or nothing is known of the message.
    pub async fn delivery(&self, proposal_id: &str, timeout: Duration) -> Option<DeliveryResult> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.wake.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let known = self
                .lock()
                .deliveries
                .iter()
                .rev()
                .find(|delivery| delivery.proposal_id == proposal_id)
                .map(|delivery| delivery.result.clone())?;
            if known.is_some() {
                return known;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return None;
            }
        }
    }

    pub fn resolve(&self, proposal_id: &str, outcome: Outcome) -> bool {
        let mut state = self.lock();
        let Some(conversation_id) = state
            .pending
            .values()
            .find(|proposal| proposal.id == proposal_id)
            .map(|proposal| proposal.conversation_id.clone())
        else {
            return false;
        };
        let Some(proposal) = state.pending.remove(&conversation_id) else {
            return false;
        };
        self.finish(&mut state, &proposal, outcome, None, false);
        let _ = self.ui.send(UiEvent::ProposalRemoved { conversation_id });
        drop(state);
        self.wake.notify_waiters();
        true
    }

    /// Ends the pending draft and hands `feedback` to the agent that wrote it.
    pub fn request_revision(&self, proposal_id: &str, feedback: &str) -> Option<Revision> {
        let feedback = feedback.trim();
        if feedback.is_empty() {
            return None;
        }
        let mut state = self.lock();
        let conversation_id = state
            .pending
            .values()
            .find(|proposal| proposal.id == proposal_id)
            .map(|proposal| proposal.conversation_id.clone())?;
        let proposal = state.pending.remove(&conversation_id)?;
        self.finish(
            &mut state,
            &proposal,
            Outcome::RevisionRequested,
            Some(feedback.to_owned()),
            false,
        );
        let revision = Revision {
            proposal_id: proposal.id.clone(),
            conversation_id: conversation_id.clone(),
            original_text: proposal.text.clone(),
            mentions: proposal.mentions.clone(),
            files: proposal
                .files
                .iter()
                .map(|file| file.name.clone())
                .collect(),
            feedback: feedback.to_owned(),
            agent: proposal.agent.clone(),
            session_id: proposal.session_id.clone(),
            writer: scoped_writer(
                &state,
                proposal.writer.as_deref(),
                proposal.session_id.as_deref(),
            ),
            reply_to_message_id: proposal.reply_to_message_id.clone(),
            subject: proposal.subject.clone(),
            importance: proposal.importance.stored().map(str::to_owned),
            gif: proposal.gif.clone(),
            send_at: proposal.send_at,
            asked_at: now_millis(),
            delivered: false,
        };
        state
            .revisions
            .insert(conversation_id.clone(), revision.clone());
        self.save_revisions(&state);
        let _ = self.ui.send(UiEvent::ProposalRemoved { conversation_id });
        let _ = self.ui.send(UiEvent::RevisionRequested(revision.clone()));
        drop(state);
        self.wake.notify_waiters();
        Some(revision)
    }

    pub fn last_seq(&self) -> u64 {
        self.lock().last_seq
    }

    pub fn revision(&self, conversation_id: &str) -> Option<Revision> {
        self.lock().revisions.get(conversation_id).cloned()
    }

    /// The user discards the old draft while waiting; held feedback is then not sent either.
    pub fn dismiss_revision(&self, conversation_id: &str) {
        self.withdraw_revision(&mut self.lock(), conversation_id);
    }

    fn withdraw_revision(&self, state: &mut HubState, conversation_id: &str) {
        if let Some(revision) = state.revisions.remove(conversation_id) {
            state.events.retain(|event| !matches!(
                &event.kind,
                EventKind::ProposalResolved { proposal_id, outcome: Outcome::RevisionRequested, .. }
                    if proposal_id == &revision.proposal_id
            ));
            self.save_revisions(state);
            if state.outcomes.forget(&[revision.proposal_id.as_str()]) {
                self.save_outcomes(state);
            }
            if let Err(error) = self
                .store
                .forget_agent_proposal_images(&revision.proposal_id)
            {
                eprintln!("mcp: could not remove revision images: {error}");
            }
        }
    }

    pub fn mark_revision_delivered(&self, conversation_id: &str, proposal_id: &str) {
        let mut state = self.lock();
        let Some(revision) = state
            .revisions
            .get_mut(conversation_id)
            .filter(|revision| revision.proposal_id == proposal_id)
        else {
            return;
        };
        revision.delivered = true;
        self.save_revisions(&state);
        if state.outcomes.forget(&[proposal_id]) {
            self.save_outcomes(&state);
        }
        drop(state);
        let _ = self.ui.send(UiEvent::AgentListening {
            conversation_id: conversation_id.to_owned(),
        });
    }

    /// Whether the agent that wrote this draft will hear the feedback: a session rusty-teams resumes, or a connection that called in just now.
    pub fn revision_reaches_agent(&self, revision: &Revision) -> bool {
        revision.delivered || self.revision_deadline(revision).is_some()
    }

    pub fn revision_deadline(&self, revision: &Revision) -> Option<Instant> {
        if revision.delivered {
            return None;
        }
        let state = self.lock();
        let writer = scoped_writer(
            &state,
            revision.writer.as_deref(),
            revision.session_id.as_deref(),
        )?;
        state
            .outcomes
            .deadline(&writer)
            .filter(|deadline| *deadline > Instant::now())
    }

    /// Whether this writer polled or called in within the listening window.
    pub fn listening(&self, writer: &str) -> bool {
        self.lock().outcomes.listening(writer, Instant::now())
    }

    /// A poll proves the connection is still listening, even when nothing is delivered.
    pub fn note_poll(&self, writers: &[String]) {
        // Only the in-memory listening time changes, so this needs no store write.
        self.lock().outcomes.touch(writers, Instant::now());
    }

    /// Marks the poll-delivered proposal outcomes as seen, the same as the legacy tool response
    /// does, so a poll-only client neither repeats the work nor lets another writer take over.
    pub fn poll_delivered(&self, proposal_ids: &[&str], writers: &[String]) {
        self.forget_outcomes(proposal_ids, writers);
    }

    /// The writer a revision belongs to, also for one saved before writers were stored.
    pub fn revision_writer(&self, revision: &Revision) -> Option<String> {
        scoped_writer(
            &self.lock(),
            revision.writer.as_deref(),
            revision.session_id.as_deref(),
        )
    }

    /// Notes that these writers called in, and hands them what became of their earlier writes.
    pub fn take_outcomes(&self, writers: &[String]) -> Vec<UnseenOutcome> {
        self.take_readable_outcomes(writers, |_, _| true)
    }

    /// As `take_outcomes`, but only those `readable` lets through, by the actual kind of their conversation.
    pub fn take_readable_outcomes(
        &self,
        writers: &[String],
        readable: impl Fn(&AgentPolicy, &UnseenOutcome) -> bool,
    ) -> Vec<UnseenOutcome> {
        let mut state = self.lock();
        let now = Instant::now();
        let mut woke: Vec<String> = state
            .revisions
            .values()
            .filter(|revision| {
                revision
                    .writer
                    .as_ref()
                    .is_some_and(|writer| writers.contains(writer))
                    && !state
                        .outcomes
                        .listening(revision.writer.as_deref().unwrap_or_default(), now)
            })
            .map(|revision| revision.conversation_id.clone())
            .collect();
        state.outcomes.touch(writers, now);
        let policy = effective_policy(&state);
        let visible = state.outcomes.take(writers, |outcome| {
            policy.enabled
                && policy.can_read_any_kind(&outcome.conversation_id)
                && readable(&policy, outcome)
        });
        if !visible.is_empty() {
            self.save_outcomes(&state);
        }
        let mut delivered = false;
        for outcome in &visible {
            if let Some(revision) =
                state
                    .revisions
                    .get_mut(&outcome.conversation_id)
                    .filter(|revision| {
                        revision.proposal_id == outcome.proposal_id && !revision.delivered
                    })
            {
                revision.delivered = true;
                delivered = true;
                woke.push(outcome.conversation_id.clone());
            }
        }
        if delivered {
            self.save_revisions(&state);
        }
        drop(state);
        for conversation_id in woke {
            let _ = self.ui.send(UiEvent::AgentListening { conversation_id });
        }
        visible
    }

    /// Drops unseen outcomes without marking a waiting revision delivered. Used when a
    /// resumed app session already received the feedback in its prompt.
    pub fn forget_unseen_outcomes(&self, proposal_ids: &[&str], writers: &[String]) {
        let mut state = self.lock();
        if state.outcomes.forget_seen(proposal_ids, writers) {
            self.save_outcomes(&state);
        }
    }

    /// Outcomes the agent already read as events need not reach it again.
    pub fn forget_outcomes(&self, proposal_ids: &[&str], writers: &[String]) {
        let mut state = self.lock();
        if state.outcomes.forget_seen(proposal_ids, writers) {
            self.save_outcomes(&state);
        }
        let mut delivered = Vec::new();
        for revision in state.revisions.values_mut() {
            if !revision.delivered
                && proposal_ids.contains(&revision.proposal_id.as_str())
                && revision
                    .writer
                    .as_ref()
                    .is_some_and(|writer| writers.contains(writer))
            {
                revision.delivered = true;
                delivered.push(revision.conversation_id.clone());
            }
        }
        if !delivered.is_empty() {
            self.save_revisions(&state);
        }
        drop(state);
        for conversation_id in delivered {
            let _ = self.ui.send(UiEvent::AgentListening { conversation_id });
        }
    }

    pub fn add_reaction_proposal(
        &self,
        new: NewReactionProposal,
    ) -> Result<ReactionProposal, String> {
        let direct = new.direct && !self.needs_review(&new.conversation_id, new.writer.as_deref());
        if !direct && self.is_headless() {
            return Err(NO_WINDOW.to_owned());
        }
        let reaction = ReactionProposal {
            id: uuid::Uuid::new_v4().to_string(),
            conversation_id: new.conversation_id,
            message_id: new.message_id,
            action: new.action,
            agent: new.agent,
            writer: new.writer,
            session_id: new.session_id,
            created_at: now_millis(),
            direct,
        };
        let mut state = self.lock();
        let key = reaction_key(&reaction);
        let replaced = state
            .pending_reactions
            .get(&key)
            .map(|previous| previous.id.as_str());
        if replaced.is_some_and(|id| state.executing_reactions.contains(id)) {
            return Err("a message change is already in progress; wait for its result".to_owned());
        }
        self.store
            .replace_agent_reaction(
                &AgentReactionRecord {
                    id: reaction.id.clone(),
                    conversation_id: reaction.conversation_id.clone(),
                    message_id: reaction.message_id.clone(),
                    emoji: reaction.action.emoji().to_owned(),
                    agent: reaction.agent.clone(),
                    session_id: reaction.session_id.clone(),
                    writer: reaction.writer.clone(),
                    created_at: reaction.created_at,
                    state: PENDING_STATE.to_owned(),
                    resolved_at: None,
                    action: reaction.action.name().to_owned(),
                    text: match &reaction.action {
                        MessageAction::Edit { text, .. } => Some(text.clone()),
                        _ => None,
                    },
                    mentions: match &reaction.action {
                        MessageAction::Edit { mentions, .. } => mentions
                            .iter()
                            .map(|mention| AgentProposalMention {
                                user_id: mention.user_id.clone(),
                                name: mention.name.clone(),
                            })
                            .collect(),
                        _ => Vec::new(),
                    },
                },
                replaced,
            )
            .map_err(|error| error.to_string())?;
        if let Some(previous) = state.pending_reactions.insert(key, reaction.clone()) {
            let same_writer = scoped_writer(
                &state,
                previous.writer.as_deref(),
                previous.session_id.as_deref(),
            ) == scoped_writer(
                &state,
                reaction.writer.as_deref(),
                reaction.session_id.as_deref(),
            );
            self.finish_reaction(
                &mut state,
                &previous,
                ReactionOutcome::Superseded,
                same_writer,
            );
        }
        let _ = self
            .ui
            .send(UiEvent::ReactionProposalChanged(reaction.clone()));
        drop(state);
        self.wake.notify_waiters();
        Ok(reaction)
    }

    pub fn begin_reaction_execution(&self, reaction_id: &str) -> bool {
        let mut state = self.lock();
        state
            .pending_reactions
            .values()
            .any(|reaction| reaction.id == reaction_id)
            && state.executing_reactions.insert(reaction_id.to_owned())
    }

    pub fn begin_direct_reaction_execution(&self, reaction_id: &str) -> bool {
        let mut state = self.lock();
        let Some((key, reaction)) = state
            .pending_reactions
            .iter()
            .find(|(_, reaction)| reaction.id == reaction_id && reaction.direct)
        else {
            return false;
        };
        if state.executing_reactions.contains(reaction_id) {
            return false;
        }
        let can_write = crate::tools::conversation_kind(&self.store, &reaction.conversation_id)
            .ok()
            .flatten()
            .is_some_and(|kind| {
                effective_policy(&state).can_write(kind, &reaction.conversation_id)
            });
        if !can_write
            || needs_review(
                &state,
                &reaction.conversation_id,
                reaction.writer.as_deref(),
            )
        {
            let key = key.clone();
            if let Some(reaction) = state.pending_reactions.get_mut(&key) {
                reaction.direct = false;
                let _ = self
                    .ui
                    .send(UiEvent::ReactionProposalChanged(reaction.clone()));
            }
            return false;
        }
        state.executing_reactions.insert(reaction_id.to_owned())
    }

    pub fn release_reaction_execution(&self, reaction_id: &str) {
        self.lock().executing_reactions.remove(reaction_id);
    }

    pub fn reaction_is_executing(&self, reaction_id: &str) -> bool {
        self.lock().executing_reactions.contains(reaction_id)
    }

    pub fn resolve_reaction(&self, reaction_id: &str, outcome: ReactionOutcome) -> bool {
        let mut state = self.lock();
        let Some(key) = state
            .pending_reactions
            .iter()
            .find(|(_, reaction)| reaction.id == reaction_id)
            .map(|(key, _)| key.clone())
        else {
            return false;
        };
        if state.executing_reactions.contains(reaction_id) && outcome != ReactionOutcome::Accepted {
            return false;
        }
        let stored =
            self.store
                .set_agent_reaction_state(reaction_id, outcome.state(), Some(now_millis()));
        if !matches!(stored, Ok(true)) {
            state.executing_reactions.remove(reaction_id);
            if let Some(reaction) = state.pending_reactions.get_mut(&key) {
                reaction.direct = false;
                let _ = self
                    .ui
                    .send(UiEvent::ReactionProposalChanged(reaction.clone()));
            }
            return false;
        }
        state.executing_reactions.remove(reaction_id);
        let reaction = state
            .pending_reactions
            .remove(&key)
            .expect("proposal exists while locked");
        self.finish_reaction(&mut state, &reaction, outcome, false);
        let _ = self.ui.send(UiEvent::ReactionProposalRemoved {
            conversation_id: reaction.conversation_id,
            message_id: reaction.message_id,
        });
        drop(state);
        self.wake.notify_waiters();
        true
    }

    pub fn reaction_changed(
        &self,
        conversation_id: &str,
        message_id: &str,
        reactions: Vec<ReactionInfo>,
    ) {
        self.push(EventKind::ReactionChanged {
            conversation_id: conversation_id.to_owned(),
            message_id: message_id.to_owned(),
            reactions,
        });
    }

    pub fn push_caption(&self, conversation_id: &str, caption_id: &str, speaker: &str, text: &str) {
        self.push_call_caption(conversation_id, 0, caption_id, speaker, text);
    }

    pub fn push_call_caption(
        &self,
        conversation_id: &str,
        call_id: u64,
        caption_id: &str,
        speaker: &str,
        text: &str,
    ) {
        let mut state = self.lock();
        let lines = state
            .captions
            .entry(conversation_id.to_owned())
            .or_default();
        let line = CaptionLine {
            caption_id: caption_id.to_owned(),
            speaker: speaker.to_owned(),
            text: text.to_owned(),
            at: now_millis(),
        };
        match lines.back_mut() {
            Some((owner, last)) if *owner == call_id && last.caption_id == caption_id => {
                *last = line
            }
            _ => lines.push_back((call_id, line)),
        }
        if lines.len() > CAPTION_CAPACITY {
            lines.pop_front();
        }
    }

    pub fn live_captions(&self, conversation_id: &str) -> Vec<CaptionLine> {
        self.lock()
            .captions
            .get(conversation_id)
            .map(|lines| lines.iter().map(|(_, line)| line.clone()).collect())
            .unwrap_or_default()
    }

    pub fn clear_call_captions(&self, conversation_id: &str, call_id: u64) {
        let mut state = self.lock();
        if let Some(lines) = state.captions.get_mut(conversation_id) {
            lines.retain(|(owner, _)| *owner != call_id);
            if lines.is_empty() {
                state.captions.remove(conversation_id);
            }
        }
    }

    pub fn clear_captions(&self, conversation_id: &str) {
        self.lock().captions.remove(conversation_id);
    }

    pub fn connection_changed(&self, state: LiveConnection) {
        self.push(EventKind::ConnectionChanged { state });
    }

    pub fn user_typing(&self, conversation_id: &str) {
        self.push(EventKind::UserTyping {
            conversation_id: conversation_id.to_owned(),
        });
    }

    pub fn user_sent(&self, conversation_id: &str) {
        self.push(EventKind::UserSent {
            conversation_id: conversation_id.to_owned(),
        });
        self.stale_pending(conversation_id);
    }

    pub fn message_arrived(
        &self,
        conversation_id: &str,
        message_id: &str,
        sender_is_me: bool,
        created_at: DateTime<Utc>,
        sender: Option<String>,
        preview: &str,
    ) {
        let _ = self.ui.send(UiEvent::MessageArrived {
            conversation_id: conversation_id.to_owned(),
            sender_is_me,
            created_at,
        });
        if sender_is_me {
            let answers_pending = self
                .pending_proposal(conversation_id)
                .is_some_and(|proposal| created_at >= proposal.created_at);
            if answers_pending {
                self.stale_pending(conversation_id);
            }
            self.push_at(
                EventKind::OwnMessage {
                    conversation_id: conversation_id.to_owned(),
                    message_id: message_id.to_owned(),
                    sender,
                    preview: preview.to_owned(),
                },
                created_at,
            );
            return;
        }
        self.push_at(
            EventKind::NewMessage {
                conversation_id: conversation_id.to_owned(),
                message_id: message_id.to_owned(),
                sender,
                preview: preview.to_owned(),
            },
            created_at,
        );
    }

    /// The latest sequence number, used as the cursor for "start from now".
    pub fn events_cursor(&self) -> u64 {
        self.lock().last_seq
    }

    /// Identifies this process's event sequence; cursors carry it to detect restarts.
    pub fn events_epoch(&self) -> &str {
        &self.epoch
    }

    /// Whether events after `since` are gone, or it is no position of this process at all.
    pub(crate) fn events_gone(&self, since: u64) -> bool {
        let state = self.lock();
        let oldest = state.events.front();
        since > state.last_seq || oldest.is_some_and(|first| first.seq > since.saturating_add(1))
    }

    /// Events after `since` with their strict visibility, plus whether the ring buffer had
    /// already dropped events the caller asked for. Events with a failed lookup are returned as
    /// `Unknown` so the subscription can decide whether they are in scope. `writers` narrows
    /// revision feedback to the connection it was addressed to, as the wait tool does.
    pub(crate) fn events_since(
        &self,
        since: u64,
        writers: Option<&[String]>,
    ) -> (Vec<ScannedEvent>, bool) {
        let state = self.lock();
        let policy = effective_policy(&state);
        let dropped = state
            .events
            .front()
            .is_some_and(|first| first.seq > since.saturating_add(1));
        let events = state
            .events
            .iter()
            .filter(|event| event.seq > since)
            .map(|event| ScannedEvent {
                event: event.clone(),
                // Feedback addressed to another writer is hidden, not skipped: the scan must
                // still move past it or an empty poll would report truncation forever.
                visibility: if !revision_addressed_to(event, &state, writers) {
                    EventVisibility::Hidden
                } else {
                    match event.kind.visible_to_events(&self.store, &policy) {
                        Ok(true) => EventVisibility::Visible,
                        Ok(false) => EventVisibility::Hidden,
                        Err(()) => EventVisibility::Unknown,
                    }
                },
            })
            .collect();
        (events, dropped)
    }

    /// Whether the current policy allows subscribing to events, optionally narrowed to one chat.
    pub fn events_authorized(&self, conversation_id: Option<&str>, meeting_events: bool) -> bool {
        let state = self.lock();
        let policy = effective_policy(&state);
        if meeting_events {
            return policy.can_organize_meetings();
        }
        conversation_id.map_or(policy.enabled, |id| {
            conversation_readable(&self.store, &policy, id)
        })
    }

    /// Whether one conversation is readable under the current policy.
    pub fn conversation_authorized(&self, conversation_id: &str) -> bool {
        self.conversation_access(conversation_id).unwrap_or(false)
    }

    /// Fallible readability check for event polling: a lookup failure is distinct from a denial.
    pub(crate) fn conversation_access(&self, conversation_id: &str) -> Result<bool, ()> {
        conversation_access(
            &self.store,
            &effective_policy(&self.lock()),
            conversation_id,
        )
    }

    /// Events of every type.
    pub async fn wait_events(&self, since: Option<u64>, timeout: Duration) -> (Vec<Event>, u64) {
        self.wait_events_scoped(since, timeout, Duration::ZERO, None, None)
            .await
    }

    /// Like `wait_events`, only for these types.
    pub async fn wait_events_of(
        &self,
        since: Option<u64>,
        timeout: Duration,
        types: &[EventName],
    ) -> (Vec<Event>, u64) {
        self.wait_events_scoped(since, timeout, Duration::ZERO, None, Some(types))
            .await
    }

    pub async fn wait_events_for(
        &self,
        since: Option<u64>,
        timeout: Duration,
        writers: &[String],
    ) -> (Vec<Event>, u64) {
        self.wait_events_scoped(since, timeout, Duration::ZERO, Some(writers), None)
            .await
    }

    pub async fn wait_events_quiet_for(
        &self,
        since: Option<u64>,
        timeout: Duration,
        quiet: Duration,
        writers: &[String],
        types: &[EventName],
    ) -> (Vec<Event>, u64) {
        self.wait_events_scoped(since, timeout, quiet, Some(writers), Some(types))
            .await
    }

    async fn wait_events_scoped(
        &self,
        since: Option<u64>,
        timeout: Duration,
        quiet: Duration,
        writers: Option<&[String]>,
        types: Option<&[EventName]>,
    ) -> (Vec<Event>, u64) {
        let deadline = tokio::time::Instant::now() + timeout;
        let last_seq = self.lock().last_seq;
        let mut cursor = match since {
            Some(cursor) if cursor <= last_seq => cursor,
            Some(_) => 0,
            None => last_seq,
        };
        loop {
            let notified = self.wake.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let (events, next, quiet_base) =
                self.events_for_wait(cursor, writers, types, !quiet.is_zero());
            if events.is_empty() {
                cursor = next;
                if tokio::time::timeout_at(deadline, notified).await.is_err() {
                    return (Vec::new(), cursor);
                }
                continue;
            }
            let Some(quiet_base) = quiet_base else {
                return (events, next);
            };
            let now = tokio::time::Instant::now();
            let Some(quiet_until) = quiet_base.checked_add(quiet) else {
                return if now >= deadline {
                    (Vec::new(), cursor)
                } else {
                    let _ = tokio::time::timeout_at(deadline, notified).await;
                    continue;
                };
            };
            if now >= quiet_until {
                return (events, next);
            }
            // Checked after `quiet_until` so a zero-timeout poll (used when unseen outcomes are
            // ready) still returns non-deferring or already-quiet events, and otherwise keeps
            // `cursor` unchanged so held events are not skipped.
            if now >= deadline {
                return (Vec::new(), cursor);
            }
            let wake_at = deadline.min(quiet_until);
            if tokio::time::timeout_at(wake_at, notified).await.is_err() && quiet_until > deadline {
                return (Vec::new(), cursor);
            }
        }
    }

    pub fn propose_meeting(
        &self,
        draft: MeetingDraft,
        agent: Option<String>,
        session_id: Option<String>,
    ) -> Result<MeetingProposal, String> {
        if self.is_headless() {
            return Err(NO_WINDOW.to_owned());
        }
        let mut state = self.lock();
        if state.pending_meetings.len() >= MAX_PENDING_MEETINGS {
            return Err(format!(
                "{MAX_PENDING_MEETINGS} meetings already wait for the user's review; wait for meeting_resolved"
            ));
        }
        let proposal = MeetingProposal {
            id: uuid::Uuid::new_v4().to_string(),
            draft,
            agent,
            session_id,
            created_at: Utc::now(),
        };
        self.store
            .insert_agent_meeting(&meeting_record(&proposal))
            .map_err(|error| error.to_string())?;
        state.pending_meetings.push(proposal.clone());
        drop(state);
        let _ = self.ui.send(UiEvent::MeetingProposalsChanged);
        Ok(proposal)
    }

    /// Hands a filled-in new chat to the app, which answers whether it opened it. Returns the
    /// draft's id with the answer to come, or None when the app is not listening.
    pub fn draft_new_chat(
        &self,
        mut draft: NewChatDraft,
    ) -> Option<(String, oneshot::Receiver<Result<(), String>>)> {
        if self.is_headless() {
            return None;
        }
        draft.id = uuid::Uuid::new_v4().simple().to_string();
        let (sender, receiver) = oneshot::channel();
        let id = draft.id.clone();
        self.lock().new_chat_answers.insert(id.clone(), sender);
        if self.ui.send(UiEvent::NewChatDrafted(draft)).is_err() {
            self.lock().new_chat_answers.remove(&id);
            return None;
        }
        Some((id, receiver))
    }

    /// Whether the agent still waits for an answer: it was told that a late draft was not shown.
    pub fn new_chat_waits(&self, id: &str) -> bool {
        self.lock().new_chat_answers.contains_key(id)
    }

    /// The app offered a draft to the user, or says why it did not.
    pub fn new_chat_answered(&self, id: &str, answer: Result<(), String>) {
        let sender = self.lock().new_chat_answers.remove(id);
        if let Some(sender) = sender {
            sender.send(answer).ok();
        }
    }

    /// Forgets a draft whose caller stopped waiting.
    pub(crate) fn forget_new_chat(&self, id: &str) {
        self.lock().new_chat_answers.remove(id);
    }

    pub(crate) async fn ask_app(&self, request: AppRequest) -> AppAnswer {
        let (sender, answer) = oneshot::channel();
        let id = {
            let mut state = self.lock();
            state.app_asked += 1;
            let id = state.app_asked;
            state.app_answers.insert(id, sender);
            id
        };
        let _ = self.ui.send(UiEvent::AppAsked { id, request });
        let answer = tokio::time::timeout(APP_ANSWER, answer).await;
        self.lock().app_answers.remove(&id);
        match answer {
            Ok(Ok(answer)) => answer,
            _ => Err("rusty-teams did not answer".to_owned()),
        }
    }

    pub fn app_answered(&self, id: u64, answer: AppAnswer) {
        if let Some(sender) = self.lock().app_answers.remove(&id) {
            sender.send(answer).ok();
        }
    }

    pub fn propose_change(
        &self,
        conversation_id: String,
        change: ReviewedChange,
        agent: Option<String>,
    ) -> Result<ChangeProposal, String> {
        if self.is_headless() {
            return Err(NO_WINDOW.to_owned());
        }
        let mut state = self.lock();
        if state.pending_changes.len() >= MAX_PENDING_CHANGES {
            return Err(format!(
                "{MAX_PENDING_CHANGES} changes already wait for the user's review"
            ));
        }
        let proposal = ChangeProposal {
            id: uuid::Uuid::new_v4().to_string(),
            conversation_id,
            change,
            agent,
            created_at: Utc::now(),
        };
        state.pending_changes.push(proposal.clone());
        drop(state);
        let _ = self.ui.send(UiEvent::ChangeProposalsChanged);
        Ok(proposal)
    }

    pub fn pending_changes(&self) -> Vec<ChangeProposal> {
        self.lock().pending_changes.clone()
    }

    /// Only once per proposal, so two clicks do not run it twice.
    pub fn take_change(&self, proposal_id: &str) -> Option<ChangeProposal> {
        let mut state = self.lock();
        let index = state
            .pending_changes
            .iter()
            .position(|proposal| proposal.id == proposal_id)?;
        let proposal = state.pending_changes.remove(index);
        drop(state);
        let _ = self.ui.send(UiEvent::ChangeProposalsChanged);
        Some(proposal)
    }

    /// Tells whoever asked for the change what became of it, after `take_change`.
    pub fn resolve_change(
        &self,
        proposal_id: &str,
        outcome: ChangeOutcome,
        feedback: Option<String>,
    ) {
        push_event(
            &mut self.lock(),
            EventKind::ChangeResolved {
                proposal_id: proposal_id.to_owned(),
                outcome,
                feedback,
            },
        );
        self.wake.notify_waiters();
    }

    /// Marks any pending card about a call whose `call_id` no longer matches `active_call_id`,
    /// or about a ring whose `ring_id` no longer matches `ringing_id`, as stale so they
    /// cannot act on another call.
    pub fn expire_stale_call_changes(&self, active_call_id: Option<u64>, ringing_id: Option<u64>) {
        self.expire_call_changes(Some(active_call_id), ringing_id, None);
    }

    /// Only this card, when its ring no longer rings. A snapshot taken for one
    /// command must not expire another command's card for a newer ring.
    pub fn expire_ring_change(&self, proposal_id: &str, ringing_id: Option<u64>) {
        self.expire_call_changes(None, ringing_id, Some(proposal_id));
    }

    fn expire_call_changes(
        &self,
        active_call_id: Option<Option<u64>>,
        ringing_id: Option<u64>,
        only_proposal: Option<&str>,
    ) {
        let mut expired = Vec::new();
        {
            let mut state = self.lock();
            let mut i = 0;
            while i < state.pending_changes.len() {
                let stale = matches!(
                    &state.pending_changes[i].change,
                    ReviewedChange::CallParticipants { call_id, .. }
                        | ReviewedChange::CallShare { call_id, .. }
                        | ReviewedChange::CallTransfer { call_id, .. }
                        | ReviewedChange::CallReact { call_id, .. }
                        | ReviewedChange::CallSet { call_id, .. }
                        | ReviewedChange::CallEnd { call_id, .. }
                        if active_call_id.is_some_and(|active| Some(*call_id) != active)
                ) || matches!(
                    &state.pending_changes[i].change,
                    ReviewedChange::CallAccept { ring_id, .. } if Some(*ring_id) != ringing_id
                );
                let stale = stale
                    && only_proposal
                        .is_none_or(|proposal_id| state.pending_changes[i].id == proposal_id);
                if stale {
                    expired.push(state.pending_changes.remove(i).id);
                } else {
                    i += 1;
                }
            }
            for proposal_id in &expired {
                push_event(
                    &mut state,
                    EventKind::ChangeResolved {
                        proposal_id: proposal_id.clone(),
                        outcome: ChangeOutcome::Stale,
                        feedback: Some("the call ended or changed".to_owned()),
                    },
                );
            }
        }
        if !expired.is_empty() {
            let _ = self.ui.send(UiEvent::ChangeProposalsChanged);
            self.wake.notify_waiters();
        }
    }

    pub fn pending_meetings(&self) -> Vec<MeetingProposal> {
        self.lock().pending_meetings.clone()
    }

    pub fn take_meeting(&self, proposal_id: &str) -> Option<MeetingProposal> {
        let mut state = self.lock();
        let index = state
            .pending_meetings
            .iter()
            .position(|proposal| proposal.id == proposal_id)?;
        Some(state.pending_meetings.remove(index))
    }

    pub fn resolve_meeting(
        &self,
        proposal_id: &str,
        outcome: MeetingOutcome,
        join_url: Option<String>,
    ) {
        {
            let mut state = self.lock();
            state
                .pending_meetings
                .retain(|proposal| proposal.id != proposal_id);
            let _ = self.store.delete_agent_meeting(proposal_id);
            push_event(
                &mut state,
                EventKind::MeetingResolved {
                    proposal_id: proposal_id.to_owned(),
                    outcome,
                    join_url,
                },
            );
        }
        self.wake.notify_waiters();
        let _ = self.ui.send(UiEvent::MeetingProposalsChanged);
    }

    fn events_for_wait(
        &self,
        cursor: u64,
        writers: Option<&[String]>,
        types: Option<&[EventName]>,
        compute_quiet: bool,
    ) -> (Vec<Event>, u64, Option<tokio::time::Instant>) {
        let state = self.lock();
        let policy = effective_policy(&state);
        let events: Vec<Event> = state
            .events
            .iter()
            .filter(|event| event.seq > cursor)
            .filter(|event| types.is_none_or(|types| types.contains(&event.kind.name())))
            .filter(|event| event.kind.visible(&self.store, &policy))
            .filter(|event| revision_addressed_to(event, &state, writers))
            .cloned()
            .collect();
        let quiet_base = if compute_quiet
            && !events.is_empty()
            && events.iter().all(|event| event.kind.defers_for_quiet())
        {
            earliest_conversation_quiet_base(&events)
        } else {
            None
        };
        (events, state.last_seq.max(cursor), quiet_base)
    }

    #[cfg(test)]
    fn events_after(&self, cursor: u64, writers: Option<&[String]>) -> (Vec<Event>, u64) {
        let (events, next, _) = self.events_for_wait(cursor, writers, None, false);
        (events, next)
    }

    fn stale_pending(&self, conversation_id: &str) {
        let mut state = self.lock();
        if is_uploading(&state, conversation_id) {
            return;
        }
        let Some(proposal) = state.pending.remove(conversation_id) else {
            return;
        };
        self.finish(&mut state, &proposal, Outcome::Stale, None, false);
        let _ = self.ui.send(UiEvent::ProposalStale(proposal));
        drop(state);
        self.wake.notify_waiters();
    }

    fn finish_reaction(
        &self,
        state: &mut HubState,
        reaction: &ReactionProposal,
        outcome: ReactionOutcome,
        suppress_outcome: bool,
    ) {
        let (proposal_id, conversation_id, message_id) = (
            reaction.id.clone(),
            reaction.conversation_id.clone(),
            reaction.message_id.clone(),
        );
        let event = match reaction.action {
            MessageAction::React { .. } => EventKind::ReactionResolved {
                proposal_id,
                conversation_id,
                message_id,
                outcome,
            },
            _ => EventKind::MessageChangeResolved {
                proposal_id,
                conversation_id,
                message_id,
                action: reaction.action.name(),
                outcome,
            },
        };
        push_event(state, event);
        let writer = scoped_writer(
            state,
            reaction.writer.as_deref(),
            reaction.session_id.as_deref(),
        );
        if reaction.direct || suppress_outcome || writer.is_none() {
            return;
        }
        let message_id = reaction.message_id.clone();
        let kind = match reaction.action {
            MessageAction::React { .. } => OutcomeKind::Reaction { message_id },
            _ => OutcomeKind::MessageChange {
                message_id,
                action: reaction.action.name().to_owned(),
            },
        };
        state.outcomes.record(UnseenOutcome {
            seq: state.last_seq,
            proposal_id: reaction.id.clone(),
            conversation_id: reaction.conversation_id.clone(),
            kind,
            outcome: outcome.state().to_owned(),
            feedback: None,
            writer,
            agent: reaction.agent.clone(),
            session_id: reaction.session_id.clone(),
        });
        self.save_outcomes(state);
    }

    fn finish(
        &self,
        state: &mut HubState,
        proposal: &Proposal,
        outcome: Outcome,
        feedback: Option<String>,
        suppress_outcome: bool,
    ) {
        if let Err(error) =
            self.store
                .set_agent_proposal_state(&proposal.id, outcome.state(), Some(now_millis()))
        {
            eprintln!("mcp: could not store proposal state: {error}");
        }
        self.announce(state, proposal, outcome, feedback, suppress_outcome);
    }

    pub fn report_message_batch(
        &self,
        proposal_id: &str,
        conversation_id: &str,
        sent: Vec<String>,
        held: Vec<String>,
        reason: Option<String>,
    ) {
        let mut state = self.lock();
        push_event(
            &mut state,
            EventKind::MessageBatch {
                proposal_id: proposal_id.to_owned(),
                conversation_id: conversation_id.to_owned(),
                sent,
                held,
                reason,
            },
        );
        drop(state);
        self.wake.notify_waiters();
    }

    /// Tells the agent what became of the draft, without storing its state.
    fn announce(
        &self,
        state: &mut HubState,
        proposal: &Proposal,
        outcome: Outcome,
        feedback: Option<String>,
        suppress_outcome: bool,
    ) {
        if proposal.direct
            && outcome == Outcome::Sent
            && let Some(writer) = &proposal.writer
            && let Some(delivery) = state
                .deliveries
                .iter_mut()
                .rev()
                .find(|d| d.proposal_id == proposal.id)
        {
            let paths: Vec<_> = proposal.local_paths().map(str::to_owned).collect();
            if !paths.is_empty() {
                delivery.local_attachments = Some((writer.clone(), paths));
            }
        }
        push_event(
            state,
            EventKind::ProposalResolved {
                proposal_id: proposal.id.clone(),
                conversation_id: proposal.conversation_id.clone(),
                outcome,
                feedback: feedback.clone(),
            },
        );
        let writer = scoped_writer(
            state,
            proposal.writer.as_deref(),
            proposal.session_id.as_deref(),
        );
        if proposal.direct || suppress_outcome || writer.is_none() {
            return;
        }
        state.outcomes.record(UnseenOutcome {
            seq: state.last_seq,
            proposal_id: proposal.id.clone(),
            conversation_id: proposal.conversation_id.clone(),
            kind: OutcomeKind::Message,
            outcome: outcome.state().to_owned(),
            feedback,
            writer,
            agent: proposal.agent.clone(),
            session_id: proposal.session_id.clone(),
        });
        self.save_outcomes(state);
    }

    fn push(&self, kind: EventKind) {
        push_event(&mut self.lock(), kind);
        self.wake.notify_waiters();
    }

    /// Records an event that happened at `at`.
    pub fn push_at(&self, kind: EventKind, at: DateTime<Utc>) {
        push_event_at(&mut self.lock(), kind, at);
        self.wake.notify_waiters();
    }

    fn lock(&self) -> MutexGuard<'_, HubState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// A draft from before writers were stored still belongs to its session when rusty-teams registered it.
fn scoped_writer(
    state: &HubState,
    writer: Option<&str>,
    session_id: Option<&str>,
) -> Option<String> {
    writer.map(str::to_owned).or_else(|| {
        session_id
            .filter(|session_id| state.app_sessions.contains_key(*session_id))
            .map(|session_id| format!("session:{session_id}"))
    })
}

fn is_uploading(state: &HubState, conversation_id: &str) -> bool {
    state
        .pending
        .get(conversation_id)
        .is_some_and(|proposal| state.uploading.get(conversation_id) == Some(&proposal.id))
}

/// What the agent may write matters only as long as the user has not approved the draft.
fn may_upload(state: &HubState, proposal: &Proposal, target: store::OutboxTarget) -> bool {
    let kind = match target {
        store::OutboxTarget::Flat => crate::ConversationKind::Chat,
        store::OutboxTarget::Thread | store::OutboxTarget::Post => crate::ConversationKind::Channel,
    };
    let conversation_id = &proposal.conversation_id;
    if !state
        .pending
        .get(conversation_id)
        .is_some_and(|current| current.id == proposal.id)
    {
        return false;
    }
    if !proposal.direct {
        return true;
    }
    let policy = effective_policy(state);
    policy.can_write(kind, conversation_id) && proposal.may_skip_review(state, &policy)
}

fn effective_policy(state: &HubState) -> AgentPolicy {
    let now = Utc::now();
    let granted: BTreeSet<String> = state
        .free_writing
        .iter()
        .filter(|(_, grant)| grant.from_user && grant.until > now)
        .map(|(conversation_id, _)| conversation_id.clone())
        .collect();
    if !state.policy.enabled && granted.is_empty() {
        return state.policy.clone();
    }
    let copy_blocked = state
        .store
        .as_deref()
        .map(teams_core::copy_blocked_conversations)
        .unwrap_or_default();
    if !state.policy.enabled {
        return AgentPolicy {
            enabled: true,
            port: state.policy.port,
            review: state.policy.review,
            granted,
            copy_blocked,
            ..AgentPolicy::default()
        };
    }
    AgentPolicy {
        granted,
        copy_blocked,
        ..state.policy.clone()
    }
}

fn now_millis() -> DateTime<Utc> {
    DateTime::from_timestamp_millis(Utc::now().timestamp_millis()).unwrap_or_default()
}

fn push_event(state: &mut HubState, kind: EventKind) {
    push_event_at(state, kind, Utc::now());
}

fn push_event_at(state: &mut HubState, kind: EventKind, at: DateTime<Utc>) {
    state.last_seq += 1;
    if state.events.len() == EVENT_CAPACITY {
        state.events.pop_front();
    }
    state.events.push_back(Event {
        seq: state.last_seq,
        kind,
        at,
        received_at: tokio::time::Instant::now(),
        id: uuid::Uuid::new_v4().simple().to_string(),
    });
}

/// When the conversation that has been quiet the longest had its last event.
fn earliest_conversation_quiet_base(events: &[Event]) -> Option<tokio::time::Instant> {
    let mut latest_by_conversation: HashMap<&str, tokio::time::Instant> = HashMap::new();
    for event in events {
        latest_by_conversation
            .entry(event.kind.conversation_id())
            .and_modify(|latest| *latest = (*latest).max(event.received_at))
            .or_insert(event.received_at);
    }
    latest_by_conversation.values().copied().min()
}

fn needs_review(state: &HubState, conversation_id: &str, writer: Option<&str>) -> bool {
    let granted = state
        .free_writing
        .get(conversation_id)
        .is_some_and(|grant| {
            grant.until > Utc::now()
                && (grant.holder.is_none() || grant.holder.as_deref() == writer)
        });
    state.policy.review && !granted
}

fn reaction_key(reaction: &ReactionProposal) -> (String, String) {
    (
        reaction.conversation_id.clone(),
        reaction.message_id.clone(),
    )
}

/// Connection ids die with the app, and a window an agent asked for always has a holder.
fn restorable(grant: &FreeWriting) -> bool {
    match &grant.holder {
        Some(holder) => !holder.starts_with("connection:"),
        None => grant.from_user,
    }
}

fn reaction_from_record(record: AgentReactionRecord) -> ReactionProposal {
    ReactionProposal {
        id: record.id,
        conversation_id: record.conversation_id,
        message_id: record.message_id,
        action: action_from_record(record.action, record.emoji, record.text, record.mentions),
        agent: record.agent,
        writer: record.writer,
        session_id: record.session_id,
        created_at: record.created_at,
        direct: false,
    }
}

fn action_from_record(
    action: String,
    emoji: String,
    text: Option<String>,
    mentions: Vec<AgentProposalMention>,
) -> MessageAction {
    match action.as_str() {
        "unreact" => MessageAction::Unreact { emoji },
        "edit" => MessageAction::Edit {
            text: text.unwrap_or_default(),
            mentions: mentions
                .into_iter()
                .map(|mention| ProposalMention {
                    user_id: mention.user_id,
                    name: mention.name,
                })
                .collect(),
        },
        "delete" => MessageAction::Delete,
        _ => MessageAction::React { emoji },
    }
}

fn meeting_record(proposal: &MeetingProposal) -> AgentMeetingRecord {
    AgentMeetingRecord {
        id: proposal.id.clone(),
        subject: proposal.draft.subject.clone(),
        start: proposal.draft.start,
        end: proposal.draft.end,
        attendees: proposal.draft.attendees.clone(),
        description: proposal.draft.description.clone(),
        agent: proposal.agent.clone(),
        session_id: proposal.session_id.clone(),
        created_at: proposal.created_at,
    }
}

fn meeting_from_record(record: AgentMeetingRecord) -> MeetingProposal {
    MeetingProposal {
        id: record.id,
        draft: MeetingDraft {
            subject: record.subject,
            start: record.start,
            end: record.end,
            attendees: record.attendees,
            description: record.description,
        },
        agent: record.agent,
        session_id: record.session_id,
        created_at: record.created_at,
    }
}

/// The row holds the path of a file the app read itself. A bare file name has no separator.
fn stored_file(attachment: AttachmentImage) -> ProposalFile {
    let stored = attachment.name;
    let (name, path) = match stored.rsplit_once(['/', '\\']) {
        Some((_, name)) => (name.to_owned(), Some(stored)),
        None => (stored, None),
    };
    ProposalFile {
        name,
        path,
        bytes: Arc::new(attachment.bytes),
    }
}

/// As `stored_file`, but an image read by path still sends under `image-N.ext` so its local name
/// never leaks to the chat.
fn stored_image(attachment: AttachmentImage, number: usize) -> ProposalImage {
    let stored = attachment.name;
    let (name, path) = if stored.contains(['/', '\\']) {
        (
            format!("image-{number}.{}", image_extension(&attachment.format)),
            Some(stored),
        )
    } else {
        (stored, None)
    };
    ProposalImage {
        name,
        mime_type: attachment.format,
        path,
        bytes: Arc::new(attachment.bytes),
    }
}

fn image_extension(mime_type: &str) -> &'static str {
    match mime_type.to_ascii_lowercase().as_str() {
        "image/png" | "png" => "png",
        "image/jpeg" | "jpeg" | "jpg" => "jpg",
        "image/gif" | "gif" => "gif",
        "image/webp" | "webp" => "webp",
        _ => "bin",
    }
}

/// The pictures and the files among the stored attachments of a draft.
pub fn stored_attachments(
    attachments: Vec<AttachmentImage>,
) -> (Vec<ProposalImage>, Vec<ProposalFile>) {
    let mut images = Vec::new();
    let mut files = Vec::new();
    for attachment in attachments {
        if attachment.format == FILE_FORMAT {
            files.push(stored_file(attachment));
        } else {
            let number = images.len() + 1;
            images.push(stored_image(attachment, number));
        }
    }
    (images, files)
}

fn proposal_from_record(record: AgentProposalRecord) -> Proposal {
    let (images, files) = stored_attachments(record.images);
    Proposal {
        id: record.id,
        conversation_id: record.conversation_id,
        reply_to_message_id: record.reply_to_message_id,
        subject: record.subject,
        text: record.text,
        send_at: record.send_at,
        forward: (record.forward).map(|(conversation_id, message_id)| ForwardedFrom {
            conversation_id,
            message_id,
        }),
        messages: record.messages,
        importance: record.importance,
        gif: record.gif,
        mentions: record
            .mentions
            .into_iter()
            .map(|mention| ProposalMention {
                user_id: mention.user_id,
                name: mention.name,
            })
            .collect(),
        images,
        files,
        free_writing_ask: None,
        agent: record.agent,
        writer: record.writer,
        session_id: record.session_id,
        created_at: record.created_at,
        direct: false,
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::*;

    const SHORT: Duration = Duration::from_millis(50);

    fn open_policy() -> AgentPolicy {
        AgentPolicy {
            enabled: true,
            chats: Access::All,
            channels: Access::All,
            write: true,
            ..AgentPolicy::default()
        }
    }

    fn hub_with(policy: AgentPolicy) -> (Arc<AgentHub>, UnboundedReceiver<UiEvent>, Arc<Store>) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (sender, receiver) = unbounded_channel();
        (
            AgentHub::new(store.clone(), policy, sender),
            receiver,
            store,
        )
    }

    fn propose(hub: &AgentHub, conversation_id: &str, text: &str) -> Proposal {
        hub.add_proposal(NewProposal {
            conversation_id: conversation_id.to_owned(),
            text: text.to_owned(),
            ..NewProposal::default()
        })
        .unwrap()
    }

    fn react(hub: &AgentHub, conversation_id: &str, message_id: &str) -> ReactionProposal {
        hub.add_reaction_proposal(NewReactionProposal {
            conversation_id: conversation_id.to_owned(),
            message_id: message_id.to_owned(),
            action: MessageAction::React {
                emoji: "\u{1F44D}".to_owned(),
            },
            ..NewReactionProposal::default()
        })
        .unwrap()
    }

    #[test]
    fn a_dispatched_change_cannot_be_replaced_or_discarded() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let change = |action| NewReactionProposal {
            conversation_id: "c1".to_owned(),
            message_id: "m1".to_owned(),
            action,
            ..NewReactionProposal::default()
        };
        let first = hub
            .add_reaction_proposal(change(MessageAction::Delete))
            .unwrap();
        assert!(hub.begin_reaction_execution(&first.id));
        assert!(
            hub.add_reaction_proposal(change(MessageAction::Delete))
                .is_err()
        );
        assert!(!hub.resolve_reaction(&first.id, ReactionOutcome::Discarded));
        assert!(hub.resolve_reaction(&first.id, ReactionOutcome::Accepted));
        assert!(
            hub.add_reaction_proposal(change(MessageAction::Delete))
                .is_ok()
        );
    }

    #[tokio::test]
    async fn the_chat_list_is_not_ready_after_a_break_until_it_was_read_again() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let ready = || hub.chat_list_ready(SHORT);
        for read in [false, true, false, true] {
            hub.set_chat_list_read(read);
            assert_eq!(ready().await, read);
        }
        hub.set_sign_in_needed(true);
        assert!(!ready().await);
    }

    #[tokio::test]
    async fn open_channels_do_not_tell_about_chats_that_are_not_selected() {
        let (hub, _ui, store) = hub_with(AgentPolicy {
            enabled: true,
            chats: Access::Selected(["allowed".to_owned()].into()),
            channels: Access::All,
            ..AgentPolicy::default()
        });
        store
            .upsert_chats(&["allowed", "secret"].map(|id| store::ChatRecord {
                id: id.to_owned(),
                ..store::ChatRecord::default()
            }))
            .unwrap();
        let cursor = hub.last_seq();
        for conversation_id in [
            "secret",
            "19:new@thread.v2",
            "19:a_b@unq.gbl.spaces",
            "unknown-kind",
            "allowed",
        ] {
            hub.message_arrived(conversation_id, "m1", false, Utc::now(), None, "text");
            hub.user_typing(conversation_id);
        }
        let (events, next) = hub.wait_events(Some(cursor), Duration::ZERO).await;
        assert_eq!(events.len(), 2);
        assert!(
            events
                .iter()
                .all(|event| event.kind.conversation_id() == "allowed")
        );
        assert_eq!(next, hub.last_seq());
        hub.user_typing("19:new@thread.tacv2");
        let (events, next) = hub.wait_events(Some(next), Duration::ZERO).await;
        assert_eq!(events.len(), 1);

        hub.grant_free_writing(
            "secret",
            Utc::now() + chrono::Duration::minutes(1),
            None,
            None,
            true,
        );
        hub.stop_free_writing("secret");
        let (events, _) = hub.wait_events(Some(next), Duration::ZERO).await;
        assert!(matches!(
            events.last().map(|event| &event.kind),
            Some(EventKind::FreeWritingChanged {
                until: None,
                closes_access: true,
                ..
            })
        ));
    }

    #[test]
    fn a_queued_direct_delete_goes_to_review_if_the_window_closes() {
        let (hub, _ui, store) = hub_with(open_policy());
        store
            .upsert_chats(&[store::ChatRecord {
                id: "c1".to_owned(),
                ..store::ChatRecord::default()
            }])
            .unwrap();
        hub.grant_free_writing(
            "c1",
            Utc::now() + chrono::Duration::minutes(1),
            None,
            None,
            true,
        );
        let make_change = || NewReactionProposal {
            conversation_id: "c1".to_owned(),
            message_id: "m1".to_owned(),
            action: MessageAction::Delete,
            direct: true,
            ..NewReactionProposal::default()
        };
        let direct = hub.add_reaction_proposal(make_change()).unwrap();
        assert!(direct.direct);
        assert!(hub.begin_direct_reaction_execution(&direct.id));
        hub.release_reaction_execution(&direct.id);

        hub.stop_free_writing("c1");
        assert!(!hub.begin_direct_reaction_execution(&direct.id));
        assert!(!hub.pending_reactions("c1")[0].direct);
        assert!(hub.begin_reaction_execution(&direct.id));
    }

    /// A hub that sends without a review, and one draft for its chat.
    fn direct_draft() -> (Arc<AgentHub>, UnboundedReceiver<UiEvent>, Proposal) {
        let (hub, ui, store) = hub_with(AgentPolicy {
            review: false,
            ..open_policy()
        });
        store
            .upsert_chats(&[store::ChatRecord {
                id: "c1".to_owned(),
                ..store::ChatRecord::default()
            }])
            .unwrap();
        let draft = hub
            .add_proposal(NewProposal {
                conversation_id: "c1".to_owned(),
                text: "hi".to_owned(),
                direct: true,
                ..NewProposal::default()
            })
            .unwrap();
        assert!(draft.direct);
        (hub, ui, draft)
    }

    fn rights_taken_away() -> [AgentPolicy; 4] {
        let direct = AgentPolicy {
            review: false,
            ..open_policy()
        };
        [
            open_policy(),
            AgentPolicy {
                write: false,
                ..direct.clone()
            },
            AgentPolicy {
                enabled: false,
                ..direct.clone()
            },
            AgentPolicy {
                chats: Access::None,
                ..direct
            },
        ]
    }

    #[test]
    fn a_draft_stored_after_the_right_is_gone_waits_for_the_user() {
        for policy in rights_taken_away() {
            let (hub, _ui, draft) = direct_draft();
            hub.set_policy(policy.clone());
            let later = Proposal {
                id: "later".to_owned(),
                ..draft
            };
            hub.store_proposal(&later).unwrap();
            assert!(!hub.accept_stored(later).unwrap().direct, "{policy:?}");
        }
    }

    #[test]
    fn a_direct_draft_goes_out_only_while_the_right_lasts() {
        let flat = store::OutboxTarget::Flat;
        let (hub, _ui, draft) = direct_draft();
        assert!(hub.take_direct(&draft, flat));
        assert!(hub.pending_proposal("c1").is_none());
        assert!(!hub.take_direct(&draft, flat), "only once");
        for policy in rights_taken_away() {
            let (hub, _ui, draft) = direct_draft();
            hub.set_policy(policy.clone());
            assert!(!hub.take_direct(&draft, flat), "{policy:?}");
            let waiting = hub
                .pending_proposal("c1")
                .expect("the draft is still there");
            assert_eq!((waiting.id, waiting.direct), (draft.id, false));
        }
    }

    #[test]
    fn at_most_five_meetings_wait_for_review() {
        let (hub, _receiver, _store) = hub_with(open_policy());
        let draft = crate::source::MeetingDraft {
            subject: "Sync".to_owned(),
            start: Utc::now(),
            end: Utc::now(),
            attendees: vec!["a@example.com".to_owned()],
            description: String::new(),
        };
        let first = hub.propose_meeting(draft.clone(), None, None).unwrap();
        for _ in 0..4 {
            hub.propose_meeting(draft.clone(), None, None).unwrap();
        }
        assert!(hub.propose_meeting(draft.clone(), None, None).is_err());
        hub.resolve_meeting(&first.id, MeetingOutcome::Discarded, None);
        assert!(hub.propose_meeting(draft, None, None).is_ok());
    }

    #[test]
    fn a_meeting_waiting_for_review_survives_a_restart() {
        let (hub, _receiver, store) = hub_with(open_policy());
        let draft = crate::source::MeetingDraft {
            subject: "Sync".to_owned(),
            start: Utc::now(),
            end: Utc::now(),
            attendees: vec!["a@example.com".to_owned()],
            description: "Agenda".to_owned(),
        };
        let kept = hub
            .propose_meeting(draft.clone(), Some("claude".to_owned()), None)
            .unwrap();
        let resolved = hub.propose_meeting(draft, None, None).unwrap();
        hub.resolve_meeting(&resolved.id, MeetingOutcome::Created, None);
        let (sender, _restarted_receiver) = unbounded_channel();
        let restarted = AgentHub::new(store, open_policy(), sender);
        restarted.restore_pending().unwrap();
        let restored = restarted.pending_meetings();
        assert_eq!(restored.len(), 1);
        assert_eq!(
            (
                restored[0].id.as_str(),
                restored[0].draft.description.as_str(),
                restored[0].agent.as_deref()
            ),
            (kept.id.as_str(), "Agenda", Some("claude"))
        );
    }

    #[test]
    fn only_a_session_rusty_teams_started_outlives_its_connection() {
        let (hub, _receiver, _store) = hub_with(open_policy());
        hub.set_app_sessions(HashMap::from([(
            "app-run".to_owned(),
            wakeable_session("claude"),
        )]));
        assert_eq!(
            hub.writer_identity(Some("app-run"), "c-1"),
            "session:app-run"
        );
        assert_eq!(
            hub.writer_identity(Some("app-run"), "c-2"),
            "session:app-run"
        );
        assert_eq!(
            hub.writer_identity(Some("made-up"), "c-1"),
            "connection:c-1"
        );
        assert_eq!(hub.writer_identity(None, "c-2"), "connection:c-2");
        assert_eq!(hub.app_session_agent("app-run").as_deref(), Some("claude"));
        assert_eq!(hub.app_session_agent("made-up"), None);
        let restored = hub
            .add_proposal(NewProposal {
                conversation_id: "c1".to_owned(),
                text: "hi".to_owned(),
                session_id: Some("app-run".to_owned()),
                ..NewProposal::default()
            })
            .unwrap();
        assert_eq!(
            hub.grant_holder(&restored).as_deref(),
            Some("session:app-run")
        );
        let outside = Proposal {
            session_id: Some("made-up".to_owned()),
            ..restored.clone()
        };
        assert_eq!(hub.grant_holder(&outside), None);
    }

    #[test]
    fn a_free_writing_window_skips_review_until_it_ends_or_stops() {
        let (hub, _receiver, _store) = hub_with(open_policy());
        let claude = Some("connection:one");
        assert!(hub.needs_review("c1", claude));
        hub.grant_free_writing(
            "c1",
            Utc::now() + chrono::Duration::minutes(15),
            Some("connection:one".to_owned()),
            Some("claude".to_owned()),
            false,
        );
        assert!(!hub.needs_review("c1", claude));
        assert!(hub.needs_review("c1", Some("connection:two")));
        assert!(hub.needs_review("c1", None));
        assert!(hub.needs_review("c2", claude));
        hub.stop_free_writing("c1");
        assert!(hub.needs_review("c1", claude));
        hub.grant_free_writing(
            "c1",
            Utc::now() - chrono::Duration::seconds(1),
            None,
            None,
            false,
        );
        assert!(hub.needs_review("c1", claude));
        let kinds: Vec<Option<DateTime<Utc>>> = hub
            .events_after(0, None)
            .0
            .into_iter()
            .filter_map(|event| match event.kind {
                EventKind::FreeWritingChanged { until, .. } => Some(until),
                _ => None,
            })
            .collect();
        assert_eq!(kinds.len(), 3);
        assert_eq!(kinds[1], None);
    }

    #[test]
    fn a_window_does_not_cover_a_message_scheduled_after_its_end() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let until = now_millis() + chrono::Duration::minutes(15);
        hub.grant_free_writing("c1", until, None, None, false);
        let skips = |send_at| {
            let proposal = hub
                .add_proposal(NewProposal {
                    conversation_id: "c1".into(),
                    text: "later".into(),
                    send_at: Some(send_at),
                    ..Default::default()
                })
                .unwrap();
            let state = hub.lock();
            proposal.may_skip_review(&state, &effective_policy(&state))
        };
        assert!(skips(until));
        assert!(!skips(until + chrono::Duration::minutes(1)));
        hub.set_policy(AgentPolicy {
            review: false,
            ..open_policy()
        });
        assert!(skips(until + chrono::Duration::days(1)));
    }

    #[test]
    fn a_chat_with_a_copy_ban_is_closed_to_agents() {
        let (hub, _ui, store) = hub_with(open_policy());
        let reads = |id| hub.policy().can_read(ConversationKind::Chat, id);
        assert!(reads("c1") && reads("c2"));
        store.set_meta("copy_blocked_chats", r#"["c1"]"#).unwrap();
        hub.grant_free_writing(
            "c1",
            Utc::now() + chrono::Duration::minutes(5),
            None,
            None,
            true,
        );
        assert!(!reads("c1") && reads("c2"));
        assert!(!hub.policy().can_read_any_kind("c1"));
        assert!(!conversation_readable(&store, &hub.policy(), "c1"));
        store.set_meta("copy_blocked_chats", "[]").unwrap();
        assert!(reads("c1"));
    }

    #[test]
    fn a_new_proposal_supersedes_the_pending_one() {
        let (hub, mut ui, store) = hub_with(open_policy());
        let first = propose(&hub, "c1", "one");
        let second = propose(&hub, "c1", "two");
        assert_eq!(hub.pending_proposal("c1"), Some(second.clone()));
        let pending = store.pending_agent_proposals().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, second.id);
        assert_eq!(
            ui.try_recv().unwrap(),
            UiEvent::ProposalChanged(first.clone())
        );
        assert_eq!(ui.try_recv().unwrap(), UiEvent::ProposalChanged(second));
        let state = hub.lock();
        assert!(matches!(
            state.events[0].kind,
            EventKind::ProposalResolved {
                outcome: Outcome::Superseded,
                ..
            }
        ));
    }

    #[test]
    fn a_write_window_opens_the_conversation_and_survives_a_restart() {
        let (hub, _ui, store) = hub_with(AgentPolicy {
            enabled: true,
            ..AgentPolicy::default()
        });
        let until = Utc::now() + chrono::Duration::minutes(15);
        hub.grant_free_writing("c1", until, None, None, true);
        hub.grant_free_writing("c2", until, Some("session:run".into()), None, false);
        hub.grant_free_writing("c3", until, Some("connection:gone".into()), None, false);
        hub.grant_free_writing("c4", until, None, None, false);
        assert_eq!(hub.free_until_for("c2", &["connection:other".into()]), None);
        assert_eq!(
            hub.free_until_for("c2", &["session:run".into()]),
            Some(until)
        );
        assert!(hub.policy().can_write(ConversationKind::Chat, "c1"));
        hub.set_policy(hub.policy());
        assert!(hub.policy().granted.contains("c1"));
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let restarted = AgentHub::new(
            store,
            AgentPolicy {
                enabled: true,
                ..AgentPolicy::default()
            },
            sender,
        );
        restarted.restore_pending().unwrap();
        assert_eq!(
            restarted.free_writing("c1").map(|grant| grant.until),
            Some(until)
        );
        assert!(restarted.free_writing("c2").is_some());
        assert!(restarted.free_writing("c3").is_none());
        assert!(restarted.free_writing("c4").is_none());
        restarted.stop_free_writing("c1");
        assert!(!restarted.policy().can_read(ConversationKind::Chat, "c1"));
    }

    #[test]
    fn a_window_with_mcp_off_opens_only_that_chat() {
        let (hub, _ui, _store) = hub_with(AgentPolicy {
            enabled: false,
            calendar: true,
            ..open_policy()
        });
        hub.grant_free_writing(
            "c1",
            Utc::now() + chrono::Duration::minutes(15),
            None,
            None,
            true,
        );
        let policy = hub.policy();
        assert!(policy.can_write(ConversationKind::Chat, "c1"));
        assert!(!policy.can_read(ConversationKind::Chat, "c2"));
        assert!(!policy.calendar);
        let saved = hub.saved_policy();
        assert!(!saved.enabled && saved.calendar && saved.granted.is_empty());
        let cursor = hub.events_after(0, None).1;
        hub.stop_free_writing("c1");
        assert!(!hub.policy().enabled);
        let (events, _) = hub.events_after(cursor, None);
        assert!(events.is_empty());
        hub.set_policy(AgentPolicy {
            enabled: true,
            chats: Access::None,
            ..open_policy()
        });
        hub.grant_free_writing(
            "c1",
            Utc::now() + chrono::Duration::minutes(15),
            None,
            None,
            true,
        );
        let cursor = hub.events_after(0, None).1;
        hub.stop_free_writing("c1");
        let (events, _) = hub.events_after(cursor, None);
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn a_window_the_agent_asked_for_does_not_lift_the_write_switch() {
        let (hub, _ui, _store) = hub_with(AgentPolicy {
            write: false,
            ..open_policy()
        });
        hub.grant_free_writing(
            "c1",
            Utc::now() + chrono::Duration::minutes(15),
            None,
            None,
            false,
        );
        assert!(!hub.policy().can_write(ConversationKind::Chat, "c1"));
    }

    #[test]
    fn a_revision_request_hands_the_feedback_to_the_agent() {
        let (hub, mut ui, store) = hub_with(open_policy());
        let proposal = propose(&hub, "c1", "hi");
        ui.try_recv().unwrap();
        assert!(hub.request_revision(&proposal.id, "  ").is_none());
        let revision = hub.request_revision(&proposal.id, " shorter ").unwrap();
        assert_eq!(revision.feedback, "shorter");
        assert!(hub.pending_proposal("c1").is_none());
        assert!(store.pending_agent_proposals().unwrap().is_empty());
        assert_eq!(hub.revision("c1"), Some(revision.clone()));
        assert_eq!(
            ui.try_recv().unwrap(),
            UiEvent::ProposalRemoved {
                conversation_id: "c1".to_owned()
            }
        );
        assert_eq!(ui.try_recv().unwrap(), UiEvent::RevisionRequested(revision));
        let event = serde_json::to_value(&hub.lock().events[0]).unwrap();
        assert_eq!(event["outcome"], "revision_requested");
        assert_eq!(event["feedback"], "shorter");
        propose(&hub, "c1", "hi again");
        assert!(hub.revision("c1").is_none());
    }

    #[test]
    fn requested_changes_wait_across_a_restart_until_delivered() {
        let (hub, _ui, store) = hub_with(open_policy());
        let proposal = propose(&hub, "c1", "hi");
        let revision = hub.request_revision(&proposal.id, "shorter").unwrap();
        let restart = |store: Arc<Store>| {
            let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
            let hub = AgentHub::new(store, open_policy(), sender);
            hub.restore_pending().unwrap();
            (hub, receiver)
        };
        let (restarted, mut ui) = restart(store.clone());
        assert_eq!(restarted.revision("c1"), Some(revision.clone()));
        assert_eq!(
            ui.try_recv().unwrap(),
            UiEvent::RevisionRequested(revision.clone())
        );
        restarted.mark_revision_delivered("c1", &revision.proposal_id);
        let (again, mut ui) = restart(store);
        assert!(again.revision("c1").unwrap().delivered);
        assert!(ui.try_recv().is_err());
    }

    fn write_as(hub: &AgentHub, conversation_id: &str, writer: &str) -> Proposal {
        hub.add_proposal(NewProposal {
            conversation_id: conversation_id.to_owned(),
            text: "hi".to_owned(),
            agent: Some("claude".to_owned()),
            writer: Some(writer.to_owned()),
            ..NewProposal::default()
        })
        .unwrap()
    }

    #[test]
    fn a_draft_from_another_writer_tells_the_first_its_feedback_was_superseded() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let first = write_as(&hub, "c1", "connection:a");
        hub.request_revision(&first.id, "shorter").unwrap();
        write_as(&hub, "c1", "connection:b");
        let outcomes = hub.take_outcomes(&["connection:a".to_owned()]);
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].proposal_id, first.id);
        assert_eq!(outcomes[0].outcome, "superseded");
        assert!(hub.revision("c1").is_none());
    }

    #[test]
    fn a_new_draft_from_the_same_writer_withdraws_its_feedback_silently() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let first = write_as(&hub, "c1", "connection:a");
        hub.request_revision(&first.id, "shorter").unwrap();
        write_as(&hub, "c1", "connection:a");
        assert!(hub.take_outcomes(&["connection:a".to_owned()]).is_empty());
    }

    #[test]
    fn a_draft_stored_without_writer_still_belongs_to_its_registered_session() {
        let (hub, _ui, _store) = hub_with(open_policy());
        hub.set_app_sessions(HashMap::from([(
            "s1".to_owned(),
            wakeable_session("claude"),
        )]));
        let proposal = hub
            .add_proposal(NewProposal {
                conversation_id: "c1".to_owned(),
                text: "hi".to_owned(),
                session_id: Some("s1".to_owned()),
                ..NewProposal::default()
            })
            .unwrap();
        let revision = hub.request_revision(&proposal.id, "shorter").unwrap();
        assert_eq!(revision.writer.as_deref(), Some("session:s1"));
        assert_eq!(hub.take_outcomes(&["session:s1".to_owned()]).len(), 1);
    }

    #[test]
    fn a_result_waits_while_its_conversation_is_not_readable() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let proposal = write_as(&hub, "c1", "connection:a");
        assert!(hub.resolve(&proposal.id, Outcome::Sent));
        let mine = ["connection:a".to_owned()];
        assert!(hub.take_readable_outcomes(&mine, |_, _| false).is_empty());
        assert_eq!(hub.take_readable_outcomes(&mine, |_, _| true).len(), 1);
    }

    #[test]
    fn an_agent_that_did_not_wait_hears_the_requested_change_on_its_next_call() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let proposal = write_as(&hub, "c1", "connection:a");
        hub.request_revision(&proposal.id, "shorter").unwrap();
        let mine = vec!["connection:a".to_owned()];
        let outcomes = hub.take_outcomes(&mine);
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].outcome, "revision_requested");
        assert_eq!(outcomes[0].feedback.as_deref(), Some("shorter"));
        assert!(hub.take_outcomes(&mine).is_empty());
    }

    #[test]
    fn sent_and_discarded_reach_the_writer_but_its_own_replacement_does_not() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let first = write_as(&hub, "c1", "connection:a");
        let second = write_as(&hub, "c1", "connection:a");
        assert!(hub.resolve(&second.id, Outcome::Discarded));
        let sent = write_as(&hub, "c2", "connection:a");
        assert!(hub.resolve(&sent.id, Outcome::Sent));
        let outcomes = hub.take_outcomes(&["connection:a".to_owned()]);
        let seen: Vec<(&str, &str)> = outcomes
            .iter()
            .map(|outcome| (outcome.proposal_id.as_str(), outcome.outcome.as_str()))
            .collect();
        assert!(!seen.iter().any(|(id, _)| *id == first.id));
        assert!(seen.contains(&(second.id.as_str(), "discarded")));
        assert!(seen.contains(&(sent.id.as_str(), "sent")));
    }

    #[test]
    fn a_reviewed_reaction_reports_its_outcome_too() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let reaction = hub
            .add_reaction_proposal(NewReactionProposal {
                conversation_id: "c1".to_owned(),
                message_id: "m1".to_owned(),
                action: MessageAction::Delete,
                writer: Some("connection:a".to_owned()),
                ..NewReactionProposal::default()
            })
            .unwrap();
        assert!(hub.resolve_reaction(&reaction.id, ReactionOutcome::Discarded));
        let outcomes = hub.take_outcomes(&["connection:a".to_owned()]);
        assert_eq!(outcomes.len(), 1);
        let event = outcomes[0].to_event();
        assert_eq!(event["type"], "message_change_resolved");
        assert_eq!(event["action"], "delete");
        assert_eq!(event["outcome"], "discarded");
    }

    #[test]
    fn unseen_outcomes_survive_a_restart() {
        let (hub, _ui, store) = hub_with(open_policy());
        let proposal = write_as(&hub, "c1", "session:a");
        hub.request_revision(&proposal.id, "shorter").unwrap();
        let (sender, _receiver) = unbounded_channel();
        let restarted = AgentHub::new(store, open_policy(), sender);
        restarted.restore_pending().unwrap();
        let outcomes = restarted.take_outcomes(&["session:a".to_owned()]);
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].proposal_id, proposal.id);
    }

    #[test]
    fn only_the_originating_connection_can_claim_the_feedback() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let proposal = write_as(&hub, "c1", "connection:a");
        let revision = hub.request_revision(&proposal.id, "shorter").unwrap();
        assert!(!hub.revision_reaches_agent(&revision));
        assert!(hub.take_outcomes(&["connection:b".to_owned()]).is_empty());
        let outcomes = hub.take_outcomes(&["connection:a".to_owned()]);
        assert_eq!(outcomes.len(), 1);
        assert!(hub.revision_reaches_agent(&hub.revision("c1").unwrap()));
    }

    #[test]
    fn dismissing_the_bar_withdraws_the_feedback() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let proposal = write_as(&hub, "c1", "connection:a");
        hub.request_revision(&proposal.id, "shorter").unwrap();
        hub.dismiss_revision("c1");
        assert!(hub.take_outcomes(&["connection:a".to_owned()]).is_empty());
    }

    #[test]
    fn cursor_feedback_is_visible_only_to_its_writer_and_can_be_withdrawn() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let proposal = write_as(&hub, "c1", "connection:a");
        let cursor = hub.events_after(0, None).1;
        hub.request_revision(&proposal.id, "shorter").unwrap();
        let other = ["connection:b".to_owned()];
        let writer = ["connection:a".to_owned()];
        assert!(hub.events_after(cursor, Some(&other)).0.is_empty());
        assert_eq!(hub.events_after(cursor, Some(&writer)).0.len(), 1);
        hub.dismiss_revision("c1");
        assert!(hub.events_after(cursor, Some(&writer)).0.is_empty());
    }

    #[test]
    fn a_replacement_by_another_writer_is_reported() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let previous = write_as(&hub, "c1", "connection:a");
        write_as(&hub, "c1", "connection:b");
        let outcomes = hub.take_outcomes(&["connection:a".to_owned()]);
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].proposal_id, previous.id);
        assert_eq!(outcomes[0].outcome, "superseded");
    }

    #[test]
    fn a_pending_proposal_keeps_its_writer_through_a_restart() {
        let (hub, _ui, store) = hub_with(open_policy());
        let proposal = write_as(&hub, "c1", "session:a");
        let (sender, _receiver) = unbounded_channel();
        let restarted = AgentHub::new(store, open_policy(), sender);
        restarted.restore_pending().unwrap();
        assert_eq!(
            restarted.pending_proposal("c1").unwrap().writer.as_deref(),
            Some("session:a")
        );
        restarted.resolve(&proposal.id, Outcome::Discarded);
        assert!(
            restarted
                .take_outcomes(&["session:b".to_owned()])
                .is_empty()
        );
        assert_eq!(restarted.take_outcomes(&["session:a".to_owned()]).len(), 1);
    }

    #[test]
    fn the_bar_knows_whether_the_writer_is_still_calling_in() {
        let (hub, mut ui, _store) = hub_with(open_policy());
        let proposal = write_as(&hub, "c1", "connection:a");
        let revision = hub.request_revision(&proposal.id, "shorter").unwrap();
        assert!(!hub.revision_reaches_agent(&revision));
        while ui.try_recv().is_ok() {}
        hub.take_outcomes(&["connection:a".to_owned()]);
        assert!(hub.revision_reaches_agent(&revision));
        assert_eq!(
            ui.try_recv().unwrap(),
            UiEvent::AgentListening {
                conversation_id: "c1".to_owned()
            }
        );
    }

    #[test]
    fn resolve_clears_the_proposal_and_notifies_the_ui() {
        let (hub, mut ui, store) = hub_with(open_policy());
        let proposal = propose(&hub, "c1", "hi");
        ui.try_recv().unwrap();
        assert!(hub.resolve(&proposal.id, Outcome::Sent));
        assert!(!hub.resolve(&proposal.id, Outcome::Sent));
        assert!(hub.pending_proposal("c1").is_none());
        assert!(store.pending_agent_proposals().unwrap().is_empty());
        assert_eq!(
            ui.try_recv().unwrap(),
            UiEvent::ProposalRemoved {
                conversation_id: "c1".to_owned()
            }
        );
    }

    #[test]
    fn user_sent_and_own_messages_make_the_proposal_stale() {
        let (hub, mut ui, _store) = hub_with(open_policy());
        let stale = propose(&hub, "c1", "hi");
        ui.try_recv().unwrap();
        hub.user_sent("c1");
        assert!(hub.pending_proposal("c1").is_none());
        assert_eq!(ui.try_recv().unwrap(), UiEvent::ProposalStale(stale));
        propose(&hub, "c2", "yo");
        hub.message_arrived("c2", "m1", false, Utc::now(), None, "other");
        assert!(hub.pending_proposal("c2").is_some());
        hub.message_arrived("c2", "m2", true, Utc::now(), None, "mine");
        assert!(hub.pending_proposal("c2").is_none());
    }

    #[test]
    fn restore_pending_reloads_unresolved_proposals() {
        let (hub, _ui, store) = hub_with(open_policy());
        let proposal = propose(&hub, "c1", "hi");
        let (sender, mut receiver) = unbounded_channel();
        let restored = AgentHub::new(store, open_policy(), sender);
        restored.restore_pending().unwrap();
        assert_eq!(restored.pending_proposal("c1"), Some(proposal.clone()));
        assert_eq!(
            receiver.try_recv().unwrap(),
            UiEvent::ProposalChanged(proposal)
        );
    }

    #[test]
    fn a_draft_keeps_its_time_and_what_it_forwards_through_a_restart_and_a_revision() {
        let (hub, _ui, store) = hub_with(open_policy());
        let send_at = now_millis() + chrono::Duration::days(1);
        let proposal = hub
            .add_proposal(NewProposal {
                conversation_id: "c1".into(),
                text: "tomorrow".into(),
                send_at: Some(send_at),
                forward: Some(ForwardedFrom {
                    conversation_id: "19:a b@thread.v2".into(),
                    message_id: "17".into(),
                }),
                ..Default::default()
            })
            .unwrap();
        let (sender, _receiver) = unbounded_channel();
        let restored = AgentHub::new(store, open_policy(), sender);
        restored.restore_pending().unwrap();
        assert_eq!(restored.pending_proposal("c1"), Some(proposal.clone()));
        let revision = restored.request_revision(&proposal.id, "shorter").unwrap();
        assert_eq!(revision.send_at, Some(send_at));
    }

    #[test]
    fn ending_a_meeting_removes_only_its_captions_from_a_shared_thread() {
        let (hub, _ui, _store) = hub_with(open_policy());
        hub.push_call_caption("channel", 1, "1", "Ana", "First");
        hub.push_call_caption("channel", 2, "1", "Bo", "Second");
        assert_eq!(hub.live_captions("channel").len(), 2);
        hub.clear_call_captions("channel", 1);
        let remaining = hub.live_captions("channel");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].text, "Second");
        hub.clear_call_captions("channel", 2);
        assert!(hub.live_captions("channel").is_empty());
    }

    #[test]
    fn a_direct_upload_stops_when_the_write_window_closes_or_the_draft_changes() {
        let (hub, _ui, _store) = hub_with(open_policy());
        hub.grant_free_writing(
            "c1",
            Utc::now() + chrono::Duration::minutes(5),
            None,
            None,
            false,
        );
        let mut draft = hub
            .add_proposal(NewProposal {
                conversation_id: "c1".into(),
                direct: true,
                ..Default::default()
            })
            .unwrap();
        assert!(draft.direct);
        assert!(hub.may_upload(&draft, store::OutboxTarget::Flat));
        hub.stop_free_writing("c1");
        assert!(!hub.may_upload(&draft, store::OutboxTarget::Flat));
        draft.direct = false; // The user can now review and send it.
        assert!(hub.may_upload(&draft, store::OutboxTarget::Flat));
        hub.set_policy(AgentPolicy::default());
        assert!(hub.may_upload(&draft, store::OutboxTarget::Flat));
        propose(&hub, "c1", "replacement");
        assert!(!hub.may_upload(&draft, store::OutboxTarget::Flat));
    }

    fn propose_file(hub: &AgentHub, direct: bool) -> Proposal {
        hub.add_proposal(NewProposal {
            conversation_id: "c1".into(),
            files: vec![ProposalFile {
                name: "notes.md".into(),
                path: None,
                bytes: Arc::new(b"# Notes".to_vec()),
            }],
            direct,
            ..Default::default()
        })
        .unwrap()
    }

    #[test]
    fn neither_the_agent_nor_the_user_cancels_a_running_upload() {
        let policy = AgentPolicy {
            review: false,
            ..open_policy()
        };
        let (hub, mut ui, store) = hub_with(policy);
        let report = propose_file(&hub, true);
        ui.try_recv().unwrap();

        let next = || NewProposal {
            conversation_id: "c1".into(),
            text: "here is the report".into(),
            direct: true,
            ..Default::default()
        };
        assert!(hub.add_proposal(next()).unwrap_err().contains("uploading"));
        assert!(hub.begin_upload(&report));
        assert!(hub.add_proposal(next()).unwrap_err().contains("uploading"));
        hub.user_sent("c1");
        hub.message_arrived("c1", "m1", true, Utc::now(), None, "mine");
        assert_eq!(hub.pending_proposal("c1"), Some(report.clone()));
        assert!(hub.may_upload(&report, store::OutboxTarget::Flat));
        assert!(matches!(ui.try_recv(), Ok(UiEvent::MessageArrived { .. })));
        assert!(ui.try_recv().is_err(), "the draft stays as it is");
        let stored = store.pending_agent_proposals().unwrap();
        assert_eq!(stored.len(), 1, "the refused message is not kept");
        assert_eq!(stored[0].id, report.id);

        propose(&hub, "c2", "another conversation goes on");
    }

    /// An agent that tries again would write up to 16 MiB each time.
    #[test]
    fn a_message_refused_during_an_upload_is_never_stored() {
        let folder = tempfile::tempdir().unwrap();
        let database = folder.path().join("teams.db");
        let store = Arc::new(Store::open(&database).unwrap());
        let (sender, _ui) = unbounded_channel();
        let hub = AgentHub::new(store, open_policy(), sender);
        let report = propose_file(&hub, false);
        assert!(hub.begin_upload(&report));
        let written = || {
            std::fs::metadata(folder.path().join("teams.db-wal"))
                .unwrap()
                .len()
        };
        let before = written();
        let refused = hub.add_proposal(NewProposal {
            conversation_id: "c1".into(),
            text: "x".repeat(1024 * 1024),
            ..Default::default()
        });
        assert!(refused.unwrap_err().contains("uploading"));
        assert_eq!(written(), before);
    }

    /// The app can close, or a write can fail, at any point after the message is stored.
    #[test]
    fn a_restart_keeps_the_upload_when_it_began_while_a_message_was_stored() {
        let (hub, _ui, store) = hub_with(open_policy());
        let report = propose_file(&hub, false);
        let next = Proposal {
            id: "next".into(),
            text: "next".into(),
            ..report.clone()
        };
        let restored = || {
            let pending = store.pending_agent_proposals().unwrap();
            pending
                .into_iter()
                .map(|record| record.id)
                .collect::<Vec<_>>()
        };
        hub.store_proposal(&next).unwrap();
        assert!(hub.begin_upload(&report));
        assert_eq!(restored(), [report.id.clone()]);

        let refused = hub.accept_stored(next);
        assert!(refused.unwrap_err().contains("uploading"));
        assert_eq!(restored(), [report.id]);
        assert_eq!(store.agent_proposal_image_count("next").unwrap(), 0);
    }

    #[test]
    fn the_agent_hears_that_a_failed_upload_waits_for_the_user() {
        let policy = AgentPolicy {
            review: false,
            ..open_policy()
        };
        let (hub, _ui, _store) = hub_with(policy);
        let held = |hub: &AgentHub| {
            let (events, _) = hub.events_after(0, None);
            let held = events
                .into_iter()
                .filter(|event| matches!(event.kind, EventKind::ProposalHeld { .. }));
            held.count()
        };
        let report = propose_file(&hub, true);
        hub.hold(&report.id);
        assert_eq!(held(&hub), 1);
        assert!(!hub.pending_proposal("c1").unwrap().direct);
        assert!(hub.begin_upload(&report), "the user presses Send");
        hub.hold(&report.id);
        assert_eq!(held(&hub), 2, "a message refused meanwhile may wait for it");
        hub.hold(&report.id);
        assert_eq!(held(&hub), 2, "nothing was on its way");
        propose(&hub, "c1", "next");
        assert!(!hub.begin_upload(&report));
    }

    #[test]
    fn an_upload_the_user_discards_frees_the_conversation() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let report = propose_file(&hub, false);
        assert!(hub.begin_upload(&report));
        assert!(hub.resolve(&report.id, Outcome::Discarded));
        assert!(!hub.may_upload(&report, store::OutboxTarget::Flat));
        propose(&hub, "c1", "next");
    }

    #[test]
    fn the_writer_hears_that_its_uploaded_files_were_sent() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let report = hub
            .add_proposal(NewProposal {
                conversation_id: "c1".into(),
                files: vec![ProposalFile {
                    name: "notes.md".into(),
                    path: None,
                    bytes: Arc::new(b"# Notes".to_vec()),
                }],
                writer: Some("connection:a".into()),
                ..Default::default()
            })
            .unwrap();
        assert!(hub.begin_upload(&report));
        let record = store::OutboxRecord {
            id: "outgoing".into(),
            conversation_id: "c1".into(),
            target: store::OutboxTarget::Flat,
            thread_root_id: None,
            payload: "{}".into(),
            images: Vec::new(),
            state: store::OutboxState::Sending,
            last_error: None,
            created_at: now_millis(),
        };
        assert!(hub.queue_uploaded(&report, &record).unwrap());
        let outcomes = hub.take_outcomes(&["connection:a".to_owned()]);
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].proposal_id, report.id);
        assert_eq!(outcomes[0].outcome, "sent");
    }

    #[test]
    fn a_held_message_shows_as_outdated_when_the_user_answers() {
        let policy = AgentPolicy {
            review: false,
            ..open_policy()
        };
        let (hub, mut ui, _store) = hub_with(policy);
        let message = hub
            .add_proposal(NewProposal {
                conversation_id: "c1".into(),
                text: "hi".into(),
                direct: true,
                ..Default::default()
            })
            .unwrap();
        assert!(message.direct);
        ui.try_recv().unwrap();
        hub.hold(&message.id);
        hub.user_sent("c1");
        let UiEvent::ProposalStale(stale) = ui.try_recv().unwrap() else {
            panic!("the message is outdated");
        };
        assert!(!stale.direct);
    }

    #[test]
    fn files_survive_restart_and_only_the_current_draft_can_be_queued_once() {
        let (hub, _ui, store) = hub_with(open_policy());
        let proposal = hub
            .add_proposal(NewProposal {
                conversation_id: "c1".into(),
                files: vec![
                    ProposalFile {
                        name: "notes.md".into(),
                        path: None,
                        bytes: Arc::new(b"# Notes".to_vec()),
                    },
                    ProposalFile {
                        name: "report.pdf".into(),
                        path: Some(r"C:\Work\report.pdf".into()),
                        bytes: Arc::new(b"%PDF".to_vec()),
                    },
                ],
                ..Default::default()
            })
            .unwrap();
        let (sender, _receiver) = unbounded_channel();
        let restored = AgentHub::new(store.clone(), open_policy(), sender);
        restored.restore_pending().unwrap();
        assert_eq!(restored.pending_proposal("c1"), Some(proposal.clone()));
        let record = store::OutboxRecord {
            id: "outgoing".into(),
            conversation_id: "c1".into(),
            target: store::OutboxTarget::Flat,
            thread_root_id: None,
            payload: "{}".into(),
            images: Vec::new(),
            state: store::OutboxState::Sending,
            last_error: None,
            created_at: now_millis(),
        };
        let older = Proposal {
            id: "older".to_owned(),
            ..proposal.clone()
        };
        assert!(!restored.queue_uploaded(&older, &record).unwrap());
        assert!(store.sending_outbox().unwrap().is_empty());
        assert!(restored.queue_uploaded(&proposal, &record).unwrap());
        assert!(!restored.queue_uploaded(&proposal, &record).unwrap());
        assert_eq!(store.sending_outbox().unwrap(), vec![record]);
        assert_eq!(store.agent_proposal_image_count(&proposal.id).unwrap(), 0);
        assert!(store.pending_agent_proposals().unwrap().is_empty());
    }

    #[test]
    fn images_by_path_survive_restart_and_keep_synthetic_names() {
        let (hub, _ui, store) = hub_with(open_policy());
        let proposal = hub
            .add_proposal(NewProposal {
                conversation_id: "c1".into(),
                text: "look".into(),
                images: vec![
                    ProposalImage {
                        name: "image-1.png".into(),
                        mime_type: "image/png".into(),
                        path: None,
                        bytes: Arc::new(vec![1, 2, 3]),
                    },
                    ProposalImage {
                        name: "image-2.jpg".into(),
                        mime_type: "image/jpeg".into(),
                        path: Some(r"C:\Pictures\diagram.bin".into()),
                        bytes: Arc::new(vec![4, 5, 6]),
                    },
                    ProposalImage {
                        name: "image-3.webp".into(),
                        mime_type: "image/webp".into(),
                        path: Some("/home/me/chart.png".into()),
                        bytes: Arc::new(vec![7, 8, 9]),
                    },
                ],
                ..Default::default()
            })
            .unwrap();
        let (sender, _receiver) = unbounded_channel();
        let restored = AgentHub::new(store, open_policy(), sender);
        restored.restore_pending().unwrap();
        assert_eq!(restored.pending_proposal("c1"), Some(proposal));
    }

    #[test]
    fn an_image_with_a_path_needs_review_by_default() {
        let policy = AgentPolicy {
            review: false,
            ..open_policy()
        };
        let (hub, _ui, _store) = hub_with(policy);
        hub.grant_free_writing(
            "c1",
            Utc::now() + chrono::Duration::minutes(30),
            None,
            None,
            true,
        );
        let proposal = hub
            .add_proposal(NewProposal {
                conversation_id: "c1".into(),
                text: "look".into(),
                images: vec![ProposalImage {
                    name: "image-1.png".into(),
                    mime_type: "image/png".into(),
                    path: Some("/home/me/chart.png".into()),
                    bytes: Arc::new(vec![1, 2, 3]),
                }],
                direct: true,
                ..Default::default()
            })
            .unwrap();
        assert!(!proposal.direct);
    }

    #[test]
    fn a_revision_of_a_draft_without_text_names_its_files() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let file = |name: &str| ProposalFile {
            name: name.into(),
            path: None,
            bytes: Arc::new(vec![1]),
        };
        let proposal = hub
            .add_proposal(NewProposal {
                conversation_id: "c1".into(),
                files: vec![file("notes.md"), file("report.pdf")],
                ..Default::default()
            })
            .unwrap();
        let revision = hub.request_revision(&proposal.id, "shorter").unwrap();
        assert_eq!(revision.summary(), "notes.md, report.pdf");
        assert_eq!(
            revision.original_text, "",
            "writing it yourself starts without text"
        );
    }

    #[test]
    fn captions_update_partials_and_clear() {
        let (hub, _ui, _store) = hub_with(open_policy());
        hub.push_caption("c1", "1", "Ana", "Hel");
        hub.push_caption("c1", "1", "Ana", "Hello");
        hub.push_caption("c1", "2", "Bo", "Hi");
        let lines = hub.live_captions("c1");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "Hello");
        assert!(hub.live_captions("c2").is_empty());
        hub.clear_captions("c1");
        assert!(hub.live_captions("c1").is_empty());
    }

    #[tokio::test]
    async fn waiting_without_a_cursor_only_sees_new_events() {
        let (hub, _ui, _store) = hub_with(open_policy());
        hub.user_typing("c1");
        let (events, next) = hub.wait_events(None, SHORT).await;
        assert!(events.is_empty());
        assert_eq!(next, 1);
        hub.user_typing("c1");
        let (events, next) = hub.wait_events(Some(next), SHORT).await;
        assert_eq!(events.len(), 1);
        assert_eq!(next, 2);
    }

    #[tokio::test]
    async fn a_cursor_from_before_a_restart_starts_over() {
        let (hub, _ui, _store) = hub_with(open_policy());
        hub.user_typing("c1");
        let (events, next) = hub.wait_events(Some(500), SHORT).await;
        assert_eq!(events.len(), 1);
        assert_eq!(next, 1);
    }

    #[tokio::test]
    async fn a_waiter_wakes_when_an_event_arrives() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let waiter = {
            let hub = hub.clone();
            tokio::spawn(async move { hub.wait_events(None, Duration::from_secs(5)).await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        hub.message_arrived(
            "c1",
            "m1",
            false,
            Utc::now(),
            Some("Ada".to_owned()),
            "hello",
        );
        let (events, next) = waiter.await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(next, events[0].seq);
    }

    #[tokio::test]
    async fn events_are_filtered_by_the_policy_at_read_time() {
        let policy = AgentPolicy {
            chats: Access::Selected(["c1".to_owned()].into()),
            channels: Access::None,
            ..open_policy()
        };
        let (hub, _ui, _store) = hub_with(policy);
        hub.user_typing("c1");
        hub.user_typing("c2");
        let (events, next) = hub.wait_events(Some(0), SHORT).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind.conversation_id(), "c1");
        assert_eq!(next, 2);
        hub.set_policy(AgentPolicy::default());
        assert!(hub.wait_events(Some(0), SHORT).await.0.is_empty());
    }

    #[test]
    fn the_ring_buffer_drops_the_oldest_events() {
        let (hub, _ui, _store) = hub_with(open_policy());
        for _ in 0..EVENT_CAPACITY + 5 {
            hub.user_typing("c1");
        }
        let state = hub.lock();
        assert_eq!(state.events.len(), EVENT_CAPACITY);
        assert_eq!(state.events[0].seq, 6);
        assert_eq!(state.last_seq, EVENT_CAPACITY as u64 + 5);
    }

    #[test]
    fn reaction_proposals_live_beside_the_message_proposal() {
        let (hub, mut ui, _store) = hub_with(open_policy());
        let proposal = propose(&hub, "c1", "hi");
        let first = react(&hub, "c1", "m1");
        let second = react(&hub, "c1", "m2");
        assert_eq!(hub.pending_proposal("c1"), Some(proposal.clone()));
        assert_eq!(hub.pending_reactions("c1").len(), 2);
        assert_eq!(ui.try_recv().unwrap(), UiEvent::ProposalChanged(proposal));
        assert_eq!(
            ui.try_recv().unwrap(),
            UiEvent::ReactionProposalChanged(first)
        );
        assert_eq!(
            ui.try_recv().unwrap(),
            UiEvent::ReactionProposalChanged(second)
        );
        assert!(hub.lock().events.is_empty());
    }

    #[test]
    fn a_second_reaction_on_the_same_message_replaces_the_first_as_superseded() {
        let (hub, _ui, store) = hub_with(open_policy());
        react(&hub, "c1", "m1");
        let second = react(&hub, "c1", "m1");
        assert_eq!(hub.pending_reactions("c1"), [second.clone()]);
        assert_eq!(store.pending_agent_reactions().unwrap().len(), 1);
        assert!(matches!(
            hub.lock().events[0].kind,
            EventKind::ReactionResolved {
                outcome: ReactionOutcome::Superseded,
                ..
            }
        ));
    }

    #[test]
    fn resolving_a_reaction_leaves_the_message_proposal_alone() {
        let (hub, mut ui, store) = hub_with(open_policy());
        let proposal = propose(&hub, "c1", "hi");
        let reaction = react(&hub, "c1", "m1");
        while ui.try_recv().is_ok() {}
        assert!(hub.resolve_reaction(&reaction.id, ReactionOutcome::Accepted));
        assert!(!hub.resolve_reaction(&reaction.id, ReactionOutcome::Accepted));
        assert_eq!(hub.pending_proposal("c1"), Some(proposal));
        assert!(store.pending_agent_reactions().unwrap().is_empty());
        assert_eq!(
            ui.try_recv().unwrap(),
            UiEvent::ReactionProposalRemoved {
                conversation_id: "c1".to_owned(),
                message_id: "m1".to_owned()
            }
        );
        assert!(matches!(
            hub.lock().events[0].kind,
            EventKind::ReactionResolved {
                outcome: ReactionOutcome::Accepted,
                ..
            }
        ));
    }

    #[test]
    fn an_edit_or_delete_survives_a_restart_and_reports_its_action() {
        let (hub, _ui, store) = hub_with(open_policy());
        let edit = hub
            .add_reaction_proposal(NewReactionProposal {
                conversation_id: "c1".to_owned(),
                message_id: "m1".to_owned(),
                action: MessageAction::Edit {
                    text: "green now, @Ada".to_owned(),
                    mentions: vec![ProposalMention {
                        user_id: "user-ada".to_owned(),
                        name: "Ada".to_owned(),
                    }],
                },
                ..NewReactionProposal::default()
            })
            .unwrap();
        let delete = hub
            .add_reaction_proposal(NewReactionProposal {
                conversation_id: "c1".to_owned(),
                message_id: "m2".to_owned(),
                action: MessageAction::Delete,
                ..NewReactionProposal::default()
            })
            .unwrap();
        let (sender, _receiver) = unbounded_channel();
        let restored = AgentHub::new(store, open_policy(), sender);
        restored.restore_pending().unwrap();
        let mut pending = restored.pending_reactions("c1");
        pending.sort_by(|left, right| left.message_id.cmp(&right.message_id));
        assert_eq!(pending, [edit.clone(), delete]);
        assert!(restored.resolve_reaction(&edit.id, ReactionOutcome::Discarded));
        assert!(matches!(
            &restored.lock().events[0].kind,
            EventKind::MessageChangeResolved {
                action: "edit",
                outcome: ReactionOutcome::Discarded,
                ..
            }
        ));
    }

    #[test]
    fn restore_pending_reloads_reaction_proposals() {
        let (hub, _ui, store) = hub_with(open_policy());
        let reaction = react(&hub, "c1", "m1");
        let (sender, mut receiver) = unbounded_channel();
        let restored = AgentHub::new(store, open_policy(), sender);
        restored.restore_pending().unwrap();
        assert_eq!(restored.pending_reactions("c1"), [reaction.clone()]);
        assert_eq!(
            receiver.try_recv().unwrap(),
            UiEvent::ReactionProposalChanged(reaction)
        );
    }

    fn propose_with_image(hub: &AgentHub, conversation_id: &str) -> Proposal {
        hub.add_proposal(NewProposal {
            conversation_id: conversation_id.to_owned(),
            text: "look".to_owned(),
            images: vec![ProposalImage {
                name: "image-1.png".to_owned(),
                mime_type: "image/png".to_owned(),
                path: None,
                bytes: Arc::new(vec![1, 2, 3]),
            }],
            ..NewProposal::default()
        })
        .unwrap()
    }

    #[test]
    fn proposal_images_are_deleted_when_the_proposal_ends() {
        let (hub, _ui, store) = hub_with(open_policy());
        let count = |proposal: &Proposal| store.agent_proposal_image_count(&proposal.id).unwrap();

        let resolved = propose_with_image(&hub, "c1");
        assert_eq!(count(&resolved), 1);
        hub.resolve(&resolved.id, Outcome::Sent);
        assert_eq!(count(&resolved), 0);

        let superseded = propose_with_image(&hub, "c2");
        let current = propose_with_image(&hub, "c2");
        assert_eq!(count(&superseded), 0);
        assert_eq!(count(&current), 1);

        hub.user_sent("c2");
        assert_eq!(count(&current), 0);
    }

    #[test]
    fn the_restore_sweep_drops_images_of_proposals_that_are_not_pending() {
        let (hub, _ui, store) = hub_with(open_policy());
        let kept = propose_with_image(&hub, "c1");
        store
            .insert_agent_proposal(&AgentProposalRecord {
                id: "old".to_owned(),
                conversation_id: "c3".to_owned(),
                reply_to_message_id: None,
                subject: None,
                text: "x".to_owned(),
                send_at: None,
                forward: None,
                messages: Vec::new(),
                importance: Default::default(),
                gif: None,
                mentions: Vec::new(),
                images: vec![AttachmentImage {
                    name: "i".to_owned(),
                    format: "image/png".to_owned(),
                    bytes: vec![9],
                    width: None,
                    height: None,
                }],
                agent: None,
                session_id: None,
                writer: None,
                created_at: now_millis(),
                state: "sent".to_owned(),
                resolved_at: None,
            })
            .unwrap();
        assert_eq!(store.agent_proposal_image_count("old").unwrap(), 1);
        let (sender, _receiver) = unbounded_channel();
        AgentHub::new(store.clone(), open_policy(), sender)
            .restore_pending()
            .unwrap();
        assert_eq!(store.agent_proposal_image_count(&kept.id).unwrap(), 1);
        assert_eq!(store.agent_proposal_image_count("old").unwrap(), 0);
    }

    #[test]
    fn a_renamed_session_keeps_every_credential_and_revokes_them_together() {
        let (hub, _receiver, _store) = hub_with(open_policy());
        let launched = hub.session_token("launched");
        let joined = hub.session_token("named-by-cli");
        hub.rename_session_tokens("launched", "named-by-cli");
        assert!([&launched, &joined].contains(&&hub.session_token("named-by-cli")));
        for token in [&launched, &joined] {
            assert_eq!(
                hub.authenticate_session(token).as_deref(),
                Some("named-by-cli")
            );
        }
        hub.revoke_session_token("named-by-cli");
        assert_eq!(hub.authenticate_session(&launched), None);
        assert_eq!(hub.authenticate_session(&joined), None);
    }

    fn wakeable_session(agent: &str) -> AppSession {
        AppSession {
            agent: Some(agent.to_owned()),
            can_be_woken: true,
        }
    }

    #[test]
    fn a_session_that_cannot_be_resumed_is_refused_a_wakeup_on_every_call() {
        let (hub, mut events, _store) = hub_with(open_policy());
        let schedule =
            |session: &str| hub.schedule_wakeup(session, Duration::from_secs(600), "check", "PR");
        let sessions = |codex_can_be_woken: bool| {
            HashMap::from([
                (
                    "codex-run".to_owned(),
                    AppSession {
                        agent: Some("codex".to_owned()),
                        can_be_woken: codex_can_be_woken,
                    },
                ),
                ("claude-run".to_owned(), wakeable_session("claude")),
            ])
        };
        assert_eq!(schedule("codex-run").unwrap_err(), NOT_AN_APP_SESSION);
        hub.set_app_sessions(sessions(false));
        for _ in 0..2 {
            assert_eq!(schedule("codex-run").unwrap_err(), CANNOT_BE_WOKEN);
        }
        assert!(events.try_recv().is_err());
        for _ in 0..2 {
            let wakeup = schedule("claude-run").unwrap();
            assert_eq!(events.try_recv().unwrap(), UiEvent::WakeupScheduled(wakeup));
        }
        hub.set_app_sessions(sessions(true));
        assert!(schedule("codex-run").is_ok());
    }

    #[test]
    fn only_sessions_the_app_started_can_schedule_a_wakeup() {
        let (hub, mut events, _store) = hub_with(open_policy());
        assert!(
            hub.schedule_wakeup("desktop", Duration::from_secs(600), "check", "PR")
                .is_err()
        );
        hub.set_app_sessions(HashMap::from([(
            "app-run".to_owned(),
            wakeable_session("claude"),
        )]));
        let before = Utc::now();
        let wakeup = hub
            .schedule_wakeup("app-run", Duration::from_secs(5), "check CI", "PR 7")
            .unwrap();
        assert!(wakeup.due_at >= before + chrono::Duration::seconds(60));
        assert_eq!(events.try_recv().unwrap(), UiEvent::WakeupScheduled(wakeup));
    }

    #[test]
    fn a_follow_up_needs_a_wakeable_session_and_a_readable_conversation() {
        let (hub, mut events, store) = hub_with(open_policy());
        seed_chats(&store, &["19:alpha@thread.v2"]);
        let follow = |session: &str, conversation: &str| {
            hub.follow_up(
                session,
                conversation,
                None,
                Duration::from_secs(5),
                "nudge them",
            )
        };
        assert!(
            follow("desktop", "19:alpha@thread.v2")
                .unwrap_err()
                .starts_with("no follow-up was scheduled")
        );
        hub.set_app_sessions(HashMap::from([(
            "app-run".to_owned(),
            wakeable_session("claude"),
        )]));
        assert!(follow("app-run", "19:unknown@thread.v2").is_err());
        let before = Utc::now();
        let follow_up = follow("app-run", "19:alpha@thread.v2").unwrap();
        assert_eq!(follow_up.after_seconds, 60);
        assert!(follow_up.due_at >= before + chrono::Duration::seconds(60));
        assert_eq!(
            events.try_recv().unwrap(),
            UiEvent::FollowUpScheduled(follow_up)
        );

        let sent = before - chrono::Duration::hours(2);
        let hour = Duration::from_secs(3600);
        let late = hub
            .follow_up("app-run", "19:alpha@thread.v2", Some(sent), hour, "nudge")
            .unwrap();
        assert_eq!(late.base_at, sent, "a reply of an hour ago still counts");
        assert!(late.due_at >= before + chrono::Duration::seconds(60));
    }

    fn seed_chats(store: &Store, ids: &[&str]) {
        let records: Vec<store::ChatRecord> = ids
            .iter()
            .map(|id| store::ChatRecord {
                id: (*id).to_owned(),
                ..store::ChatRecord::default()
            })
            .collect();
        store.upsert_chats(&records).unwrap();
    }

    #[tokio::test]
    async fn wait_events_quiet_for_batches_activity_until_quiet() {
        let (hub, _events, store) = hub_with(open_policy());
        seed_chats(&store, &["c1"]);
        let cursor = hub.last_seq();
        let hub_bg = hub.clone();
        let start = tokio::time::Instant::now();
        let emitter = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            hub_bg.message_arrived("c1", "m1", false, Utc::now(), None, "one");
            tokio::time::sleep(Duration::from_millis(80)).await;
            hub_bg.user_typing("c1");
            tokio::time::sleep(Duration::from_millis(80)).await;
            hub_bg.user_sent("c1");
        });

        let (events, next) = hub
            .wait_events_quiet_for(
                Some(cursor),
                Duration::from_secs(3),
                Duration::from_millis(250),
                &[],
                &EventName::ALL,
            )
            .await;
        emitter.await.unwrap();
        let elapsed = start.elapsed();

        assert_eq!(events.len(), 3);
        assert!(matches!(events[0].kind, EventKind::NewMessage { .. }));
        assert!(matches!(events[1].kind, EventKind::UserTyping { .. }));
        assert!(matches!(events[2].kind, EventKind::UserSent { .. }));
        assert_eq!(next, events[2].seq);
        assert!(
            elapsed >= Duration::from_millis(400),
            "expected quiet reset across burst, elapsed={elapsed:?}"
        );
    }

    fn edited(conversation_id: &str) -> EventKind {
        EventKind::MessageEdited {
            conversation_id: conversation_id.to_owned(),
            message_id: "m1".to_owned(),
            sender: Some("Ada".to_owned()),
            own: false,
            edited_at: Utc::now(),
            preview: "new text".to_owned(),
        }
    }

    #[tokio::test]
    async fn an_event_reaches_only_who_asked_for_its_type() {
        let (hub, _events, store) = hub_with(open_policy());
        seed_chats(&store, &["c1"]);
        let cursor = hub.last_seq();
        hub.message_arrived("c1", "theirs", false, Utc::now(), None, "theirs");
        hub.message_arrived("c1", "mine", true, Utc::now(), None, "mine");
        hub.push_at(edited("c1"), Utc::now());

        let short = Duration::from_millis(30);
        let unasked = [EventName::ReactionChanged, EventName::MessageDeleted];
        let (events, next) = hub.wait_events_of(Some(cursor), short, &unasked).await;
        assert!(events.is_empty(), "{events:?}");
        assert_eq!(next, hub.last_seq());

        for (asked, message) in [
            (EventName::NewMessage, "theirs"),
            (EventName::OwnMessage, "mine"),
        ] {
            let (events, _) = hub.wait_events_of(Some(cursor), short, &[asked]).await;
            assert_eq!(events.len(), 1);
            let event = serde_json::to_value(&events[0]).unwrap();
            assert_eq!(event["type"], asked.as_str());
            assert_eq!(event["message_id"], message);
        }
        assert_eq!(hub.wait_events(Some(cursor), short).await.0.len(), 3);
    }

    #[test]
    fn a_caller_that_names_no_known_type_hears_which_there_are() {
        let parse = |names: &[&str]| {
            let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
            EventName::parse_all(&names)
        };
        for names in [&[][..], &["new_message", "new_mesage"]] {
            let error = parse(names).unwrap_err();
            for known in EventName::ALL {
                assert!(error.contains(known.as_str()), "{error}");
            }
        }
        let all = EventName::ALL.map(EventName::as_str);
        assert_eq!(parse(&all).unwrap(), EventName::ALL);
    }

    #[tokio::test]
    async fn the_connection_is_told_only_when_asked_for_and_with_mcp_on() {
        let (hub, _events, _store) = hub_with(open_policy());
        let short = Duration::from_millis(30);
        let asked = [EventName::ConnectionChanged];
        hub.connection_changed(LiveConnection::Lost);
        let (events, _) = hub.wait_events_of(Some(0), short, &asked).await;
        assert_eq!(events.len(), 1);
        assert_eq!(serde_json::to_value(&events[0]).unwrap()["state"], "lost");
        let other = [EventName::NewMessage];
        assert!(
            hub.wait_events_of(Some(0), short, &other)
                .await
                .0
                .is_empty()
        );

        hub.set_policy(AgentPolicy::default());
        let (events, _) = hub.wait_events_of(Some(0), short, &asked).await;
        assert!(events.is_empty(), "MCP is off");
    }

    #[tokio::test]
    async fn an_event_nobody_asked_for_does_not_hold_back_a_quiet_chat() {
        let (hub, _events, store) = hub_with(open_policy());
        seed_chats(&store, &["c1"]);
        let cursor = hub.last_seq();
        hub.message_arrived("c1", "m1", false, Utc::now(), None, "one");
        tokio::time::sleep(Duration::from_millis(150)).await;
        hub.message_arrived("c1", "mine", true, Utc::now(), None, "mine");
        hub.push_at(
            EventKind::UserTyping {
                conversation_id: "c1".to_owned(),
            },
            Utc::now(),
        );
        let quiet = Duration::from_millis(100);
        let asked = [EventName::NewMessage];
        let (events, _) = hub
            .wait_events_quiet_for(Some(cursor), Duration::ZERO, quiet, &[], &asked)
            .await;
        assert_eq!(events.len(), 1);
    }

    #[tokio::test]
    async fn edits_and_deletions_in_a_chat_that_is_not_allowed_stay_hidden() {
        let (hub, _events, store) = hub_with(AgentPolicy {
            chats: Access::Selected(["c1".to_owned()].into()),
            channels: Access::None,
            ..open_policy()
        });
        seed_chats(&store, &["c1", "secret"]);
        let cursor = hub.last_seq();
        hub.push_at(edited("secret"), Utc::now());
        hub.push_at(
            EventKind::MessageDeleted {
                conversation_id: "secret".to_owned(),
                message_id: "m2".to_owned(),
                sender: None,
                own: false,
            },
            Utc::now(),
        );
        hub.push_at(edited("c1"), Utc::now());
        let asked = [EventName::MessageEdited, EventName::MessageDeleted];
        let (events, _) = hub
            .wait_events_of(Some(cursor), Duration::from_millis(30), &asked)
            .await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind.conversation_id(), "c1");
    }

    #[tokio::test]
    async fn wait_events_quiet_for_returns_immediately_for_control_event() {
        let (hub, _events, store) = hub_with(open_policy());
        seed_chats(&store, &["c1"]);
        let cursor = hub.last_seq();
        let proposal = propose(&hub, "c1", "hello");
        hub.message_arrived("c1", "m1", false, Utc::now(), None, "one");
        let hub_bg = hub.clone();
        let proposal_id = proposal.id.clone();
        let start = tokio::time::Instant::now();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            hub_bg.resolve(&proposal_id, Outcome::Sent);
        });

        let (events, next) = hub
            .wait_events_quiet_for(
                Some(cursor),
                Duration::from_secs(3),
                Duration::from_secs(5),
                &[],
                &EventName::ALL,
            )
            .await;

        assert_eq!(events.len(), 2);
        assert!(matches!(events[0].kind, EventKind::NewMessage { .. }));
        assert!(matches!(events[1].kind, EventKind::ProposalResolved { .. }));
        assert_eq!(next, events[1].seq);
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn wait_events_quiet_for_returns_empty_and_keeps_cursor_on_timeout() {
        let (hub, _events, store) = hub_with(open_policy());
        seed_chats(&store, &["c1"]);
        let cursor = hub.last_seq();
        hub.message_arrived("c1", "m1", false, Utc::now(), None, "one");
        let arrived = tokio::time::Instant::now();

        // A zero-timeout poll (used when unseen outcomes are ready) leaves held events intact.
        let (events, next) = hub
            .wait_events_quiet_for(
                Some(cursor),
                Duration::ZERO,
                Duration::from_millis(600),
                &[],
                &EventName::ALL,
            )
            .await;
        assert!(events.is_empty());
        assert_eq!(next, cursor);

        let (events, next) = hub
            .wait_events_quiet_for(
                Some(cursor),
                Duration::from_millis(350),
                Duration::from_millis(600),
                &[],
                &EventName::ALL,
            )
            .await;
        assert!(events.is_empty());
        assert_eq!(next, cursor);

        let (events, next) = hub
            .wait_events_quiet_for(
                Some(next),
                Duration::from_secs(2),
                Duration::from_millis(600),
                &[],
                &EventName::ALL,
            )
            .await;
        let total = arrived.elapsed();
        assert_eq!(events.len(), 1);
        assert_eq!(next, events[0].seq);
        // Reusing `received_at` finishes around 600ms; restarting the full 600ms window from
        // call 2 after the 350ms wait would take at least 950ms.
        assert!(
            total < Duration::from_millis(820),
            "expected follow-up wait to reuse received_at, total={total:?}"
        );
    }

    #[tokio::test]
    async fn wait_events_quiet_for_returns_when_one_conversation_is_quiet() {
        let (hub, _events, store) = hub_with(open_policy());
        seed_chats(&store, &["quiet", "busy"]);
        let cursor = hub.last_seq();
        hub.message_arrived("quiet", "m1", false, Utc::now(), None, "one");
        let hub_bg = hub.clone();
        let start = tokio::time::Instant::now();
        let spammer = tokio::spawn(async move {
            for _ in 0..8 {
                tokio::time::sleep(Duration::from_millis(80)).await;
                hub_bg.user_typing("busy");
            }
        });

        let (events, next) = hub
            .wait_events_quiet_for(
                Some(cursor),
                Duration::from_secs(2),
                Duration::from_millis(220),
                &[],
                &EventName::ALL,
            )
            .await;
        let elapsed = start.elapsed();
        spammer.await.unwrap();

        assert!(
            events
                .iter()
                .any(|event| event.kind.conversation_id() == "quiet")
        );
        assert_eq!(next, events.last().unwrap().seq);
        assert!(
            elapsed < Duration::from_millis(550),
            "busy chat starved quiet chat: {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn wait_events_quiet_for_ignores_disallowed_conversation_activity() {
        let policy = AgentPolicy {
            enabled: true,
            chats: Access::Selected(["allowed".to_owned()].into_iter().collect()),
            channels: Access::None,
            ..AgentPolicy::default()
        };
        let (hub, _events, store) = hub_with(policy);
        seed_chats(&store, &["allowed", "secret"]);
        let cursor = hub.last_seq();
        hub.message_arrived("allowed", "m1", false, Utc::now(), None, "one");
        let hub_bg = hub.clone();
        let start = tokio::time::Instant::now();
        let spammer = tokio::spawn(async move {
            for _ in 0..8 {
                tokio::time::sleep(Duration::from_millis(80)).await;
                hub_bg.user_typing("secret");
            }
        });

        let (events, _) = hub
            .wait_events_quiet_for(
                Some(cursor),
                Duration::from_secs(2),
                Duration::from_millis(200),
                &[],
                &EventName::ALL,
            )
            .await;
        let elapsed = start.elapsed();
        spammer.await.unwrap();

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind.conversation_id(), "allowed");
        assert!(
            elapsed < Duration::from_millis(550),
            "disallowed chat activity delayed quiet wait: {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn wait_events_quiet_for_ignores_unselected_chat_when_channels_all() {
        let policy = AgentPolicy {
            enabled: true,
            chats: Access::Selected(["allowed".to_owned()].into_iter().collect()),
            channels: Access::All,
            ..AgentPolicy::default()
        };
        let (hub, _events, store) = hub_with(policy);
        seed_chats(&store, &["allowed", "unselected"]);
        let cursor = hub.last_seq();
        // Earlier activity in the unselected chat must NOT release `allowed` early, and later
        // activity in the unselected chat must NOT delay `allowed`.
        hub.user_typing("unselected");
        tokio::time::sleep(Duration::from_millis(200)).await;
        let allowed_at = tokio::time::Instant::now();
        hub.message_arrived("allowed", "m1", false, Utc::now(), None, "one");
        let hub_bg = hub.clone();
        let spammer = tokio::spawn(async move {
            for _ in 0..6 {
                tokio::time::sleep(Duration::from_millis(80)).await;
                hub_bg.user_typing("unselected");
            }
        });

        let (events, _) = hub
            .wait_events_quiet_for(
                Some(cursor),
                Duration::from_secs(2),
                Duration::from_millis(240),
                &[],
                &EventName::ALL,
            )
            .await;
        let waited_from_allowed = allowed_at.elapsed();
        spammer.await.unwrap();

        assert!(
            events
                .iter()
                .any(|event| event.kind.conversation_id() == "allowed")
        );
        assert!(
            waited_from_allowed >= Duration::from_millis(200),
            "unselected chat released allowed chat early: {waited_from_allowed:?}"
        );
        assert!(
            waited_from_allowed < Duration::from_millis(520),
            "unselected chat extended allowed chat wait: {waited_from_allowed:?}"
        );
    }

    #[tokio::test]
    async fn wait_events_quiet_for_already_quiet_and_zero_quiet_return_immediately() {
        let (hub, _events, store) = hub_with(open_policy());
        seed_chats(&store, &["c1"]);
        let cursor = hub.last_seq();
        hub.message_arrived("c1", "m1", false, Utc::now(), None, "one");
        let start = tokio::time::Instant::now();
        let (events, next) = hub
            .wait_events_quiet_for(
                Some(cursor),
                Duration::from_secs(2),
                Duration::ZERO,
                &[],
                &EventName::ALL,
            )
            .await;
        assert_eq!(events.len(), 1);
        assert_eq!(next, events[0].seq);
        assert!(start.elapsed() < Duration::from_millis(250));

        tokio::time::sleep(Duration::from_millis(220)).await;
        let start = tokio::time::Instant::now();
        let (events, next) = hub
            .wait_events_quiet_for(
                Some(cursor),
                Duration::from_secs(2),
                Duration::from_millis(120),
                &[],
                &EventName::ALL,
            )
            .await;
        assert_eq!(events.len(), 1);
        assert_eq!(next, events[0].seq);
        assert!(start.elapsed() < Duration::from_millis(250));
    }

    #[test]
    fn headless_refuses_reviewed_proposals_even_when_review_is_off() {
        let mut policy = open_policy();
        policy.review = false;
        let (hub, _events, _store) = hub_with(policy);
        hub.set_headless(true);

        let err = hub
            .propose_change(
                "19:chat@thread.v2".to_owned(),
                ReviewedChange::Leave,
                Some("claude".to_owned()),
            )
            .unwrap_err();
        assert_eq!(err, NO_WINDOW);

        let direct = hub
            .add_proposal(NewProposal {
                conversation_id: "19:chat@thread.v2".to_owned(),
                text: "hello".to_owned(),
                direct: true,
                ..NewProposal::default()
            })
            .expect("direct message without review works headless");
        assert!(direct.direct);
    }
}
