use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::Serialize;
use store::{
    AgentMeetingRecord, AgentProposalMention, AgentProposalRecord, AgentReactionRecord,
    AttachmentImage, Store,
};
use subtle::ConstantTimeEq;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{Notify, Semaphore, oneshot};

use crate::outcomes::{OutcomeKind, Outcomes, UnseenOutcome};
use crate::policy::{Access, AgentPolicy, ConversationKind};
use crate::source::{MeetingDraft, ReactionInfo};
use crate::tokens::AgentTokens;

const EVENT_CAPACITY: usize = 1000;
const CAPTION_CAPACITY: usize = 2000;
const PENDING_STATE: &str = "pending";
/// A draft that is stored but not published yet. A start leaves it out.
const UNPUBLISHED_STATE: &str = "unpublished";
const PROPOSAL_PERMITS: usize = 4;
const MAX_PENDING_MEETINGS: usize = 5;
pub const MIN_WAKEUP_DELAY: Duration = Duration::from_secs(60);
pub const MAX_WAKEUP_DELAY: Duration = Duration::from_secs(24 * 60 * 60);
const FREE_WRITING_KEY: &str = "mcp.free_writing";
/// The agent reads it.
const SESSION_NOT_SAVED: &str = "rusty-teams could not save this session yet; try again shortly";
const REVISIONS_KEY: &str = "mcp.revisions";
const OUTCOMES_KEY: &str = "mcp.unseen_outcomes";
pub(crate) const NOT_AN_APP_SESSION: &str = "no wake-up was scheduled: this call doesn't come from a session rusty-teams can wake. If your client has its own scheduling, use that; otherwise finish now, or tell the user what to check later";
const CANNOT_BE_WOKEN: &str = "no wake-up was scheduled: this session can't be woken, because rusty-teams can't resume it with the agent's settings (a command needs \"--session-id {session_id}\"). Don't wait for one: finish now, or tell the user what to check later";
const WAKEUP_NOT_TAKEN: &str =
    "rusty-teams did not take the wake-up, it may be closing; nothing is scheduled";
/// How [`AgentHub::writer_identity`] starts the writer of a caller whose token proves an app session.
const SESSION_WRITER: &str = "session:";
const OTHER_WRITERS_CHANGE: &str = "another agent's reaction or change to this message is still pending; wait for its reaction_resolved or message_change_resolved event";
const OTHER_WRITERS_DRAFT: &str = "another agent's draft, or the changes the user asked it for, is still waiting for the user in this conversation; write again once the user has sent or discarded it";

/// A session rusty-teams started.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppSession {
    /// The agent launched in it (claude, codex, copilot), if known.
    pub agent: Option<String>,
    pub can_be_woken: bool,
}

/// When and with what `prompt` a run wants its session resumed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wakeup {
    pub due_at: DateTime<Utc>,
    pub prompt: String,
    pub reason: String,
}

/// A wakeup the app has yet to save. The call that asks for it waits for [`WakeupRequest::answer`],
/// and fails when the request is dropped without one.
pub struct WakeupRequest {
    pub wakeup: Wakeup,
    /// The token the call came with. It names the run that asks: the session alone does not,
    /// another run may follow in it.
    pub credential: String,
    answer: oneshot::Sender<Result<(), String>>,
}

impl WakeupRequest {
    pub fn new(
        wakeup: Wakeup,
        credential: String,
    ) -> (Self, oneshot::Receiver<Result<(), String>>) {
        let (answer, answered) = oneshot::channel();
        let request = WakeupRequest {
            wakeup,
            credential,
            answer,
        };
        (request, answered)
    }

    /// `Ok` only once the wakeup is saved. The agent reads the error.
    pub fn answer(self, saved: Result<(), String>) {
        let _ = self.answer.send(saved);
    }
}

/// Without the caller's token.
impl std::fmt::Debug for WakeupRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.wakeup.fmt(formatter)
    }
}

impl PartialEq for WakeupRequest {
    fn eq(&self, other: &Self) -> bool {
        self.wakeup == other.wakeup && self.credential == other.credential
    }
}

impl Eq for WakeupRequest {}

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
const UPLOAD_RUNNING: &str = "the files of your previous message in this conversation are still uploading; follow it with wait_for_event and write this one again after proposal_resolved. After proposal_held it waits for the user, and a new message would replace it";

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

impl Proposal {
    /// The text, or the file names of a draft that only has files.
    pub fn summary(&self) -> String {
        if !self.text.is_empty() {
            return self.text.clone();
        }
        let names: Vec<&str> = self.files.iter().map(|file| file.name.as_str()).collect();
        names.join(", ")
    }
}

impl Revision {
    /// As `Proposal::summary`.
    pub fn summary(&self) -> String {
        if self.original_text.is_empty() {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingProposal {
    pub id: String,
    pub draft: MeetingDraft,
    pub agent: Option<String>,
    pub session_id: Option<String>,
    pub created_at: DateTime<Utc>,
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
        /// Who proposed the meeting: no run of the app but theirs hears how it ended, and only
        /// they get the join link.
        #[serde(skip)]
        writer: Option<String>,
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
        return Ok(true);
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
    /// The names of the kinds, as `type` in JSON.
    pub const TYPES: [&'static str; 10] = [
        "new_message",
        "user_typing",
        "user_sent",
        "proposal_resolved",
        "reaction_resolved",
        "message_change_resolved",
        "reaction_changed",
        "proposal_held",
        "free_writing_changed",
        "meeting_resolved",
    ];

    /// Visibility for the `wait_for_event` tool. The notice that a user-granted write window
    /// closed still arrives when the access went with it.
    fn visible(&self, store: &Store, policy: &AgentPolicy) -> bool {
        match self {
            EventKind::MeetingResolved { .. } => policy.can_organize_meetings(),
            EventKind::FreeWritingChanged {
                closes_access: true,
                ..
            } => policy.enabled,
            other => events_readable(store, policy, other.conversation_id()),
        }
    }

    /// Strict visibility for `events/poll`: known conversation kinds use their own permission.
    /// A store lookup error is returned as `Err` so the polling window stops before that event.
    fn visible_to_events(&self, store: &Store, policy: &AgentPolicy) -> Result<bool, ()> {
        match self {
            EventKind::MeetingResolved { .. } => Ok(policy.can_organize_meetings()),
            EventKind::FreeWritingChanged {
                closes_access: true,
                ..
            } => Ok(policy.enabled),
            other => conversation_access(store, policy, other.conversation_id()),
        }
    }

    pub fn proposal_id(&self) -> Option<&str> {
        match self {
            EventKind::ProposalResolved { proposal_id, .. }
            | EventKind::ReactionResolved { proposal_id, .. }
            | EventKind::MessageChangeResolved { proposal_id, .. } => Some(proposal_id),
            _ => None,
        }
    }

    pub fn conversation_id(&self) -> &str {
        match self {
            EventKind::MeetingResolved { .. } => "",
            EventKind::NewMessage {
                conversation_id, ..
            }
            | EventKind::UserTyping { conversation_id }
            | EventKind::UserSent { conversation_id }
            | EventKind::ProposalResolved {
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
/// was addressed to, so another connection that can read the conversation cannot take over the
/// work, and not while the prompt of a run carries it.
///
/// A run hears of its own meetings only. A client with the user's token that lost its connection
/// cannot show that a meeting was its own: it still hears how the review of one from such a
/// client ended, without the join link ([`as_told_to`]).
fn addressed_to(event: &Event, state: &HubState, writers: Option<&[String]>) -> bool {
    match (&event.kind, writers) {
        (
            EventKind::ProposalResolved {
                proposal_id,
                conversation_id,
                outcome: Outcome::RevisionRequested,
                ..
            },
            Some(writers),
        ) => {
            !in_prompt(&state.in_prompts, proposal_id)
                && state
                    .revisions
                    .get(conversation_id)
                    .is_some_and(|revision| {
                        revision.proposal_id == *proposal_id && is_own(&revision.writer, writers)
                    })
        }
        (EventKind::MeetingResolved { writer, .. }, Some(writers)) => {
            is_own(writer, writers)
                || !writers.iter().any(|writer| of_session(writer))
                    && !writer.as_deref().is_some_and(of_session)
        }
        _ => true,
    }
}

/// The event as these writers get it: the join link of a meeting only goes to who proposed it.
fn as_told_to(event: &Event, writers: Option<&[String]>) -> Event {
    let mut event = event.clone();
    if let EventKind::MeetingResolved {
        writer, join_url, ..
    } = &mut event.kind
        && writers.is_some_and(|writers| !is_own(writer, writers))
    {
        *join_url = None;
    }
    event
}

#[derive(Debug, PartialEq, Eq)]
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
    WakeupRequested(WakeupRequest),
    RevisionRequested(Revision),
    AgentListening {
        conversation_id: String,
    },
}

#[derive(Default)]
struct HubState {
    policy: AgentPolicy,
    pending: HashMap<String, Proposal>,
    /// The pending draft of a conversation whose files are on their way up, by proposal id.
    uploading: HashMap<String, String>,
    pending_reactions: HashMap<(String, String), ReactionProposal>,
    executing_reactions: HashSet<String>,
    events: VecDeque<Event>,
    last_seq: u64,
    captions: HashMap<String, VecDeque<(u64, CaptionLine)>>,
    free_writing: HashMap<String, FreeWriting>,
    pending_meetings: Vec<MeetingProposal>,
    /// Who proposed each meeting that waits for review, by proposal id.
    meeting_writers: HashMap<String, String>,
    app_sessions: HashMap<String, AppSession>,
    session_tokens: HashMap<String, String>,
    /// The id a session goes on under, by the one it had ([`AgentHub::rename_session`]): a call
    /// that was being handled meanwhile still writes as the old one.
    renamed_sessions: HashMap<String, String>,
    /// By new id: the one the app last saved the session's run with, as long as it has not saved
    /// it with the new one ([`AgentHub::rename_session`]).
    unsaved_sessions: HashMap<String, String>,
    revisions: HashMap<String, Revision>,
    outcomes: Outcomes,
    /// Not all that was stored could be read at the start ([`AgentHub::restore_pending`]):
    /// [`AgentHub::store_session`] must not store what is here over it.
    restore_failed: bool,
    /// By run of the app: the drafts whose requested changes its prompt carries
    /// ([`AgentHub::withhold_carried`]).
    in_prompts: HashMap<u64, Vec<String>>,
    /// The calls that may write and are being handled, by the app session they came from. Each
    /// has a number of its own, counted up in `next_write`.
    writes: HashMap<String, BTreeSet<u64>>,
    next_write: u64,
    /// The latest accepted messages, oldest first.
    deliveries: VecDeque<Delivery>,
}

/// What became of an accepted message after it went to the outbox.
struct Delivery {
    proposal_id: String,
    outbox_id: String,
    result: Option<DeliveryResult>,
}

/// The id Teams gave the message, when it told one, or why it was not sent.
pub type DeliveryResult = Result<Option<String>, String>;

const DELIVERIES_KEPT: usize = 100;

pub struct AgentHub {
    state: Mutex<HubState>,
    wake: Notify,
    /// Told each time a call counted in `writes` has been handled.
    write_done: Notify,
    proposal_permits: Arc<Semaphore>,
    /// Held while older messages load.
    older_loads: Arc<tokio::sync::Mutex<()>>,
    store: Arc<Store>,
    ui: UnboundedSender<UiEvent>,
    tokens: AgentTokens,
    /// Identifies this process's event sequence so cursors from an earlier run are detected.
    epoch: String,
}

/// A call that may write, counted by [`AgentHub::begin_write`] until this is dropped.
pub struct WriteInFlight {
    hub: Arc<AgentHub>,
    credential: String,
    /// The session it was counted for, as that was called when the call began.
    session_id: String,
    number: u64,
}

impl WriteInFlight {
    pub(crate) fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Its session as that is called now: the count moves along when it gets another id.
    fn session_now<'a>(&self, state: &'a HubState) -> Option<&'a String> {
        let mut counted = state.writes.iter();
        counted.find_map(|(id, calls)| calls.contains(&self.number).then_some(id))
    }
}

impl Drop for WriteInFlight {
    fn drop(&mut self) {
        {
            let mut state = self.hub.lock();
            // By number: the session may have another id by now.
            state.writes.retain(|_, calls| {
                calls.remove(&self.number);
                !calls.is_empty()
            });
        }
        self.hub.write_done.notify_waiters();
    }
}

impl AgentHub {
    pub fn new(store: Arc<Store>, policy: AgentPolicy, ui: UnboundedSender<UiEvent>) -> Arc<Self> {
        Arc::new(AgentHub {
            state: Mutex::new(HubState {
                policy,
                ..HubState::default()
            }),
            wake: Notify::new(),
            write_done: Notify::new(),
            proposal_permits: Arc::new(Semaphore::new(PROPOSAL_PERMITS)),
            older_loads: Arc::default(),
            store,
            ui,
            tokens: AgentTokens::default(),
            epoch: uuid::Uuid::new_v4().simple().to_string(),
        })
    }

    /// The tokens handed to single agents. They outlive a restart of the server.
    pub fn tokens(&self) -> &AgentTokens {
        &self.tokens
    }

    pub fn proposal_permits(&self) -> Arc<Semaphore> {
        self.proposal_permits.clone()
    }

    /// Counts a call that may write from the app session `credential`, the token it came with,
    /// proves, until the guard is dropped, when its handler and what that started have finished.
    /// `None` when the token has been taken back since the server let its request in: the call is
    /// refused.
    pub fn begin_write(self: &Arc<Self>, credential: &str) -> Option<WriteInFlight> {
        let mut state = self.lock();
        // Under the lock `take_back` takes a credential back under: a call is either counted
        // below the mark of its run's end or refused, never let through uncounted.
        let session_id = self.session_by(&state, credential)?;
        let number = state.next_write;
        state.next_write += 1;
        let calls = state.writes.entry(session_id.clone()).or_default();
        calls.insert(number);
        Some(WriteInFlight {
            hub: self.clone(),
            credential: credential.to_owned(),
            session_id,
            number,
        })
    }

    /// The app session `credential` proves, as it is called now. By the token alone: the id the
    /// session had when the request came in can be another run's by now.
    fn session_by(&self, state: &HubState, credential: &str) -> Option<String> {
        let known = state.session_tokens.get(credential).cloned();
        known.or_else(|| self.tokens.session_of(credential))
    }

    /// `writers` as they are called now: a call can have noted its session before that got another
    /// id, and a new run can have the old one since. So the credential says which session it is.
    /// Without one that does, the id is followed to its new name.
    fn writers_now(
        &self,
        state: &HubState,
        credential: Option<&str>,
        writers: &[String],
    ) -> Vec<String> {
        let session = credential.and_then(|credential| self.session_by(state, credential));
        let now = |writer: &String| match &session {
            Some(session) if of_session(writer) => format!("{SESSION_WRITER}{session}"),
            _ => {
                let mut writer = Some(writer.clone());
                follow_rename(state, &mut writer, &mut None);
                writer.unwrap_or_default()
            }
        };
        writers.iter().map(now).collect()
    }

    /// See [`AgentHub::session_by`]. `None` for the global token, one of the panel, and one that
    /// was taken back.
    pub(crate) fn session_of(&self, credential: Option<&str>) -> Option<String> {
        self.session_by(&self.lock(), credential?)
    }

    fn credential_live(&self, state: &HubState, credential: &str) -> bool {
        state.session_tokens.contains_key(credential) || self.tokens.find(credential).is_some()
    }

    /// Whether a call that came with `credential` may still see and take anything: a run's
    /// token until it is taken back, the global token (`None`) always.
    pub fn call_live(&self, credential: Option<&str>) -> bool {
        credential.is_none_or(|credential| self.credential_live(&self.lock(), credential))
    }

    /// The run with the token `credential` took up its prompt: its calls go on
    /// ([`AgentTokens::hold`]).
    pub fn prompt_taken(&self, credential: &str) {
        self.tokens.set_held(credential, false);
        self.wake.notify_waiters();
    }

    pub(crate) fn waits_for_prompt(&self, credential: Option<&str>) -> bool {
        credential.is_some_and(|credential| self.tokens.is_held(credential))
    }

    /// Waits until the run that `credential` was given to took up its prompt, `limit` at most.
    /// Tells whether it did. The app hears of that from the adapter and the call from the agent,
    /// so a call can be a little early.
    pub(crate) async fn has_prompt(&self, credential: Option<&str>, limit: Duration) -> bool {
        let Some(credential) = credential else {
            return true;
        };
        let taken = async {
            loop {
                // Made before the check, so what happens in between still wakes it.
                let changed = self.wake.notified();
                if !self.tokens.is_held(credential) {
                    return;
                }
                changed.await;
            }
        };
        tokio::time::timeout(limit, taken).await.is_ok()
    }

    /// Whether a call that came with `credential` may name a file of this computer to attach. Not
    /// one with a run token ([`Grant::Session`](crate::tokens::Grant)): that is an ACP agent,
    /// which asks the app before it reads a file, and this app would read this one with rights the
    /// agent was not given.
    pub(crate) fn may_attach_local_files(&self, credential: Option<&str>) -> bool {
        credential.is_none_or(|credential| self.lock().session_tokens.contains_key(credential))
    }

    fn live(&self, state: &HubState, credential: Option<&str>) -> bool {
        credential.is_none_or(|credential| self.credential_live(state, credential))
    }

    /// Takes back `credentials`, session tokens or run tokens, and returns the mark that
    /// [`AgentHub::writes_settled`] waits to. Both in one step under the lock
    /// [`AgentHub::begin_write`] checks a credential under: a call it counted before is below
    /// the mark, and a later one is refused, also when the server had let its request in
    /// already. So a run's agent that sent a write and ended before the server took the
    /// request up cannot write after the run: the request is refused when it gets there.
    pub fn take_back(&self, credentials: &[String]) -> u64 {
        let mark = {
            let mut state = self.lock();
            state
                .session_tokens
                .retain(|token, _| !credentials.contains(token));
            for credential in credentials {
                self.tokens.revoke(credential);
            }
            state.next_write
        };
        // A wait for events of one of them ends now, not at its next turn.
        self.wake.notify_waiters();
        mark
    }

    /// Waits until every call that may write from the app session `session_id`, and that was
    /// counted below `mark` (see [`AgentHub::take_back`]), has been handled; one counted later
    /// does not hold it. The answer to a call does not tell that: the server finishes a call
    /// whose caller gave up or lost its connection, and what it writes lands after the caller
    /// saw the call fail.
    pub async fn writes_settled(&self, session_id: &str, mark: u64) {
        loop {
            // Made before the check, so a call that ends in between still wakes it.
            let done = self.write_done.notified();
            if !self.writes_pending(session_id, mark) {
                return;
            }
            done.await;
        }
    }

    /// Whether a call that may write from the app session `session_id`, and that was counted
    /// below `mark`, is still being handled: [`AgentHub::writes_settled`] waits for it.
    pub fn writes_pending(&self, session_id: &str, mark: u64) -> bool {
        self.lock()
            .writes
            .get(session_id)
            .and_then(|calls| calls.first())
            .is_some_and(|first| *first < mark)
    }

    pub(crate) fn older_loads(&self) -> &Arc<tokio::sync::Mutex<()>> {
        &self.older_loads
    }

    /// The credential a run the app starts presents instead of the global token; it proves its session.
    /// The same one until it is taken back, as when the run's agent ends: the next run of the
    /// session then gets another, so what the ended one still sends is refused.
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
        // A run under an id that a session once left is that session again, not its successor.
        state.renamed_sessions.remove(session_id);
        state
            .session_tokens
            .insert(token.clone(), session_id.to_owned());
        token
    }

    /// As [`AgentHub::session_token`] for a run over ACP: each run gets a token of its own
    /// ([`AgentTokens::for_run`]).
    pub fn run_token(&self, agent_id: &str, session_id: &str) -> String {
        let mut state = self.lock();
        state.renamed_sessions.remove(session_id);
        self.tokens.for_run(agent_id, session_id)
    }

    /// A CLI can name its session itself, also one it resumed. The session keeps its credential
    /// under the new id, and what it wrote: left under the old id, its own draft would refuse its
    /// next one as another agent's. [`AgentHub::store_session`] stores it.
    ///
    /// `saved` is false when the app could not save the run with the new id yet. Nothing is stored
    /// under that id until [`AgentHub::runs_saved`]: a restart would not find whose it is. What
    /// changes meanwhile is stored under the id the saved run has ([`stored_owner`]).
    pub fn rename_session(&self, from: &str, to: &str, saved: bool) {
        let mut guard = self.lock();
        let state = &mut *guard;
        let known = state.unsaved_sessions.remove(from);
        let known = known.unwrap_or_else(|| from.to_owned());
        if !saved && known != to {
            state.unsaved_sessions.insert(to.to_owned(), known);
        }
        let ids = state.session_tokens.values_mut();
        for session in ids.chain(state.renamed_sessions.values_mut()) {
            if session == from {
                *session = to.to_owned();
            }
        }
        self.tokens.rename_session(from, to);
        state
            .renamed_sessions
            .insert(from.to_owned(), to.to_owned());
        state.renamed_sessions.remove(to);
        // Until the app next lists its sessions.
        if let Some(agent) = state.app_sessions.get(from).cloned() {
            state.app_sessions.insert(to.to_owned(), agent);
        }
        if let Some(calls) = state.writes.remove(from) {
            state.writes.entry(to.to_owned()).or_default().extend(calls);
        }
        let old_writer = format!("{SESSION_WRITER}{from}");
        let new_writer = format!("{SESSION_WRITER}{to}");
        for proposal in state.pending.values_mut() {
            rename_owner(&mut proposal.writer, &mut proposal.session_id, from, to);
        }
        for reaction in state.pending_reactions.values_mut() {
            rename_owner(&mut reaction.writer, &mut reaction.session_id, from, to);
        }
        for meeting in &mut state.pending_meetings {
            rename_owner(&mut None, &mut meeting.session_id, from, to);
        }
        let resolved = state
            .events
            .iter_mut()
            .filter_map(|event| match &mut event.kind {
                EventKind::MeetingResolved { writer, .. } => writer.as_mut(),
                _ => None,
            });
        for writer in state.meeting_writers.values_mut().chain(resolved) {
            if *writer == old_writer {
                writer.clone_from(&new_writer);
            }
        }
        for revision in state.revisions.values_mut() {
            rename_owner(&mut revision.writer, &mut revision.session_id, from, to);
        }
        for grant in state.free_writing.values_mut() {
            if grant.holder.as_ref() == Some(&old_writer) {
                grant.holder = Some(new_writer.clone());
            }
        }
        state.outcomes.rename_writer(&old_writer, &new_writer);
    }

    /// A run has this session, or something it wrote still waits.
    pub fn session_in_use(&self, session_id: &str) -> bool {
        let state = &*self.lock();
        let owned = format!("{SESSION_WRITER}{session_id}");
        let drafts = state.pending.values().map(|draft| &draft.writer);
        let changes = state
            .pending_reactions
            .values()
            .map(|change| &change.writer);
        let revisions = state.revisions.values().map(|revision| &revision.writer);
        let grants = state.free_writing.values().map(|grant| &grant.holder);
        let outcomes = state.outcomes.unseen().iter();
        state.session_tokens.values().any(|id| id == session_id)
            || state
                .meeting_writers
                .values()
                .any(|writer| *writer == owned)
            || drafts
                .chain(changes)
                .chain(revisions)
                .chain(grants)
                .chain(outcomes.map(|outcome| &outcome.writer))
                .any(|writer| writer.as_ref() == Some(&owned))
    }

    /// The app saved its runs with the ids their sessions have now.
    pub fn runs_saved(&self) {
        self.lock().unsaved_sessions.clear();
    }

    /// False when [`AgentHub::store_session`] cannot succeed before the app starts again.
    pub fn can_store_sessions(&self) -> bool {
        !self.lock().restore_failed
    }

    /// Stores what the app session `session_id` owns as its own, once it was renamed and the app
    /// saved its run so. False when that failed: try it again.
    pub fn store_session(&self, session_id: &str) -> bool {
        let state = &*self.lock();
        if state.restore_failed {
            return false;
        }
        let writer = format!("{SESSION_WRITER}{session_id}");
        let owns = |other: &Option<String>, session: &Option<String>| match other {
            Some(other) => *other == writer,
            None => session.as_deref() == Some(session_id),
        };
        let drafts = state.pending.values();
        let changes = state.pending_reactions.values();
        let meetings = state.pending_meetings.iter();
        let ids: Vec<&str> = drafts
            .filter(|draft| owns(&draft.writer, &draft.session_id))
            .map(|draft| draft.id.as_str())
            .chain(
                changes
                    .filter(|change| owns(&change.writer, &change.session_id))
                    .map(|change| change.id.as_str()),
            )
            .chain(
                meetings
                    .filter(|meeting| owns(&None, &meeting.session_id))
                    .map(|meeting| meeting.id.as_str()),
            )
            .collect();
        let drafts_stored = self.store.set_agent_draft_owner(&ids, session_id, &writer);
        if let Err(error) = &drafts_stored {
            eprintln!("mcp: could not store the new session of waiting drafts: {error}");
        }
        let revisions = self.save_revisions(state);
        let free_writing = self.save_free_writing(state);
        let outcomes = self.save_outcomes(state);
        drafts_stored.is_ok() && revisions && free_writing && outcomes
    }

    pub fn revoke_session_token(&self, session_id: &str) {
        self.lock()
            .session_tokens
            .retain(|_, session| session != session_id);
        self.wake.notify_waiters();
    }

    pub fn clear_session_tokens(&self) {
        self.lock().session_tokens.clear();
        self.wake.notify_waiters();
    }

    pub(crate) fn authenticate_session(&self, presented: &str) -> Option<String> {
        self.lock()
            .session_tokens
            .iter()
            .find_map(|(token, session)| {
                bool::from(presented.as_bytes().ct_eq(token.as_bytes())).then(|| session.clone())
            })
    }

    /// Who a call writes as: the session its token proves, else its connection. `app_sessions` has
    /// no say in it: an ACP adapter has its token before the app can resume its session, or the
    /// app never can, and as a connection the run could replace another agent's draft.
    pub fn writer_identity(proven_session: Option<&str>, connection_id: &str) -> String {
        match proven_session {
            Some(session_id) => format!("{SESSION_WRITER}{session_id}"),
            None => format!("connection:{connection_id}"),
        }
    }

    /// The sessions rusty-teams started, by session id.
    pub fn set_app_sessions(&self, sessions: HashMap<String, AppSession>) {
        self.lock().app_sessions = sessions;
    }

    /// Who a window granted on this draft belongs to; a draft restored after a restart keeps only its app session.
    pub fn grant_holder(&self, proposal: &Proposal) -> Option<String> {
        let state = self.lock();
        // The caller's copy can be from before its session was renamed, and another run can have
        // the old id by now: what waits here names its owner.
        let proposal = state
            .pending
            .get(&proposal.conversation_id)
            .filter(|pending| pending.id == proposal.id)
            .unwrap_or(proposal);
        let (mut writer, mut session_id) = (proposal.writer.clone(), proposal.session_id.clone());
        follow_rename(&state, &mut writer, &mut session_id);
        scoped_writer(&state, writer.as_deref(), session_id.as_deref())
    }

    pub fn app_session_agent(&self, session_id: &str) -> Option<String> {
        self.lock().app_sessions.get(session_id)?.agent.clone()
    }

    /// Has the app save a wakeup for the run whose call `write` counts, and returns once it is
    /// saved, or with the error that says why it is not. The call stays counted meanwhile, so the
    /// run does not end before. The hub is not locked while this waits: the app locks it to save.
    pub async fn schedule_wakeup(
        &self,
        write: &WriteInFlight,
        delay: Duration,
        prompt: &str,
        reason: &str,
    ) -> Result<Wakeup, String> {
        {
            let state = self.lock();
            // As its session is called now: it may have got another id since the call began.
            let session = write.session_now(&state);
            match session.and_then(|id| state.app_sessions.get(id)) {
                None => return Err(NOT_AN_APP_SESSION.to_owned()),
                Some(session) if !session.can_be_woken => return Err(CANNOT_BE_WOKEN.to_owned()),
                Some(_) => {}
            }
        }
        let delay = delay.clamp(MIN_WAKEUP_DELAY, MAX_WAKEUP_DELAY);
        let wakeup = Wakeup {
            due_at: Utc::now() + chrono::Duration::from_std(delay).unwrap_or_default(),
            prompt: prompt.to_owned(),
            reason: reason.to_owned(),
        };
        let (request, answered) = WakeupRequest::new(wakeup.clone(), write.credential.clone());
        let _ = self.ui.send(UiEvent::WakeupRequested(request));
        answered
            .await
            .unwrap_or_else(|_| Err(WAKEUP_NOT_TAKEN.to_owned()))?;
        Ok(wakeup)
    }

    pub fn set_policy(&self, mut policy: AgentPolicy) {
        policy.granted.clear();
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

    fn save_free_writing(&self, state: &HubState) -> bool {
        let mut grants = state.free_writing.clone();
        for grant in grants.values_mut() {
            stored_owner(state, &mut grant.holder, &mut None);
        }
        let Ok(json) = serde_json::to_string(&grants) else {
            return false;
        };
        let stored = self.store.set_meta(FREE_WRITING_KEY, &json);
        if let Err(error) = &stored {
            eprintln!("mcp: could not store write windows: {error}");
        }
        stored.is_ok()
    }

    fn save_revisions(&self, state: &HubState) -> bool {
        let mut revisions = state.revisions.clone();
        for revision in revisions.values_mut() {
            stored_owner(state, &mut revision.writer, &mut revision.session_id);
        }
        let Ok(json) = serde_json::to_string(&revisions) else {
            return false;
        };
        let stored = self.store.set_meta(REVISIONS_KEY, &json);
        if let Err(error) = &stored {
            eprintln!("mcp: could not store requested changes: {error}");
        }
        stored.is_ok()
    }

    /// What is saved under `key`. Nothing, with a note of it, when the store cannot read it.
    fn restore_meta<T: serde::de::DeserializeOwned + Default>(
        &self,
        key: &str,
        state: &mut HubState,
    ) -> T {
        let saved = self.store.meta(key).unwrap_or_else(|error| {
            eprintln!("mcp: could not read {key}: {error}");
            state.restore_failed = true;
            None
        });
        saved
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    }

    fn restore_revisions(&self, state: &mut HubState) {
        state.revisions = self.restore_meta(REVISIONS_KEY, state);
    }

    fn save_outcomes(&self, state: &HubState) -> bool {
        let mut unseen = state.outcomes.unseen().to_vec();
        for outcome in &mut unseen {
            stored_owner(state, &mut outcome.writer, &mut outcome.session_id);
        }
        let Ok(json) = serde_json::to_string(&unseen) else {
            return false;
        };
        let stored = self.store.set_meta(OUTCOMES_KEY, &json);
        if let Err(error) = &stored {
            eprintln!("mcp: could not store unseen outcomes: {error}");
        }
        stored.is_ok()
    }

    fn restore_outcomes(&self, state: &mut HubState) {
        let unseen: Vec<UnseenOutcome> = self.restore_meta(OUTCOMES_KEY, state);
        state.outcomes.restore(unseen);
    }

    fn restore_free_writing(&self, state: &mut HubState) {
        let now = Utc::now();
        let saved: HashMap<String, FreeWriting> = self.restore_meta(FREE_WRITING_KEY, state);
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
        let writers = self.writers_now(&self.lock(), None, writers);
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
        // Until all of it is read.
        self.lock().restore_failed = true;
        // Drafts the app ended with before it published them.
        self.store
            .close_agent_proposals_in(UNPUBLISHED_STATE, now_millis())?;
        self.store.sweep_agent_proposal_images()?;
        let records = self.store.pending_agent_proposals()?;
        let reactions = self.store.pending_agent_reactions()?;
        let meetings = self.store.agent_meetings()?;
        let mut state = self.lock();
        state.restore_failed = false;
        self.restore_free_writing(&mut state);
        self.restore_revisions(&mut state);
        self.restore_outcomes(&mut state);
        state.pending_meetings = meetings.into_iter().map(meeting_from_record).collect();
        // A connection does not outlive a restart; a session rusty-teams started does.
        state.meeting_writers = state
            .pending_meetings
            .iter()
            .filter_map(|meeting| {
                let session_id = meeting.session_id.as_ref()?;
                Some((meeting.id.clone(), format!("session:{session_id}")))
            })
            .collect();
        if !state.pending_meetings.is_empty() {
            let _ = self.ui.send(UiEvent::MeetingProposalsChanged);
        }
        // One draft waits per conversation and one change per message: the newest. An older row is
        // left when its result could not be stored, and is closed here so it does not come back.
        let newest: HashMap<String, String> = records
            .iter()
            .map(|record| (record.conversation_id.clone(), record.id.clone()))
            .collect();
        for record in records {
            let proposal = proposal_from_record(record);
            let revised = state
                .revisions
                .get(&proposal.conversation_id)
                .map(|revision| revision.proposal_id == proposal.id);
            let closed = if newest.get(&proposal.conversation_id) != Some(&proposal.id) {
                Some(Outcome::Superseded)
            } else if revised == Some(true) {
                Some(Outcome::RevisionRequested)
            } else {
                None
            };
            if let Some(outcome) = closed {
                self.store_outcome(&proposal.id, outcome);
                continue;
            }
            // The app ended after it published this draft and before it withdrew the changes the
            // draft answers.
            if revised.is_some() {
                self.withdraw_revision(&mut state, &proposal.conversation_id);
            }
            let _ = self.ui.send(UiEvent::ProposalChanged(proposal.clone()));
            state
                .pending
                .insert(proposal.conversation_id.clone(), proposal);
        }
        for revision in state
            .revisions
            .values()
            .filter(|revision| !revision.delivered)
        {
            let _ = self.ui.send(UiEvent::RevisionRequested(revision.clone()));
        }
        let reactions: Vec<_> = reactions.into_iter().map(reaction_from_record).collect();
        let newest: HashMap<_, String> = reactions
            .iter()
            .map(|reaction| (reaction_key(reaction), reaction.id.clone()))
            .collect();
        for reaction in reactions {
            if newest.get(&reaction_key(&reaction)) != Some(&reaction.id) {
                if let Err(error) = self.store.set_agent_reaction_state(
                    &reaction.id,
                    ReactionOutcome::Superseded.state(),
                    Some(now_millis()),
                ) {
                    eprintln!("mcp: could not store reaction state: {error}");
                }
                continue;
            }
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
        self.add_proposal_by(new, None)
    }

    /// `by` is the call that proposes it, when that is counted: the draft is its session's.
    pub(crate) fn add_proposal_by(
        &self,
        mut new: NewProposal,
        by: Option<&WriteInFlight>,
    ) -> Result<Proposal, String> {
        own_now(&self.lock(), by, &mut new.writer, &mut new.session_id);
        // The app may read files the agent itself may not, so the user sees them before they leave.
        let direct = new.direct
            && new.files.iter().all(|file| file.path.is_none())
            && new.images.iter().all(|image| image.path.is_none())
            && !self.needs_review(&new.conversation_id, new.writer.as_deref());
        let mut proposal = Proposal {
            id: uuid::Uuid::new_v4().to_string(),
            conversation_id: new.conversation_id,
            reply_to_message_id: new.reply_to_message_id,
            subject: new.subject,
            text: new.text,
            mentions: new.mentions,
            images: new.images,
            files: new.files,
            free_writing_ask: new.free_writing_ask,
            agent: new.agent,
            writer: new.writer,
            session_id: new.session_id,
            created_at: now_millis(),
            direct,
        };
        // A run the app started replaces only its own session's draft and requested changes.
        {
            let state = self.lock();
            // The session may have got another id since the lock above.
            own_now(&state, by, &mut proposal.writer, &mut proposal.session_id);
            if is_uploading(&state, &proposal.conversation_id) {
                return Err(UPLOAD_RUNNING.to_owned());
            }
            if session_refused_draft(&state, &proposal) {
                return Err(OTHER_WRITERS_DRAFT.to_owned());
            }
            session_saved(
                &state,
                proposal.writer.as_deref(),
                proposal.session_id.as_deref(),
            )?;
        }
        self.store_draft(&proposal)?;
        self.publish_draft(proposal, by)
    }

    /// Stores a draft with its images and files, which can be large, without the hub's lock. It does not
    /// wait for the user before [`AgentHub::publish_draft`].
    fn store_draft(&self, proposal: &Proposal) -> Result<(), String> {
        self.store
            .insert_agent_proposal(&AgentProposalRecord {
                id: proposal.id.clone(),
                conversation_id: proposal.conversation_id.clone(),
                reply_to_message_id: proposal.reply_to_message_id.clone(),
                subject: proposal.subject.clone(),
                text: proposal.text.clone(),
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
                state: UNPUBLISHED_STATE.to_owned(),
                resolved_at: None,
            })
            .map_err(|error| error.to_string())
    }

    /// Makes a stored draft the one that waits for the user, in the store and here under one lock.
    fn publish_draft(
        &self,
        mut proposal: Proposal,
        by: Option<&WriteInFlight>,
    ) -> Result<Proposal, String> {
        let mut state = self.lock();
        // Its session may have got another id while the draft was being stored.
        let renamed = own_now(&state, by, &mut proposal.writer, &mut proposal.session_id);
        // The files of what waits may be on their way up since.
        if is_uploading(&state, &proposal.conversation_id) {
            self.store_outcome(&proposal.id, Outcome::Superseded);
            return Err(UPLOAD_RUNNING.to_owned());
        }
        // Another writer may have written here while the draft was being stored.
        if session_refused_draft(&state, &proposal) {
            self.store_outcome(&proposal.id, Outcome::Superseded);
            return Err(OTHER_WRITERS_DRAFT.to_owned());
        }
        if let Err(error) = session_saved(
            &state,
            proposal.writer.as_deref(),
            proposal.session_id.as_deref(),
        ) {
            self.store_outcome(&proposal.id, Outcome::Superseded);
            return Err(error);
        }
        let owned = if renamed
            && let Some(writer) = &proposal.writer
            && let Some(session_id) = &proposal.session_id
        {
            self.store
                .set_agent_draft_owner(&[&proposal.id], session_id, writer)
        } else {
            Ok(())
        };
        if let Err(error) = owned.and_then(|()| {
            self.store
                .publish_agent_proposal(&proposal.id, now_millis())
        }) {
            self.store_outcome(&proposal.id, Outcome::Superseded);
            return Err(error.to_string());
        }
        // What waits is replaced; an earlier writer other than this one hears `superseded`.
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
        if proposal.direct && !proposal.files.is_empty() {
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
            result: None,
        });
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

    /// A poll proves the connection is still listening, even when nothing is delivered. False,
    /// with nothing noted, once `credential` was taken back ([`AgentHub::call_live`]).
    pub fn note_poll(&self, credential: Option<&str>, writers: &[String]) -> bool {
        // Only the in-memory listening time changes, so this needs no store write.
        let mut state = self.lock();
        if !self.live(&state, credential) {
            return false;
        }
        let writers = self.writers_now(&state, credential, writers);
        state.outcomes.touch(&writers, Instant::now());
        true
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

    /// As `take_outcomes`, but only for conversations `readable` still allows by their actual kind.
    pub fn take_readable_outcomes(
        &self,
        writers: &[String],
        readable: impl Fn(&AgentPolicy, &str) -> bool,
    ) -> Vec<UnseenOutcome> {
        self.take_readable_outcomes_if_live(None, writers, readable)
            .unwrap_or_default()
    }

    /// As `take_readable_outcomes`, for a call that came with `credential` (see
    /// [`AgentHub::call_live`]). `None` once that was taken back, with nothing taken, marked
    /// delivered or noted as listening: the call is from a run that has ended, and what it would
    /// take belongs to the next run of the session. Checked under the lock
    /// [`AgentHub::take_back`] takes it back under, so none slips in between.
    pub fn take_readable_outcomes_if_live(
        &self,
        credential: Option<&str>,
        writers: &[String],
        readable: impl Fn(&AgentPolicy, &str) -> bool,
    ) -> Option<Vec<UnseenOutcome>> {
        let mut state = self.lock();
        if !self.live(&state, credential) {
            return None;
        }
        let writers = &self.writers_now(&state, credential, writers);
        let mut woke = note_listening(&mut state, writers);
        let taken = self.take_outcomes_of(&mut state, writers, |_| true, readable, &mut woke);
        drop(state);
        self.tell_listening(woke);
        Some(taken)
    }

    /// Notes that these writers called in, as [`AgentHub::take_readable_outcomes_if_live`] does,
    /// but leaves what waits for them: only its proposals are returned.
    pub fn waiting_outcomes_if_live(
        &self,
        credential: Option<&str>,
        writers: &[String],
        readable: impl Fn(&AgentPolicy, &str) -> bool,
    ) -> Option<Vec<String>> {
        let mut state = self.lock();
        if !self.live(&state, credential) {
            return None;
        }
        let writers = &self.writers_now(&state, credential, writers);
        let woke = note_listening(&mut state, writers);
        let policy = effective_policy(&state);
        let waiting = state
            .outcomes
            .unseen()
            .iter()
            .filter(|outcome| {
                outcome.belongs_to(writers)
                    && may_have(outcome, &state.in_prompts, &policy, &readable)
            })
            .map(|outcome| outcome.proposal_id.clone())
            .collect();
        drop(state);
        self.tell_listening(woke);
        Some(waiting)
    }

    /// Takes the outcomes of `waiting` ([`AgentHub::waiting_outcomes_if_live`]) for an answer
    /// whose events resolve the proposals `resolved`: those count as seen and are not taken too.
    /// One step, so that a call whose `credential` was taken back leaves all of it (`None`).
    pub fn take_waiting_outcomes_if_live(
        &self,
        credential: Option<&str>,
        waiting: &[String],
        resolved: &[&str],
        writers: &[String],
        readable: impl Fn(&AgentPolicy, &str) -> bool,
    ) -> Option<Vec<UnseenOutcome>> {
        let mut state = self.lock();
        if !self.live(&state, credential) {
            return None;
        }
        let writers = &self.writers_now(&state, credential, writers);
        let mut woke = self.forget_outcomes_of(&mut state, resolved, writers);
        let wanted = |outcome: &UnseenOutcome| waiting.contains(&outcome.proposal_id);
        let taken = self.take_outcomes_of(&mut state, writers, wanted, readable, &mut woke);
        drop(state);
        self.tell_listening(woke);
        Some(taken)
    }

    /// Takes what `wanted` picks of the outcomes these writers may have, and counts the changes
    /// asked for among them as delivered. Adds the conversations of those to `woke`.
    fn take_outcomes_of(
        &self,
        state: &mut HubState,
        writers: &[String],
        wanted: impl Fn(&UnseenOutcome) -> bool,
        readable: impl Fn(&AgentPolicy, &str) -> bool,
        woke: &mut Vec<String>,
    ) -> Vec<UnseenOutcome> {
        let policy = effective_policy(state);
        let HubState {
            outcomes,
            in_prompts,
            ..
        } = &mut *state;
        let taken = outcomes.take(writers, |outcome| {
            wanted(outcome) && may_have(outcome, in_prompts, &policy, &readable)
        });
        if !taken.is_empty() {
            self.save_outcomes(state);
        }
        let mut delivered = false;
        for outcome in &taken {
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
            self.save_revisions(state);
        }
        taken
    }

    fn tell_listening(&self, conversation_ids: Vec<String>) {
        for conversation_id in conversation_ids {
            let _ = self.ui.send(UiEvent::AgentListening { conversation_id });
        }
    }

    /// Drops unseen outcomes without marking a waiting revision delivered. Used when a
    /// resumed app session already received the feedback in its prompt.
    pub fn forget_unseen_outcomes(&self, proposal_ids: &[&str], writers: &[String]) {
        let mut state = self.lock();
        let writers = &self.writers_now(&state, None, writers);
        if state.outcomes.forget_seen(proposal_ids, writers) {
            self.save_outcomes(&state);
        }
    }

    /// Outcomes the agent already read as events need not reach it again. False, with nothing
    /// forgotten or marked delivered, once `credential` was taken back, as for
    /// [`AgentHub::take_readable_outcomes_if_live`].
    pub fn forget_outcomes_if_live(
        &self,
        credential: Option<&str>,
        proposal_ids: &[&str],
        writers: &[String],
    ) -> bool {
        let mut state = self.lock();
        if !self.live(&state, credential) {
            return false;
        }
        let writers = &self.writers_now(&state, credential, writers);
        let woke = self.forget_outcomes_of(&mut state, proposal_ids, writers);
        drop(state);
        self.tell_listening(woke);
        true
    }

    /// The outcomes of these proposals reached their writers another way: none is left, and the
    /// changes asked for count as delivered. Returns the conversations of those.
    fn forget_outcomes_of(
        &self,
        state: &mut HubState,
        proposal_ids: &[&str],
        writers: &[String],
    ) -> Vec<String> {
        if state.outcomes.forget_seen(proposal_ids, writers) {
            self.save_outcomes(state);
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
            self.save_revisions(state);
        }
        delivered
    }

    /// The prompt of the app's run `run` carries the requested changes to the drafts `carried`:
    /// until the run ends (`release_carried`) no call gets them, which would bring them twice. A
    /// call does not tell that the agent has the prompt, because an ACP adapter has its token
    /// before it loads the session. So they stay unseen, for a later run, until the app drops
    /// them (`forget_unseen_outcomes`).
    pub fn withhold_carried(&self, run: u64, carried: Vec<String>) {
        self.lock().in_prompts.insert(run, carried);
    }

    /// The run `run` ended: what its prompt carried and is still unseen comes with the next call.
    pub fn release_carried(&self, run: u64) {
        self.lock().in_prompts.remove(&run);
    }

    pub fn add_reaction_proposal(
        &self,
        new: NewReactionProposal,
    ) -> Result<ReactionProposal, String> {
        self.add_reaction_proposal_by(new, None)
    }

    /// `by` as for [`AgentHub::add_proposal_by`].
    pub(crate) fn add_reaction_proposal_by(
        &self,
        mut new: NewReactionProposal,
        by: Option<&WriteInFlight>,
    ) -> Result<ReactionProposal, String> {
        let mut state = self.lock();
        own_now(&state, by, &mut new.writer, &mut new.session_id);
        let direct =
            new.direct && !needs_review(&state, &new.conversation_id, new.writer.as_deref());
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
        session_saved(
            &state,
            reaction.writer.as_deref(),
            reaction.session_id.as_deref(),
        )?;
        let key = reaction_key(&reaction);
        let previous = state.pending_reactions.get(&key);
        if previous.is_some_and(|previous| state.executing_reactions.contains(&previous.id)) {
            return Err("a message change is already in progress; wait for its result".to_owned());
        }
        let new_writer = scoped_writer(
            &state,
            reaction.writer.as_deref(),
            reaction.session_id.as_deref(),
        );
        // A run the app started replaces only its own session's change; another agent's waits.
        if previous.is_some_and(|previous| {
            session_refused(
                new_writer.as_deref(),
                scoped_writer(
                    &state,
                    previous.writer.as_deref(),
                    previous.session_id.as_deref(),
                )
                .as_deref(),
            )
        }) {
            return Err(OTHER_WRITERS_CHANGE.to_owned());
        }
        let replaced = previous.map(|previous| previous.id.as_str());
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
            // A different earlier writer hears `superseded`; its own replacement needs no outcome.
            let same_writer = scoped_writer(
                &state,
                previous.writer.as_deref(),
                previous.session_id.as_deref(),
            ) == new_writer;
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
        if sender_is_me {
            let answers_pending = self
                .pending_proposal(conversation_id)
                .is_some_and(|proposal| created_at >= proposal.created_at);
            if answers_pending {
                self.stale_pending(conversation_id);
            }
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

    /// Events after `since` with their strict visibility, plus whether the ring buffer had
    /// already dropped events the caller asked for. Events with a failed lookup are returned as
    /// `Unknown` so the subscription can decide whether they are in scope. `writers` narrows
    /// revision feedback and meetings to the connection they were addressed to, as the wait
    /// tool does.
    pub(crate) fn events_since(
        &self,
        credential: Option<&str>,
        since: u64,
        writers: Option<&[String]>,
    ) -> (Vec<ScannedEvent>, bool) {
        let state = self.lock();
        let policy = effective_policy(&state);
        let writers = writers.map(|writers| self.writers_now(&state, credential, writers));
        let writers = writers.as_deref();
        let dropped = state
            .events
            .front()
            .is_some_and(|first| first.seq > since.saturating_add(1));
        let events = state
            .events
            .iter()
            .filter(|event| event.seq > since)
            .map(|event| ScannedEvent {
                event: as_told_to(event, writers),
                // What is addressed to another writer is hidden, not skipped: the scan must
                // still move past it or an empty poll would report truncation forever.
                visibility: if !addressed_to(event, &state, writers) {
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

    pub async fn wait_events(&self, since: Option<u64>, timeout: Duration) -> (Vec<Event>, u64) {
        self.wait_events_scoped(since, timeout, Duration::ZERO, None, None)
            .await
    }

    /// The events `writers` may see, for a call that came with `credential` (see
    /// [`AgentHub::call_live`]): it ends early, with none, once that is taken back.
    pub async fn wait_events_for(
        &self,
        credential: Option<&str>,
        since: Option<u64>,
        timeout: Duration,
        writers: &[String],
    ) -> (Vec<Event>, u64) {
        self.wait_events_quiet_for(credential, since, timeout, Duration::ZERO, writers)
            .await
    }

    /// As [`Self::wait_events_for`], but new messages and typing wait until a conversation has
    /// been `quiet` for so long.
    pub async fn wait_events_quiet_for(
        &self,
        credential: Option<&str>,
        since: Option<u64>,
        timeout: Duration,
        quiet: Duration,
        writers: &[String],
    ) -> (Vec<Event>, u64) {
        self.wait_events_scoped(since, timeout, quiet, Some(writers), credential)
            .await
    }

    async fn wait_events_scoped(
        &self,
        since: Option<u64>,
        timeout: Duration,
        quiet: Duration,
        writers: Option<&[String]>,
        credential: Option<&str>,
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
            // Looked at after `enable`, so a token taken back in between still wakes the wait.
            let (events, next, quiet_base) = {
                let state = self.lock();
                if !self.live(&state, credential) {
                    return (Vec::new(), cursor);
                }
                let writers = writers.map(|writers| self.writers_now(&state, credential, writers));
                let writers = writers.as_deref();
                events_for_wait(&self.store, &state, cursor, writers, !quiet.is_zero())
            };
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
        writer: Option<String>,
    ) -> Result<MeetingProposal, String> {
        self.propose_meeting_by(draft, agent, session_id, writer, None)
    }

    /// `by` as for [`AgentHub::add_proposal_by`].
    pub(crate) fn propose_meeting_by(
        &self,
        draft: MeetingDraft,
        agent: Option<String>,
        mut session_id: Option<String>,
        mut writer: Option<String>,
        by: Option<&WriteInFlight>,
    ) -> Result<MeetingProposal, String> {
        let mut state = self.lock();
        own_now(&state, by, &mut writer, &mut session_id);
        session_saved(&state, writer.as_deref(), session_id.as_deref())?;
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
        if let Some(writer) = writer {
            state.meeting_writers.insert(proposal.id.clone(), writer);
        }
        drop(state);
        let _ = self.ui.send(UiEvent::MeetingProposalsChanged);
        Ok(proposal)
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
            let writer = state.meeting_writers.remove(proposal_id);
            push_event(
                &mut state,
                EventKind::MeetingResolved {
                    proposal_id: proposal_id.to_owned(),
                    outcome,
                    join_url,
                    writer,
                },
            );
        }
        self.wake.notify_waiters();
        let _ = self.ui.send(UiEvent::MeetingProposalsChanged);
    }

    #[cfg(test)]
    fn events_after(&self, cursor: u64, writers: Option<&[String]>) -> (Vec<Event>, u64) {
        let state = self.lock();
        let writers = writers.map(|writers| self.writers_now(&state, None, writers));
        let (events, next, _) =
            events_for_wait(&self.store, &state, cursor, writers.as_deref(), false);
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

    fn store_outcome(&self, proposal_id: &str, outcome: Outcome) {
        if let Err(error) =
            self.store
                .set_agent_proposal_state(proposal_id, outcome.state(), Some(now_millis()))
        {
            eprintln!("mcp: could not store proposal state: {error}");
        }
    }

    fn finish(
        &self,
        state: &mut HubState,
        proposal: &Proposal,
        outcome: Outcome,
        feedback: Option<String>,
        suppress_outcome: bool,
    ) {
        self.store_outcome(&proposal.id, outcome);
        self.announce(state, proposal, outcome, feedback, suppress_outcome);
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

    fn push_at(&self, kind: EventKind, at: DateTime<Utc>) {
        push_event_at(&mut self.lock(), kind, at);
        self.wake.notify_waiters();
    }

    fn lock(&self) -> MutexGuard<'_, HubState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Whether the prompt of a running run carries the requested changes to the draft `proposal_id`.
fn in_prompt(in_prompts: &HashMap<u64, Vec<String>>, proposal_id: &str) -> bool {
    in_prompts
        .values()
        .flatten()
        .any(|carried| carried == proposal_id)
}

/// Notes that `writers` called in. Returns the conversations with changes asked of one that was
/// not listening before.
fn note_listening(state: &mut HubState, writers: &[String]) -> Vec<String> {
    let now = Instant::now();
    let woke = state
        .revisions
        .values()
        .filter(|revision| {
            revision.writer.as_ref().is_some_and(|writer| {
                writers.contains(writer) && !state.outcomes.listening(writer, now)
            })
        })
        .map(|revision| revision.conversation_id.clone())
        .collect();
    state.outcomes.touch(writers, now);
    woke
}

/// The writer of `outcome` may have it now: its conversation is still allowed, and no prompt
/// brings it already.
fn may_have(
    outcome: &UnseenOutcome,
    in_prompts: &HashMap<u64, Vec<String>>,
    policy: &AgentPolicy,
    readable: impl Fn(&AgentPolicy, &str) -> bool,
) -> bool {
    let withheld = outcome.outcome == Outcome::RevisionRequested.state()
        && in_prompt(in_prompts, &outcome.proposal_id);
    !withheld
        && policy.enabled
        && policy.can_read_any_kind(&outcome.conversation_id)
        && readable(policy, &outcome.conversation_id)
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
            .map(|session_id| format!("{SESSION_WRITER}{session_id}"))
    })
}

/// Refuses what a session writes under an id the app has not saved its run with
/// ([`AgentHub::rename_session`]).
fn session_saved(
    state: &HubState,
    writer: Option<&str>,
    session_id: Option<&str>,
) -> Result<(), String> {
    let owner = match writer {
        Some(writer) => writer.strip_prefix(SESSION_WRITER),
        None => session_id,
    };
    match owner {
        Some(session_id) if state.unsaved_sessions.contains_key(session_id) => {
            Err(SESSION_NOT_SAVED.to_owned())
        }
        _ => Ok(()),
    }
}

/// Gives what the call `by` writes to its session as that is called now. Not by the id the call
/// began with: the session can have left it since, and another run have it. Tells whether it had
/// to change something. What no counted call writes goes by [`follow_rename`].
fn own_now(
    state: &HubState,
    by: Option<&WriteInFlight>,
    writer: &mut Option<String>,
    session_id: &mut Option<String>,
) -> bool {
    let Some(session) = by.and_then(|by| by.session_now(state)) else {
        return follow_rename(state, writer, session_id);
    };
    let owner = (
        Some(format!("{SESSION_WRITER}{session}")),
        Some(session.clone()),
    );
    if (&*writer, &*session_id) == (&owner.0, &owner.1) {
        return false;
    }
    (*writer, *session_id) = owner;
    true
}

/// Gives what a call writes as a session under its old id to the id the session has now
/// ([`rename_owner`]). Tells whether it had to.
fn follow_rename(
    state: &HubState,
    writer: &mut Option<String>,
    session_id: &mut Option<String>,
) -> bool {
    let from = match writer.as_deref() {
        Some(writer) => writer.strip_prefix(SESSION_WRITER),
        None => session_id.as_deref(),
    }
    .map(str::to_owned);
    let Some(from) = from else {
        return false;
    };
    let Some(to) = state.renamed_sessions.get(&from) else {
        return false;
    };
    rename_owner(writer, session_id, &from, to)
}

fn is_own(writer: &Option<String>, writers: &[String]) -> bool {
    writer
        .as_ref()
        .is_some_and(|writer| writers.contains(writer))
}

fn of_session(writer: &str) -> bool {
    writer.starts_with(SESSION_WRITER)
}

/// Hands what the app session `from` wrote to `to`, the same session under its new id. What
/// another session or a connection wrote stays theirs. Tells whether it was from `from`.
fn rename_owner(
    writer: &mut Option<String>,
    session_id: &mut Option<String>,
    from: &str,
    to: &str,
) -> bool {
    let owner = match writer.as_deref() {
        Some(writer) => writer.strip_prefix(SESSION_WRITER),
        None => session_id.as_deref(),
    };
    if owner != Some(from) {
        return false;
    }
    if writer.is_some() {
        *writer = Some(format!("{SESSION_WRITER}{to}"));
    }
    *session_id = Some(to.to_owned());
    true
}

/// In a copy that is about to be stored: names the owner by the id the app last saved its run
/// with, which a restart finds it by.
fn stored_owner(state: &HubState, writer: &mut Option<String>, session_id: &mut Option<String>) {
    for (now, known) in &state.unsaved_sessions {
        if rename_owner(writer, session_id, now, known) {
            return;
        }
    }
}

/// A writer whose token proves an app session may not replace what another writer left waiting.
/// Any other writer (the global token: a new `connection:` on every reconnect) may, as before.
fn session_refused(writer: Option<&str>, waiting: Option<&str>) -> bool {
    writer.is_some_and(|writer| writer.starts_with(SESSION_WRITER)) && waiting != writer
}

/// `proposal` comes from a session writer, and another writer's draft or requested change waits
/// in its conversation.
fn session_refused_draft(state: &HubState, proposal: &Proposal) -> bool {
    let writer = scoped_writer(
        state,
        proposal.writer.as_deref(),
        proposal.session_id.as_deref(),
    );
    let pending = state
        .pending
        .get(&proposal.conversation_id)
        .map(|pending| (pending.writer.as_deref(), pending.session_id.as_deref()));
    let revision = state
        .revisions
        .get(&proposal.conversation_id)
        .map(|revision| (revision.writer.as_deref(), revision.session_id.as_deref()));
    pending
        .into_iter()
        .chain(revision)
        .any(|(other, session_id)| {
            session_refused(
                writer.as_deref(),
                scoped_writer(state, other, session_id).as_deref(),
            )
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
    state
        .pending
        .get(conversation_id)
        .filter(|current| current.id == proposal.id)
        // Its writer as it is called now: the session may have got another id since the upload
        // began, and holds its write window under that one.
        .is_some_and(|current| {
            !proposal.direct
                || (effective_policy(state).can_write(kind, conversation_id)
                    && !needs_review(state, conversation_id, current.writer.as_deref()))
        })
}

fn effective_policy(state: &HubState) -> AgentPolicy {
    let now = Utc::now();
    let granted: BTreeSet<String> = state
        .free_writing
        .iter()
        .filter(|(_, grant)| grant.from_user && grant.until > now)
        .map(|(conversation_id, _)| conversation_id.clone())
        .collect();
    if !state.policy.enabled && !granted.is_empty() {
        return AgentPolicy {
            enabled: true,
            port: state.policy.port,
            review: state.policy.review,
            granted,
            ..AgentPolicy::default()
        };
    }
    AgentPolicy {
        granted,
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

/// The events after `cursor` that `writers` may see, the cursor for the next look and, with
/// `compute_quiet`, since when the longest quiet conversation is quiet, if they can all wait.
fn events_for_wait(
    store: &Store,
    state: &HubState,
    cursor: u64,
    writers: Option<&[String]>,
    compute_quiet: bool,
) -> (Vec<Event>, u64, Option<tokio::time::Instant>) {
    let policy = effective_policy(state);
    let events: Vec<Event> = state
        .events
        .iter()
        .filter(|event| event.seq > cursor)
        .filter(|event| event.kind.visible(store, &policy))
        .filter(|event| addressed_to(event, state, writers))
        .map(|event| as_told_to(event, writers))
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
    // The window has moved to the id the session has now (`rename_owner`).
    let mut writer = writer.map(str::to_owned);
    follow_rename(state, &mut writer, &mut None);
    let granted = state
        .free_writing
        .get(conversation_id)
        .is_some_and(|grant| {
            grant.until > Utc::now() && (grant.holder.is_none() || grant.holder == writer)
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
        let first = hub
            .propose_meeting(draft.clone(), None, None, None)
            .unwrap();
        for _ in 0..4 {
            hub.propose_meeting(draft.clone(), None, None, None)
                .unwrap();
        }
        assert!(
            hub.propose_meeting(draft.clone(), None, None, None)
                .is_err()
        );
        hub.resolve_meeting(&first.id, MeetingOutcome::Discarded, None);
        assert!(hub.propose_meeting(draft, None, None, None).is_ok());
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
            .propose_meeting(draft.clone(), Some("claude".to_owned()), None, None)
            .unwrap();
        let resolved = hub.propose_meeting(draft, None, None, None).unwrap();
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
            AgentHub::writer_identity(Some("app-run"), "c-1"),
            "session:app-run"
        );
        assert_eq!(AgentHub::writer_identity(None, "c-2"), "connection:c-2");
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
            id: "not-waiting".to_owned(),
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

    fn try_write_as(
        hub: &AgentHub,
        conversation_id: &str,
        writer: &str,
    ) -> Result<Proposal, String> {
        hub.add_proposal(NewProposal {
            conversation_id: conversation_id.to_owned(),
            text: "mine instead".to_owned(),
            writer: Some(writer.to_owned()),
            ..NewProposal::default()
        })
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
    fn a_session_cannot_withdraw_the_changes_asked_of_another_writer() {
        let (hub, _ui, store) = hub_with(open_policy());
        let first = write_as(&hub, "c1", "connection:a");
        let revision = hub.request_revision(&first.id, "shorter").unwrap();
        assert_eq!(
            try_write_as(&hub, "c1", "session:run"),
            Err(OTHER_WRITERS_DRAFT.to_owned())
        );
        assert_eq!(hub.revision("c1"), Some(revision));
        assert!(store.pending_agent_proposals().unwrap().is_empty());
        let outcomes = hub.take_outcomes(&["connection:a".to_owned()]);
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].outcome, "revision_requested");
        write_as(&hub, "c1", "connection:a");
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
    fn a_session_replaces_only_its_own_draft() {
        let (hub, mut ui, store) = hub_with(open_policy());
        let previous = write_as(&hub, "c1", "connection:a");
        while ui.try_recv().is_ok() {}
        assert_eq!(
            try_write_as(&hub, "c1", "session:run"),
            Err(OTHER_WRITERS_DRAFT.to_owned())
        );
        assert_eq!(hub.pending_proposal("c1"), Some(previous.clone()));
        let pending = store.pending_agent_proposals().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, previous.id);
        assert!(ui.try_recv().is_err());
        assert!(hub.take_outcomes(&["connection:a".to_owned()]).is_empty());
        assert!(hub.resolve(&previous.id, Outcome::Discarded));

        try_write_as(&hub, "c1", "session:run").unwrap();
        assert_eq!(
            try_write_as(&hub, "c1", "session:other"),
            Err(OTHER_WRITERS_DRAFT.to_owned())
        );
        // Its own draft, and the changes the user asked for it, it replaces without an outcome.
        let again = try_write_as(&hub, "c1", "session:run").unwrap();
        assert_eq!(hub.pending_proposal("c1"), Some(again.clone()));
        hub.request_revision(&again.id, "shorter").unwrap();
        hub.take_outcomes(&["session:run".to_owned()]);
        try_write_as(&hub, "c1", "session:run").unwrap();
        assert!(hub.revision("c1").is_none());
        let outcomes = hub.take_outcomes(&["session:run".to_owned()]);
        assert!(outcomes.is_empty(), "{outcomes:?}");
    }

    #[test]
    fn the_global_token_replaces_a_sessions_draft_and_the_session_hears_it() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let draft = write_as(&hub, "c1", "session:run");
        write_as(&hub, "c1", "connection:b");
        let asked = write_as(&hub, "c2", "session:run");
        hub.request_revision(&asked.id, "shorter").unwrap();
        write_as(&hub, "c2", "connection:b");
        assert!(hub.revision("c2").is_none());
        let outcomes: Vec<_> = hub
            .take_outcomes(&["session:run".to_owned()])
            .into_iter()
            .map(|outcome| (outcome.proposal_id, outcome.outcome))
            .collect();
        assert_eq!(
            outcomes,
            [
                (draft.id, "superseded".to_owned()),
                (asked.id, "superseded".to_owned())
            ]
        );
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

    #[tokio::test]
    async fn a_change_a_running_prompt_carries_comes_with_no_call_and_is_not_seen() {
        let (hub, mut ui, store) = hub_with(open_policy());
        let mine = ["session:s1".to_owned()];
        let carried = write_as(&hub, "c1", "session:s1");
        hub.request_revision(&carried.id, "shorter").unwrap();
        let other = write_as(&hub, "c2", "session:s1");
        assert!(hub.resolve(&other.id, Outcome::Discarded));
        let ids = |outcomes: Vec<UnseenOutcome>| -> Vec<String> {
            outcomes.into_iter().map(|kept| kept.proposal_id).collect()
        };
        let asks_changes = |events: &[Event]| {
            events.iter().any(|event| {
                matches!(
                    &event.kind,
                    EventKind::ProposalResolved { proposal_id, outcome: Outcome::RevisionRequested, .. }
                        if *proposal_id == carried.id
                )
            })
        };
        let now = Duration::ZERO;
        hub.withhold_carried(7, vec![carried.id.clone()]);
        while ui.try_recv().is_ok() {}
        // A call of the run gets the other result only, and so does a wait for events that
        // starts before the change was asked for.
        assert_eq!(ids(hub.take_outcomes(&mine)), [other.id.clone()]);
        let (events, _) = hub.wait_events_for(None, Some(0), now, &mine).await;
        assert!(!events.is_empty() && !asks_changes(&events), "{events:?}");
        assert!(!hub.revision("c1").unwrap().delivered);
        // The app ends meanwhile: the change waits for the next run.
        let (sender, _receiver) = unbounded_channel();
        let restarted = AgentHub::new(store, open_policy(), sender);
        restarted.restore_pending().unwrap();
        assert_eq!(ids(restarted.take_outcomes(&mine)), [carried.id.clone()]);

        // The run ended without its agent having the prompt: the change comes with the next call.
        hub.release_carried(7);
        let (events, _) = hub.wait_events_for(None, Some(0), now, &mine).await;
        assert!(asks_changes(&events), "{events:?}");
        assert_eq!(ids(hub.take_outcomes(&mine)), [carried.id.clone()]);
        assert!(hub.revision("c1").unwrap().delivered);
    }

    #[test]
    fn a_change_the_agent_has_from_its_prompt_does_not_come_after_the_run() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let mine = ["session:s1".to_owned()];
        let carried = write_as(&hub, "c1", "session:s1");
        hub.request_revision(&carried.id, "shorter").unwrap();
        hub.withhold_carried(7, vec![carried.id.clone()]);
        // What the app does once the agent took up the prompt.
        hub.forget_unseen_outcomes(&[&carried.id], &mine);
        hub.release_carried(7);
        assert!(hub.take_outcomes(&mine).is_empty());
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

    fn restart(store: &Arc<Store>) -> (Arc<AgentHub>, UnboundedReceiver<UiEvent>) {
        let (sender, receiver) = unbounded_channel();
        let hub = AgentHub::new(store.clone(), open_policy(), sender);
        hub.restore_pending().unwrap();
        (hub, receiver)
    }

    fn draft(id: &str, writer: &str, second: i64) -> Proposal {
        Proposal {
            id: id.to_owned(),
            conversation_id: "c1".to_owned(),
            reply_to_message_id: None,
            subject: None,
            text: id.to_owned(),
            mentions: Vec::new(),
            images: Vec::new(),
            files: Vec::new(),
            free_writing_ask: None,
            agent: None,
            writer: Some(writer.to_owned()),
            session_id: None,
            created_at: DateTime::from_timestamp(second, 0).unwrap(),
            direct: false,
        }
    }

    #[test]
    fn a_draft_that_lost_the_race_does_not_come_back_after_a_crash() {
        let (hub, _ui, store) = hub_with(open_policy());
        let first = draft("first", "connection:a", 1);
        let late = draft("late", "session:run", 2);
        // Both passed the first check while nothing waited, and the app ends before the second.
        hub.store_draft(&first).unwrap();
        hub.publish_draft(first.clone(), None).unwrap();
        hub.store_draft(&late).unwrap();

        let (restarted, mut ui) = restart(&store);
        assert_eq!(restarted.pending_proposal("c1"), Some(first.clone()));
        assert_eq!(ui.try_recv().unwrap(), UiEvent::ProposalChanged(first));
        assert!(ui.try_recv().is_err());
        let left = store.close_agent_proposals_in(UNPUBLISHED_STATE, now_millis());
        assert_eq!(left.unwrap(), 0, "the start closed it");

        assert_eq!(
            hub.publish_draft(late, None),
            Err(OTHER_WRITERS_DRAFT.to_owned())
        );
        assert_eq!(hub.pending_proposal("c1").unwrap().id, "first");
        assert_eq!(store.pending_agent_proposals().unwrap().len(), 1);
    }

    #[test]
    fn publishing_a_draft_closes_the_one_it_replaces_in_the_same_step() {
        let (hub, _ui, store) = hub_with(open_policy());
        // Written first, published last: what counts is the publication, not `created_at`.
        let published_last = draft("last", "connection:b", 1);
        hub.store_draft(&published_last).unwrap();
        hub.store_draft(&draft("replaced", "connection:a", 2))
            .unwrap();
        store
            .publish_agent_proposal("replaced", now_millis())
            .unwrap();
        // The app ends right after the store has the second one.
        store.publish_agent_proposal("last", now_millis()).unwrap();
        let pending = store.pending_agent_proposals().unwrap();
        assert_eq!(pending.len(), 1);
        let (restarted, _ui) = restart(&store);
        assert_eq!(restarted.pending_proposal("c1"), Some(published_last));
    }

    #[test]
    fn a_start_closes_older_rows_left_pending() {
        let (hub, _ui, store) = hub_with(open_policy());
        for (id, second) in [("old", 1), ("new", 2)] {
            hub.store_draft(&draft(id, "connection:a", second)).unwrap();
            // As after a failed store write: nothing closed the older one.
            store
                .set_agent_proposal_state(id, PENDING_STATE, None)
                .unwrap();
        }
        let old = react(&hub, "c1", "m1");
        let new = react(&hub, "c1", "m1");
        for (reaction, second) in [(&old, 1), (&new, 2)] {
            store
                .set_agent_reaction_state(&reaction.id, "superseded", None)
                .unwrap();
            store
                .insert_agent_reaction(&AgentReactionRecord {
                    id: format!("again-{second}"),
                    conversation_id: "c1".to_owned(),
                    message_id: "m1".to_owned(),
                    emoji: "x".to_owned(),
                    agent: None,
                    session_id: None,
                    writer: None,
                    created_at: DateTime::from_timestamp(second, 0).unwrap(),
                    state: PENDING_STATE.to_owned(),
                    resolved_at: None,
                    action: "react".to_owned(),
                    text: None,
                    mentions: Vec::new(),
                })
                .unwrap();
        }

        let (restarted, _ui) = restart(&store);
        assert_eq!(restarted.pending_proposal("c1").unwrap().id, "new");
        assert_eq!(restarted.pending_reactions("c1")[0].id, "again-2");
        assert!(restarted.resolve("new", Outcome::Discarded));
        assert!(restarted.resolve_reaction("again-2", ReactionOutcome::Discarded));
        let (again, mut ui) = restart(&store);
        assert!(again.pending_proposal("c1").is_none());
        assert!(again.pending_reactions("c1").is_empty());
        assert!(ui.try_recv().is_err());
    }

    #[test]
    fn a_start_keeps_the_new_draft_or_the_changes_it_answers_not_both() {
        let (hub, _ui, store) = hub_with(open_policy());
        let asked = write_as(&hub, "c1", "session:run");
        let revision = hub.request_revision(&asked.id, "shorter").unwrap();
        // The state of the old draft could not be stored: the changes asked of it still wait.
        store
            .set_agent_proposal_state(&asked.id, PENDING_STATE, None)
            .unwrap();
        let (restarted, mut ui) = restart(&store);
        assert!(restarted.pending_proposal("c1").is_none());
        assert_eq!(restarted.revision("c1"), Some(revision.clone()));
        assert_eq!(ui.try_recv().unwrap(), UiEvent::RevisionRequested(revision));

        // The app ends after the store has the new draft and before the changes are withdrawn.
        let answer = draft("answer", "session:run", 1);
        hub.store_draft(&answer).unwrap();
        store
            .publish_agent_proposal("answer", now_millis())
            .unwrap();
        let (restarted, mut ui) = restart(&store);
        assert_eq!(restarted.pending_proposal("c1"), Some(answer.clone()));
        assert!(restarted.revision("c1").is_none());
        assert_eq!(ui.try_recv().unwrap(), UiEvent::ProposalChanged(answer));
        assert!(ui.try_recv().is_err());
        assert!(
            restarted
                .take_outcomes(&["session:run".to_owned()])
                .is_empty()
        );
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

    #[test]
    fn a_direct_upload_goes_on_when_its_session_gets_another_id() {
        let (hub, _ui, _store) = hub_with(open_policy());
        hub.session_token("s1");
        let writer = Some("session:s1".to_owned());
        let until = Utc::now() + chrono::Duration::minutes(5);
        hub.grant_free_writing("c1", until, writer.clone(), None, false);
        let draft = hub
            .add_proposal(NewProposal {
                conversation_id: "c1".into(),
                direct: true,
                writer,
                session_id: Some("s1".into()),
                ..Default::default()
            })
            .unwrap();
        assert!(hub.begin_upload(&draft));
        assert!(hub.may_upload(&draft, store::OutboxTarget::Flat));
        hub.rename_session("s1", "s2", true);
        assert!(hub.may_upload(&draft, store::OutboxTarget::Flat));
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
        assert!(ui.try_recv().is_err());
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
        hub.store_draft(&next).unwrap();
        assert!(hub.begin_upload(&report));
        assert_eq!(restored(), [report.id.clone()]);

        let refused = hub.publish_draft(next, None);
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
    fn an_image_with_a_path_is_never_direct() {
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
    async fn a_session_settles_once_the_writes_it_had_begun_are_handled() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let long = Duration::from_secs(5);
        let (one, two) = (hub.session_token("s1"), hub.session_token("s2"));
        let first = hub.begin_write(&one).unwrap();
        let other = hub.begin_write(&two).unwrap();
        // Taking nothing back only marks where the calls counted so far end.
        let mark = hub.take_back(&[]);
        let settled = hub.writes_settled("s1", mark);
        tokio::pin!(settled);
        assert!(tokio::time::timeout(SHORT, &mut settled).await.is_err());
        // A call counted after the mark does not hold it, nor does another session's.
        let later = hub.begin_write(&one).unwrap();
        drop(first);
        tokio::time::timeout(long, &mut settled).await.unwrap();
        // A later mark waits for that call.
        assert!(
            tokio::time::timeout(SHORT, hub.writes_settled("s1", hub.take_back(&[])))
                .await
                .is_err()
        );
        drop(later);
        tokio::time::timeout(long, hub.writes_settled("s1", hub.take_back(&[])))
            .await
            .unwrap();
        drop(other);
        tokio::time::timeout(long, hub.writes_settled("s2", mark))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_write_that_names_a_renamed_session_counts_for_the_id_it_has_now() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let token = hub.session_token("s1");
        // The request came in as "s1"; its handler starts after the CLI renamed the session twice.
        hub.rename_session("s1", "s2", true);
        hub.rename_session("s2", "s3", true);
        let write = hub.begin_write(&token).unwrap();
        let mark = hub.take_back(std::slice::from_ref(&token));
        assert!(hub.writes_pending("s3", mark));
        assert!(
            tokio::time::timeout(SHORT, hub.writes_settled("s3", mark))
                .await
                .is_err()
        );
        drop(write);
        assert!(!hub.writes_pending("s3", mark));
    }

    #[test]
    fn a_renamed_session_stays_apart_from_a_new_run_under_its_old_id() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let (command, acp) = (hub.session_token("s1"), hub.tokens().for_run("acp", "s1"));
        hub.rename_session("s1", "s2", true);
        // An older run goes on under the id the session left.
        let next = hub.session_token("s1");
        let next_acp = hub.tokens().for_run("acp", "s1");
        for (token, session) in [
            (&command, "s2"),
            (&acp, "s2"),
            (&next, "s1"),
            (&next_acp, "s1"),
        ] {
            assert_eq!(hub.session_of(Some(token)).as_deref(), Some(session));
            let write = hub.begin_write(token).unwrap();
            assert_eq!(write.session_id(), session);
            let mark = hub.take_back(&[]);
            assert_eq!(hub.writes_pending("s1", mark), session == "s1");
            assert_eq!(hub.writes_pending("s2", mark), session == "s2");
        }
        assert_eq!(hub.session_of(None), None);
        assert_eq!(hub.session_of(Some(&hub.tokens().read_only("a"))), None);
    }

    #[test]
    fn a_write_renamed_on_its_way_is_not_the_new_runs_of_the_old_id() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let calls = [hub.session_token("s1"), hub.tokens().for_run("acp", "s1")]
            .map(|token| hub.begin_write(&token).unwrap());
        // While its files are read the session gets another id, and a new run has the old one.
        hub.rename_session("s1", "s2", true);
        hub.session_token("s1");
        let theirs = write_as(&hub, "c1", "session:s1");
        let as_s1 = |conversation_id: &str| NewProposal {
            conversation_id: conversation_id.to_owned(),
            text: "mine".to_owned(),
            writer: Some("session:s1".to_owned()),
            session_id: Some("s1".to_owned()),
            ..NewProposal::default()
        };
        for by in &calls {
            let refused = hub.add_proposal_by(as_s1("c1"), Some(by)).unwrap_err();
            assert_eq!(refused, OTHER_WRITERS_DRAFT);
            assert_eq!(hub.pending_proposal("c1").unwrap().id, theirs.id);
            let mine = hub.add_proposal_by(as_s1("c2"), Some(by)).unwrap();
            assert_eq!(mine.writer.as_deref(), Some("session:s2"));
            assert_eq!(mine.session_id.as_deref(), Some("s2"));
        }
    }

    #[tokio::test]
    async fn a_wait_renamed_on_its_way_does_not_hear_of_the_new_run_of_the_old_id() {
        for acp in [false, true] {
            let (hub, _ui, store) = hub_with(open_policy());
            store
                .upsert_chats(&[store::ChatRecord {
                    id: "c1".to_owned(),
                    ..store::ChatRecord::default()
                }])
                .unwrap();
            let token = |session: &str| match acp {
                true => hub.run_token("acp", session),
                false => hub.session_token(session),
            };
            let (first, long) = (token("s1"), Duration::from_secs(5));
            // As the call noted them when it began.
            let noted = ["connection:a".to_owned(), "session:s1".to_owned()];
            let waits = hub.wait_events_for(Some(&first), None, long, &noted);
            tokio::pin!(waits);
            assert!(tokio::time::timeout(SHORT, &mut waits).await.is_err());

            // The session gets another id, and a new run has the old one.
            hub.rename_session("s1", "s2", true);
            let second = token("s1");
            let theirs = write_as(&hub, "c1", "session:s1");
            hub.request_revision(&theirs.id, "shorter").unwrap();
            let early = tokio::time::timeout(SHORT, &mut waits).await;
            assert!(early.is_err(), "{early:?}");
            assert!(hub.note_poll(Some(&first), &noted));
            assert!(hub.listening("session:s2") && !hub.listening("session:s1"));
            let ids = [theirs.id.as_str()];
            assert!(hub.forget_outcomes_if_live(Some(&first), &ids, &noted));
            let any = |_: &AgentPolicy, _: &str| true;
            let waiting = hub.waiting_outcomes_if_live(Some(&first), &noted, any);
            assert_eq!(waiting, Some(Vec::new()));
            let ids = [theirs.id.clone()];
            let taken = hub.take_waiting_outcomes_if_live(Some(&first), &ids, &[], &noted, any);
            assert!(taken.unwrap().is_empty());
            let taken = hub.take_readable_outcomes_if_live(Some(&first), &noted, any);
            assert!(taken.unwrap().is_empty());
            let hidden = |credential: &str| {
                let (events, _) = hub.events_since(Some(credential), 0, Some(&noted));
                let asked = events.iter().find(|event| {
                    let outcome = Outcome::RevisionRequested;
                    matches!(&event.event.kind, EventKind::ProposalResolved { outcome: told, .. }
                        if *told == outcome)
                });
                asked.unwrap().visibility == EventVisibility::Hidden
            };
            assert!(hidden(&first) && !hidden(&second));
            assert!(!hub.revision("c1").unwrap().delivered);

            // What is its own reaches it, and the new run gets what is for that.
            let mine = write_as(&hub, "c2", "session:s2");
            hub.request_revision(&mine.id, "longer").unwrap();
            let (events, _) = waits.await;
            let ids = events.iter().filter_map(|event| event.kind.proposal_id());
            assert_eq!(ids.collect::<Vec<_>>(), [mine.id.as_str()]);
            let taken = hub.take_readable_outcomes_if_live(Some(&second), &noted, any);
            assert_eq!(taken.unwrap()[0].proposal_id, theirs.id);
        }
    }

    #[tokio::test]
    async fn a_held_token_has_its_prompt_only_once_the_app_says_so() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let (acp, other) = (
            hub.tokens().for_run("acp", "s1"),
            hub.tokens().for_run("acp", "s2"),
        );
        hub.tokens().hold(&acp);
        assert!(!hub.has_prompt(Some(&acp), SHORT).await);
        for free in [None, Some(other.as_str())] {
            assert!(hub.has_prompt(free, SHORT).await);
        }
        let waits = hub.has_prompt(Some(&acp), Duration::from_secs(5));
        tokio::pin!(waits);
        assert!(tokio::time::timeout(SHORT, &mut waits).await.is_err());
        hub.prompt_taken(&acp);
        assert!(waits.await);
    }

    #[tokio::test]
    async fn a_write_let_in_before_its_run_ended_is_refused_once_its_token_is_taken_back() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let long = Duration::from_secs(5);
        let command = hub.session_token("s1");
        let acp = hub.tokens().for_run("acp", "s2");
        let other = hub.session_token("s3");
        let begun = hub.begin_write(&command).unwrap();
        let acp_begun = hub.begin_write(&acp).unwrap();

        // The agents end. A write each sent just before passed the server's token check, but its
        // handler starts only now: it is refused, not counted after the mark.
        let mark = hub.take_back(&[command.clone(), acp.clone()]);
        assert!(hub.begin_write(&command).is_none());
        assert!(hub.begin_write(&acp).is_none());
        assert!(hub.authenticate_session(&command).is_none());
        assert!(hub.tokens().find(&acp).is_none());
        drop(hub.begin_write(&other).unwrap());

        // What they had begun still holds their sessions.
        let settled = hub.writes_settled("s1", mark);
        tokio::pin!(settled);
        assert!(tokio::time::timeout(SHORT, &mut settled).await.is_err());
        assert!(
            tokio::time::timeout(SHORT, hub.writes_settled("s2", mark))
                .await
                .is_err()
        );
        drop(begun);
        tokio::time::timeout(long, &mut settled).await.unwrap();
        drop(acp_begun);
        tokio::time::timeout(long, hub.writes_settled("s2", mark))
            .await
            .unwrap();

        // The next run of the session gets a token of its own; the old one stays refused.
        let next = hub.session_token("s1");
        assert_ne!(next, command);
        assert!(hub.begin_write(&next).is_some());
        assert!(hub.begin_write(&command).is_none());
    }

    #[test]
    fn a_call_whose_token_was_taken_back_takes_and_marks_nothing() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let mine = vec!["session:s1".to_owned()];
        let command = hub.session_token("s1");
        let acp = hub.tokens().for_run("acp", "s1");
        let proposal = write_as(&hub, "c1", "session:s1");
        hub.request_revision(&proposal.id, "shorter").unwrap();

        // The run's agent ends while a call of it is still under way. What the call goes on to
        // take or mark seen is refused: the requested change stays for the next run.
        hub.take_back(&[command.clone(), acp.clone()]);
        for dead in [&command, &acp] {
            assert!(!hub.call_live(Some(dead)));
            assert!(
                hub.take_readable_outcomes_if_live(Some(dead), &mine, |_, _| true)
                    .is_none()
            );
            assert!(!hub.forget_outcomes_if_live(Some(dead), &[proposal.id.as_str()], &mine));
        }
        let revision = hub.revision("c1").unwrap();
        assert!(!revision.delivered);
        assert!(
            hub.revision_deadline(&revision).is_none(),
            "nothing noted the session as listening"
        );

        // The first call of the next run, with a token of its own, gets it.
        let next = hub.session_token("s1");
        assert!(hub.call_live(Some(&next)));
        let taken = hub
            .take_readable_outcomes_if_live(Some(&next), &mine, |_, _| true)
            .unwrap();
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].proposal_id, proposal.id);
        assert_eq!(taken[0].outcome, "revision_requested");
        assert!(hub.revision("c1").unwrap().delivered);

        // The global token is never taken back.
        assert!(hub.call_live(None));
        assert!(hub.forget_outcomes_if_live(None, &[], &mine));
    }

    #[test]
    fn what_a_wait_saw_waiting_stays_when_its_token_is_taken_back_before_the_answer() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let mine = vec!["session:s1".to_owned()];
        let all = |_: &AgentPolicy, _: &str| true;
        let ended = hub.session_token("s1");
        let [first, second] = ["c1", "c2"].map(|chat| write_as(&hub, chat, "session:s1"));
        for proposal in [&first, &second] {
            hub.request_revision(&proposal.id, "shorter").unwrap();
        }
        let waiting = hub
            .waiting_outcomes_if_live(Some(&ended), &mine, all)
            .unwrap();
        assert_eq!(waiting, [first.id.clone(), second.id.clone()]);

        // An event of the answer resolves the first one.
        let resolved = [first.id.as_str()];
        let take = |token: &str| {
            hub.take_waiting_outcomes_if_live(Some(token), &waiting, &resolved, &mine, all)
        };
        hub.take_back(std::slice::from_ref(&ended));
        assert!(take(&ended).is_none());
        assert!(
            hub.waiting_outcomes_if_live(Some(&ended), &mine, all)
                .is_none()
        );
        for chat in ["c1", "c2"] {
            assert!(!hub.revision(chat).unwrap().delivered);
        }

        // The next run gets both: one as the event, the other as an outcome.
        let taken = take(&hub.session_token("s1")).unwrap();
        let taken: Vec<&str> = taken.iter().map(|one| one.proposal_id.as_str()).collect();
        assert_eq!(taken, [second.id.as_str()]);
        for chat in ["c1", "c2"] {
            assert!(hub.revision(chat).unwrap().delivered);
        }
        assert!(hub.take_outcomes(&mine).is_empty());
    }

    #[tokio::test]
    async fn a_wait_for_events_ends_once_its_token_is_taken_back() {
        let (hub, _ui, _store) = hub_with(open_policy());
        let mine = vec!["session:s1".to_owned()];
        let long = Duration::from_secs(50);
        let token = hub.session_token("s1");
        let waiter = {
            let (hub, token, mine) = (hub.clone(), token.clone(), mine.clone());
            tokio::spawn(async move { hub.wait_events_for(Some(&token), None, long, &mine).await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;

        // Taking the token back wakes the wait: it ends with no events, long before its timeout.
        hub.take_back(std::slice::from_ref(&token));
        let (events, _) = tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .unwrap()
            .unwrap();
        assert!(events.is_empty());

        // A later wait with that token sees none of the events there are, and does not wait.
        hub.user_typing("c1");
        let (events, _) = tokio::time::timeout(
            Duration::from_secs(5),
            hub.wait_events_for(Some(&token), Some(0), long, &mine),
        )
        .await
        .unwrap();
        assert!(events.is_empty());
        let (events, _) = hub.wait_events_for(None, Some(0), long, &mine).await;
        assert_eq!(events.len(), 1);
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
    fn a_session_replaces_only_its_own_pending_change() {
        let (hub, _ui, store) = hub_with(open_policy());
        hub.set_app_sessions(HashMap::from([("s1".to_owned(), AppSession::default())]));
        let change = |message_id: &str, writer: Option<&str>, action| NewReactionProposal {
            conversation_id: "c1".to_owned(),
            message_id: message_id.to_owned(),
            action,
            writer: writer.map(str::to_owned),
            ..NewReactionProposal::default()
        };
        let like = MessageAction::React {
            emoji: "\u{1F44D}".to_owned(),
        };
        let superseded = |writer: &str| -> Vec<String> {
            hub.take_outcomes(&[writer.to_owned()])
                .into_iter()
                .filter(|outcome| outcome.outcome == "superseded")
                .map(|outcome| outcome.proposal_id)
                .collect()
        };
        let first = hub
            .add_reaction_proposal(change("m1", Some("connection:a"), like.clone()))
            .unwrap();
        let refused = hub
            .add_reaction_proposal(change("m1", Some("session:s1"), MessageAction::Delete))
            .unwrap_err();
        assert!(refused.contains("another agent"), "{refused}");
        assert_eq!(hub.pending_reactions("c1"), [first.clone()]);
        let stored = store.pending_agent_reactions().unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].id, first.id);
        assert!(hub.lock().events.is_empty());
        assert!(hub.take_outcomes(&["connection:a".to_owned()]).is_empty());

        // The global token replaces another writer's change, and that writer hears it.
        let global = hub
            .add_reaction_proposal(change("m1", Some("connection:b"), MessageAction::Delete))
            .unwrap();
        assert_eq!(hub.pending_reactions("c1"), [global]);
        assert_eq!(superseded("connection:a"), [first.id]);

        // A change saved without a writer still belongs to its registered session.
        let unscoped = hub
            .add_reaction_proposal(NewReactionProposal {
                session_id: Some("s1".to_owned()),
                ..change("m2", None, like.clone())
            })
            .unwrap();
        assert!(
            hub.add_reaction_proposal(change("m2", Some("session:s2"), like.clone()))
                .is_err()
        );
        let on_m2 = || {
            let mut pending = hub.pending_reactions("c1");
            pending.retain(|reaction| reaction.message_id == "m2");
            pending
        };
        assert_eq!(on_m2(), [unscoped]);
        let own = hub
            .add_reaction_proposal(change("m2", Some("session:s1"), MessageAction::Delete))
            .unwrap();
        assert_eq!(on_m2(), [own.clone()]);
        assert!(superseded("session:s1").is_empty());
        hub.add_reaction_proposal(change("m2", Some("connection:b"), like))
            .unwrap();
        assert_eq!(superseded("session:s1"), [own.id]);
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
        hub.rename_session("launched", "named-by-cli", true);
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

    #[tokio::test]
    async fn a_session_that_cannot_be_resumed_is_refused_a_wakeup_on_every_call() {
        let (hub, mut events, _store) = hub_with(open_policy());
        let write_of = |session: &str| hub.begin_write(&hub.session_token(session)).unwrap();
        let (codex, claude) = (write_of("codex-run"), write_of("claude-run"));
        let soon = Duration::from_secs(600);
        let schedule = |write| hub.schedule_wakeup(write, soon, "check", "PR");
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
        assert_eq!(schedule(&codex).await.unwrap_err(), NOT_AN_APP_SESSION);
        hub.set_app_sessions(sessions(false));
        for _ in 0..2 {
            assert_eq!(schedule(&codex).await.unwrap_err(), CANNOT_BE_WOKEN);
        }
        // Also under the id it gets while the call is being handled.
        hub.rename_session("codex-run", "named-by-cli", true);
        assert_eq!(schedule(&codex).await.unwrap_err(), CANNOT_BE_WOKEN);
        hub.rename_session("named-by-cli", "codex-run", true);
        while let Ok(event) = events.try_recv() {
            assert!(!matches!(event, UiEvent::WakeupRequested(_)));
        }
        let mut accepted = async |write| {
            let app = async {
                loop {
                    if let UiEvent::WakeupRequested(request) = events.recv().await.unwrap() {
                        return request.answer(Ok(()));
                    }
                }
            };
            tokio::join!(schedule(write), app).0.is_ok()
        };
        for _ in 0..2 {
            assert!(accepted(&claude).await);
        }
        hub.set_app_sessions(sessions(true));
        assert!(accepted(&codex).await);
    }

    #[test]
    fn a_renamed_session_is_stored_under_its_old_id_until_the_app_saved_its_run() {
        let (hub, _ui, store) = hub_with(open_policy());
        let restarted = || {
            let (sender, _receiver) = unbounded_channel();
            let hub = AgentHub::new(store.clone(), open_policy(), sender);
            hub.restore_pending().unwrap();
            hub
        };
        let owner = |hub: &AgentHub, conversation_id: &str| {
            let revision = hub.revision(conversation_id).unwrap();
            (revision.writer.unwrap(), revision.session_id)
        };
        let asked = write_as(&hub, "c1", "session:launched");
        let other = write_as(&hub, "c3", "session:other");
        hub.request_revision(&asked.id, "shorter").unwrap();
        let until = Utc::now() + chrono::Duration::hours(1);
        let holder = |id: &str| Some(format!("session:{id}"));
        hub.grant_free_writing("c1", until, holder("launched"), None, false);
        // Named twice before the app could save the run.
        hub.rename_session("launched", "resumed", false);
        hub.rename_session("resumed", "named", false);
        // Its agent still calls with the token of the first id.
        assert!(!hub.needs_review("c1", holder("launched").as_deref()));
        assert!(hub.needs_review("c1", holder("another").as_deref()));
        assert!(hub.session_in_use("named") && !hub.session_in_use("launched"));
        assert_eq!(
            try_write_as(&hub, "c2", "session:named"),
            Err(SESSION_NOT_SAVED.to_owned())
        );

        // Another session's draft is closed meanwhile: what the user asked for it is stored.
        hub.request_revision(&other.id, "longer").unwrap();
        let early = restarted();
        assert!(early.pending_proposal("c3").is_none());
        assert_eq!(early.revision("c3").unwrap().feedback, "longer");
        assert_eq!(owner(&early, "c3").0, "session:other");
        assert_eq!(early.take_outcomes(&["session:other".to_owned()]).len(), 1);
        // The saved run knows its session by the old id only.
        assert_eq!(owner(&early, "c1").0, "session:launched");
        assert_eq!(
            early.take_outcomes(&["session:launched".to_owned()]).len(),
            1
        );
        assert_eq!(early.free_writing("c1").unwrap().holder, holder("launched"));

        hub.runs_saved();
        assert!(hub.store_session("named"));
        let late = restarted();
        let named = ("session:named".to_owned(), Some("named".to_owned()));
        assert_eq!(owner(&late, "c1"), named);
        assert_eq!(late.take_outcomes(&["session:named".to_owned()]).len(), 1);
        assert_eq!(late.free_writing("c1").unwrap().holder, holder("named"));
        write_as(&hub, "c2", "session:named");
    }

    #[test]
    fn a_renamed_session_keeps_its_drafts_and_gets_no_other() {
        let (hub, _ui, store) = hub_with(open_policy());
        let draft = write_as(&hub, "c1", "session:launched");
        let asked = write_as(&hub, "c2", "session:launched");
        hub.request_revision(&asked.id, "shorter").unwrap();
        write_as(&hub, "c3", "session:other");
        write_as(&hub, "c4", "connection:a");
        // A call that is still being handled when the run ends under its new id.
        let call = hub.begin_write(&hub.session_token("launched")).unwrap();
        let late = |conversation_id: &str, id: &str| Proposal {
            id: id.to_owned(),
            conversation_id: conversation_id.to_owned(),
            writer: Some("session:launched".to_owned()),
            ..draft.clone()
        };
        let (own, new) = (late("c1", "late-1"), late("c5", "late-5"));
        hub.store_draft(&own).unwrap();
        hub.store_draft(&new).unwrap();
        hub.rename_session("launched", "named-by-cli", true);
        let renamed = "session:named-by-cli";
        assert!(hub.writes_pending("named-by-cli", u64::MAX));
        drop(call);
        assert!(!hub.writes_pending("named-by-cli", u64::MAX));
        for stored in [own, new] {
            let published = hub.publish_draft(stored, None).unwrap();
            assert_eq!(published.writer.as_deref(), Some(renamed));
        }
        // `draft` is a copy from before the rename, as the app keeps one.
        assert_eq!(hub.grant_holder(&draft).as_deref(), Some(renamed));

        assert!(hub.store_session("named-by-cli"));
        let restart = || {
            let (sender, _receiver) = unbounded_channel();
            let hub = AgentHub::new(store.clone(), open_policy(), sender);
            hub.restore_pending().unwrap();
            hub
        };
        let restarted = restart();
        let outcomes = restarted.take_outcomes(&[renamed.to_owned()]);
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].proposal_id, asked.id);
        // A call that noted its session before the rename still brings the feedback.
        let mine = hub.take_outcomes(&["session:launched".to_owned()]);
        assert_eq!(mine.len(), 1);
        for hub in [&hub, &restarted] {
            for conversation_id in ["c3", "c4"] {
                assert_eq!(
                    try_write_as(hub, conversation_id, renamed),
                    Err(OTHER_WRITERS_DRAFT.to_owned())
                );
            }
            for conversation_id in ["c1", "c2", "c5"] {
                try_write_as(hub, conversation_id, renamed).unwrap();
            }
        }
        // A new run under the id the session left is another session, and does not get the
        // window the user grants on the draft that waits, which the app still has under that id.
        let waiting = hub.pending_proposal("c5").unwrap();
        hub.session_token("launched");
        let stale = late("c5", &waiting.id);
        assert_eq!(hub.grant_holder(&stale).as_deref(), Some(renamed));
        assert_eq!(
            try_write_as(&hub, "c1", "session:launched"),
            Err(OTHER_WRITERS_DRAFT.to_owned())
        );

        // An app that ended before the rename was stored does it again at its next start.
        hub.rename_session("named-by-cli", "again", true);
        let writer_in = |hub: &AgentHub| hub.pending_proposal("c1").unwrap().writer.unwrap();
        let again = restart();
        assert_eq!(writer_in(&again), renamed);
        again.rename_session("named-by-cli", "again", true);
        assert!(again.store_session("again"));
        assert_eq!(writer_in(&restart()), "session:again");
    }

    #[tokio::test]
    async fn only_sessions_the_app_started_can_schedule_a_wakeup() {
        let (hub, mut events, _store) = hub_with(open_policy());
        let token = hub.session_token("app-run");
        let write = hub.begin_write(&token).unwrap();
        let soon = Duration::from_secs(5);
        assert!(
            hub.schedule_wakeup(&write, soon, "check", "PR")
                .await
                .is_err()
        );
        assert!(events.try_recv().is_err());
        hub.set_app_sessions(HashMap::from([(
            "app-run".to_owned(),
            wakeable_session("claude"),
        )]));
        let before = Utc::now();
        let app = async {
            let Some(UiEvent::WakeupRequested(request)) = events.recv().await else {
                panic!("no request");
            };
            // The app takes the hub's lock to save it.
            hub.set_app_sessions(HashMap::new());
            assert_eq!(request.credential, token);
            assert!(!format!("{request:?}").contains(&token));
            let wakeup = request.wakeup.clone();
            request.answer(Ok(()));
            wakeup
        };
        let (scheduled, asked) =
            tokio::join!(hub.schedule_wakeup(&write, soon, "check CI", "PR 7"), app);
        assert_eq!(scheduled.unwrap(), asked);
        assert!(asked.due_at >= before + chrono::Duration::seconds(60));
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
                None,
                Some(cursor),
                Duration::from_secs(3),
                Duration::from_millis(250),
                &[],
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
                None,
                Some(cursor),
                Duration::from_secs(3),
                Duration::from_secs(5),
                &[],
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
                None,
                Some(cursor),
                Duration::ZERO,
                Duration::from_millis(600),
                &[],
            )
            .await;
        assert!(events.is_empty());
        assert_eq!(next, cursor);

        let (events, next) = hub
            .wait_events_quiet_for(
                None,
                Some(cursor),
                Duration::from_millis(350),
                Duration::from_millis(600),
                &[],
            )
            .await;
        assert!(events.is_empty());
        assert_eq!(next, cursor);

        let (events, next) = hub
            .wait_events_quiet_for(
                None,
                Some(next),
                Duration::from_secs(2),
                Duration::from_millis(600),
                &[],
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
                None,
                Some(cursor),
                Duration::from_secs(2),
                Duration::from_millis(220),
                &[],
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
                None,
                Some(cursor),
                Duration::from_secs(2),
                Duration::from_millis(200),
                &[],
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
                None,
                Some(cursor),
                Duration::from_secs(2),
                Duration::from_millis(240),
                &[],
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
                None,
                Some(cursor),
                Duration::from_secs(2),
                Duration::ZERO,
                &[],
            )
            .await;
        assert_eq!(events.len(), 1);
        assert_eq!(next, events[0].seq);
        assert!(start.elapsed() < Duration::from_millis(250));

        tokio::time::sleep(Duration::from_millis(220)).await;
        let start = tokio::time::Instant::now();
        let (events, next) = hub
            .wait_events_quiet_for(
                None,
                Some(cursor),
                Duration::from_secs(2),
                Duration::from_millis(120),
                &[],
            )
            .await;
        assert_eq!(events.len(), 1);
        assert_eq!(next, events[0].seq);
        assert!(start.elapsed() < Duration::from_millis(250));
    }
}
