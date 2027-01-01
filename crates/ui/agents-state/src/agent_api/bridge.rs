use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use agent_source::AppSource;
use agent_source::image_scale::downscale;
use app_base::ui_locale::tr_with;
use chrono::{DateTime, Local, Utc};
use gpui_kit::*;
use mcp::{
    AgentHub, AgentPolicy, EventKind, MessageAction, Proposal, ReactionOutcome, ReactionProposal,
    UiEvent,
};
use store::{MessageRecord, MessageVersion, Store};
use teams_core::CoreEvent;
use tokio::sync::mpsc::UnboundedReceiver;

use super::body::body_blocks;
use super::{AgentApi, ProposalEntry, ProposalPicture, ProposalStatus, Thumbnail};
use crate::backend::Engine;
use crate::rows::{has_own_reaction, is_own_reaction, reaction_glyph};
use crate::runtime;
use mcp::extras::message_extras;

const PREVIEW_CHARACTERS: usize = 200;
const NEW_MESSAGE_BATCH: usize = 50;
const CLOCK_SKEW_ALLOWANCE: chrono::TimeDelta = chrono::TimeDelta::minutes(2);
const REACTION_WATCH_WINDOW: usize = 50;
const MESSAGE_WATCH_WINDOW: usize = 100;
const THUMBNAIL_EDGE: u32 = 96;
const SEED_RETRY: std::time::Duration = std::time::Duration::from_secs(5);

pub fn drain_ui_events(
    mut receiver: UnboundedReceiver<UiEvent>,
    api: WeakEntity<AgentApi>,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        while let Some(event) = receiver.recv().await {
            let pictures = match &event {
                UiEvent::ProposalChanged(proposal) | UiEvent::ProposalStale(proposal)
                    if !proposal.images.is_empty() =>
                {
                    let proposal = proposal.clone();
                    cx.background_executor()
                        .spawn(async move { build_pictures(&proposal) })
                        .await
                }
                _ => Vec::new(),
            };
            if api
                .update(cx, |api, cx| api.apply_ui_event(event, pictures, cx))
                .is_err()
            {
                return;
            }
        }
    })
    .detach();
}

pub fn build_pictures(proposal: &Proposal) -> Vec<ProposalPicture> {
    proposal
        .images
        .iter()
        .map(|image| ProposalPicture {
            name: image.name.clone(),
            path: image.path.clone(),
            bytes: image.bytes.clone(),
            thumbnail: downscale(&image.bytes, THUMBNAIL_EDGE).ok().map(|scaled| {
                let format = if scaled.mime_type == "image/png" {
                    ImageFormat::Png
                } else {
                    ImageFormat::Jpeg
                };
                Thumbnail {
                    image: Arc::new(Image::from_bytes(format, scaled.bytes)),
                    dimensions: (scaled.width, scaled.height),
                }
            }),
        })
        .collect()
}

fn mention_labels(proposal: &Proposal, store: &Store) -> Vec<String> {
    let user_ids: Vec<String> = proposal
        .mentions
        .iter()
        .map(|mention| mention.user_id.clone())
        .collect();
    let mut names = store.display_names(&user_ids).unwrap_or_default();
    proposal
        .mentions
        .iter()
        .map(|mention| {
            names.remove(&mention.user_id).unwrap_or_else(|| {
                tr_with(
                    "agent_api.not_in_contacts",
                    &[("name", mention.name.as_str())],
                )
            })
        })
        .collect()
}

fn entry(
    proposal: Proposal,
    images: Vec<ProposalPicture>,
    status: ProposalStatus,
    store: &Store,
) -> ProposalEntry {
    let message_bodies = proposal
        .messages
        .iter()
        .map(|text| Arc::new(body_blocks(text, &proposal.mentions)))
        .collect();
    ProposalEntry {
        body: Arc::new(body_blocks(&proposal.text, &proposal.mentions)),
        message_bodies,
        mention_labels: mention_labels(&proposal, store),
        proposal,
        images,
        status,
    }
}

pub fn apply(
    proposals: &mut HashMap<String, ProposalEntry>,
    reactions: &mut HashMap<(String, String), ReactionProposal>,
    event: UiEvent,
    pictures: Vec<ProposalPicture>,
    store: &Store,
) {
    match event {
        UiEvent::ProposalChanged(proposal) => {
            proposals.insert(
                proposal.conversation_id.clone(),
                entry(proposal, pictures, ProposalStatus::Pending, store),
            );
        }
        UiEvent::ProposalStale(proposal) => {
            proposals.insert(
                proposal.conversation_id.clone(),
                entry(
                    proposal,
                    pictures,
                    ProposalStatus::Stale {
                        answered_at: Local::now(),
                    },
                    store,
                ),
            );
        }
        UiEvent::ProposalRemoved { conversation_id } => {
            proposals.remove(&conversation_id);
        }
        UiEvent::ReactionProposalChanged(reaction) => {
            reactions.insert(
                (
                    reaction.conversation_id.clone(),
                    reaction.message_id.clone(),
                ),
                reaction,
            );
        }
        UiEvent::ReactionProposalRemoved {
            conversation_id,
            message_id,
        } => {
            reactions.remove(&(conversation_id, message_id));
        }
        UiEvent::MeetingProposalsChanged
        | UiEvent::ChangeProposalsChanged
        | UiEvent::WakeupScheduled(_)
        | UiEvent::FollowUpScheduled(_)
        | UiEvent::MessageArrived { .. }
        | UiEvent::RevisionRequested(_)
        | UiEvent::AgentListening { .. }
        | UiEvent::NewChatDrafted(_)
        | UiEvent::AppAsked { .. }
        | UiEvent::TypedDraftChanged => {}
    }
}

/// The last known state of the newest messages, by conversation and message id.
pub struct StateWatch<S> {
    states: HashMap<String, HashMap<String, S>>,
}

pub type ReactionWatch = StateWatch<u64>;

impl<S> Default for StateWatch<S> {
    fn default() -> Self {
        StateWatch {
            states: HashMap::new(),
        }
    }
}

impl StateWatch<u64> {
    /// The first look at a conversation only records the state.
    pub fn observe(&mut self, conversation_id: &str, current: HashMap<String, u64>) -> Vec<String> {
        let Some(previous) = self.replace(conversation_id, current.clone()) else {
            return Vec::new();
        };
        current
            .into_iter()
            .filter(|(message_id, now)| {
                previous.get(message_id).is_some_and(|before| before != now)
            })
            .map(|(message_id, _)| message_id)
            .collect()
    }
}

impl StateWatch<MessageVersion> {
    /// Teams sometimes lists messages without their marks, and with them again later: an edit that
    /// is known stays known, or it would be reported again.
    fn keep_edits(&self, conversation_id: &str, current: &mut HashMap<String, MessageVersion>) {
        let Some(known) = self.states.get(conversation_id) else {
            return;
        };
        for (message_id, now) in current {
            if let Some(before) = known.get(message_id) {
                now.edited_at = now.edited_at.max(before.edited_at);
            }
        }
    }
}

impl<S> StateWatch<S> {
    fn replace(
        &mut self,
        conversation_id: &str,
        current: HashMap<String, S>,
    ) -> Option<HashMap<String, S>> {
        self.states.insert(conversation_id.to_owned(), current)
    }

    pub fn forget(&mut self, conversation_id: &str) {
        self.states.remove(conversation_id);
    }

    pub fn clear(&mut self) {
        self.states.clear();
    }

    pub fn known(&self) -> Vec<String> {
        self.states.keys().cloned().collect()
    }

    fn knows_conversation(&self, conversation_id: &str) -> bool {
        self.states.contains_key(conversation_id)
    }

    fn retain_readable(&mut self, policy: &AgentPolicy) {
        self.states
            .retain(|conversation_id, _| policy.can_read_any_kind(conversation_id));
    }

    #[cfg(test)]
    pub fn knows(&self, conversation_id: &str) -> bool {
        self.knows_conversation(conversation_id)
    }

    fn seed(&mut self, conversation_id: &str, state: HashMap<String, S>) {
        self.states
            .entry(conversation_id.to_owned())
            .or_insert(state);
    }
}

fn known_conversation_ids(store: &Store) -> Vec<String> {
    let chat_ids = store
        .recent_chats(usize::MAX >> 1)
        .unwrap_or_default()
        .into_iter()
        .map(|chat| chat.id);
    let channel_ids = store
        .sidebar()
        .map(|sidebar| sidebar.teams)
        .unwrap_or_default()
        .into_iter()
        .flat_map(|team| team.channels)
        .map(|channel| channel.id);
    chat_ids.chain(channel_ids).collect()
}

pub type SharedWatch = Mutex<ReactionWatch>;
type SharedVersions = Mutex<StateWatch<MessageVersion>>;

fn locked<S>(watch: &Mutex<StateWatch<S>>) -> std::sync::MutexGuard<'_, StateWatch<S>> {
    watch
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Returns false while the user id is still unknown.
pub async fn seed_reaction_watch(
    watch: &SharedWatch,
    hub: &AgentHub,
    store: &Arc<Store>,
    my_user_id: Option<&str>,
) -> bool {
    let policy = hub.policy();
    if !policy.enabled {
        locked(watch).clear();
        return true;
    }
    let Some(my_user_id) = my_user_id.map(str::to_owned) else {
        return false;
    };
    seed_watch(watch, &policy, store, move |store, conversation_id| {
        Some(reaction_state(store, conversation_id, &my_user_id))
    })
    .await;
    true
}

async fn seed_versions(versions: &SharedVersions, policy: &AgentPolicy, store: &Arc<Store>) {
    if policy.enabled {
        seed_watch(versions, policy, store, message_versions).await;
    } else {
        locked(versions).clear();
    }
}

/// Records the state of every readable conversation that is not watched yet.
async fn seed_watch<S: Send + 'static>(
    watch: &Mutex<StateWatch<S>>,
    policy: &AgentPolicy,
    store: &Arc<Store>,
    read: impl Fn(&Store, &str) -> Option<HashMap<String, S>> + Send + 'static,
) {
    let wanted: Vec<String> = known_conversation_ids(store)
        .into_iter()
        .filter(|conversation_id| policy.can_read_any_kind(conversation_id))
        .collect();
    let fresh: Vec<String> = {
        let mut watch = locked(watch);
        watch.retain_readable(policy);
        wanted
            .into_iter()
            .filter(|conversation_id| !watch.knows_conversation(conversation_id))
            .collect()
    };
    let store = store.clone();
    let seeds = tokio::task::spawn_blocking(move || {
        fresh
            .into_iter()
            .filter_map(|conversation_id| {
                let state = read(&store, &conversation_id)?;
                Some((conversation_id, state))
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    let mut watch = locked(watch);
    for (conversation_id, state) in seeds {
        watch.seed(&conversation_id, state);
    }
}

/// A changed policy needs a reseed, a set flag a rescan; otherwise the tick has nothing to do.
fn watch_work_due(seeded: [Option<&AgentPolicy>; 2], policy: &AgentPolicy, rescan: bool) -> bool {
    seeded.iter().any(|seeded| *seeded != Some(policy)) || rescan
}

pub async fn reseed_if_needed(
    watch: &SharedWatch,
    seeded: &mut Option<AgentPolicy>,
    hub: &AgentHub,
    store: &Arc<Store>,
    my_user_id: Option<&str>,
) {
    let policy = hub.policy();
    if seeded.as_ref() == Some(&policy) {
        return;
    }
    if seed_reaction_watch(watch, hub, store, my_user_id).await {
        *seeded = Some(policy);
    }
}

pub fn rescan_watched(
    watch: &SharedWatch,
    hub: &AgentHub,
    store: &Store,
    my_user_id: Option<&str>,
) {
    let mut conversation_ids = locked(watch).known();
    conversation_ids.extend(hub.conversations_with_pending_reactions());
    conversation_ids.sort();
    conversation_ids.dedup();
    for conversation_id in conversation_ids {
        publish_reaction_changes(watch, hub, store, &conversation_id, my_user_id);
        expire_reaction_proposals(hub, store, &conversation_id, my_user_id);
    }
}

fn reactions_hash(reactions_json: &str, my_user_id: &str) -> u64 {
    let record = MessageRecord {
        reactions_json: reactions_json.to_owned(),
        ..MessageRecord::default()
    };
    let mut hasher = DefaultHasher::new();
    let mut summaries = teams_core::reaction_summaries(&record, Some(my_user_id));
    summaries.sort_by(|left, right| left.emoji.cmp(&right.emoji));
    for summary in summaries {
        (summary.emoji, summary.count, summary.mine).hash(&mut hasher);
    }
    hasher.finish()
}

fn reaction_state(store: &Store, conversation_id: &str, my_user_id: &str) -> HashMap<String, u64> {
    store
        .reaction_state_of_sender(conversation_id, my_user_id, REACTION_WATCH_WINDOW)
        .unwrap_or_default()
        .into_iter()
        .map(|(message_id, json)| (message_id, reactions_hash(&json, my_user_id)))
        .collect()
}

pub fn publish_reaction_changes(
    watch: &SharedWatch,
    hub: &AgentHub,
    store: &Store,
    conversation_id: &str,
    my_user_id: Option<&str>,
) {
    let policy = hub.policy();
    if !(policy.enabled && policy.can_read_any_kind(conversation_id)) {
        locked(watch).forget(conversation_id);
        return;
    }
    let Some(my_user_id) = my_user_id else {
        return;
    };
    let changed = {
        let mut guard = locked(watch);
        let current = reaction_state(store, conversation_id, my_user_id);
        guard.observe(conversation_id, current)
    };
    if changed.is_empty() {
        return;
    }
    let found = store
        .messages_by_id(conversation_id, &changed)
        .unwrap_or_default();
    for message_id in changed {
        if let Some(message) = found.get(&message_id) {
            hub.reaction_changed(
                conversation_id,
                &message_id,
                message_extras(message, Some(my_user_id)).reactions,
            );
        }
    }
}

pub fn expire_reaction_proposals(
    hub: &AgentHub,
    store: &Store,
    conversation_id: &str,
    my_user_id: Option<&str>,
) {
    for reaction in hub.pending_reactions(conversation_id) {
        if hub.reaction_is_executing(&reaction.id) {
            continue;
        }
        let Ok(mut messages) =
            store.messages_by_id(conversation_id, std::slice::from_ref(&reaction.message_id))
        else {
            continue;
        };
        let message = messages.remove(&reaction.message_id);
        let outcome = match (message, &reaction.action) {
            (Some(message), MessageAction::Delete) if message.deleted => {
                Some(ReactionOutcome::Accepted)
            }
            (None, _) => Some(ReactionOutcome::Stale),
            (Some(message), _) if message.deleted => Some(ReactionOutcome::Stale),
            (Some(message), MessageAction::React { emoji }) => {
                own_reaction_outcome(&message, &reaction, emoji, my_user_id)
            }
            (Some(message), MessageAction::Unreact { emoji }) => my_user_id
                .filter(|&user| {
                    !has_own_reaction(&teams_core::reactions(&message), emoji, Some(user))
                })
                .map(|_| ReactionOutcome::Accepted),
            (Some(_), MessageAction::Edit { .. } | MessageAction::Delete) => None,
        };
        if let Some(outcome) = outcome {
            hub.resolve_reaction(&reaction.id, outcome);
        }
    }
}

/// An own reaction with the proposed emoji from after the proposal means the user accepted it.
fn own_reaction_outcome(
    message: &MessageRecord,
    proposal: &ReactionProposal,
    emoji: &str,
    my_user_id: Option<&str>,
) -> Option<ReactionOutcome> {
    let own = own_reactions(message, emoji, my_user_id);
    if own.is_empty() {
        return None;
    }
    let after = own.iter().any(|reaction| {
        reaction
            .created_at
            .is_some_and(|at| at >= proposal.created_at - CLOCK_SKEW_ALLOWANCE)
    });
    Some(if after {
        ReactionOutcome::Accepted
    } else {
        ReactionOutcome::Stale
    })
}

fn own_reactions(
    message: &MessageRecord,
    emoji: &str,
    my_user_id: Option<&str>,
) -> Vec<teams_core::ReactionInfo> {
    let wanted = reaction_glyph(emoji);
    teams_core::reactions(message)
        .into_iter()
        .filter(|reaction| is_own_reaction(reaction, &wanted, my_user_id))
        .collect()
}

fn preview_of(message: &MessageRecord) -> String {
    store::plain_text(&message.body_html)
        .chars()
        .take(PREVIEW_CHARACTERS)
        .collect()
}

/// None when the store cannot be read: taken as empty, every message would look new afterwards.
fn message_versions(
    store: &Store,
    conversation_id: &str,
) -> Option<HashMap<String, MessageVersion>> {
    let versions = store
        .message_versions(conversation_id, MESSAGE_WATCH_WINDOW)
        .ok()?;
    Some(versions.into_iter().collect())
}

/// Tells the agents about the messages after `watermark` and moves it on. Returns what it
/// read of them.
fn report_new_messages(
    store: &Store,
    hub: &AgentHub,
    conversation_id: &str,
    watermark: &mut DateTime<Utc>,
    my_id: Option<&str>,
) -> HashMap<String, MessageVersion> {
    let mut handled = HashMap::new();
    loop {
        let Ok(messages) = store.messages_after(conversation_id, *watermark, NEW_MESSAGE_BATCH)
        else {
            break;
        };
        let batch_full = messages.len() == NEW_MESSAGE_BATCH;
        for message in messages {
            *watermark = (*watermark).max(message.created_at);
            let version = MessageVersion {
                created_at: message.created_at,
                edited_at: message.edited_at,
                deleted: message.deleted,
            };
            handled.insert(message.message_id.clone(), version);
            if message.deleted {
                continue;
            }
            let sender_is_me = my_id.is_some() && message.sender_id.as_deref() == my_id;
            let preview = preview_of(&message);
            hub.message_arrived(
                conversation_id,
                &message.message_id,
                sender_is_me,
                message.created_at,
                message.sender_name,
                &preview,
            );
        }
        if !batch_full {
            break;
        }
    }
    handled
}

enum MessageChange {
    Edited(DateTime<Utc>),
    Deleted,
    Late,
}

/// Tells the agents about new, late, edited and deleted messages. The engine or, for a personal
/// account, the app says which conversation changed.
pub struct MessageReporter {
    started_at: DateTime<Utc>,
    watermarks: HashMap<String, DateTime<Utc>>,
    versions: Arc<SharedVersions>,
    /// Reported, but not in `versions` because the store could not be read then.
    reported: HashMap<String, HashMap<String, MessageVersion>>,
}

impl MessageReporter {
    pub fn from_now() -> Self {
        MessageReporter {
            started_at: Utc::now() - CLOCK_SKEW_ALLOWANCE,
            watermarks: HashMap::new(),
            versions: Arc::default(),
            reported: HashMap::new(),
        }
    }

    /// Compares every watched conversation, after changes went by unseen. `stored_late` has the
    /// messages whose change was still to come.
    fn rescan(
        &mut self,
        store: &Store,
        hub: &AgentHub,
        mut stored_late: LateIds,
        my_id: Option<&str>,
    ) {
        for conversation_id in locked(&self.versions).known() {
            stored_late.entry(conversation_id).or_default();
        }
        for (conversation_id, late) in stored_late {
            self.conversation_changed(store, hub, &conversation_id, &late, my_id);
        }
    }

    /// `late`: messages the engine stored outside the usual order.
    pub fn conversation_changed(
        &mut self,
        store: &Store,
        hub: &AgentHub,
        conversation_id: &str,
        late: &HashSet<String>,
        my_id: Option<&str>,
    ) {
        let watermark = self
            .watermarks
            .entry(conversation_id.to_owned())
            .or_insert(self.started_at);
        let mut handled = report_new_messages(store, hub, conversation_id, watermark, my_id);
        let watermark = *watermark;
        handled.extend(self.reported.remove(conversation_id).unwrap_or_default());
        let policy = hub.policy();
        if !(policy.enabled && policy.can_read_any_kind(conversation_id)) {
            locked(&self.versions).forget(conversation_id);
            return;
        }
        let (previous, current) = {
            let mut versions = locked(&self.versions);
            let Some(mut current) = message_versions(store, conversation_id) else {
                self.reported.insert(conversation_id.to_owned(), handled);
                return;
            };
            versions.keep_edits(conversation_id, &mut current);
            let previous = versions.replace(conversation_id, current.clone());
            (previous, current)
        };
        let mut changes: Vec<(String, DateTime<Utc>, MessageChange)> = current
            .iter()
            .filter_map(|(message_id, now)| {
                // A message just reported can have changed since it was read for that.
                let known = previous.as_ref().and_then(|known| known.get(message_id));
                let before = handled.get(message_id).or(known);
                let stored_late = late.contains(message_id)
                    || (previous.is_some() && now.created_at <= watermark);
                let change = self.change(before, now, stored_late)?;
                Some((message_id.clone(), now.created_at, change))
            })
            .collect();
        if changes.is_empty() {
            return;
        }
        changes.sort_by(|left, right| (left.1, &left.0).cmp(&(right.1, &right.0)));
        let ids: Vec<String> = changes.iter().map(|(id, _, _)| id.clone()).collect();
        let Ok(mut found) = store.messages_by_id(conversation_id, &ids) else {
            // The next look has to find these changes again, but not the messages just reported.
            let mut known = previous.unwrap_or_default();
            known.extend(handled);
            locked(&self.versions).replace(conversation_id, known);
            return;
        };
        for (message_id, _, change) in changes {
            if let Some(message) = found.remove(&message_id) {
                push_message_change(hub, message, change, my_id);
            }
        }
    }

    /// Edits and deletions need a known state from before. An edit made before the start is left
    /// out by its time; a deletion has none, so one made while the app was closed can still show.
    fn change(
        &self,
        before: Option<&MessageVersion>,
        now: &MessageVersion,
        stored_late: bool,
    ) -> Option<MessageChange> {
        if now.deleted {
            return before
                .is_some_and(|before| !before.deleted)
                .then_some(MessageChange::Deleted);
        }
        if before.is_none() && stored_late && now.created_at > self.started_at {
            return Some(MessageChange::Late);
        }
        // Undoing a deletion leaves no time of its own.
        if before.is_some_and(|before| before.deleted) {
            return Some(MessageChange::Edited(
                now.edited_at.unwrap_or_else(Utc::now),
            ));
        }
        now.edited_at
            .filter(|edited_at| *edited_at > self.started_at)
            .filter(|_| before.is_some_and(|before| now.edited_at > before.edited_at))
            .map(MessageChange::Edited)
    }
}

fn push_message_change(
    hub: &AgentHub,
    message: MessageRecord,
    change: MessageChange,
    my_id: Option<&str>,
) {
    let own = my_id.is_some() && message.sender_id.as_deref() == my_id;
    let preview = preview_of(&message);
    let MessageRecord {
        conversation_id,
        message_id,
        sender_name: sender,
        created_at,
        ..
    } = message;
    let kind = match change {
        MessageChange::Edited(edited_at) => EventKind::MessageEdited {
            conversation_id,
            message_id,
            sender,
            own,
            edited_at,
            preview,
        },
        MessageChange::Deleted => EventKind::MessageDeleted {
            conversation_id,
            message_id,
            sender,
            own,
        },
        MessageChange::Late => EventKind::LateMessage {
            conversation_id,
            message_id,
            sender,
            own,
            sent_at: created_at,
            preview,
        },
    };
    // Now, not when it was written: a poll with an age limit would drop what comes late.
    hub.push_at(kind, Utc::now());
}

/// Ids of messages stored outside the usual order, by conversation.
type LateIds = HashMap<String, HashSet<String>>;

/// Keeps which conversation changed and which of its messages were stored late.
fn note_change(event: CoreEvent, changed: &mut LateIds) {
    match event {
        CoreEvent::MessagesChanged { conversation_id } => {
            changed.entry(conversation_id).or_default();
        }
        CoreEvent::MessagesStoredLate {
            conversation_id,
            message_ids,
        } => changed
            .entry(conversation_id)
            .or_default()
            .extend(message_ids),
        _ => {}
    }
}

/// Reads what is left after a lag, so that the rescan knows the late messages among it. One whose
/// notice was dropped cannot be told from a new message.
fn drain_changes(
    receiver: &mut tokio::sync::broadcast::Receiver<CoreEvent>,
    changed: &mut LateIds,
) {
    use tokio::sync::broadcast::error::TryRecvError;
    loop {
        match receiver.try_recv() {
            Ok(event) => note_change(event, changed),
            Err(TryRecvError::Lagged(_)) => {}
            Err(TryRecvError::Empty | TryRecvError::Closed) => return,
        }
    }
}

pub fn spawn_message_bridge(engine: Arc<Engine>, hub: Arc<AgentHub>, source: Arc<AppSource>) {
    let reporter = MessageReporter::from_now();
    let versions = reporter.versions.clone();
    let reporter = Arc::new(Mutex::new(reporter));
    let watch: Arc<SharedWatch> = Arc::default();
    let rescan = Arc::new(AtomicBool::new(false));
    let wake = Arc::new(tokio::sync::Notify::new());
    drop(runtime::spawn({
        let (watch, versions, hub, source, rescan, wake) = (
            watch.clone(),
            versions,
            hub.clone(),
            source.clone(),
            rescan.clone(),
            wake.clone(),
        );
        async move {
            let mut seeded: Option<AgentPolicy> = None;
            let mut versions_seeded: Option<AgentPolicy> = None;
            let mut ticker = tokio::time::interval(SEED_RETRY);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = ticker.tick() => {}
                    _ = wake.notified() => {}
                }
                // The policy is in memory; the store and `me_id` (SQLite) only when work is due.
                if !watch_work_due(
                    [seeded.as_ref(), versions_seeded.as_ref()],
                    &hub.policy(),
                    rescan.load(Ordering::SeqCst),
                ) {
                    continue;
                }
                let Ok(store) = mcp::TeamsSource::store(source.as_ref()) else {
                    continue;
                };
                let policy = hub.policy();
                if versions_seeded.as_ref() != Some(&policy) {
                    seed_versions(&versions, &policy, &store).await;
                    versions_seeded = Some(policy);
                }
                let my_id = mcp::TeamsSource::me_id(source.as_ref());
                reseed_if_needed(&watch, &mut seeded, &hub, &store, my_id.as_deref()).await;
                if rescan.swap(false, Ordering::SeqCst) {
                    let (watch, hub) = (watch.clone(), hub.clone());
                    let _ = tokio::task::spawn_blocking(move || {
                        rescan_watched(&watch, &hub, &store, my_id.as_deref())
                    })
                    .await;
                }
            }
        }
    }));
    drop(runtime::spawn(async move {
        let mut receiver = engine.subscribe();
        let mut stored_late: LateIds = HashMap::new();
        loop {
            let conversation_id = match receiver.recv().await {
                Ok(CoreEvent::MessagesChanged { conversation_id }) => Some(conversation_id),
                Ok(event) => {
                    note_change(event, &mut stored_late);
                    continue;
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    // First: the rescan has to see what the drained events were about.
                    drain_changes(&mut receiver, &mut stored_late);
                    rescan.store(true, Ordering::SeqCst);
                    wake.notify_one();
                    None
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            };
            let Ok(store) = mcp::TeamsSource::store(source.as_ref()) else {
                continue;
            };
            let my_id = mcp::TeamsSource::me_id(source.as_ref());
            let (reporter, watch, hub) = (reporter.clone(), watch.clone(), hub.clone());
            let late = match &conversation_id {
                Some(id) => stored_late.remove_entry(id).into_iter().collect(),
                None => std::mem::take(&mut stored_late),
            };
            let _ = tokio::task::spawn_blocking(move || {
                let my_id = my_id.as_deref();
                let mut reporter = reporter
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(id) = conversation_id else {
                    reporter.rescan(&store, &hub, late, my_id);
                    return;
                };
                let late = late.get(&id).cloned().unwrap_or_default();
                reporter.conversation_changed(&store, &hub, &id, &late, my_id);
                publish_reaction_changes(&watch, &hub, &store, &id, my_id);
                expire_reaction_proposals(&hub, &store, &id, my_id);
            })
            .await;
        }
    }));
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;
    use std::time::Duration;

    use chrono::{TimeZone, Utc};
    use mcp::{
        Access, AgentPolicy, EventKind, MessageAction, NewProposal, NewReactionProposal,
        ReactionOutcome, UiEvent,
    };
    use serde_json::json;
    use store::{MessageRecord, Store};
    use teams_core::CoreEvent;

    use super::{
        AgentHub, MessageReporter, ReactionWatch, SharedWatch, apply, expire_reaction_proposals,
        locked, publish_reaction_changes, reactions_hash, rescan_watched, reseed_if_needed,
        seed_reaction_watch, seed_versions, watch_work_due,
    };
    use crate::runtime;

    const ME: &str = "user-me";
    const CONVERSATION: &str = "19:chat@thread.v2";

    fn message(message_id: &str, sender_id: &str, reactions: &[(&str, &str)]) -> MessageRecord {
        let reactions: Vec<_> = reactions
            .iter()
            .map(|(reaction_type, user_id)| {
                json!({"reaction_type": reaction_type, "user_id": user_id, "user_name": null})
            })
            .collect();
        MessageRecord {
            conversation_id: CONVERSATION.to_owned(),
            message_id: message_id.to_owned(),
            sender_id: Some(sender_id.to_owned()),
            created_at: Utc.with_ymd_and_hms(2026, 1, 1, 9, 0, 0).unwrap(),
            body_html: "<p>hi</p>".to_owned(),
            attachments_json: "[]".to_owned(),
            reactions_json: serde_json::Value::Array(reactions).to_string(),
            mentions_json: "[]".to_owned(),
            links_json: "[]".to_owned(),
            ..MessageRecord::default()
        }
    }

    fn enabled_policy() -> AgentPolicy {
        AgentPolicy {
            enabled: true,
            chats: Access::All,
            write: true,
            ..AgentPolicy::default()
        }
    }

    fn hub_with(store: &Arc<Store>) -> Arc<AgentHub> {
        let (ui, _receiver) = tokio::sync::mpsc::unbounded_channel();
        AgentHub::new(store.clone(), enabled_policy(), ui)
    }

    fn events(hub: &AgentHub) -> Vec<EventKind> {
        runtime::handle()
            .block_on(hub.wait_events(Some(0), Duration::from_millis(20)))
            .0
            .into_iter()
            .map(|event| event.kind)
            .collect()
    }

    fn run<T>(future: impl std::future::Future<Output = T>) -> T {
        runtime::handle().block_on(future)
    }

    fn seeded_store() -> Arc<Store> {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_chats(&[store::ChatRecord {
                id: CONVERSATION.to_owned(),
                kind: "group".to_owned(),
                ..store::ChatRecord::default()
            }])
            .unwrap();
        store.upsert_messages(&[message("old", ME, &[])]).unwrap();
        store
    }

    #[test]
    fn a_personal_chat_tells_the_agents_about_each_new_message_once() {
        let store = seeded_store();
        let hub = hub_with(&store);
        let mut personal = super::MessageReporter::from_now();
        let arrived = |hub: &AgentHub| {
            (events(hub).iter())
                .filter(|kind| matches!(kind, EventKind::NewMessage { .. }))
                .count()
        };
        personal.conversation_changed(&store, &hub, CONVERSATION, &HashSet::new(), Some(ME));
        assert_eq!(
            arrived(&hub),
            0,
            "what was there before the start is not new"
        );

        let mut fresh = message("fresh", "someone", &[]);
        fresh.created_at = Utc::now();
        store.upsert_messages(&[fresh]).unwrap();
        personal.conversation_changed(&store, &hub, CONVERSATION, &HashSet::new(), Some(ME));
        personal.conversation_changed(&store, &hub, CONVERSATION, &HashSet::new(), Some(ME));
        assert_eq!(arrived(&hub), 1);
    }

    fn changes(hub: &AgentHub) -> Vec<(&'static str, String)> {
        run(hub.wait_events(Some(0), Duration::from_millis(20)))
            .0
            .into_iter()
            .map(|event| match event.kind {
                EventKind::NewMessage { message_id, .. } => ("new", message_id),
                EventKind::MessageEdited { message_id, .. } => ("edited", message_id),
                EventKind::MessageDeleted { message_id, .. } => ("deleted", message_id),
                EventKind::OwnMessage { message_id, .. } => ("own", message_id),
                EventKind::LateMessage { message_id, .. } => ("late", message_id),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    fn written(message_id: &str, sender_id: &str, seconds: i64) -> MessageRecord {
        MessageRecord {
            created_at: Utc::now() + chrono::Duration::seconds(seconds),
            ..message(message_id, sender_id, &[])
        }
    }

    fn edited(record: &MessageRecord, seconds: i64) -> MessageRecord {
        MessageRecord {
            edited_at: Some(Utc::now() + chrono::Duration::seconds(seconds)),
            body_html: "<p>changed</p>".to_owned(),
            ..record.clone()
        }
    }

    fn deleted(record: &MessageRecord) -> MessageRecord {
        MessageRecord {
            deleted: true,
            ..record.clone()
        }
    }

    fn seeded_reporter(hub: &AgentHub, store: &Arc<Store>) -> MessageReporter {
        let reporter = MessageReporter::from_now();
        run(seed_versions(&reporter.versions, &hub.policy(), store));
        reporter
    }

    fn report(reporter: &mut MessageReporter, hub: &AgentHub, store: &Store, late: &[&str]) {
        let late = late.iter().map(|id| (*id).to_owned()).collect();
        reporter.conversation_changed(store, hub, CONVERSATION, &late, Some(ME));
    }

    #[test]
    fn an_edit_and_a_deletion_are_each_reported_once() {
        let store = seeded_store();
        let hub = hub_with(&store);
        let mut reporter = seeded_reporter(&hub, &store);
        let old = message("old", ME, &[]);

        store.upsert_messages(&[edited(&old, 0)]).unwrap();
        report(&mut reporter, &hub, &store, &[]);
        report(&mut reporter, &hub, &store, &[]);
        assert_eq!(changes(&hub), [("edited", "old".to_owned())]);

        store.upsert_messages(&[edited(&old, 5)]).unwrap();
        report(&mut reporter, &hub, &store, &[]);
        store.upsert_messages(&[deleted(&edited(&old, 9))]).unwrap();
        report(&mut reporter, &hub, &store, &[]);
        report(&mut reporter, &hub, &store, &[]);
        let kinds: Vec<_> = changes(&hub).into_iter().map(|(kind, _)| kind).collect();
        assert_eq!(kinds, ["edited", "edited", "deleted"]);
    }

    #[test]
    fn a_message_that_is_back_after_its_deletion_is_reported_with_its_text() {
        let store = seeded_store();
        let hub = hub_with(&store);
        let mut reporter = seeded_reporter(&hub, &store);
        let old = message("old", ME, &[]);
        for listed in [&deleted(&old), &old, &old] {
            store.upsert_messages(std::slice::from_ref(listed)).unwrap();
            report(&mut reporter, &hub, &store, &[]);
        }
        let reported = changes(&hub);
        let expected = ["deleted", "edited"].map(|kind| (kind, "old".to_owned()));
        assert_eq!(reported, expected);
    }

    #[test]
    fn an_edit_is_not_repeated_after_a_listing_without_its_mark() {
        let store = seeded_store();
        let hub = hub_with(&store);
        let mut reporter = seeded_reporter(&hub, &store);
        let old = message("old", ME, &[]);
        let first = edited(&old, 0);
        for listed in [&first, &old, &first] {
            store.upsert_messages(std::slice::from_ref(listed)).unwrap();
            report(&mut reporter, &hub, &store, &[]);
        }
        assert_eq!(changes(&hub), [("edited", "old".to_owned())]);

        store.upsert_messages(&[edited(&old, 5)]).unwrap();
        report(&mut reporter, &hub, &store, &[]);
        assert_eq!(changes(&hub).len(), 2);
    }

    #[test]
    fn edits_and_deletions_from_before_the_start_stay_silent() {
        let store = seeded_store();
        let old = message("old", ME, &[]);
        let gone = message("gone", "user-ada", &[]);
        store
            .upsert_messages(&[edited(&old, -3600), deleted(&gone)])
            .unwrap();
        let hub = hub_with(&store);
        let mut seeded = seeded_reporter(&hub, &store);
        report(&mut seeded, &hub, &store, &[]);
        let mut unseeded = MessageReporter::from_now();
        report(&mut unseeded, &hub, &store, &[]);

        // An edit made while the app was closed arrives with the first sync.
        store.upsert_messages(&[edited(&old, -1800)]).unwrap();
        report(&mut seeded, &hub, &store, &[]);
        assert!(changes(&hub).is_empty());
    }

    #[test]
    fn a_new_message_that_is_already_edited_is_only_new() {
        let store = seeded_store();
        let hub = hub_with(&store);
        let mut reporter = seeded_reporter(&hub, &store);
        let fresh = written("fresh", "user-ada", 0);
        store.upsert_messages(&[edited(&fresh, 1)]).unwrap();
        report(&mut reporter, &hub, &store, &[]);
        report(&mut reporter, &hub, &store, &[]);
        assert_eq!(changes(&hub), [("new", "fresh".to_owned())]);
    }

    #[test]
    fn own_messages_are_marked_and_new_ones_come_as_before() {
        let store = seeded_store();
        let hub = hub_with(&store);
        let mut reporter = seeded_reporter(&hub, &store);
        store
            .upsert_messages(&[written("theirs", "user-ada", 0), written("mine", ME, 1)])
            .unwrap();
        report(&mut reporter, &hub, &store, &[]);
        let expected = [("new", "theirs".to_owned()), ("own", "mine".to_owned())];
        assert_eq!(changes(&hub), expected);
    }

    #[test]
    fn messages_stored_after_a_newer_one_are_late() {
        let store = seeded_store();
        let hub = hub_with(&store);
        let mut reporter = seeded_reporter(&hub, &store);
        store
            .upsert_messages(&[written("newest", "user-ada", 0)])
            .unwrap();
        report(&mut reporter, &hub, &store, &[]);
        // The gap before it is filled, and a page of history comes with it.
        store
            .upsert_messages(&[
                written("missed", "user-ada", -30),
                written("history", "user-ada", -3600),
            ])
            .unwrap();
        report(&mut reporter, &hub, &store, &[]);
        // A reaction made the engine store a message from before the start.
        store
            .upsert_messages(&[written("reacted", "user-ada", -3600)])
            .unwrap();
        report(&mut reporter, &hub, &store, &["reacted"]);
        // The same for the newest one of all: nothing newer was stored, so it is new.
        store
            .upsert_messages(&[written("last", "user-ada", 5)])
            .unwrap();
        report(&mut reporter, &hub, &store, &["last"]);
        report(&mut reporter, &hub, &store, &[]);
        let expected = [("new", "newest"), ("late", "missed"), ("new", "last")]
            .map(|(kind, id)| (kind, id.to_owned()));
        assert_eq!(changes(&hub), expected);
    }

    #[test]
    fn a_rescan_after_a_lag_finds_new_messages_edits_and_deletions() {
        let store = seeded_store();
        store
            .upsert_messages(&[message("gone", "user-ada", &[])])
            .unwrap();
        let hub = hub_with(&store);
        let mut reporter = seeded_reporter(&hub, &store);
        store
            .upsert_messages(&[
                edited(&message("old", ME, &[]), 0),
                deleted(&message("gone", "user-ada", &[])),
                written("fresh", "user-ada", 0),
            ])
            .unwrap();
        store
            .upsert_messages(&[written("reacted", "user-ada", 5)])
            .unwrap();
        let late = HashMap::from([(
            CONVERSATION.to_owned(),
            HashSet::from(["reacted".to_owned()]),
        )]);
        reporter.rescan(&store, &hub, late, Some(ME));
        reporter.rescan(&store, &hub, HashMap::new(), Some(ME));
        let mut found = changes(&hub);
        found.sort();
        let expected = [
            ("deleted", "gone"),
            ("edited", "old"),
            ("new", "fresh"),
            ("new", "reacted"),
        ]
        .map(|(kind, id)| (kind, id.to_owned()));
        assert_eq!(found, expected);
    }

    #[test]
    fn a_conversation_without_access_is_not_watched_and_starts_fresh_when_allowed_again() {
        let store = seeded_store();
        store
            .upsert_messages(&[message("gone", "user-ada", &[])])
            .unwrap();
        let hub = hub_with(&store);
        let mut reporter = seeded_reporter(&hub, &store);
        hub.set_policy(AgentPolicy {
            chats: Access::None,
            ..enabled_policy()
        });
        store
            .upsert_messages(&[
                edited(&message("old", ME, &[]), 0),
                deleted(&message("gone", "user-ada", &[])),
            ])
            .unwrap();
        report(&mut reporter, &hub, &store, &[]);
        assert!(!locked(&reporter.versions).knows(CONVERSATION));

        // A change can come before the next seed.
        hub.set_policy(enabled_policy());
        report(&mut reporter, &hub, &store, &[]);
        run(seed_versions(&reporter.versions, &hub.policy(), &store));
        report(&mut reporter, &hub, &store, &[]);
        assert!(changes(&hub).is_empty());

        store
            .upsert_messages(&[edited(&message("old", ME, &[]), 5)])
            .unwrap();
        report(&mut reporter, &hub, &store, &[]);
        assert_eq!(changes(&hub), [("edited", "old".to_owned())]);
    }

    #[test]
    fn a_lag_keeps_the_late_notices_that_are_left() {
        let (sender, mut receiver) = tokio::sync::broadcast::channel(2);
        let changed = |id: &str| CoreEvent::MessagesChanged {
            conversation_id: id.to_owned(),
        };
        sender.send(changed("dropped")).unwrap();
        sender
            .send(CoreEvent::MessagesStoredLate {
                conversation_id: "a".to_owned(),
                message_ids: vec!["m1".to_owned()],
            })
            .unwrap();
        sender.send(changed("b")).unwrap();
        let mut found = HashMap::new();
        super::drain_changes(&mut receiver, &mut found);
        let expected = [
            ("a".to_owned(), HashSet::from(["m1".to_owned()])),
            ("b".to_owned(), HashSet::new()),
        ];
        assert_eq!(found, HashMap::from(expected));
    }

    #[test]
    fn the_watch_reports_only_known_messages_whose_reactions_changed() {
        let mut watch = ReactionWatch::default();
        let state = |entries: &[(&str, u64)]| -> HashMap<String, u64> {
            entries
                .iter()
                .map(|(id, hash)| ((*id).to_owned(), *hash))
                .collect()
        };
        assert!(
            watch
                .observe(CONVERSATION, state(&[("old", 1), ("same", 5)]))
                .is_empty()
        );
        let changed = watch.observe(CONVERSATION, state(&[("old", 2), ("same", 5), ("new", 9)]));
        assert_eq!(changed, ["old"]);
        assert!(
            watch
                .observe(CONVERSATION, state(&[("old", 2), ("same", 5), ("new", 9)]))
                .is_empty()
        );
    }

    #[test]
    fn the_hash_follows_the_grouped_reactions_not_the_raw_json() {
        let like = |user: &str| format!(r#"{{"reaction_type":"like","user_id":"{user}"}}"#);
        let one = format!("[{}]", like("a"));
        let reordered = format!("[ {} ]", like("a"));
        let two = format!("[{},{}]", like("a"), like("b"));
        assert_eq!(reactions_hash(&one, ME), reactions_hash(&reordered, ME));
        assert_ne!(reactions_hash(&one, ME), reactions_hash(&two, ME));
        assert_ne!(
            reactions_hash(&one, ME),
            reactions_hash(&format!("[{}]", like(ME)), ME)
        );
    }

    #[test]
    fn a_reaction_on_an_old_message_emits_reaction_changed() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_messages(&[message("old", ME, &[]), message("theirs", "user-ada", &[])])
            .unwrap();
        let hub = hub_with(&store);
        let watch = SharedWatch::default();
        publish_reaction_changes(&watch, &hub, &store, CONVERSATION, Some(ME));
        assert!(events(&hub).is_empty());

        store
            .upsert_messages(&[
                message("old", ME, &[("like", "user-ada"), ("heart", ME)]),
                message("theirs", "user-ada", &[("like", ME)]),
            ])
            .unwrap();
        publish_reaction_changes(&watch, &hub, &store, CONVERSATION, Some(ME));
        let events = events(&hub);
        assert_eq!(events.len(), 1);
        let EventKind::ReactionChanged {
            message_id,
            reactions,
            ..
        } = &events[0]
        else {
            panic!("{events:?}");
        };
        assert_eq!(message_id, "old");
        let summary: Vec<_> = reactions
            .iter()
            .map(|reaction| (reaction.emoji.as_str(), reaction.count, reaction.mine))
            .collect();
        assert_eq!(summary, [("\u{1F44D}", 1, false), ("\u{2764}", 1, true)]);
    }

    #[test]
    fn a_delete_or_reaction_removal_counts_as_done_once_it_shows() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_messages(&[
                message("deleted", ME, &[]),
                message("unreacted", "user-ada", &[]),
                message("edited", ME, &[]),
            ])
            .unwrap();
        let hub = hub_with(&store);
        for (message_id, action) in [
            ("deleted", MessageAction::Delete),
            (
                "unreacted",
                MessageAction::Unreact {
                    emoji: "\u{1F44D}".to_owned(),
                },
            ),
            (
                "edited",
                MessageAction::Edit {
                    text: "new".to_owned(),
                    mentions: Vec::new(),
                },
            ),
        ] {
            hub.add_reaction_proposal(NewReactionProposal {
                conversation_id: CONVERSATION.to_owned(),
                message_id: message_id.to_owned(),
                action,
                ..NewReactionProposal::default()
            })
            .unwrap();
        }
        let mut deleted = message("deleted", ME, &[]);
        deleted.deleted = true;
        store.upsert_messages(&[deleted]).unwrap();

        expire_reaction_proposals(&hub, &store, CONVERSATION, Some(ME));
        let pending: Vec<_> = hub
            .pending_reactions(CONVERSATION)
            .into_iter()
            .map(|reaction| reaction.message_id)
            .collect();
        assert_eq!(pending, ["edited"]);
        let accepted = events(&hub)
            .iter()
            .filter(|kind| {
                matches!(
                    kind,
                    EventKind::MessageChangeResolved {
                        outcome: ReactionOutcome::Accepted,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(accepted, 2);
    }

    #[test]
    fn reaction_removal_waits_for_the_user_and_matches_skin_tones() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_messages(&[message("m", "sender", &[("👍🏽", ME)])])
            .unwrap();
        let hub = hub_with(&store);
        hub.add_reaction_proposal(NewReactionProposal {
            conversation_id: CONVERSATION.to_owned(),
            message_id: "m".to_owned(),
            action: MessageAction::Unreact {
                emoji: "👍".to_owned(),
            },
            ..NewReactionProposal::default()
        })
        .unwrap();

        expire_reaction_proposals(&hub, &store, CONVERSATION, Some(ME));
        assert_eq!(hub.pending_reactions(CONVERSATION).len(), 1);
        store
            .upsert_messages(&[message("m", "sender", &[])])
            .unwrap();
        expire_reaction_proposals(&hub, &store, CONVERSATION, None);
        assert_eq!(hub.pending_reactions(CONVERSATION).len(), 1);
        expire_reaction_proposals(&hub, &store, CONVERSATION, Some(ME));
        assert!(hub.pending_reactions(CONVERSATION).is_empty());
    }

    #[test]
    fn reaction_proposals_go_stale_when_the_message_is_gone_or_already_reacted() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_messages(&[
                message("open", "user-ada", &[]),
                message("done", "user-ada", &[("like", ME)]),
                message("gone", "user-ada", &[]),
            ])
            .unwrap();
        let hub = hub_with(&store);
        for message_id in ["open", "done", "gone"] {
            hub.add_reaction_proposal(NewReactionProposal {
                conversation_id: CONVERSATION.to_owned(),
                message_id: message_id.to_owned(),
                action: MessageAction::React {
                    emoji: "\u{1F44D}".to_owned(),
                },
                ..NewReactionProposal::default()
            })
            .unwrap();
        }
        let mut gone = message("gone", "user-ada", &[]);
        gone.deleted = true;
        store.upsert_messages(&[gone]).unwrap();

        expire_reaction_proposals(&hub, &store, CONVERSATION, Some(ME));
        let pending: Vec<_> = hub
            .pending_reactions(CONVERSATION)
            .into_iter()
            .map(|reaction| reaction.message_id)
            .collect();
        assert_eq!(pending, ["open"]);
        let stale = events(&hub)
            .iter()
            .filter(|kind| {
                matches!(
                    kind,
                    EventKind::ReactionResolved {
                        outcome: ReactionOutcome::Stale,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(stale, 2);
    }

    #[test]
    fn a_reaction_proposal_sits_beside_the_message_proposal() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let hub = hub_with(&store);
        let proposal = hub
            .add_proposal(NewProposal {
                conversation_id: CONVERSATION.to_owned(),
                text: "hi".to_owned(),
                ..NewProposal::default()
            })
            .unwrap();
        let reaction = hub
            .add_reaction_proposal(NewReactionProposal {
                conversation_id: CONVERSATION.to_owned(),
                message_id: "m1".to_owned(),
                action: MessageAction::React {
                    emoji: "\u{1F44D}".to_owned(),
                },
                ..NewReactionProposal::default()
            })
            .unwrap();
        let (mut proposals, mut reactions) = (HashMap::new(), HashMap::new());
        apply(
            &mut proposals,
            &mut reactions,
            UiEvent::ProposalChanged(proposal),
            Vec::new(),
            &store,
        );
        apply(
            &mut proposals,
            &mut reactions,
            UiEvent::ReactionProposalChanged(reaction),
            Vec::new(),
            &store,
        );
        assert_eq!(proposals.len(), 1);
        assert_eq!(reactions.len(), 1);
        apply(
            &mut proposals,
            &mut reactions,
            UiEvent::ReactionProposalRemoved {
                conversation_id: CONVERSATION.to_owned(),
                message_id: "m1".to_owned(),
            },
            Vec::new(),
            &store,
        );
        assert_eq!(proposals.len(), 1);
        assert!(reactions.is_empty());
    }

    #[test]
    fn the_watch_starts_lazily_only_for_readable_conversations_and_known_users() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store.upsert_messages(&[message("old", ME, &[])]).unwrap();
        let (ui, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let hub = AgentHub::new(store.clone(), AgentPolicy::default(), ui);
        let watch = SharedWatch::default();

        publish_reaction_changes(&watch, &hub, &store, CONVERSATION, Some(ME));
        assert!(locked(&watch).known().is_empty());

        hub.set_policy(enabled_policy());
        publish_reaction_changes(&watch, &hub, &store, CONVERSATION, None);
        assert!(locked(&watch).known().is_empty());

        publish_reaction_changes(&watch, &hub, &store, CONVERSATION, Some(ME));
        assert!(locked(&watch).knows(CONVERSATION));

        hub.set_policy(AgentPolicy::default());
        publish_reaction_changes(&watch, &hub, &store, CONVERSATION, Some(ME));
        assert!(locked(&watch).known().is_empty());
    }

    #[test]
    fn the_first_reaction_after_the_start_seed_is_reported() {
        let store = seeded_store();
        let hub = hub_with(&store);
        let watch = SharedWatch::default();
        assert!(run(seed_reaction_watch(&watch, &hub, &store, Some(ME))));
        assert!(locked(&watch).knows(CONVERSATION));

        store
            .upsert_messages(&[message("old", ME, &[("like", "user-ada")])])
            .unwrap();
        publish_reaction_changes(&watch, &hub, &store, CONVERSATION, Some(ME));
        assert_eq!(events(&hub).len(), 1);
    }

    #[test]
    fn switching_the_policy_on_reseeds_and_an_unknown_user_retries() {
        let store = seeded_store();
        let (ui, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let hub = AgentHub::new(store.clone(), AgentPolicy::default(), ui);
        let watch = SharedWatch::default();
        let mut seeded = None;

        run(reseed_if_needed(
            &watch,
            &mut seeded,
            &hub,
            &store,
            Some(ME),
        ));
        assert!(!locked(&watch).knows(CONVERSATION));

        hub.set_policy(enabled_policy());
        run(reseed_if_needed(&watch, &mut seeded, &hub, &store, None));
        assert!(!locked(&watch).knows(CONVERSATION));
        assert_ne!(seeded, Some(enabled_policy()));

        run(reseed_if_needed(
            &watch,
            &mut seeded,
            &hub,
            &store,
            Some(ME),
        ));
        assert!(locked(&watch).knows(CONVERSATION));
        assert_eq!(seeded, Some(enabled_policy()));

        store
            .upsert_messages(&[message("old", ME, &[("heart", "user-ada")])])
            .unwrap();
        publish_reaction_changes(&watch, &hub, &store, CONVERSATION, Some(ME));
        assert_eq!(events(&hub).len(), 1);

        hub.set_policy(AgentPolicy::default());
        run(reseed_if_needed(
            &watch,
            &mut seeded,
            &hub,
            &store,
            Some(ME),
        ));
        assert!(!locked(&watch).knows(CONVERSATION));
    }

    #[test]
    fn narrowing_the_policy_forgets_conversations_and_widening_seeds_the_new_ones() {
        let store = seeded_store();
        let hub = hub_with(&store);
        let watch = SharedWatch::default();
        run(seed_reaction_watch(&watch, &hub, &store, Some(ME)));
        assert!(locked(&watch).knows(CONVERSATION));

        hub.set_policy(AgentPolicy {
            enabled: true,
            chats: Access::None,
            ..AgentPolicy::default()
        });
        run(seed_reaction_watch(&watch, &hub, &store, Some(ME)));
        assert!(!locked(&watch).knows(CONVERSATION));

        store
            .upsert_messages(&[message("old", ME, &[("like", "user-ada")])])
            .unwrap();
        hub.set_policy(enabled_policy());
        run(seed_reaction_watch(&watch, &hub, &store, Some(ME)));
        publish_reaction_changes(&watch, &hub, &store, CONVERSATION, Some(ME));
        assert!(events(&hub).is_empty());
    }

    #[test]
    fn a_lagged_receiver_rescans_the_watched_conversations() {
        let store = seeded_store();
        let hub = hub_with(&store);
        let watch = SharedWatch::default();
        run(seed_reaction_watch(&watch, &hub, &store, Some(ME)));
        store
            .upsert_messages(&[message("old", ME, &[("like", "user-ada")])])
            .unwrap();
        rescan_watched(&watch, &hub, &store, Some(ME));
        assert_eq!(events(&hub).len(), 1);
    }

    #[test]
    fn an_own_reaction_from_after_the_proposal_resolves_it_as_accepted() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let hub = hub_with(&store);
        let reaction = hub
            .add_reaction_proposal(NewReactionProposal {
                conversation_id: CONVERSATION.to_owned(),
                message_id: "m1".to_owned(),
                action: MessageAction::React {
                    emoji: "\u{1F44D}".to_owned(),
                },
                ..NewReactionProposal::default()
            })
            .unwrap();
        let after = (reaction.created_at + chrono::Duration::seconds(5)).to_rfc3339();
        let mut accepted = message("m1", "user-ada", &[]);
        accepted.reactions_json = format!(
            r#"[{{"reaction_type":"like","user_id":"{ME}","user_name":null,"created_at":"{after}"}}]"#
        );
        store.upsert_messages(&[accepted]).unwrap();
        expire_reaction_proposals(&hub, &store, CONVERSATION, Some(ME));
        assert!(hub.pending_reactions(CONVERSATION).is_empty());
        assert!(events(&hub).iter().any(|kind| matches!(
            kind,
            EventKind::ReactionResolved {
                outcome: ReactionOutcome::Accepted,
                ..
            }
        )));
    }

    #[test]
    fn a_reaction_just_before_the_proposal_still_counts_as_accepted_within_the_clock_skew() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let hub = hub_with(&store);
        let reaction = hub
            .add_reaction_proposal(NewReactionProposal {
                conversation_id: CONVERSATION.to_owned(),
                message_id: "m1".to_owned(),
                action: MessageAction::React {
                    emoji: "\u{1F44D}".to_owned(),
                },
                ..NewReactionProposal::default()
            })
            .unwrap();
        let at =
            |seconds: i64| (reaction.created_at + chrono::Duration::seconds(seconds)).to_rfc3339();
        let reacted = |when: String| {
            let mut record = message("m1", "user-ada", &[]);
            record.reactions_json = format!(
                r#"[{{"reaction_type":"like","user_id":"{ME}","user_name":null,"created_at":"{when}"}}]"#
            );
            record
        };
        assert_eq!(
            super::own_reaction_outcome(&reacted(at(-1)), &reaction, "\u{1F44D}", Some(ME)),
            Some(ReactionOutcome::Accepted)
        );
        assert_eq!(
            super::own_reaction_outcome(&reacted(at(-3600)), &reaction, "\u{1F44D}", Some(ME)),
            Some(ReactionOutcome::Stale)
        );
    }

    #[test]
    fn a_rescan_also_expires_reaction_proposals_of_unwatched_conversations() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_messages(&[message("m1", "user-ada", &[])])
            .unwrap();
        let hub = hub_with(&store);
        hub.add_reaction_proposal(NewReactionProposal {
            conversation_id: CONVERSATION.to_owned(),
            message_id: "m1".to_owned(),
            action: MessageAction::React {
                emoji: "\u{1F44D}".to_owned(),
            },
            ..NewReactionProposal::default()
        })
        .unwrap();
        let mut gone = message("m1", "user-ada", &[]);
        gone.deleted = true;
        store.upsert_messages(&[gone]).unwrap();
        rescan_watched(&SharedWatch::default(), &hub, &store, Some(ME));
        assert!(hub.pending_reactions(CONVERSATION).is_empty());
    }

    #[test]
    fn the_watch_tick_touches_the_store_only_for_a_new_policy_or_a_rescan() {
        let policy = AgentPolicy::default();
        let changed = AgentPolicy {
            enabled: !policy.enabled,
            ..AgentPolicy::default()
        };
        assert!(watch_work_due([None, None], &policy, false));
        assert!(watch_work_due(
            [Some(&policy), Some(&changed)],
            &policy,
            false
        ));
        assert!(watch_work_due([Some(&policy); 2], &policy, true));
        assert!(!watch_work_due([Some(&policy); 2], &policy, false));
    }
}
