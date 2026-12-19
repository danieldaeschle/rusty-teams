use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use store::{
    AgentMeetingRecord, AgentProposalMention, AgentProposalRecord, AgentReactionRecord,
    AttachmentImage, Store,
};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{Notify, Semaphore};

use crate::policy::AgentPolicy;
use crate::source::{MeetingDraft, ReactionInfo};

const EVENT_CAPACITY: usize = 1000;
const CAPTION_CAPACITY: usize = 2000;
const PENDING_STATE: &str = "pending";
/// Written, but not accepted yet: a restart does not bring it back.
const STORED_STATE: &str = "stored";
const PROPOSAL_PERMITS: usize = 4;
const MAX_PENDING_MEETINGS: usize = 5;
pub const MIN_WAKEUP_DELAY: Duration = Duration::from_secs(60);
pub const MAX_WAKEUP_DELAY: Duration = Duration::from_secs(24 * 60 * 60);
const FREE_WRITING_KEY: &str = "mcp.free_writing";
const REVISIONS_KEY: &str = "mcp.revisions";
const NOT_AN_APP_SESSION: &str = "schedule_wakeup only works in a session rusty-teams started (Answer, Build this or a send to a session); in your own session use your client's scheduling";

/// A run started by rusty-teams that asks to be resumed later with `prompt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wakeup {
    pub session_id: String,
    pub due_at: DateTime<Utc>,
    pub prompt: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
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
    pub feedback: String,
    pub agent: Option<String>,
    pub session_id: Option<String>,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactionProposal {
    pub id: String,
    pub conversation_id: String,
    pub message_id: String,
    pub emoji: String,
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
    pub emoji: String,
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
    },
}

impl EventKind {
    fn visible(&self, policy: &AgentPolicy) -> bool {
        match self {
            EventKind::MeetingResolved { .. } => policy.can_organize_meetings(),
            EventKind::FreeWritingChanged {
                closes_access: true,
                ..
            } => policy.enabled,
            other => policy.can_read_any_kind(other.conversation_id()),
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
            | EventKind::ReactionChanged {
                conversation_id, ..
            }
            | EventKind::FreeWritingChanged {
                conversation_id, ..
            } => conversation_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Event {
    pub seq: u64,
    #[serde(flatten)]
    pub kind: EventKind,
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
    WakeupScheduled(Wakeup),
    RevisionRequested(Revision),
}

#[derive(Default)]
struct HubState {
    policy: AgentPolicy,
    pending: HashMap<String, Proposal>,
    /// The pending draft of a conversation whose files are on their way up, by proposal id.
    uploading: HashMap<String, String>,
    pending_reactions: HashMap<(String, String), ReactionProposal>,
    events: VecDeque<Event>,
    last_seq: u64,
    captions: HashMap<String, VecDeque<CaptionLine>>,
    free_writing: HashMap<String, FreeWriting>,
    pending_meetings: Vec<MeetingProposal>,
    app_sessions: HashMap<String, Option<String>>,
    revisions: HashMap<String, Revision>,
}

pub struct AgentHub {
    state: Mutex<HubState>,
    wake: Notify,
    proposal_permits: Arc<Semaphore>,
    store: Arc<Store>,
    ui: UnboundedSender<UiEvent>,
}

impl AgentHub {
    pub fn new(store: Arc<Store>, policy: AgentPolicy, ui: UnboundedSender<UiEvent>) -> Arc<Self> {
        Arc::new(AgentHub {
            state: Mutex::new(HubState {
                policy,
                ..HubState::default()
            }),
            wake: Notify::new(),
            proposal_permits: Arc::new(Semaphore::new(PROPOSAL_PERMITS)),
            store,
            ui,
        })
    }

    pub fn proposal_permits(&self) -> Arc<Semaphore> {
        self.proposal_permits.clone()
    }

    /// The identity a granted window is bound to: a session rusty-teams started, else this connection.
    pub fn writer_identity(&self, session_id: Option<&str>, connection_id: &str) -> String {
        match session_id.filter(|session_id| self.lock().app_sessions.contains_key(*session_id)) {
            Some(session_id) => format!("session:{session_id}"),
            None => format!("connection:{connection_id}"),
        }
    }

    /// Session id to the agent rusty-teams launched in it (claude, codex, copilot), if known.
    pub fn set_app_sessions(&self, sessions: HashMap<String, Option<String>>) {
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
        self.lock().app_sessions.get(session_id).cloned().flatten()
    }

    pub fn schedule_wakeup(
        &self,
        session_id: &str,
        delay: Duration,
        prompt: &str,
        reason: &str,
    ) -> Result<Wakeup, String> {
        if !self.lock().app_sessions.contains_key(session_id) {
            return Err(NOT_AN_APP_SESSION.to_owned());
        }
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

    pub fn set_policy(&self, mut policy: AgentPolicy) {
        policy.granted.clear();
        self.lock().policy = policy;
    }

    /// The saved policy plus the conversations with a running write window.
    /// What the user set in Settings > MCP, without write windows; the one to show and to save.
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
        let closes_access = removed.from_user && !state.policy.can_read_any_kind(conversation_id);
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
        // The app may read files the agent itself may not, so the user sees them before they leave.
        let direct = new.direct
            && new.files.iter().all(|file| file.path.is_none())
            && !self.needs_review(&new.conversation_id, new.writer.as_deref());
        let proposal = Proposal {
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
                        name: image.name.clone(),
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
                created_at: proposal.created_at,
                state: STORED_STATE.to_owned(),
                resolved_at: None,
            })
            .map_err(|error| error.to_string())
    }

    fn accept_stored(&self, proposal: Proposal) -> Result<Proposal, String> {
        let mut state = self.lock();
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
        if state.revisions.remove(&proposal.conversation_id).is_some() {
            self.save_revisions(&state);
        }
        if let Some(previous) = state
            .pending
            .insert(proposal.conversation_id.clone(), proposal.clone())
        {
            self.finish(&mut state, &previous, Outcome::Superseded, None);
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
        state.pending.remove(conversation_id);
        state.uploading.remove(conversation_id);
        push_event(
            &mut state,
            EventKind::ProposalResolved {
                proposal_id: proposal.id.clone(),
                conversation_id: conversation_id.clone(),
                outcome: Outcome::Sent,
                feedback: None,
            },
        );
        let _ = self.ui.send(UiEvent::ProposalRemoved {
            conversation_id: conversation_id.clone(),
        });
        drop(state);
        self.wake.notify_waiters();
        Ok(true)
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
        self.finish(&mut state, &proposal, outcome, None);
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
        );
        let revision = Revision {
            proposal_id: proposal.id.clone(),
            conversation_id: conversation_id.clone(),
            original_text: proposal.summary(),
            feedback: feedback.to_owned(),
            agent: proposal.agent.clone(),
            session_id: proposal.session_id.clone(),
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

    pub fn revision(&self, conversation_id: &str) -> Option<Revision> {
        self.lock().revisions.get(conversation_id).cloned()
    }

    /// The user discards the old draft while waiting; held feedback is then not sent either.
    pub fn dismiss_revision(&self, conversation_id: &str) {
        let mut state = self.lock();
        if state.revisions.remove(conversation_id).is_some() {
            self.save_revisions(&state);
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
    }

    pub fn add_reaction_proposal(
        &self,
        new: NewReactionProposal,
    ) -> store::Result<ReactionProposal> {
        let direct = new.direct && !self.needs_review(&new.conversation_id, new.writer.as_deref());
        let reaction = ReactionProposal {
            id: uuid::Uuid::new_v4().to_string(),
            conversation_id: new.conversation_id,
            message_id: new.message_id,
            emoji: new.emoji,
            agent: new.agent,
            writer: new.writer,
            session_id: new.session_id,
            created_at: now_millis(),
            direct,
        };
        self.store.insert_agent_reaction(&AgentReactionRecord {
            id: reaction.id.clone(),
            conversation_id: reaction.conversation_id.clone(),
            message_id: reaction.message_id.clone(),
            emoji: reaction.emoji.clone(),
            agent: reaction.agent.clone(),
            session_id: reaction.session_id.clone(),
            created_at: reaction.created_at,
            state: PENDING_STATE.to_owned(),
            resolved_at: None,
        })?;
        let mut state = self.lock();
        if let Some(previous) = state
            .pending_reactions
            .insert(reaction_key(&reaction), reaction.clone())
        {
            self.finish_reaction(&mut state, &previous, ReactionOutcome::Superseded);
        }
        let _ = self
            .ui
            .send(UiEvent::ReactionProposalChanged(reaction.clone()));
        drop(state);
        self.wake.notify_waiters();
        Ok(reaction)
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
        let Some(reaction) = state.pending_reactions.remove(&key) else {
            return false;
        };
        self.finish_reaction(&mut state, &reaction, outcome);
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
            Some(last) if last.caption_id == caption_id => *last = line,
            _ => lines.push_back(line),
        }
        if lines.len() > CAPTION_CAPACITY {
            lines.pop_front();
        }
    }

    pub fn live_captions(&self, conversation_id: &str) -> Vec<CaptionLine> {
        self.lock()
            .captions
            .get(conversation_id)
            .map(|lines| lines.iter().cloned().collect())
            .unwrap_or_default()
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
        self.push(EventKind::NewMessage {
            conversation_id: conversation_id.to_owned(),
            message_id: message_id.to_owned(),
            sender,
            preview: preview.to_owned(),
        });
    }

    pub async fn wait_events(&self, since: Option<u64>, timeout: Duration) -> (Vec<Event>, u64) {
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
            let (events, next) = self.events_after(cursor);
            if !events.is_empty() {
                return (events, next);
            }
            cursor = next;
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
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

    fn events_after(&self, cursor: u64) -> (Vec<Event>, u64) {
        let state = self.lock();
        let policy = effective_policy(&state);
        let events = state
            .events
            .iter()
            .filter(|event| event.seq > cursor)
            .filter(|event| event.kind.visible(&policy))
            .cloned()
            .collect();
        (events, state.last_seq.max(cursor))
    }

    fn stale_pending(&self, conversation_id: &str) {
        let mut state = self.lock();
        if is_uploading(&state, conversation_id) {
            return;
        }
        let Some(proposal) = state.pending.remove(conversation_id) else {
            return;
        };
        self.finish(&mut state, &proposal, Outcome::Stale, None);
        let _ = self.ui.send(UiEvent::ProposalStale(proposal));
        drop(state);
        self.wake.notify_waiters();
    }

    fn finish_reaction(
        &self,
        state: &mut HubState,
        reaction: &ReactionProposal,
        outcome: ReactionOutcome,
    ) {
        if let Err(error) =
            self.store
                .set_agent_reaction_state(&reaction.id, outcome.state(), Some(now_millis()))
        {
            eprintln!("mcp: could not store reaction proposal state: {error}");
        }
        push_event(
            state,
            EventKind::ReactionResolved {
                proposal_id: reaction.id.clone(),
                conversation_id: reaction.conversation_id.clone(),
                message_id: reaction.message_id.clone(),
                outcome,
            },
        );
    }

    fn finish(
        &self,
        state: &mut HubState,
        proposal: &Proposal,
        outcome: Outcome,
        feedback: Option<String>,
    ) {
        if let Err(error) =
            self.store
                .set_agent_proposal_state(&proposal.id, outcome.state(), Some(now_millis()))
        {
            eprintln!("mcp: could not store proposal state: {error}");
        }
        push_event(
            state,
            EventKind::ProposalResolved {
                proposal_id: proposal.id.clone(),
                conversation_id: proposal.conversation_id.clone(),
                outcome,
                feedback,
            },
        );
    }

    fn push(&self, kind: EventKind) {
        push_event(&mut self.lock(), kind);
        self.wake.notify_waiters();
    }

    fn lock(&self) -> MutexGuard<'_, HubState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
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
        .is_some_and(|current| current.id == proposal.id)
        && (!proposal.direct
            || (effective_policy(state).can_write(kind, conversation_id)
                && !needs_review(state, conversation_id, proposal.writer.as_deref())))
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
    state.last_seq += 1;
    if state.events.len() == EVENT_CAPACITY {
        state.events.pop_front();
    }
    state.events.push_back(Event {
        seq: state.last_seq,
        kind,
    });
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
        emoji: record.emoji,
        agent: record.agent,
        writer: None,
        session_id: record.session_id,
        created_at: record.created_at,
        direct: false,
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

fn proposal_from_record(record: AgentProposalRecord) -> Proposal {
    let mut files = Vec::new();
    let mut images = Vec::new();
    for attachment in record.images {
        if attachment.format == FILE_FORMAT {
            files.push(stored_file(attachment));
        } else {
            images.push(ProposalImage {
                name: attachment.name,
                mime_type: attachment.format,
                bytes: Arc::new(attachment.bytes),
            });
        }
    }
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
        writer: None,
        session_id: record.session_id,
        created_at: record.created_at,
        direct: false,
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::*;
    use crate::policy::{Access, ConversationKind};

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
            emoji: "\u{1F44D}".to_owned(),
            ..NewReactionProposal::default()
        })
        .unwrap()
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
            Some("claude".to_owned()),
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
            .events_after(0)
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
        let cursor = hub.events_after(0).1;
        hub.stop_free_writing("c1");
        assert!(!hub.policy().enabled);
        let (events, _) = hub.events_after(cursor);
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
        let cursor = hub.events_after(0).1;
        hub.stop_free_writing("c1");
        let (events, _) = hub.events_after(cursor);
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
            let (events, _) = hub.events_after(0);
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
        assert_eq!(revision.original_text, "notes.md, report.pdf");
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
    fn only_sessions_the_app_started_can_schedule_a_wakeup() {
        let (hub, mut events, _store) = hub_with(open_policy());
        assert!(
            hub.schedule_wakeup("desktop", Duration::from_secs(600), "check", "PR")
                .is_err()
        );
        hub.set_app_sessions(HashMap::from([(
            "app-run".to_owned(),
            Some("claude".to_owned()),
        )]));
        let before = Utc::now();
        let wakeup = hub
            .schedule_wakeup("app-run", Duration::from_secs(5), "check CI", "PR 7")
            .unwrap();
        assert!(wakeup.due_at >= before + chrono::Duration::seconds(60));
        assert_eq!(events.try_recv().unwrap(), UiEvent::WakeupScheduled(wakeup));
    }
}
