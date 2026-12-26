use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use agents::{AgentSettings, SETTINGS_KEY};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use store::Store;

use super::runs::AgentRun;

const RUNS_KEY: &str = "agents.runs";
/// [`SavedRuns`] of the last save. An earlier version of the app does not know the key, and
/// leaves it as it is.
const SAVED_RUNS_KEY: &str = "agents.saved_runs";
/// [`AgentSettings::acp_agents`]. The settings say it too, but an earlier version drops what it
/// does not know of them: this is read for the agents it saved.
const ACP_AGENTS_KEY: &str = "agents.acp_agents";
/// [`AgentSettings::destinations`], for the same agents.
const DESTINATIONS_KEY: &str = "agents.destinations";
const PANEL_SESSIONS_KEY: &str = "agents.panel_sessions";
const UNCONFIRMED_PANEL_SESSIONS_KEY: &str = "agents.panel_unconfirmed_sessions";
const PANEL_PROCESSES_KEY: &str = "agents.panel_processes";
const PANEL_GENERATIONS_KEY: &str = "agents.panel_generations";
pub const RUNS_HISTORY_LIMIT: usize = 50;
pub const PANEL_SESSIONS_LIMIT: usize = 50;
pub const PANEL_TURNS_LIMIT: usize = 50;
/// Reset fences are tiny and kept far longer than transcripts, so a transcript evicted by
/// [`PANEL_SESSIONS_LIMIT`] still remembers that New chat cleared it.
///
/// Fences that still name a session handed to a terminal do not count here and are never dropped
/// for space: once the transcript is evicted, the fence is all that lets the panel offer Continue
/// here after a restart. A key holds one fence, and it names a handoff only while the user has
/// neither taken the session back nor started a New chat there, so only the user's own handoffs
/// add to them. Deleting the agent drops them ([`forget_deleted_panel_agents`]).
pub const PANEL_GENERATIONS_LIMIT: usize = 1000;

static PANEL_SESSIONS_LOCK: Mutex<()> = Mutex::new(());
/// Counts stored New chat resets, under [`PANEL_SESSIONS_LOCK`].
static RESET_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPanelTurn {
    /// Stable identity of the turn, assigned by the view that asked it. Turns saved before ids
    /// existed get `legacy-<index>` when they are loaded.
    #[serde(default)]
    pub id: String,
    pub prompt: String,
    pub answer: String,
    /// Why `answer` is only what there was of it. `None` for a whole answer, and for turns saved
    /// before this was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut_short: Option<PanelCutShort>,
}

/// How an answer ended before it was whole.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelCutShort {
    Stopped,
    TimedOut,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPanelSession {
    pub conversation_id: String,
    pub agent_id: String,
    pub session_id: Option<String>,
    #[serde(default)]
    pub context_sent: bool,
    #[serde(default)]
    pub revision: u64,
    /// A token New chat replaces with a fresh one (0 until the first New chat). A write from a view
    /// that loaded another generation can no longer bring back the turns or the native session
    /// that New chat cleared.
    #[serde(default)]
    pub generation: u64,
    /// The native session last handed to a terminal. The launcher only proves that it spawned, not
    /// that the session opened, so the id is kept as a durable fence against reattaching it.
    #[serde(default)]
    pub handoff_session_id: Option<String>,
    /// One more for every handoff to a terminal, also of a session handed off before. Continue
    /// here and a rollback name the handoff they undo, so a view that still shows an earlier
    /// handoff of the session cannot take back a later one.
    #[serde(default)]
    pub handoff_number: u64,
    /// The sessions handed to a terminal before that one and not taken back: a view that still
    /// runs one cannot make it the panel's session again either.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier_handoffs: Vec<String>,
    /// API recipient fingerprint (backend + normalized `base_url`) for API-backed agents; `None`
    /// for CLI agents. Editing an API profile's destination in place does not inherit prior turns.
    #[serde(default)]
    pub destination: Option<String>,
    /// Monotonic version advanced whenever a record's destination changes so a stale queued save
    /// carrying an older destination cannot overwrite a newer destination's saved record.
    #[serde(default)]
    pub destination_version: u64,
    pub turns: Vec<SavedPanelTurn>,
    pub updated_at: DateTime<Utc>,
}

impl SavedPanelSession {
    /// A terminal has the session: it was handed over, last or before, and not taken back.
    pub fn is_handed_off(&self, session_id: &str) -> bool {
        self.handoff_session_id.as_deref() == Some(session_id)
            || self.earlier_handoffs.iter().any(|id| id == session_id)
    }
}

/// What a write says about `handoff_session_id`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum HandoffWrite {
    /// Keep whatever handoff fence is stored.
    #[default]
    Keep,
    /// Record that `session_id` was handed off to a terminal.
    Set(String),
    /// An ordinary save reports the marker its view last saw. It never replaces a stored fence (a
    /// later handoff or rollback may have changed it since); it is kept only when neither a
    /// record nor a fence is stored, so a session in a terminal stays there.
    Observed(String),
    /// Roll back an expected handoff fence when spawning the terminal failed immediately.
    Clear { expected: String },
}

/// What a write says about the native session id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionIdWrite {
    /// The view has no session of its own: keep whatever is stored.
    Keep,
    /// The view runs this session, which it started or adopted since it last saw the store.
    Set(String),
    /// The view runs the session it last saw stored. It never replaces another session (or a
    /// detach) stored since; it is kept only when no record is stored.
    Observed(String),
    /// The view left `expected` on purpose (handed to a terminal, or the agent could not resume
    /// it). Applied only while the store still holds `expected`, so a session another view has
    /// started since is never cleared.
    Detach { expected: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelTurnWrite {
    pub turn: SavedPanelTurn,
    /// True when the view knows the store already held this turn (it was restored from the store
    /// or a save returned it). A committed turn the store no longer holds was trimmed by the turn
    /// limit or cleared by New chat, and is not added back.
    pub committed: bool,
    /// The generations of the chat the turn belongs to: the one it was asked in, and every New
    /// chat its answer outlived (which of them is stored was not known then). A save that finds a
    /// newer generation stored adds only turns of that one: the others were answered before New
    /// chat, which cleared them.
    pub generations: Vec<u64>,
}

/// One view's save of its transcript, merged into the stored record by turn identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelSessionWrite {
    pub conversation_id: String,
    pub agent_id: String,
    pub generation: u64,
    pub session_id: SessionIdWrite,
    pub context_sent: bool,
    pub handoff: HandoffWrite,
    pub destination: Option<String>,
    pub destination_version: u64,
    pub turns: Vec<PanelTurnWrite>,
}

/// Reads the saved panel transcripts. Missing metadata is an empty list; a failed read or a
/// document this version cannot parse is an error, so a later write never replaces records it
/// could not see (for example ones a newer version wrote).
pub fn try_load_panel_sessions(store: &Store) -> Result<Vec<SavedPanelSession>, String> {
    read_panel_sessions(store)
        .map_err(|unread| unread.describe("saved agent chats could not be read"))
}

fn read_panel_sessions(store: &Store) -> Result<Vec<SavedPanelSession>, Unread> {
    let mut sessions: Vec<SavedPanelSession> = read_recovery(store, PANEL_SESSIONS_KEY)?;
    for session in &mut sessions {
        for (index, turn) in session.turns.iter_mut().enumerate() {
            if turn.id.is_empty() {
                turn.id = format!("legacy-{index}");
            }
        }
    }
    Ok(sessions)
}

pub fn save_panel_sessions(store: &Store, sessions: &[SavedPanelSession]) -> Result<(), String> {
    save_panel_sessions_keeping(store, sessions, None)
}

/// Like [`save_panel_sessions`], and the record of `keep` (the one just written) is never the
/// one the limit drops, even when the clock went back and others look newer.
fn save_panel_sessions_keeping(
    store: &Store,
    sessions: &[SavedPanelSession],
    keep: Option<(&str, &str)>,
) -> Result<(), String> {
    let json = panel_sessions_json(sessions, keep)?;
    store
        .set_meta(PANEL_SESSIONS_KEY, &json)
        .map_err(|error| error.to_string())
}

fn panel_sessions_json(
    sessions: &[SavedPanelSession],
    keep: Option<(&str, &str)>,
) -> Result<String, String> {
    let mut trimmed: Vec<SavedPanelSession> = sessions
        .iter()
        .cloned()
        .map(|mut session| {
            retain_latest_turns(&mut session.turns);
            session
        })
        .collect();
    let kept = |session: &SavedPanelSession| {
        keep.is_some_and(|(conversation_id, agent_id)| {
            session.conversation_id == conversation_id && session.agent_id == agent_id
        })
    };
    trimmed.sort_by(|left, right| {
        kept(right)
            .cmp(&kept(left))
            .then(right.updated_at.cmp(&left.updated_at))
    });
    trimmed.truncate(PANEL_SESSIONS_LIMIT);
    serde_json::to_string(&trimmed).map_err(|error| error.to_string())
}

fn retain_latest_turns(turns: &mut Vec<SavedPanelTurn>) {
    if turns.len() > PANEL_TURNS_LIMIT {
        let drop_count = turns.len() - PANEL_TURNS_LIMIT;
        turns.drain(..drop_count);
    }
}

/// The generation New chat last gave a `(conversation_id, agent_id)`, kept apart from the
/// transcripts so it outlives their eviction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PanelGeneration {
    conversation_id: String,
    agent_id: String,
    generation: u64,
    /// The session last handed to a terminal in this generation, so a view that still runs it
    /// cannot make it the panel's session again after the record is evicted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handoff_session_id: Option<String>,
    /// The record's `handoff_number`, kept with the marker.
    #[serde(default)]
    handoff_number: u64,
    /// The record's `earlier_handoffs`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    earlier_handoffs: Vec<String>,
    /// The record's `destination` and `destination_version`: without them a session handed off by
    /// an edited agent would look like one of the agent before the edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    destination: Option<String>,
    #[serde(default)]
    destination_version: u64,
    updated_at: DateTime<Utc>,
}

/// What the store remembers about a key apart from its transcript.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct PanelFence {
    generation: u64,
    handoff_session_id: Option<String>,
    handoff_number: u64,
    earlier_handoffs: Vec<String>,
    destination: Option<String>,
    destination_version: u64,
}

impl PanelGeneration {
    fn fence(&self) -> PanelFence {
        PanelFence {
            generation: self.generation,
            handoff_session_id: self.handoff_session_id.clone(),
            handoff_number: self.handoff_number,
            earlier_handoffs: self.earlier_handoffs.clone(),
            destination: self.destination.clone(),
            destination_version: self.destination_version,
        }
    }

    fn record(self) -> SavedPanelSession {
        fence_record(&self.conversation_id, &self.agent_id, self.fence())
    }
}

fn try_load_panel_generations(store: &Store) -> Result<Vec<PanelGeneration>, String> {
    read_recovery(store, PANEL_GENERATIONS_KEY)
        .map_err(|unread| unread.describe("saved agent chat resets could not be read"))
}

fn panel_fence(
    generations: &[PanelGeneration],
    conversation_id: &str,
    agent_id: &str,
) -> Option<PanelFence> {
    generations
        .iter()
        .find(|entry| entry.conversation_id == conversation_id && entry.agent_id == agent_id)
        .map(PanelGeneration::fence)
}

#[cfg(test)]
fn panel_generation(
    generations: &[PanelGeneration],
    conversation_id: &str,
    agent_id: &str,
) -> Option<u64> {
    panel_fence(generations, conversation_id, agent_id).map(|fence| fence.generation)
}

/// The fence list with `fence` recorded for the key, as JSON.
fn panel_generations_json(
    generations: Vec<PanelGeneration>,
    conversation_id: &str,
    agent_id: &str,
    fence: PanelFence,
) -> Result<String, String> {
    let mut generations = generations;
    generations
        .retain(|entry| entry.conversation_id != conversation_id || entry.agent_id != agent_id);
    generations.push(PanelGeneration {
        conversation_id: conversation_id.to_owned(),
        agent_id: agent_id.to_owned(),
        generation: fence.generation,
        handoff_session_id: fence.handoff_session_id,
        handoff_number: fence.handoff_number,
        earlier_handoffs: fence.earlier_handoffs,
        destination: fence.destination,
        destination_version: fence.destination_version,
        updated_at: Utc::now(),
    });
    // The fence just recorded is kept first, even when the clock went back and others look newer.
    let kept = |entry: &PanelGeneration| {
        entry.conversation_id == conversation_id && entry.agent_id == agent_id
    };
    generations.sort_by(|left, right| {
        kept(right)
            .cmp(&kept(left))
            .then(right.updated_at.cmp(&left.updated_at))
    });
    // Only resets are trimmed, newest first. An outstanding handoff stays until Continue here,
    // New chat or a rollback clears it.
    let mut resets = 0;
    generations.retain(|entry| {
        if entry.handoff_session_id.is_some() || !entry.earlier_handoffs.is_empty() {
            return true;
        }
        resets += 1;
        resets <= PANEL_GENERATIONS_LIMIT
    });
    serde_json::to_string(&generations).map_err(|error| error.to_string())
}

/// Stores `sessions` after `committed` was written into it. When the record's handoff marker is
/// not what the fence list holds, both are written in one transaction, so the marker outlives
/// the record's eviction and a rolled-back marker is not brought back from the fence.
fn save_panel_sessions_with_fence(
    store: &Store,
    sessions: &[SavedPanelSession],
    committed: &SavedPanelSession,
) -> Result<(), String> {
    let generations = try_load_panel_generations(store)?;
    let key = (
        committed.conversation_id.as_str(),
        committed.agent_id.as_str(),
    );
    let stored = panel_fence(&generations, key.0, key.1);
    let wanted = PanelFence {
        generation: committed.generation,
        handoff_session_id: committed.handoff_session_id.clone(),
        handoff_number: committed.handoff_number,
        earlier_handoffs: committed.earlier_handoffs.clone(),
        destination: committed.destination.clone(),
        destination_version: committed.destination_version,
    };
    let needs_fence = match &stored {
        Some(stored) => stored != &wanted,
        None => wanted.handoff_session_id.is_some() || !wanted.earlier_handoffs.is_empty(),
    };
    let sessions_json = panel_sessions_json(sessions, Some(key))?;
    if !needs_fence {
        return store
            .set_meta(PANEL_SESSIONS_KEY, &sessions_json)
            .map_err(|error| error.to_string());
    }
    let generations_json = panel_generations_json(generations, key.0, key.1, wanted)?;
    store
        .set_metas(&[
            (PANEL_SESSIONS_KEY, &sessions_json),
            (PANEL_GENERATIONS_KEY, &generations_json),
        ])
        .map_err(|error| error.to_string())
}

/// Every record a pane can be given: the transcripts, then what the fences know of their keys. This
/// is every place in the store that can name a session, so [`find_panel_session`] and
/// [`load_panel_recovery`] both read it. The fences are read only when asked for; a
/// list that cannot be read is an error in its place.
fn panel_records(store: &Store) -> impl Iterator<Item = Result<SavedPanelSession, String>> {
    let lists: [fn(&Store) -> Result<Vec<SavedPanelSession>, String>; 2] =
        [try_load_panel_sessions, |store| {
            let fences = try_load_panel_generations(store)?;
            Ok(fences.into_iter().map(PanelGeneration::record).collect())
        }];
    lists.into_iter().flat_map(|load| match load(store) {
        Ok(records) => records.into_iter().map(Ok).collect(),
        Err(error) => vec![Err(error)],
    })
}

/// The stored record for `(conversation_id, agent_id)`. A record cleared by New chat is returned
/// too (with no turns) so the view learns its generation, also after the transcript was evicted.
/// `None` when nothing is stored or the store cannot be read.
pub fn find_panel_session(
    store: &Store,
    conversation_id: &str,
    agent_id: &str,
) -> Option<SavedPanelSession> {
    try_find_panel_session(store, conversation_id, agent_id)
        .ok()
        .flatten()
}

/// As [`find_panel_session`], but tells when the store could not be read.
pub fn try_find_panel_session(
    store: &Store,
    conversation_id: &str,
    agent_id: &str,
) -> Result<Option<SavedPanelSession>, String> {
    panel_records(store)
        .find(|record| {
            record.as_ref().map_or(true, |record| {
                record.conversation_id == conversation_id && record.agent_id == agent_id
            })
        })
        .transpose()
}

/// As [`find_panel_session`], for a pane that opens the chat. An error when the store could not be
/// asked: it may hold the chat, and what the pane saved without it would be lost. A damaged list
/// stays damaged, so the chat counts as not stored then and the pane can still be used.
pub fn load_panel_session(
    store: &Store,
    conversation_id: &str,
    agent_id: &str,
) -> Result<Option<SavedPanelSession>, String> {
    let of_pane = |record: &SavedPanelSession| {
        record.conversation_id == conversation_id && record.agent_id == agent_id
    };
    let mut damaged = false;
    let sessions = known_or_damaged(read_panel_sessions(store), &mut damaged)?;
    if let Some(saved) = sessions.into_iter().find(of_pane) {
        return Ok(Some(saved));
    }
    let fences: Vec<PanelGeneration> =
        known_or_damaged(read_recovery(store, PANEL_GENERATIONS_KEY), &mut damaged)?;
    let mut fences = fences.into_iter().map(PanelGeneration::record);
    Ok(fences.find(of_pane))
}

/// What a view learns of a key whose record was evicted: only its fence.
fn fence_record(conversation_id: &str, agent_id: &str, fence: PanelFence) -> SavedPanelSession {
    SavedPanelSession {
        conversation_id: conversation_id.to_owned(),
        agent_id: agent_id.to_owned(),
        session_id: None,
        context_sent: false,
        revision: 0,
        generation: fence.generation,
        handoff_session_id: fence.handoff_session_id,
        handoff_number: fence.handoff_number,
        earlier_handoffs: fence.earlier_handoffs,
        destination: fence.destination,
        destination_version: fence.destination_version,
        turns: Vec::new(),
        updated_at: Utc::now(),
    }
}

/// Merges `write` into the stored record and returns what was committed.
///
/// Turns merge by id: the stored order is kept, a turn the view changed replaces its stored copy,
/// and a turn the view started is appended. Retention runs after the merge, so a turn the limit
/// trimmed is not brought back by a view that still shows it.
///
/// For a deleted agent ([`agent_deleted`]) nothing is stored, and the view gets the record its
/// write would have made, so it shows what it showed.
pub fn upsert_panel_session(
    store: &Store,
    write: PanelSessionWrite,
) -> Result<SavedPanelSession, String> {
    let _guard = PANEL_SESSIONS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut sessions = try_load_panel_sessions(store)?;
    let existing = sessions
        .iter()
        .position(|session| {
            session.conversation_id == write.conversation_id && session.agent_id == write.agent_id
        })
        .map(|index| sessions.remove(index));
    let fence = match existing {
        Some(_) => None,
        None => panel_fence(
            &try_load_panel_generations(store)?,
            &write.conversation_id,
            &write.agent_id,
        ),
    };
    let committed = merge_panel_write(existing, fence, write);
    if agent_deleted(store, &committed.agent_id) {
        return Ok(committed);
    }
    sessions.push(committed.clone());
    save_panel_sessions_with_fence(store, &sessions, &committed)?;
    Ok(committed)
}

/// Result of durably committing a terminal handoff detach+fence before spawning the terminal.
#[derive(Debug, Clone)]
pub struct PanelHandoffCommit {
    pub saved: SavedPanelSession,
    /// True when this commit transitioned the stored `session_id` from `Some(expected)` (or a
    /// missing unfenced record) to `None`, so conditional rollback may restore `expected` only
    /// while `session_id` remains `None`.
    pub detached_session: bool,
    /// True when the committed record carries the handoff fence for `expected`.
    pub fenced: bool,
    /// Prior handoff marker on the same generation before this commit replaced it, so rollback can
    /// restore that fence instead of erasing an earlier completed handoff.
    pub previous_handoff_session_id: Option<String>,
    /// Another view replaced `expected` with a different active session, handed it to a terminal
    /// already, ran New chat or moved the key to another destination: nothing was written, and the caller must not launch `expected`.
    /// `saved` is the stored record, or what the write would have made of it.
    pub superseded: bool,
}

/// Durably commits a terminal handoff detach+fence and reports what state this commit changed so
/// a pre-launch cancellation or launch failure can roll back only its own mutation.
///
/// For a deleted agent ([`agent_deleted`]) nothing is stored and the result is an error, so the
/// caller does not start the terminal, as for any commit that failed.
pub fn commit_panel_handoff(
    store: &Store,
    write: PanelSessionWrite,
    expected_session_id: &str,
) -> Result<PanelHandoffCommit, String> {
    let _guard = PANEL_SESSIONS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if agent_deleted(store, &write.agent_id) {
        return Err("the agent was deleted".to_owned());
    }
    let mut sessions = try_load_panel_sessions(store)?;
    let existing = sessions
        .iter()
        .position(|session| {
            session.conversation_id == write.conversation_id && session.agent_id == write.agent_id
        })
        .map(|index| sessions.remove(index));
    let fence = match existing {
        Some(_) => None,
        None => panel_fence(
            &try_load_panel_generations(store)?,
            &write.conversation_id,
            &write.agent_id,
        ),
    };
    let had_expected_session = match &existing {
        Some(session) => {
            session.generation == write.generation
                && session.session_id.as_deref() == Some(expected_session_id)
        }
        None => fence.as_ref().is_none_or(|fence| {
            fence.generation == write.generation
                && fence.handoff_session_id.as_deref() != Some(expected_session_id)
        }),
    };
    if let Some(session) = &existing
        && session.generation == write.generation
        && session
            .session_id
            .as_deref()
            .is_some_and(|stored| stored != expected_session_id)
    {
        let saved = session.clone();
        return Ok(PanelHandoffCommit {
            saved,
            detached_session: false,
            fenced: false,
            previous_handoff_session_id: None,
            superseded: true,
        });
    }
    // What is stored of the key. Once the transcript was evicted only the fence knows it.
    let stored = match (&existing, &fence) {
        (Some(session), _) => Some(session.clone()),
        (None, Some(fence)) => Some(fence_record(
            &write.conversation_id,
            &write.agent_id,
            fence.clone(),
        )),
        (None, None) => None,
    };
    if let Some(saved) = stored.as_ref().filter(|stored| {
        stored.generation == write.generation
            && stored.destination == write.destination
            && stored.is_handed_off(expected_session_id)
    }) {
        // Another terminal has it: two must not write the same session.
        return Ok(PanelHandoffCommit {
            saved: saved.clone(),
            detached_session: false,
            fenced: false,
            previous_handoff_session_id: None,
            superseded: true,
        });
    }
    let stored_number = stored.as_ref().map_or(0, |stored| stored.handoff_number);
    // A marker of another recipient is not one a rollback may put back.
    let previous_handoff_session_id = stored
        .filter(|stored| {
            stored.generation == write.generation && stored.destination == write.destination
        })
        .and_then(|stored| stored.handoff_session_id)
        .filter(|handed_off| handed_off != expected_session_id);
    let committed = merge_panel_write(existing, fence, write);
    let fenced = committed.handoff_session_id.as_deref() == Some(expected_session_id)
        && committed.handoff_number > stored_number;
    if !fenced {
        // New chat ran since, or the key has left the write's destination: the handoff is not
        // in the store, so no terminal may open.
        return Ok(PanelHandoffCommit {
            saved: committed,
            detached_session: false,
            fenced: false,
            previous_handoff_session_id: None,
            superseded: true,
        });
    }
    let detached_session = had_expected_session && committed.session_id.is_none();
    sessions.push(committed.clone());
    save_panel_sessions_with_fence(store, &sessions, &committed)?;
    Ok(PanelHandoffCommit {
        saved: committed,
        detached_session,
        fenced,
        previous_handoff_session_id,
        superseded: false,
    })
}

/// Conditionally rolls back a durable terminal handoff commit.
///
/// Only mutates the stored record when it still belongs to `generation` and holds
/// `handoff_session_id == Some(session_id)` from the handoff `handoff_number` (the commit's
/// `saved.handoff_number`), not from a later handoff of the same session. When
/// `restore_session` is true, restores `session_id` only if the stored `session_id` is still
/// `None`, so rollback can never undo a New chat or overwrite a newer session saved by another
/// pane. Restores `previous_handoff_session_id` if an earlier handoff marker existed on the same
/// generation.
///
/// `transcript` is the write the commit stored (the view's turns and destination). When newer
/// records evicted the transcript since and only the fence names the session, a rollback that
/// restores the session stores it again with that transcript, as Continue here does: clearing
/// the fence alone would leave nothing that names the session after a restart.
#[allow(clippy::too_many_arguments)]
pub fn rollback_panel_handoff(
    store: &Store,
    transcript: PanelSessionWrite,
    generation: u64,
    session_id: &str,
    handoff_number: u64,
    restore_session: bool,
    restore_context_sent: bool,
    previous_handoff_session_id: Option<&str>,
) -> Result<Option<SavedPanelSession>, String> {
    let conversation_id = transcript.conversation_id.clone();
    let agent_id = transcript.agent_id.clone();
    rollback_handoff(
        store,
        &conversation_id,
        &agent_id,
        generation,
        session_id,
        handoff_number,
        restore_session,
        restore_context_sent,
        previous_handoff_session_id,
        transcript,
    )
}

/// Continue here: makes `session_id`, handed to a terminal, the panel's session again, as
/// [`rollback_panel_handoff`] does when it restores the session. When newer records evicted the
/// transcript and only the fence names the session, `transcript` (the view's turns and
/// destination) is stored again with the session, so the panel still resumes it after a restart.
/// `handoff_number` is the handoff the view showed: a later handoff of the session is not taken.
pub fn take_back_panel_session(
    store: &Store,
    transcript: PanelSessionWrite,
    session_id: &str,
    handoff_number: u64,
) -> Result<Option<SavedPanelSession>, String> {
    let conversation_id = transcript.conversation_id.clone();
    let agent_id = transcript.agent_id.clone();
    let generation = transcript.generation;
    rollback_handoff(
        store,
        &conversation_id,
        &agent_id,
        generation,
        session_id,
        handoff_number,
        true,
        true,
        None,
        transcript,
    )
}

#[allow(clippy::too_many_arguments)]
fn rollback_handoff(
    store: &Store,
    conversation_id: &str,
    agent_id: &str,
    generation: u64,
    session_id: &str,
    handoff_number: u64,
    restore_session: bool,
    restore_context_sent: bool,
    previous_handoff_session_id: Option<&str>,
    transcript: PanelSessionWrite,
) -> Result<Option<SavedPanelSession>, String> {
    let _guard = PANEL_SESSIONS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut sessions = try_load_panel_sessions(store)?;
    let Some(index) = sessions.iter().position(|session| {
        session.conversation_id == conversation_id && session.agent_id == agent_id
    }) else {
        // The record was evicted since the commit: only the fence still holds the marker.
        let generations = try_load_panel_generations(store)?;
        let Some(stored) = panel_fence(&generations, conversation_id, agent_id).filter(|fence| {
            fence.generation == generation
                && fence.handoff_session_id.as_deref() == Some(session_id)
        }) else {
            return Ok(None);
        };
        if stored.handoff_number != handoff_number {
            // The session was handed off again since: that handoff is not this one to undo.
            return Ok(Some(fence_record(conversation_id, agent_id, stored)));
        }
        let fence = PanelFence {
            generation,
            handoff_session_id: previous_handoff_session_id.map(str::to_owned),
            handoff_number,
            earlier_handoffs: undone(
                stored.earlier_handoffs,
                session_id,
                previous_handoff_session_id,
            ),
            destination: stored.destination,
            destination_version: stored.destination_version,
        };
        if restore_session {
            // With only the fence cleared, nothing would name the session after a restart.
            let mut write = transcript;
            write.session_id = SessionIdWrite::Set(session_id.to_owned());
            write.context_sent = write.context_sent || restore_context_sent;
            write.handoff = HandoffWrite::Keep;
            // The session belongs to the destination it was handed off with, not to the one the
            // view has by now. Turns of another destination stay out of it.
            if write.destination != fence.destination {
                write.turns.clear();
            }
            write.destination = fence.destination.clone();
            write.destination_version = fence.destination_version;
            let committed = merge_panel_write(None, Some(fence), write);
            sessions.push(committed.clone());
            save_panel_sessions_with_fence(store, &sessions, &committed)?;
            return Ok(Some(committed));
        }
        let json = panel_generations_json(generations, conversation_id, agent_id, fence)?;
        store
            .set_meta(PANEL_GENERATIONS_KEY, &json)
            .map_err(|error| error.to_string())?;
        return Ok(None);
    };
    let record = &mut sessions[index];
    if record.generation != generation
        || record.handoff_session_id.as_deref() != Some(session_id)
        || record.handoff_number != handoff_number
    {
        return Ok(Some(record.clone()));
    }
    record.handoff_session_id = previous_handoff_session_id.map(str::to_owned);
    let earlier = std::mem::take(&mut record.earlier_handoffs);
    record.earlier_handoffs = undone(earlier, session_id, previous_handoff_session_id);
    if restore_session && record.session_id.is_none() {
        record.session_id = Some(session_id.to_owned());
        record.context_sent = record.context_sent || restore_context_sent;
    }
    record.revision += 1;
    record.updated_at = Utc::now();
    let updated = record.clone();
    save_panel_sessions_with_fence(store, &sessions, &updated)?;
    Ok(Some(updated))
}

/// `earlier_handoffs` once the marker is `now` instead of `before`. A marker that is gone was
/// taken back or rolled back.
fn earlier_handoffs(
    mut earlier: Vec<String>,
    before: Option<String>,
    now: &Option<String>,
) -> Vec<String> {
    if now.is_some() {
        earlier.extend(before);
    }
    let mut seen = HashSet::new();
    earlier.retain(|id| Some(id) != now.as_ref() && seen.insert(id.clone()));
    earlier
}

/// `earlier_handoffs` once the handoff of `session_id` is undone and the marker is `previous`
/// again.
fn undone(mut earlier: Vec<String>, session_id: &str, previous: Option<&str>) -> Vec<String> {
    earlier.retain(|id| id != session_id && Some(id.as_str()) != previous);
    earlier
}

/// `fence` is what the store remembers about the key apart from its transcript (the generation
/// New chat last gave it and the session last handed to a terminal), consulted when no record is
/// stored.
fn merge_panel_write(
    existing: Option<SavedPanelSession>,
    fence: Option<PanelFence>,
    mut write: PanelSessionWrite,
) -> SavedPanelSession {
    let Some(existing) = existing else {
        // No record: either nothing was saved yet or the session limit evicted it. If New chat
        // ran since this view loaded (its generation differs from the fence), only the turns that
        // outlived it are kept, without the old native session. Otherwise the view's whole
        // transcript and session are its own and are stored again.
        let fenced = fence.is_some();
        let fence = fence.unwrap_or_else(|| PanelFence {
            generation: write.generation,
            handoff_session_id: None,
            handoff_number: 0,
            earlier_handoffs: Vec::new(),
            destination: write.destination.clone(),
            destination_version: write.destination_version,
        });
        let stale = fence.generation != write.generation;
        let destination_changed = fence.destination != write.destination;
        if write.destination_version < fence.destination_version || (stale && destination_changed) {
            // A write for a destination the key has left, as for a stored record below.
            return fence_record(&write.conversation_id, &write.agent_id, fence);
        }
        let PanelFence {
            generation,
            handoff_session_id: fenced_handoff,
            handoff_number: fenced_number,
            earlier_handoffs: mut earlier,
            destination_version: fenced_version,
            ..
        } = fence;
        // The session handed off belongs to the destination before the change.
        let fenced_handoff = fenced_handoff.filter(|_| !destination_changed);
        if destination_changed {
            earlier.clear();
        }
        let fenced_before = fenced_handoff.clone();
        let handoff_number =
            fenced_number + u64::from(!stale && matches!(write.handoff, HandoffWrite::Set(_)));
        let mut turns: Vec<SavedPanelTurn> = write
            .turns
            .into_iter()
            .filter(|turn| !stale || turn.generations.contains(&generation))
            .map(|write| write.turn)
            .collect();
        retain_latest_turns(&mut turns);
        let handoff_session_id = if stale {
            fenced_handoff
        } else {
            match write.handoff {
                HandoffWrite::Set(id) => Some(id),
                // A fence without a marker says that the handoff was taken back since.
                HandoffWrite::Observed(id) => fenced_handoff.or((!fenced).then_some(id)),
                HandoffWrite::Keep => fenced_handoff,
                HandoffWrite::Clear { expected } => {
                    fenced_handoff.filter(|fenced| *fenced != expected)
                }
            }
        };
        let earlier_handoffs = earlier_handoffs(earlier, fenced_before, &handoff_session_id);
        let (session_id, context_sent) = match write.session_id {
            _ if stale => (None, false),
            // The session was handed to a terminal: a view that still runs it cannot make it
            // the panel's session again, also after the record was evicted.
            SessionIdWrite::Set(id) | SessionIdWrite::Observed(id)
                if handoff_session_id.as_ref() == Some(&id) || earlier_handoffs.contains(&id) =>
            {
                (None, false)
            }
            SessionIdWrite::Set(id) | SessionIdWrite::Observed(id) => {
                (Some(id), write.context_sent)
            }
            SessionIdWrite::Keep => (None, write.context_sent),
            SessionIdWrite::Detach { .. } => (None, false),
        };
        return SavedPanelSession {
            conversation_id: write.conversation_id,
            agent_id: write.agent_id,
            session_id,
            context_sent,
            revision: 1,
            generation,
            handoff_session_id,
            handoff_number,
            earlier_handoffs,
            destination: write.destination,
            destination_version: write
                .destination_version
                .max(fenced_version + u64::from(destination_changed)),
            turns,
            updated_at: Utc::now(),
        };
    };
    let destination_changed = existing.destination != write.destination
        && (existing.destination.is_some() || write.destination.is_some());
    if destination_changed {
        if write.generation != existing.generation
            || write.destination_version < existing.destination_version
        {
            // A stale write from an older generation or older destination version must never
            // replace a newer destination's record, transcript, or native-session state.
            return existing;
        }
        // The API profile's destination changed in place: never merge or replay old turns from the
        // previous recipient into the new one. Advance destination_version so any earlier queued
        // write from a sibling pane is rejected.
        let next_destination_version = write
            .destination_version
            .max(existing.destination_version.saturating_add(1));
        let mut turns: Vec<SavedPanelTurn> = write
            .turns
            .into_iter()
            .filter(|turn| !turn.committed)
            .map(|write| write.turn)
            .collect();
        retain_latest_turns(&mut turns);
        let (session_id, context_sent) = match write.session_id {
            SessionIdWrite::Set(id) | SessionIdWrite::Observed(id) => {
                (Some(id), write.context_sent)
            }
            SessionIdWrite::Keep => (None, write.context_sent),
            SessionIdWrite::Detach { .. } => (None, false),
        };
        let handoff_number =
            existing.handoff_number + u64::from(matches!(write.handoff, HandoffWrite::Set(_)));
        let handoff_session_id = match write.handoff {
            HandoffWrite::Set(id) => Some(id),
            HandoffWrite::Keep | HandoffWrite::Observed(_) | HandoffWrite::Clear { .. } => None,
        };
        return SavedPanelSession {
            conversation_id: write.conversation_id,
            agent_id: write.agent_id,
            session_id,
            context_sent,
            revision: existing.revision + 1,
            generation: existing.generation,
            handoff_session_id,
            handoff_number,
            // Those of the destination before.
            earlier_handoffs: Vec::new(),
            destination: write.destination,
            destination_version: next_destination_version,
            turns,
            updated_at: Utc::now(),
        };
    }
    // The same destination again after another one in between (X, then Y, then X): a write queued
    // in the first X period names an older version and must not merge its turns into the record
    // that began when X came back.
    if write.destination_version < existing.destination_version {
        return existing;
    }
    let next_handoff = match &write.handoff {
        HandoffWrite::Keep | HandoffWrite::Observed(_) => existing.handoff_session_id.clone(),
        HandoffWrite::Set(id) => Some(id.clone()),
        HandoffWrite::Clear { expected } => {
            if existing.handoff_session_id.as_deref() == Some(expected.as_str()) {
                None
            } else {
                existing.handoff_session_id.clone()
            }
        }
    };
    let mut handoffs = earlier_handoffs(
        existing.earlier_handoffs.clone(),
        existing.handoff_session_id.clone(),
        &next_handoff,
    );
    if let SessionIdWrite::Set(id) = &write.session_id
        && (next_handoff.as_ref() == Some(id) || handoffs.contains(id))
        && existing.session_id.as_deref() != Some(id.as_str())
    {
        // The session was handed to a terminal. A view that still runs it (a pop-out that had
        // not heard of the handoff) cannot make it the panel's session again; its turns stay.
        write.session_id = SessionIdWrite::Keep;
        write.context_sent = false;
    }
    let mut handoff_session_id = next_handoff;
    let mut handoff_number =
        existing.handoff_number + u64::from(matches!(write.handoff, HandoffWrite::Set(_)));
    if write.generation != existing.generation {
        // New chat ran in another view after this one loaded. Only the turns that outlived it
        // are kept, without the old native session or its context. The reset erased a copy that
        // was stored before it.
        write
            .turns
            .retain(|turn| turn.generations.contains(&existing.generation));
        for turn in &mut write.turns {
            turn.committed = false;
        }
        write.session_id = SessionIdWrite::Keep;
        write.context_sent = false;
        handoff_session_id = existing.handoff_session_id.clone();
        handoff_number = existing.handoff_number;
        handoffs.clone_from(&existing.earlier_handoffs);
    }
    let mut turns = existing.turns;
    for incoming in write.turns {
        if let Some(stored) = turns.iter_mut().find(|turn| turn.id == incoming.turn.id) {
            // A view can still hold what there was of the answer when another one stored more.
            let has_more =
                stored.cut_short.is_none() || stored.answer.len() > incoming.turn.answer.len();
            if incoming.turn.cut_short.is_none() || !has_more {
                *stored = incoming.turn;
            }
        } else if !incoming.committed {
            turns.push(incoming.turn);
        }
    }
    retain_latest_turns(&mut turns);
    let (session_id, context_sent) = match write.session_id {
        SessionIdWrite::Set(id) => {
            let same = existing.session_id.as_deref() == Some(id.as_str());
            (
                Some(id),
                write.context_sent || (same && existing.context_sent),
            )
        }
        SessionIdWrite::Keep => match existing.session_id {
            Some(id) => (Some(id), existing.context_sent),
            None => (None, existing.context_sent || write.context_sent),
        },
        SessionIdWrite::Observed(id) => {
            let same = existing.session_id.as_deref() == Some(id.as_str());
            let context_sent = existing.context_sent || (same && write.context_sent);
            (existing.session_id, context_sent)
        }
        SessionIdWrite::Detach { expected } => {
            if existing
                .session_id
                .as_deref()
                .is_none_or(|stored| stored == expected)
            {
                (None, false)
            } else {
                (existing.session_id, existing.context_sent)
            }
        }
    };
    SavedPanelSession {
        conversation_id: write.conversation_id,
        agent_id: write.agent_id,
        session_id,
        context_sent,
        revision: existing.revision + 1,
        generation: existing.generation,
        handoff_session_id,
        handoff_number,
        earlier_handoffs: handoffs,
        destination: write.destination,
        destination_version: existing.destination_version.max(write.destination_version),
        turns,
        updated_at: Utc::now(),
    }
}

/// New chat: clears the stored transcript and native session and gives the key the fresh
/// `generation` token the view chose (so its next saves carry the generation the store holds,
/// without waiting for this result). An empty record is left behind and the generation is also
/// kept apart from the transcripts, so a view that still shows the old transcript cannot save it
/// back, even after the record is evicted.
///
/// `destination` is where the agent the view keeps sends its prompts, and `destination_version`
/// the version the view holds for it: the empty record names both, so the first saves after New
/// chat count as the same destination, not as a new one that drops the answers still being saved.
/// After an edit of the address the store has not recorded yet, the higher version turns away a
/// sibling's save for the old address. A view behind the address the record names (an older
/// version) leaves address and version as stored, as a save from that view would.
///
/// Also returns the reset's place in the order resets were stored in this run of the app: the
/// results can reach the views in another order, and only the latest stored one counts.
///
/// For a deleted agent ([`agent_deleted`]) nothing is stored, and the result is the one a stored
/// reset gives, so the view clears its pane as asked.
pub fn reset_panel_session(
    store: &Store,
    conversation_id: &str,
    agent_id: &str,
    generation: u64,
    destination: Option<String>,
    destination_version: u64,
) -> Result<(SavedPanelSession, u64), String> {
    let _guard = PANEL_SESSIONS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut sessions = try_load_panel_sessions(store)?;
    let existing = sessions
        .iter()
        .position(|session| {
            session.conversation_id == conversation_id && session.agent_id == agent_id
        })
        .map(|index| sessions.remove(index));
    let generations = try_load_panel_generations(store)?;
    let existing = existing.or_else(|| {
        panel_fence(&generations, conversation_id, agent_id)
            .map(|fence| fence_record(conversation_id, agent_id, fence))
    });
    let (revision, destination, destination_version) = match existing {
        Some(session)
            if session.destination != destination
                && destination_version < session.destination_version =>
        {
            (
                session.revision + 1,
                session.destination,
                session.destination_version,
            )
        }
        Some(session) => (
            session.revision + 1,
            destination,
            session.destination_version.max(destination_version),
        ),
        None => (1, destination, destination_version),
    };
    let cleared = SavedPanelSession {
        conversation_id: conversation_id.to_owned(),
        agent_id: agent_id.to_owned(),
        session_id: None,
        context_sent: false,
        revision,
        generation,
        handoff_session_id: None,
        handoff_number: 0,
        earlier_handoffs: Vec::new(),
        destination: destination.clone(),
        destination_version,
        turns: Vec::new(),
        updated_at: Utc::now(),
    };
    if agent_deleted(store, agent_id) {
        let sequence = RESET_SEQUENCE.fetch_add(1, Ordering::SeqCst) + 1;
        return Ok((cleared, sequence));
    }
    sessions.push(cleared.clone());
    // The cleared record and its fence are stored together or not at all: a fence without the
    // reset would reject the rolled-back generation, a reset without its fence would forget it
    // once the record is evicted.
    let sessions_json = panel_sessions_json(&sessions, Some((conversation_id, agent_id)))?;
    let generations_json = panel_generations_json(
        generations,
        conversation_id,
        agent_id,
        PanelFence {
            generation,
            handoff_session_id: None,
            handoff_number: 0,
            earlier_handoffs: Vec::new(),
            destination,
            destination_version,
        },
    )?;
    store
        .set_metas(&[
            (PANEL_SESSIONS_KEY, &sessions_json),
            (PANEL_GENERATIONS_KEY, &generations_json),
        ])
        .map_err(|error| error.to_string())?;
    let sequence = RESET_SEQUENCE.fetch_add(1, Ordering::SeqCst) + 1;
    Ok((cleared, sequence))
}

/// Drops the panel transcripts and fences of the agents `settings` lists as deleted. A deleted
/// agent's id is never given to another one, so no pane can show them or open its sessions again,
/// and its handoffs guard nothing. An id an agent has again is kept. What stops a session's
/// processes ([`save_panel_processes`]) stays; a session not confirmed stopped is left out at the
/// next load, as nothing names it any more.
pub fn forget_deleted_panel_agents(store: &Store, settings: &AgentSettings) -> Result<(), String> {
    let deleted = deleted_agent_ids(settings);
    if deleted.is_empty() {
        return Ok(());
    }
    let _guard = PANEL_SESSIONS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut sessions = try_load_panel_sessions(store)?;
    let mut generations = try_load_panel_generations(store)?;
    let stored = (sessions.len(), generations.len());
    sessions.retain(|session| !deleted.contains(session.agent_id.as_str()));
    generations.retain(|entry| !deleted.contains(entry.agent_id.as_str()));
    if (sessions.len(), generations.len()) == stored {
        return Ok(());
    }
    let sessions_json = serde_json::to_string(&sessions).map_err(|error| error.to_string())?;
    let generations_json =
        serde_json::to_string(&generations).map_err(|error| error.to_string())?;
    // Together, so a record and its fence never disagree.
    store
        .set_metas(&[
            (PANEL_SESSIONS_KEY, &sessions_json),
            (PANEL_GENERATIONS_KEY, &generations_json),
        ])
        .map_err(|error| error.to_string())
}

/// The ids `settings` lists as deleted: retired, and no agent has them again.
fn deleted_agent_ids(settings: &AgentSettings) -> HashSet<&str> {
    settings
        .retired_agent_ids
        .iter()
        .map(String::as_str)
        .filter(|id| !settings.agents.iter().any(|agent| agent.id == *id))
        .collect()
}

/// True when the stored settings list `agent_id` as deleted. The panel writers ask under
/// [`PANEL_SESSIONS_LOCK`] and then store nothing, so a pane that saves after
/// [`forget_deleted_panel_agents`], when a turn or a handoff ends late, cannot store the agent's
/// transcript or fence again. The settings are stored before the forget starts: a write that read
/// them before is dropped by the forget, and one after stores nothing. A rollback and Continue
/// here only change a record or fence that is still stored, so after the forget they find none.
/// The settings are an app setting: another org's store reads the home org's.
fn agent_deleted(store: &Store, agent_id: &str) -> bool {
    deleted_agent_ids(&load_settings(store)).contains(agent_id)
}

/// The `(agent id, session id)` of the panel sessions whose process could not be confirmed stopped,
/// as [`save_unconfirmed_panel_sessions`] left them. Those neither a saved transcript nor a handoff
/// names any more are left out: nothing would reopen them.
fn load_unconfirmed_panel_sessions(store: &Store) -> Result<HashSet<(String, String)>, Unread> {
    let mut sessions: HashSet<(String, String)> =
        read_recovery(store, UNCONFIRMED_PANEL_SESSIONS_KEY)?;
    if sessions.is_empty() {
        return Ok(sessions);
    }
    // Continue here moves a session from its fence to a transcript: not between the two reads.
    let _guard = PANEL_SESSIONS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Ok(records) = panel_records(store).collect::<Result<Vec<_>, _>>() {
        sessions.retain(|(agent_id, session_id)| {
            records.iter().any(|record| {
                let named = [&record.session_id, &record.handoff_session_id];
                let mut named = named.into_iter().flatten().chain(&record.earlier_handoffs);
                record.agent_id == *agent_id && named.any(|named| named == session_id)
            })
        });
    }
    Ok(sessions)
}

/// Why what the store holds of the panel has no value.
enum Unread {
    /// The store could not be asked. It may answer later.
    Store(String),
    /// What is saved is damaged, and stays so.
    Damaged(String),
}

impl Unread {
    fn describe(self, damaged: &str) -> String {
        match self {
            Self::Store(error) => error,
            Self::Damaged(error) => format!("{damaged}: {error}"),
        }
    }
}

fn read_recovery<T: serde::de::DeserializeOwned + Default>(
    store: &Store,
    key: &str,
) -> Result<T, Unread> {
    let json = store
        .meta(key)
        .map_err(|error| Unread::Store(error.to_string()))?;
    json.map_or_else(
        || Ok(T::default()),
        |json| serde_json::from_str(&json).map_err(|error| Unread::Damaged(error.to_string())),
    )
}

/// What an earlier start of the app left about its panel sessions.
#[derive(Debug, Default)]
pub struct PanelRecovery {
    /// The `(agent id, session id)` that may still run: nobody reopens them.
    pub unconfirmed: HashSet<(String, String)>,
    /// By the id of each panel session in that run of the app.
    pub processes: HashMap<String, PanelProcesses>,
}

/// An error when the store could not be asked for all of it: nothing may be saved over what it holds then, and
/// none of its sessions resumed. Damaged records tell nobody any more which sessions still run:
/// every saved one counts as unconfirmed then.
pub fn load_panel_recovery(store: &Store) -> Result<PanelRecovery, String> {
    let mut damaged = false;
    let unconfirmed = known_or_damaged(load_unconfirmed_panel_sessions(store), &mut damaged)?;
    let processes = known_or_damaged(read_recovery(store, PANEL_PROCESSES_KEY), &mut damaged)?;
    let mut recovery = PanelRecovery {
        unconfirmed,
        processes,
    };
    if damaged {
        // Those of a damaged list cannot be resumed either.
        let sessions: Vec<SavedPanelSession> =
            known_or_damaged(read_recovery(store, PANEL_SESSIONS_KEY), &mut damaged)?;
        let fences: Vec<PanelGeneration> =
            known_or_damaged(read_recovery(store, PANEL_GENERATIONS_KEY), &mut damaged)?;
        let fences = fences.into_iter().map(PanelGeneration::record);
        for record in sessions.into_iter().chain(fences) {
            let named = [record.session_id, record.handoff_session_id];
            let named = named.into_iter().flatten().chain(record.earlier_handoffs);
            let agent_id = &record.agent_id;
            recovery
                .unconfirmed
                .extend(named.map(|session_id| (agent_id.clone(), session_id)));
        }
    }
    Ok(recovery)
}

fn known_or_damaged<T: Default>(read: Result<T, Unread>, damaged: &mut bool) -> Result<T, String> {
    match read {
        Ok(known) => Ok(known),
        Err(Unread::Store(error)) => Err(error),
        Err(Unread::Damaged(error)) => {
            log::warn!("agents: what the panel saved could not be read: {error}");
            *damaged = true;
            Ok(T::default())
        }
    }
}

/// A panel session whose agent processes run, and what stops them. Left in the store when the app
/// ends without having done that.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelProcesses {
    pub agent_id: String,
    pub session_ids: Vec<String>,
    pub processes: Vec<agents::PanelProcess>,
}

/// What [`save_panel_processes`] left, by the id of each panel session in that run of the app.
#[cfg(any(test, feature = "test-support"))]
pub fn load_panel_processes(store: &Store) -> HashMap<String, PanelProcesses> {
    store
        .meta(PANEL_PROCESSES_KEY)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

/// False when they could not be saved.
pub fn save_panel_processes(store: &Store, processes: &HashMap<&String, &PanelProcesses>) -> bool {
    serde_json::to_string(processes)
        .is_ok_and(|json| store.set_meta(PANEL_PROCESSES_KEY, &json).is_ok())
}

/// False when they could not be saved.
pub fn save_unconfirmed_panel_sessions(
    store: &Store,
    sessions: &HashSet<(String, String)>,
) -> bool {
    serde_json::to_string(sessions).is_ok_and(|json| {
        store
            .set_meta(UNCONFIRMED_PANEL_SESSIONS_KEY, &json)
            .is_ok()
    })
}

pub fn load_settings(store: &Store) -> AgentSettings {
    let mut moved = false;
    let recorded = read_meta(store, DESTINATIONS_KEY);
    let settings = store
        .meta(SETTINGS_KEY)
        .ok()
        .flatten()
        .and_then(|json| {
            let mut settings = AgentSettings::from_json(&json).ok()?;
            let unknown = AgentSettings::saved_without_protocol(&json);
            if !unknown.is_empty() {
                let known = match &recorded {
                    // The first start of this version: no panel has told an agent anything.
                    Ok(None) if matches!(store.meta(PANEL_SESSIONS_KEY), Ok(None)) => None,
                    Ok(known) => Some(known.clone().unwrap_or_default()),
                    Err(error) => {
                        log::warn!("agents: could not read whom they talked to: {error}");
                        Some(BTreeMap::new())
                    }
                };
                if let Some(known) = known {
                    // By chance: which ones there were may be what could not be read. Settings
                    // goes on counting from it, so not near the end.
                    let fresh = uuid::Uuid::new_v4().as_u64_pair().0 >> 1;
                    moved = settings.restore_destinations(&unknown, &known, fresh);
                }
                match read_meta::<BTreeMap<String, agents::AcpAgent>>(store, ACP_AGENTS_KEY) {
                    Ok(acp) => {
                        let mut acp = acp.unwrap_or_default();
                        acp.retain(|id, _| unknown.contains(id));
                        settings.restore_acp(&acp);
                    }
                    Err(error) => {
                        log::warn!("agents: could not read which speak ACP: {error}");
                        settings.unknown_protocol = unknown;
                    }
                }
            }
            Some(settings)
        })
        .unwrap_or_default();
    if moved {
        // The next start is to find the same revisions.
        save_settings(store, &settings);
    } else if matches!(recorded, Ok(None))
        && let Ok(destinations) = serde_json::to_string(&settings.destinations())
    {
        // Before the panel can tell an agent anything: the user need not change a setting, or have
        // any saved, before an earlier version gives one another account.
        let _ = store.set_meta(DESTINATIONS_KEY, &destinations);
    }
    settings
}

pub fn save_settings(store: &Store, settings: &AgentSettings) {
    let json = settings.to_json();
    let (Ok(acp), Ok(destinations)) = (
        serde_json::to_string(&settings.acp_agents()),
        serde_json::to_string(&settings.destinations()),
    ) else {
        return;
    };
    let mut records = vec![
        (SETTINGS_KEY, json.as_str()),
        (DESTINATIONS_KEY, destinations.as_str()),
    ];
    // What could not be read stays, for the next start to read.
    if settings.unknown_protocol.is_empty() {
        records.push((ACP_AGENTS_KEY, acp.as_str()));
    }
    let _ = store.set_metas(&records);
}

pub fn load_runs(store: &Store) -> Vec<AgentRun> {
    store
        .meta(RUNS_KEY)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str::<Vec<AgentRun>>(&json).ok())
        .map(|runs| runs.into_iter().map(AgentRun::loaded).collect())
        .unwrap_or_default()
}

/// Keeps the last [`RUNS_HISTORY_LIMIT`] finished runs. A run with something left to do
/// ([`AgentRun::is_settled`]), and the runs `kept_apart`, stay whatever their number and take none
/// of those places.
/// False when the store refused.
#[cfg(test)]
pub fn save_runs(store: &Store, runs: &[AgentRun], kept_apart: &HashSet<u64>) -> bool {
    save_runs_with(store, runs, kept_apart, true, &[]).is_ok()
}

/// As [`save_runs`], but the runs an earlier version of the app started can still be told apart.
#[cfg(test)]
pub fn save_runs_only(store: &Store, runs: &[AgentRun], kept_apart: &HashSet<u64>) -> bool {
    save_runs_with(store, runs, kept_apart, false, &[]).is_ok()
}

/// As [`save_runs`] when `known`, else as [`save_runs_only`], and `others` with the runs: all of
/// it is stored, or nothing.
pub fn save_runs_with(
    store: &Store,
    runs: &[AgentRun],
    kept_apart: &HashSet<u64>,
    known: bool,
    others: &[(&str, &str)],
) -> Result<(), String> {
    let kept = kept_runs(runs, kept_apart);
    let runs: Vec<_> = kept.iter().map(|run| run.to_save()).collect();
    let json = serde_json::to_string(&runs).map_err(|error| error.to_string())?;
    let saved = serde_json::to_string(&SavedRuns::of(kept)).map_err(|error| error.to_string())?;
    let mut pairs = vec![(RUNS_KEY, json.as_str())];
    if known {
        pairs.push((SAVED_RUNS_KEY, saved.as_str()));
    }
    pairs.extend_from_slice(others);
    store.set_metas(&pairs).map_err(|error| error.to_string())
}

/// The runs as this version of the app saved them last: what differs since was an earlier
/// version's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedRuns {
    /// The highest id. The runs after it are the earlier version's.
    pub last: u64,
    pub runs: Vec<SavedRun>,
}

/// What tells whether an earlier version of the app went on with the run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedRun {
    pub id: u64,
    pub session_id: String,
    /// The id its session had when its agent started.
    pub launch_session_id: Option<String>,
    pub launched: bool,
    pub stopped: bool,
    pub dismissed: bool,
}

impl SavedRun {
    pub fn of(run: &AgentRun) -> Self {
        SavedRun {
            id: run.id,
            session_id: run.session_id.clone(),
            launch_session_id: run.launch_session_id.clone(),
            launched: run.launched,
            stopped: matches!(run.state, super::RunState::Stopped),
            dismissed: run.dismissed,
        }
    }

    pub fn is_of(&self, session_id: &str) -> bool {
        self.session_id == session_id || self.launch_session_id.as_deref() == Some(session_id)
    }
}

impl SavedRuns {
    pub fn of<'a>(runs: impl IntoIterator<Item = &'a AgentRun>) -> Self {
        let runs: Vec<SavedRun> = runs.into_iter().map(SavedRun::of).collect();
        SavedRuns {
            last: runs.iter().map(|run| run.id).max().unwrap_or(0),
            runs,
        }
    }

    /// `Ok(None)` when this version saved no runs yet.
    pub fn load(store: &Store) -> Result<Option<Self>, String> {
        Self::read(store)?
    }

    /// As [`Self::load`], but the outer error is the store's, which may give them later, and the
    /// inner one says that they are damaged.
    pub fn read(store: &Store) -> Result<Result<Option<Self>, String>, String> {
        let json = store
            .meta(SAVED_RUNS_KEY)
            .map_err(|error| error.to_string())?;
        let saved = json.map(|json| serde_json::from_str(&json)).transpose();
        Ok(saved.map_err(|error| error.to_string()))
    }
}

/// `Ok(None)` when nothing is saved under `key`, an error when what is cannot be read.
pub fn read_meta<T: serde::de::DeserializeOwned>(
    store: &Store,
    key: &str,
) -> Result<Option<T>, String> {
    let json = store.meta(key).map_err(|error| error.to_string())?;
    json.map(|json| serde_json::from_str(&json).map_err(|error| error.to_string()))
        .transpose()
}

fn kept_runs<'a>(runs: &'a [AgentRun], kept_apart: &HashSet<u64>) -> Vec<&'a AgentRun> {
    let counted = |run: &AgentRun| run.is_settled() && !kept_apart.contains(&run.id);
    let finished = runs.iter().filter(|&run| counted(run)).count();
    let mut skipped = finished.saturating_sub(RUNS_HISTORY_LIMIT);
    runs.iter()
        .filter(|&run| {
            if skipped > 0 && counted(run) {
                skipped -= 1;
                return false;
            }
            true
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use agents::AgentAction;

    use super::*;
    use crate::agents::fixtures::finished_run;

    #[test]
    fn settings_round_trip_and_default_when_missing() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(load_settings(&store), AgentSettings::default());
        let mut settings = AgentSettings::default();
        settings.actions.push(AgentAction::build_this("copilot"));
        settings.actions[0].label = "Ask".to_owned();
        settings.agents[0].output = agents::OutputFormat::Acp;
        settings.agents[0].acp_teams_tools = Some(false);
        save_settings(&store, &settings);
        assert_eq!(load_settings(&store), settings);
        // What is kept for the settings of an earlier version is not needed for these, and does
        // not change them.
        store.set_meta(ACP_AGENTS_KEY, "{not json").unwrap();
        assert_eq!(load_settings(&store), settings);
        save_settings(&store, &settings);
        let acp = store.meta(ACP_AGENTS_KEY).unwrap().unwrap();
        settings.agents[0].output = agents::OutputFormat::Text;
        save_settings(&store, &settings);
        store.set_meta(ACP_AGENTS_KEY, &acp).unwrap();
        assert_eq!(load_settings(&store), settings);
    }

    #[test]
    fn an_agent_of_an_earlier_version_speaks_acp_again_once_that_can_be_read() {
        let store = Store::open_in_memory().unwrap();
        let mut settings = AgentSettings::default();
        settings.agents.truncate(2);
        for agent in &mut settings.agents {
            agent.output = agents::OutputFormat::Acp;
        }
        save_settings(&store, &settings);
        let acp = store.meta(ACP_AGENTS_KEY).unwrap().unwrap();
        // An earlier version saves them without what it does not know.
        let json = store.meta(SETTINGS_KEY).unwrap().unwrap();
        let mut earlier: serde_json::Value = serde_json::from_str(&json).unwrap();
        for agent in earlier["agents"].as_array_mut().unwrap() {
            let known = agent.as_object_mut().unwrap().remove("speaks_acp");
            assert_eq!(known, Some(true.into()));
        }
        store.set_meta(SETTINGS_KEY, &earlier.to_string()).unwrap();
        store.set_meta(ACP_AGENTS_KEY, "{not json").unwrap();

        // Two starts that cannot read it, each of which saves a change.
        for name in ["First", "Second"] {
            let mut loaded = load_settings(&store);
            assert_eq!(loaded.agents[0].output, agents::OutputFormat::Text);
            loaded.agents[0].name = name.to_owned();
            save_settings(&store, &loaded);
            let kept = store.meta(ACP_AGENTS_KEY).unwrap();
            assert_eq!(kept.as_deref(), Some("{not json"));
        }
        // The user picks ACP for one of them meanwhile, then plain text: that is known now.
        let mut loaded = load_settings(&store);
        for output in [agents::OutputFormat::Acp, agents::OutputFormat::Text] {
            loaded.agents[1].output = output;
            loaded.unknown_protocol.remove(&loaded.agents[1].id);
            save_settings(&store, &loaded);
            assert_eq!(load_settings(&store).agents[1].output, output);
        }
        settings.agents[1].output = agents::OutputFormat::Text;

        store.set_meta(ACP_AGENTS_KEY, &acp).unwrap();
        settings.agents[0].name = "Second".to_owned();
        assert_eq!(load_settings(&store), settings);
        save_settings(&store, &load_settings(&store));
        store.set_meta(ACP_AGENTS_KEY, "{not json").unwrap();
        assert_eq!(load_settings(&store), settings);
    }

    #[test]
    fn an_agent_that_an_earlier_version_gave_another_account_is_a_new_destination() {
        let api = |id: &str, backend| agents::AgentProfile {
            id: id.to_owned(),
            backend,
            destination_revision: 3,
            ..Default::default()
        };
        let anthropic = |key: &str| agents::AgentBackend::Anthropic {
            model: "model".to_owned(),
            api_key: key.to_owned(),
        };
        let openai = |key: &str| agents::AgentBackend::OpenAi {
            base_url: "https://host.example/v1".to_owned(),
            model: "model".to_owned(),
            api_key: key.to_owned(),
        };
        let command = |id: &str| agents::AgentProfile {
            command: "agent acp".to_owned(),
            output: agents::OutputFormat::Acp,
            ..api(id, agents::AgentBackend::Command)
        };
        let settings = AgentSettings {
            agents: vec![
                api("anthropic", anthropic("first")),
                api("openai", openai("first")),
                command("command"),
                api("kept", anthropic("first")),
                command("kept-command"),
            ],
            ..Default::default()
        };
        // Saves as an earlier version, which knows neither of the two.
        let save_earlier = |store: &Store, edit: &dyn Fn(&mut Vec<serde_json::Value>)| {
            let json = store.meta(SETTINGS_KEY).unwrap().unwrap();
            let mut earlier: serde_json::Value = serde_json::from_str(&json).unwrap();
            let agents = earlier["agents"].as_array_mut().unwrap();
            for agent in agents.iter_mut() {
                let agent = agent.as_object_mut().unwrap();
                agent.remove("speaks_acp");
                agent.remove("destination_revision");
            }
            edit(agents);
            store.set_meta(SETTINGS_KEY, &earlier.to_string()).unwrap();
        };
        let changed_there = |agents: &mut Vec<serde_json::Value>| {
            for (agent, backend) in [(0, anthropic("second")), (1, openai("second"))] {
                agents[agent]["backend"] = serde_json::to_value(backend).unwrap();
            }
            agents[2]["command"] = "other acp".into();
        };
        let destinations = |settings: &AgentSettings| -> Vec<Option<String>> {
            let agents = settings.agents.iter();
            agents.map(agents::AgentProfile::destination).collect()
        };
        let before = destinations(&settings);

        let store = Store::open_in_memory().unwrap();
        save_settings(&store, &settings);
        let record = store.meta(DESTINATIONS_KEY).unwrap().unwrap();
        assert!(!record.contains("first"), "no key in it: {record}");
        save_earlier(&store, &changed_there);
        let loaded = load_settings(&store);
        let after = destinations(&loaded);
        for (agent, kept) in [false, false, false, true, true].into_iter().enumerate() {
            assert_eq!(after[agent] == before[agent], kept, "{agent}");
        }
        assert_eq!(loaded.agents[4].output, agents::OutputFormat::Acp);
        // Saved with that: the next start finds the same.
        assert_eq!(load_settings(&store), loaded);
        // Back to the first account in an earlier version: a new destination once more.
        save_earlier(&store, &|agents| {
            agents[0]["backend"] = serde_json::to_value(anthropic("first")).unwrap();
        });
        let again = destinations(&load_settings(&store));
        assert!(again[0] != before[0] && again[0] != after[0]);
        assert_eq!(again[1..], after[1..]);

        // Nobody knows whom they talked to.
        store.set_meta(DESTINATIONS_KEY, "{not json").unwrap();
        save_earlier(&store, &|_| {});
        let unknown = destinations(&load_settings(&store));
        assert!(unknown.iter().zip(&again).all(|(now, then)| now != then));
        // The first start after an update.
        let store = Store::open_in_memory().unwrap();
        store.set_meta(SETTINGS_KEY, &settings.to_json()).unwrap();
        save_earlier(&store, &|_| {});
        let first = load_settings(&store);
        assert!(
            first
                .agents
                .iter()
                .all(|agent| agent.destination_revision == 0)
        );
        // It saves nothing but that, and the panel is used. An earlier version then changes them.
        save_earlier(&store, &changed_there);
        let after = destinations(&load_settings(&store));
        for (agent, kept) in [false, false, false, true, true].into_iter().enumerate() {
            let same = after[agent] == first.agents[agent].destination();
            assert_eq!(same, kept, "{agent}");
        }
        // That could not be saved, but a transcript was: it is nobody's.
        let store = Store::open_in_memory().unwrap();
        store.set_meta(SETTINGS_KEY, &settings.to_json()).unwrap();
        save_earlier(&store, &|_| {});
        store.set_meta(PANEL_SESSIONS_KEY, "[]").unwrap();
        let agents = load_settings(&store).agents;
        assert!(agents.iter().all(|agent| agent.destination_revision != 0));
        // Without any settings the default agents are the ones known.
        let store = Store::open_in_memory().unwrap();
        let before = load_settings(&store);
        store.set_meta(SETTINGS_KEY, &before.to_json()).unwrap();
        save_earlier(&store, &|agents| agents[0]["command"] = "other".into());
        let after = load_settings(&store);
        assert_ne!(after.agents[0].destination_revision, 0);
        assert_eq!(after.agents[1], before.agents[1]);
    }

    #[test]
    fn broken_settings_json_falls_back_to_defaults() {
        let store = Store::open_in_memory().unwrap();
        store.set_meta(SETTINGS_KEY, "{not json").unwrap();
        assert_eq!(load_settings(&store), AgentSettings::default());
    }

    #[test]
    fn runs_round_trip_and_keep_the_last_fifty_finished() {
        let store = Store::open_in_memory().unwrap();
        assert!(load_runs(&store).is_empty());
        let runs: Vec<AgentRun> = (0..60).map(finished_run).collect();
        save_runs(&store, &runs, &HashSet::new());
        let loaded = load_runs(&store);
        assert_eq!(loaded.len(), RUNS_HISTORY_LIMIT);
        assert_eq!(loaded[0].id, 10);
        assert_eq!(loaded[49], runs[59]);
    }

    #[test]
    fn runs_kept_apart_take_no_place_in_the_history() {
        let store = Store::open_in_memory().unwrap();
        // More runs with something left to do than the history holds, then a run kept apart and
        // others.
        let mut runs: Vec<AgentRun> = (0..60).map(finished_run).collect();
        for unsettled in runs.chunks_mut(3) {
            unsettled[0].unconfirmed_stop = true;
            unsettled[1].renamed_from = vec!["launched".to_owned()];
            unsettled[2].pending_prompt = Some("not sent".to_owned());
            unsettled[2].state = crate::agents::runs::RunState::Failed {
                message: "not sent".to_owned(),
                log: Vec::new(),
            };
        }
        runs.extend((60..120).map(finished_run));
        save_runs(&store, &runs, &HashSet::from([60]));
        let loaded: Vec<u64> = load_runs(&store).iter().map(|run| run.id).collect();
        // All of those stay, and the last fifty of the others.
        assert_eq!(loaded, (0..61).chain(70..120).collect::<Vec<u64>>());
    }

    #[test]
    fn running_runs_are_persisted_and_load_as_interrupted() {
        let store = Store::open_in_memory().unwrap();
        let mut running = finished_run(1);
        running.state = crate::agents::runs::RunState::Running;
        running.ended_at = None;
        save_runs(&store, &[running, finished_run(2)], &HashSet::new());
        let stored = load_runs(&store);
        assert_eq!(stored.len(), 2);
        assert!(stored[0].is_running());
    }

    fn turn(id: &str, prompt: &str, answer: &str) -> SavedPanelTurn {
        SavedPanelTurn {
            id: id.to_owned(),
            prompt: prompt.to_owned(),
            answer: answer.to_owned(),
            cut_short: None,
        }
    }

    /// A view's save: `committed` turns came from the store, the rest the view started.
    fn write(
        generation: u64,
        session_id: SessionIdWrite,
        committed: &[SavedPanelTurn],
        started: &[SavedPanelTurn],
    ) -> PanelSessionWrite {
        PanelSessionWrite {
            conversation_id: "chat-1".to_owned(),
            agent_id: "claude".to_owned(),
            generation,
            session_id,
            context_sent: true,
            handoff: HandoffWrite::Keep,
            destination: None,
            destination_version: 0,
            turns: committed
                .iter()
                .map(|turn| PanelTurnWrite {
                    turn: turn.clone(),
                    committed: true,
                    generations: vec![generation],
                })
                .chain(started.iter().map(|turn| PanelTurnWrite {
                    turn: turn.clone(),
                    committed: false,
                    generations: vec![generation],
                }))
                .collect(),
        }
    }

    /// The save of a view that has not heard of New chat (generation 7) yet, whose answer was
    /// still running when New chat was clicked.
    fn outliving(turns: &[SavedPanelTurn]) -> PanelSessionWrite {
        let mut save = write(0, SessionIdWrite::Set("sid-1".to_owned()), &[], turns);
        for turn in &mut save.turns {
            turn.generations.push(7);
        }
        save
    }

    fn prompts(session: &SavedPanelSession) -> Vec<&str> {
        session
            .turns
            .iter()
            .map(|turn| turn.prompt.as_str())
            .collect()
    }

    #[test]
    fn panel_sessions_round_trip_upsert_and_reset() {
        let store = Store::open_in_memory().unwrap();
        assert!(find_panel_session(&store, "chat-1", "claude").is_none());

        let first = turn("t1", "Summarize", "Done");
        let committed = upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Set("sid-1".to_owned()),
                &[],
                &[first.clone()],
            ),
        )
        .unwrap();
        assert_eq!(committed.revision, 1);
        assert_eq!(
            find_panel_session(&store, "chat-1", "claude"),
            Some(committed.clone())
        );

        let committed = upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Set("sid-1".to_owned()),
                &[first],
                &[turn("t2", "Follow up", "More")],
            ),
        )
        .unwrap();
        assert_eq!(committed.revision, 2);
        assert_eq!(prompts(&committed), ["Summarize", "Follow up"]);

        let (cleared, _) = reset_panel_session(&store, "chat-1", "claude", 7, None, 0).unwrap();
        assert_eq!(cleared.generation, 7);
        let stored = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert!(stored.turns.is_empty());
        assert_eq!(stored.session_id, None);
    }

    #[test]
    fn panel_sessions_merge_concurrent_window_followups() {
        let store = Store::open_in_memory().unwrap();
        let initial = turn("t0", "Initial", "Base answer");
        let sid = || SessionIdWrite::Set("sid-1".to_owned());
        upsert_panel_session(&store, write(0, sid(), &[], &[initial.clone()])).unwrap();

        upsert_panel_session(
            &store,
            write(
                0,
                sid(),
                &[initial.clone()],
                &[turn("a", "From main window", "A")],
            ),
        )
        .unwrap();
        let saved_b = upsert_panel_session(
            &store,
            write(
                0,
                sid(),
                &[initial.clone()],
                &[turn("b", "From popout window", "B")],
            ),
        )
        .unwrap();
        assert_eq!(
            prompts(&saved_b),
            ["Initial", "From main window", "From popout window"]
        );

        // The pop-out asks again holding only its own turns: the main window's turn survives.
        let committed_b: Vec<SavedPanelTurn> = vec![initial, turn("b", "From popout window", "B")];
        let saved = upsert_panel_session(
            &store,
            write(0, sid(), &committed_b, &[turn("c", "Third", "C")]),
        )
        .unwrap();
        assert_eq!(
            prompts(&saved),
            ["Initial", "From main window", "From popout window", "Third"]
        );
    }

    #[test]
    fn a_part_of_an_answer_does_not_replace_the_whole_one() {
        let store = Store::open_in_memory().unwrap();
        let part = SavedPanelTurn {
            cut_short: Some(PanelCutShort::Stopped),
            ..turn("a", "Q", "Half")
        };
        let more = SavedPanelTurn {
            cut_short: Some(PanelCutShort::Stopped),
            ..turn("a", "Q", "Half and more")
        };
        let whole = turn("a", "Q", "Half and the rest");
        // One view stores what there is, then all of it. Another one loaded the part, and saves
        // that again with its own next question.
        for (committed, started, expected) in [
            (&[][..], &[part.clone()][..], "Half"),
            (&[], &[more], "Half and more"),
            (&[part.clone()], &[], "Half and more"),
            (&[], &[whole], "Half and the rest"),
            (&[part], &[turn("b", "Next", "B")], "Half and the rest"),
        ] {
            let write = write(0, SessionIdWrite::Keep, committed, started);
            let saved = upsert_panel_session(&store, write).unwrap();
            assert_eq!(saved.turns[0].answer, expected);
        }
    }

    #[test]
    fn a_turn_trimmed_at_the_limit_is_not_brought_back_by_another_window() {
        let store = Store::open_in_memory().unwrap();
        let sid = || SessionIdWrite::Set("sid-1".to_owned());
        let full: Vec<SavedPanelTurn> = (0..PANEL_TURNS_LIMIT)
            .map(|index| turn(&format!("t{index}"), &format!("Q{index}"), "A"))
            .collect();
        upsert_panel_session(&store, write(0, sid(), &[], &full)).unwrap();

        // Both windows hold the full transcript; each adds one turn.
        let after_a =
            upsert_panel_session(&store, write(0, sid(), &full, &[turn("a", "From A", "A")]))
                .unwrap();
        assert_eq!(after_a.turns.len(), PANEL_TURNS_LIMIT);
        assert_eq!(after_a.turns[0].id, "t1");

        let after_b =
            upsert_panel_session(&store, write(0, sid(), &full, &[turn("b", "From B", "B")]))
                .unwrap();
        assert_eq!(after_b.turns.len(), PANEL_TURNS_LIMIT);
        assert!(after_b.turns.iter().all(|turn| turn.id != "t0"));
        assert_eq!(after_b.turns[0].id, "t2");
        assert_eq!(
            after_b.turns[PANEL_TURNS_LIMIT - 2..]
                .iter()
                .map(|turn| turn.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
    }

    #[test]
    fn a_detach_applies_only_to_the_session_it_names() {
        let store = Store::open_in_memory().unwrap();
        let first = turn("t1", "Q", "A");
        upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Set("sid-1".to_owned()),
                &[],
                &[first.clone()],
            ),
        )
        .unwrap();

        // Another window moved on to a new session; a stale detach of sid-1 must not clear it.
        upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Set("sid-2".to_owned()),
                &[first.clone()],
                &[],
            ),
        )
        .unwrap();
        let kept = upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Detach {
                    expected: "sid-1".to_owned(),
                },
                &[first.clone()],
                &[],
            ),
        )
        .unwrap();
        assert_eq!(kept.session_id.as_deref(), Some("sid-2"));
        assert!(kept.context_sent);

        // A detach of the stored session clears it and its context, even from an older revision.
        let detached = upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Detach {
                    expected: "sid-2".to_owned(),
                },
                &[first.clone()],
                &[],
            ),
        )
        .unwrap();
        assert_eq!(detached.session_id, None);
        assert!(!detached.context_sent);

        // A view with no session of its own keeps what is stored.
        let kept =
            upsert_panel_session(&store, write(0, SessionIdWrite::Keep, &[first], &[])).unwrap();
        assert_eq!(kept.session_id, None);
    }

    #[test]
    fn a_stale_window_cannot_restore_a_transcript_new_chat_cleared() {
        let store = Store::open_in_memory().unwrap();
        let old = turn("t1", "Old question", "Old answer");
        upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Set("sid-1".to_owned()),
                &[],
                &[old.clone()],
            ),
        )
        .unwrap();
        let (cleared, _) = reset_panel_session(&store, "chat-1", "claude", 7, None, 0).unwrap();
        assert_eq!(cleared.generation, 7);

        // The pop-out has not learned of the reset. It still shows the old turn, one whose save
        // never came through, and one whose answer was running at New chat: only that one is
        // kept, without the old native session.
        let mut stale = outliving(&[turn("t2", "New question", "New answer")]);
        stale.turns.extend(
            write(
                0,
                SessionIdWrite::Keep,
                &[old],
                &[turn("t3", "Unsaved", "Old answer")],
            )
            .turns,
        );
        let saved = upsert_panel_session(&store, stale.clone()).unwrap();
        assert_eq!(prompts(&saved), ["New question"]);
        // Nor does the fence alone let the others back.
        evict_all(&store);
        let again = upsert_panel_session(&store, stale).unwrap();
        assert_eq!(prompts(&again), ["New question"]);
        assert_eq!(saved.session_id, None);
        assert_eq!(saved.generation, 7);
    }

    /// Drops every stored transcript, as the session limit does with old ones.
    fn evict_all(store: &Store) {
        store.set_meta(PANEL_SESSIONS_KEY, "[]").unwrap();
    }

    #[test]
    fn new_chat_still_fences_a_stale_window_after_its_record_is_evicted() {
        let store = Store::open_in_memory().unwrap();
        // The pop-out saved only its native session (the first answer was still streaming).
        upsert_panel_session(
            &store,
            write(0, SessionIdWrite::Set("sid-1".to_owned()), &[], &[]),
        )
        .unwrap();
        reset_panel_session(&store, "chat-1", "claude", 7, None, 0).unwrap();
        evict_all(&store);
        // A fresh view learns the generation even without a record.
        assert_eq!(
            find_panel_session(&store, "chat-1", "claude").map(|saved| saved.generation),
            Some(7)
        );

        // ID-only like what it saved before: the fence alone rejects the old session.
        let saved = upsert_panel_session(
            &store,
            outliving(&[turn("t2", "New question", "New answer")]),
        )
        .unwrap();
        assert_eq!(prompts(&saved), ["New question"]);
        assert_eq!(saved.session_id, None);
        assert!(!saved.context_sent);
        assert_eq!(saved.generation, 7);

        // A view that loaded the reset generation saves normally.
        let current = upsert_panel_session(
            &store,
            write(7, SessionIdWrite::Set("sid-2".to_owned()), &[], &[]),
        )
        .unwrap();
        assert_eq!(current.session_id.as_deref(), Some("sid-2"));
    }

    #[test]
    fn a_stale_window_saving_twice_after_eviction_restores_neither_session() {
        let store = Store::open_in_memory().unwrap();
        upsert_panel_session(
            &store,
            write(0, SessionIdWrite::Set("sid-1".to_owned()), &[], &[]),
        )
        .unwrap();
        reset_panel_session(&store, "chat-1", "claude", 7, None, 0).unwrap();
        evict_all(&store);

        // The stale pop-out had handed one session to a terminal and still runs another.
        let stale = |turns: &[SavedPanelTurn]| {
            let mut stale = outliving(turns);
            stale.handoff = HandoffWrite::Set("sid-terminal".to_owned());
            stale
        };
        let first = upsert_panel_session(&store, stale(&[turn("t2", "Q2", "A2")])).unwrap();
        // The second save finds the record the first one created, with the reset generation.
        let second = upsert_panel_session(&store, stale(&[turn("t3", "Q3", "A3")])).unwrap();
        for saved in [&first, &second] {
            assert_eq!(saved.session_id, None);
            assert_eq!(saved.handoff_session_id, None);
            assert_eq!(saved.generation, 7);
        }
        assert_eq!(prompts(&second), ["Q2", "Q3"]);
        let stored = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(stored.session_id, None);
        assert_eq!(stored.handoff_session_id, None);
    }

    #[test]
    fn new_chat_stores_its_record_and_fence_and_numbers_the_resets() {
        let store = Store::open_in_memory().unwrap();
        let (_, first) = reset_panel_session(&store, "chat-1", "claude", 7, None, 0).unwrap();
        let (_, second) = reset_panel_session(&store, "chat-1", "claude", 9, None, 0).unwrap();
        // A later stored reset has a later place, whichever result reaches the views first.
        assert!(second > first);
        let stored = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(stored.generation, 9);
        let fences = try_load_panel_generations(&store).unwrap();
        assert_eq!(panel_generation(&fences, "chat-1", "claude"), Some(9));
    }

    #[test]
    fn saves_after_new_chat_with_the_same_api_agent_keep_its_answers() {
        let store = Store::open_in_memory().unwrap();
        let api = || Some("openai:https://api.example/v1".to_owned());
        let mut before = write(
            0,
            SessionIdWrite::Keep,
            &[turn("t0", "Old", "Old answer")],
            &[],
        );
        before.destination = api();
        upsert_panel_session(&store, before).unwrap();

        let (cleared, _) = reset_panel_session(&store, "chat-1", "claude", 7, api(), 0).unwrap();
        assert_eq!(cleared.destination, api());
        assert_eq!(cleared.destination_version, 0);

        // The prompt is saved, then its answer: both were queued before the first result came
        // back, so both name the version the view had.
        let started = turn("t1", "Q1", "");
        let mut prompt = write(7, SessionIdWrite::Keep, &[], &[started]);
        prompt.destination = api();
        let saved = upsert_panel_session(&store, prompt).unwrap();
        assert_eq!(saved.destination_version, 0);
        let mut answer = write(7, SessionIdWrite::Keep, &[], &[turn("t1", "Q1", "A1")]);
        answer.destination = api();
        let saved = upsert_panel_session(&store, answer).unwrap();
        assert_eq!(prompts(&saved), ["Q1"]);
        assert_eq!(saved.turns[0].answer, "A1");
    }

    /// A save for `destination` at `version` in generation 7 of a turn the view started.
    fn api_save(destination: &str, version: u64, started: SavedPanelTurn) -> PanelSessionWrite {
        let mut save = write(7, SessionIdWrite::Keep, &[], &[started]);
        save.destination = Some(destination.to_owned());
        save.destination_version = version;
        save
    }

    #[test]
    fn new_chat_after_an_address_edit_turns_away_saves_for_the_old_address() {
        let store = Store::open_in_memory().unwrap();
        let (x, y) = ("openai:https://x.example/v1", "openai:https://y.example/v1");
        let mut before = api_save(x, 0, turn("t0", "Old", "Old answer"));
        before.generation = 0;
        upsert_panel_session(&store, before).unwrap();

        // The view saw the address change to Y (version 1) before anything was saved for it.
        let (cleared, _) =
            reset_panel_session(&store, "chat-1", "claude", 7, Some(y.to_owned()), 1).unwrap();
        assert_eq!(cleared.destination.as_deref(), Some(y));
        assert_eq!(cleared.destination_version, 1);

        // A sibling that has not seen the edit yet saves for X: it does not take the record.
        let stale = upsert_panel_session(&store, api_save(x, 0, turn("s1", "Old Q", ""))).unwrap();
        assert_eq!(stale.destination.as_deref(), Some(y));
        assert!(stale.turns.is_empty());

        // The view's prompt and answer were both queued before the first result came back.
        upsert_panel_session(&store, api_save(y, 1, turn("t1", "Q1", ""))).unwrap();
        let saved = upsert_panel_session(&store, api_save(y, 1, turn("t1", "Q1", "A1"))).unwrap();
        assert_eq!(prompts(&saved), ["Q1"]);
        assert_eq!(saved.turns[0].answer, "A1");
        assert_eq!(saved.destination_version, 1);
    }

    #[test]
    fn new_chat_from_a_view_behind_an_address_edit_keeps_the_newer_address() {
        let store = Store::open_in_memory().unwrap();
        let (x, y) = ("openai:https://x.example/v1", "openai:https://y.example/v1");
        // Another view saw the address change back to X (version 1) and saved for it.
        let mut before = api_save(x, 1, turn("t0", "Old", "Old answer"));
        before.generation = 0;
        upsert_panel_session(&store, before).unwrap();

        // New chat in a view that still holds Y at version 0.
        let (cleared, _) =
            reset_panel_session(&store, "chat-1", "claude", 7, Some(y.to_owned()), 0).unwrap();
        assert_eq!(cleared.destination.as_deref(), Some(x));
        assert_eq!(cleared.destination_version, 1);
        assert!(cleared.turns.is_empty());

        // The view on X keeps the prompt and the answer it saves after the New chat.
        upsert_panel_session(&store, api_save(x, 1, turn("t1", "Q1", ""))).unwrap();
        let saved = upsert_panel_session(&store, api_save(x, 1, turn("t1", "Q1", "A1"))).unwrap();
        assert_eq!(prompts(&saved), ["Q1"]);
        assert_eq!(saved.turns[0].answer, "A1");
        assert_eq!(saved.destination_version, 1);
    }

    #[test]
    fn new_chat_keeps_its_record_and_fence_when_the_clock_went_back() {
        let store = Store::open_in_memory().unwrap();
        // Both lists are full of entries dated after the reset (the clock moved back).
        let future = Utc::now() + chrono::Duration::days(1);
        let others: Vec<SavedPanelSession> = (0..PANEL_SESSIONS_LIMIT)
            .map(|index| SavedPanelSession {
                conversation_id: format!("other-{index}"),
                agent_id: "claude".to_owned(),
                session_id: None,
                context_sent: false,
                revision: 1,
                generation: 0,
                handoff_session_id: None,
                handoff_number: 0,
                earlier_handoffs: Vec::new(),
                destination: None,
                destination_version: 0,
                turns: Vec::new(),
                updated_at: future,
            })
            .collect();
        save_panel_sessions(&store, &others).unwrap();
        let fences: Vec<PanelGeneration> = (0..PANEL_GENERATIONS_LIMIT)
            .map(|index| PanelGeneration {
                handoff_session_id: None,
                handoff_number: 0,
                earlier_handoffs: Vec::new(),
                destination: None,
                destination_version: 0,
                conversation_id: format!("other-{index}"),
                agent_id: "claude".to_owned(),
                generation: 1,
                updated_at: future,
            })
            .collect();
        store
            .set_meta(
                PANEL_GENERATIONS_KEY,
                &serde_json::to_string(&fences).unwrap(),
            )
            .unwrap();

        reset_panel_session(&store, "chat-1", "claude", 7, None, 0).unwrap();
        let stored = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(stored.generation, 7);
        let fences = try_load_panel_generations(&store).unwrap();
        assert_eq!(panel_generation(&fences, "chat-1", "claude"), Some(7));
        assert_eq!(fences.len(), PANEL_GENERATIONS_LIMIT);
    }

    #[test]
    fn a_record_evicted_without_new_chat_is_stored_again_whole() {
        let store = Store::open_in_memory().unwrap();
        let old = turn("t1", "Old question", "Old answer");
        upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Set("sid-1".to_owned()),
                &[],
                &[old.clone()],
            ),
        )
        .unwrap();
        evict_all(&store);
        let saved = upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Set("sid-1".to_owned()),
                &[old],
                &[turn("t2", "New question", "New answer")],
            ),
        )
        .unwrap();
        assert_eq!(prompts(&saved), ["Old question", "New question"]);
        assert_eq!(saved.session_id.as_deref(), Some("sid-1"));
    }

    #[test]
    fn a_window_cannot_reattach_a_session_handed_to_a_terminal() {
        let store = Store::open_in_memory().unwrap();
        let first = turn("t1", "Question", "Answer");
        upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Set("sid-1".to_owned()),
                &[],
                &[first.clone()],
            ),
        )
        .unwrap();
        let mut handoff = write(
            0,
            SessionIdWrite::Detach {
                expected: "sid-1".to_owned(),
            },
            &[first.clone()],
            &[],
        );
        handoff.handoff = HandoffWrite::Set("sid-1".to_owned());
        upsert_panel_session(&store, handoff).unwrap();

        // The pop-out finishes an answer on the old session after the handoff committed.
        let late = upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Set("sid-1".to_owned()),
                &[first],
                &[turn("t2", "Late question", "Late answer")],
            ),
        )
        .unwrap();
        assert_eq!(prompts(&late), ["Question", "Late question"]);
        assert_eq!(late.session_id, None);
        assert_eq!(late.handoff_session_id.as_deref(), Some("sid-1"));

        // A new native session is still taken.
        let fresh = upsert_panel_session(
            &store,
            write(0, SessionIdWrite::Set("sid-2".to_owned()), &[], &[]),
        )
        .unwrap();
        assert_eq!(fresh.session_id.as_deref(), Some("sid-2"));
    }

    #[test]
    fn a_view_reporting_its_old_session_does_not_replace_a_newer_one() {
        let store = Store::open_in_memory().unwrap();
        let set = |id: &str| write(0, SessionIdWrite::Set(id.to_owned()), &[], &[]);
        upsert_panel_session(&store, set("sid-1")).unwrap();
        // Another view starts sid-2. This view, which loaded sid-1, stops a question before it
        // was sent and saves: it only reports sid-1, so sid-2 stays the resume target.
        upsert_panel_session(&store, set("sid-2")).unwrap();
        let late = write(
            0,
            SessionIdWrite::Observed("sid-1".to_owned()),
            &[],
            &[turn("t1", "Stopped", "")],
        );
        let saved = upsert_panel_session(&store, late.clone()).unwrap();
        assert_eq!(saved.session_id.as_deref(), Some("sid-2"));
        assert_eq!(prompts(&saved), ["Stopped"]);

        // A session another view detached is not brought back either.
        upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Detach {
                    expected: "sid-2".to_owned(),
                },
                &[],
                &[],
            ),
        )
        .unwrap();
        let mut observed_two = late.clone();
        observed_two.session_id = SessionIdWrite::Observed("sid-2".to_owned());
        assert_eq!(
            upsert_panel_session(&store, observed_two)
                .unwrap()
                .session_id,
            None
        );

        // With no record stored (evicted), the reported session is kept.
        store.set_meta(PANEL_SESSIONS_KEY, "[]").unwrap();
        let saved = upsert_panel_session(&store, late).unwrap();
        assert_eq!(saved.session_id.as_deref(), Some("sid-1"));
    }

    #[test]
    fn an_ordinary_save_does_not_replace_a_newer_handoff_fence() {
        let store = Store::open_in_memory().unwrap();
        let handoff = |id: &str| {
            let mut detach = write(
                0,
                SessionIdWrite::Detach {
                    expected: id.to_owned(),
                },
                &[],
                &[],
            );
            detach.handoff = HandoffWrite::Set(id.to_owned());
            detach
        };
        upsert_panel_session(
            &store,
            write(0, SessionIdWrite::Set("sid-1".to_owned()), &[], &[]),
        )
        .unwrap();
        upsert_panel_session(&store, handoff("sid-1")).unwrap();
        upsert_panel_session(
            &store,
            write(0, SessionIdWrite::Set("sid-2".to_owned()), &[], &[]),
        )
        .unwrap();
        let second = upsert_panel_session(&store, handoff("sid-2")).unwrap();

        // A pane that last saw the first handoff saves late: the newer fence stays, so sid-2
        // cannot be resumed after a restart.
        let mut late = write(0, SessionIdWrite::Keep, &[], &[turn("t1", "Q", "A")]);
        late.handoff = HandoffWrite::Observed("sid-1".to_owned());
        let saved = upsert_panel_session(&store, late.clone()).unwrap();
        assert_eq!(saved.handoff_session_id.as_deref(), Some("sid-2"));

        // Nor does it bring back a fence a rollback cleared.
        let rolled_back = rollback_panel_handoff(
            &store,
            write(0, SessionIdWrite::Keep, &[], &[]),
            0,
            "sid-2",
            second.handoff_number,
            true,
            false,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(rolled_back.handoff_session_id, None);
        assert_eq!(rolled_back.session_id.as_deref(), Some("sid-2"));
        let saved = upsert_panel_session(&store, late.clone()).unwrap();
        assert_eq!(saved.handoff_session_id, None);
        assert_eq!(saved.session_id.as_deref(), Some("sid-2"));

        // Nor once the record is evicted: its fence still says that none is left.
        evict_all(&store);
        let saved = upsert_panel_session(&store, late.clone()).unwrap();
        assert_eq!(saved.handoff_session_id, None);

        // With neither stored, the save keeps the fence it saw.
        evict_all(&store);
        store.set_meta(PANEL_GENERATIONS_KEY, "[]").unwrap();
        let saved = upsert_panel_session(&store, late).unwrap();
        assert_eq!(saved.handoff_session_id.as_deref(), Some("sid-1"));
    }

    #[test]
    fn an_unreadable_record_fails_the_write_instead_of_replacing_it() {
        let store = Store::open_in_memory().unwrap();
        store.set_meta(PANEL_SESSIONS_KEY, "{not json").unwrap();
        assert!(try_load_panel_sessions(&store).is_err());
        assert!(
            upsert_panel_session(
                &store,
                write(0, SessionIdWrite::Keep, &[], &[turn("t1", "Q", "A")])
            )
            .is_err()
        );
        assert!(reset_panel_session(&store, "chat-1", "claude", 7, None, 0).is_err());
        assert_eq!(
            store.meta(PANEL_SESSIONS_KEY).unwrap().as_deref(),
            Some("{not json")
        );
    }

    #[test]
    fn legacy_turns_without_ids_get_stable_ones() {
        let store = Store::open_in_memory().unwrap();
        store
            .set_meta(
                PANEL_SESSIONS_KEY,
                r#"[{"conversation_id":"chat-1","agent_id":"claude","session_id":"sid","turns":[{"prompt":"Q","answer":"A"}],"updated_at":"2026-01-01T00:00:00Z"}]"#,
            )
            .unwrap();
        let loaded = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(loaded.turns[0].id, "legacy-0");
        assert_eq!(loaded.generation, 0);
    }

    #[test]
    fn changing_api_destination_does_not_inherit_previous_endpoint_turns() {
        let store = Store::open_in_memory().unwrap();
        let mut old_write = write(0, SessionIdWrite::Keep, &[], &[turn("t1", "Secret", "Old")]);
        old_write.destination = Some("openai:https://old.example/v1".to_owned());
        let saved = upsert_panel_session(&store, old_write).unwrap();
        assert_eq!(prompts(&saved), ["Secret"]);

        let mut new_write = write(
            0,
            SessionIdWrite::Keep,
            &[turn("t1", "Secret", "Old")],
            &[turn("t2", "Fresh", "New")],
        );
        new_write.destination = Some("openai:https://new.example/v1".to_owned());
        let replaced = upsert_panel_session(&store, new_write).unwrap();
        assert_eq!(prompts(&replaced), ["Fresh"]);
        assert_eq!(
            replaced.destination.as_deref(),
            Some("openai:https://new.example/v1")
        );
    }

    fn detach(session_id: &str) -> PanelSessionWrite {
        let mut detach = write(
            0,
            SessionIdWrite::Detach {
                expected: session_id.to_owned(),
            },
            &[],
            &[],
        );
        detach.handoff = HandoffWrite::Set(session_id.to_owned());
        detach
    }

    #[test]
    fn a_handoff_the_app_quit_in_stays_fenced_until_the_user_takes_the_session_back() {
        let store = Store::open_in_memory().unwrap();
        upsert_panel_session(
            &store,
            write(0, SessionIdWrite::Set("sid-1".to_owned()), &[], &[]),
        )
        .unwrap();
        commit_panel_handoff(&store, detach("sid-1"), "sid-1").unwrap();

        // Whether the terminal opened is not known any more: no load hands the session out.
        let loaded = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(loaded.session_id, None);
        assert_eq!(loaded.handoff_session_id.as_deref(), Some("sid-1"));

        let taken = rollback_panel_handoff(
            &store,
            write(0, SessionIdWrite::Keep, &[], &[]),
            0,
            "sid-1",
            loaded.handoff_number,
            true,
            true,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(taken.session_id.as_deref(), Some("sid-1"));
        assert!(taken.context_sent);
        assert_eq!(taken.handoff_session_id, None);
    }

    #[test]
    fn a_session_handed_off_before_the_last_one_stays_out_of_the_panel() {
        let store = Store::open_in_memory().unwrap();
        let set = |id: &str| write(0, SessionIdWrite::Set(id.to_owned()), &[], &[]);
        for session_id in ["sid-1", "sid-2"] {
            upsert_panel_session(&store, set(session_id)).unwrap();
            commit_panel_handoff(&store, detach(session_id), session_id).unwrap();
        }
        // A pop-out that had not heard of either saves late, also once only the fence is left.
        let late = |session_id: &str| {
            let saved = upsert_panel_session(&store, set(session_id)).unwrap();
            assert_eq!(saved.session_id, None);
            assert_eq!(saved.handoff_session_id.as_deref(), Some("sid-2"));
            assert_eq!(saved.earlier_handoffs, ["sid-1"]);
        };
        late("sid-1");
        late("sid-2");
        store.set_meta(PANEL_SESSIONS_KEY, "[]").unwrap();
        late("sid-1");

        // A terminal that does not open puts the marker before it back, and keeps the others.
        upsert_panel_session(&store, set("sid-3")).unwrap();
        let failed = commit_panel_handoff(&store, detach("sid-3"), "sid-3").unwrap();
        assert_eq!(failed.saved.earlier_handoffs, ["sid-1", "sid-2"]);
        let number = failed.saved.handoff_number;
        let kept = write(0, SessionIdWrite::Keep, &[], &[]);
        let previous = failed.previous_handoff_session_id.as_deref();
        let back = rollback_panel_handoff(&store, kept, 0, "sid-3", number, true, true, previous)
            .unwrap()
            .unwrap();
        assert_eq!(back.session_id.as_deref(), Some("sid-3"));
        assert_eq!(back.handoff_session_id.as_deref(), Some("sid-2"));
        assert_eq!(back.earlier_handoffs, ["sid-1"]);

        // Continue here takes back the one it names only, and New chat starts without any.
        let kept = write(0, SessionIdWrite::Keep, &[], &[]);
        let taken = take_back_panel_session(&store, kept, "sid-2", number)
            .unwrap()
            .unwrap();
        assert_eq!(taken.handoff_session_id, None);
        assert_eq!(taken.earlier_handoffs, ["sid-1"]);
        let (cleared, _) = reset_panel_session(&store, "chat-1", "claude", 1, None, 0).unwrap();
        assert!(cleared.earlier_handoffs.is_empty());
    }

    #[test]
    fn continue_here_takes_back_only_the_handoff_its_view_saw() {
        let store = Store::open_in_memory().unwrap();
        let first = turn("t1", "Q1", "A1");
        let keep = |turns: &[SavedPanelTurn]| write(0, SessionIdWrite::Keep, turns, &[]);
        upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Set("sid-1".to_owned()),
                &[],
                &[first.clone()],
            ),
        )
        .unwrap();
        let earlier = commit_panel_handoff(&store, detach("sid-1"), "sid-1").unwrap();
        // Two panes show the marker. One takes the session back and opens it in a terminal again.
        let shown = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(shown.handoff_number, earlier.saved.handoff_number);
        let taken = take_back_panel_session(
            &store,
            keep(&[first.clone()]),
            "sid-1",
            shown.handoff_number,
        )
        .unwrap()
        .unwrap();
        assert_eq!(taken.session_id.as_deref(), Some("sid-1"));
        let again = commit_panel_handoff(&store, detach("sid-1"), "sid-1").unwrap();
        assert!(again.fenced);
        assert_ne!(again.saved.handoff_number, shown.handoff_number);

        // The other pane still shows the first handoff. Its Continue here (or one it queued
        // before the second handoff) takes nothing back while the new terminal may run the
        // session.
        let stale = take_back_panel_session(
            &store,
            keep(&[first.clone()]),
            "sid-1",
            shown.handoff_number,
        )
        .unwrap()
        .unwrap();
        assert_eq!(stale.session_id, None);
        assert_eq!(stale.handoff_session_id.as_deref(), Some("sid-1"));
        assert_eq!(stale.handoff_number, again.saved.handoff_number);
        // Nor does a late rollback of the first handoff.
        let late = rollback_panel_handoff(
            &store,
            write(0, SessionIdWrite::Keep, &[], &[]),
            0,
            "sid-1",
            earlier.saved.handoff_number,
            earlier.detached_session,
            true,
            earlier.previous_handoff_session_id.as_deref(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(late.session_id, None);
        assert_eq!(late.handoff_session_id.as_deref(), Some("sid-1"));

        // The same once only the fence names the session.
        evict_all(&store);
        let stale = take_back_panel_session(
            &store,
            keep(&[first.clone()]),
            "sid-1",
            shown.handoff_number,
        )
        .unwrap()
        .unwrap();
        assert_eq!(stale.session_id, None);
        assert_eq!(stale.handoff_session_id.as_deref(), Some("sid-1"));
        let found = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(found.session_id, None);
        assert_eq!(found.handoff_session_id.as_deref(), Some("sid-1"));
        assert_eq!(found.revision, 0);

        // A pane that learned of the second handoff takes it back.
        let taken = take_back_panel_session(&store, keep(&[first]), "sid-1", found.handoff_number)
            .unwrap()
            .unwrap();
        assert_eq!(taken.session_id.as_deref(), Some("sid-1"));
        assert_eq!(taken.handoff_session_id, None);
    }

    #[test]
    fn a_session_taken_back_after_its_record_was_evicted_is_stored_again() {
        let store = Store::open_in_memory().unwrap();
        let first = turn("t1", "Q1", "A1");
        upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Set("sid-1".to_owned()),
                &[],
                &[first.clone()],
            ),
        )
        .unwrap();
        let handoff = commit_panel_handoff(&store, detach("sid-1"), "sid-1")
            .unwrap()
            .saved
            .handoff_number;
        evict_all(&store);

        // A view of another generation takes nothing back and leaves the fence.
        let stale = take_back_panel_session(
            &store,
            write(1, SessionIdWrite::Keep, &[first.clone()], &[]),
            "sid-1",
            handoff,
        )
        .unwrap();
        assert_eq!(stale, None);
        let found = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(found.session_id, None);
        assert_eq!(found.handoff_session_id.as_deref(), Some("sid-1"));
        assert_eq!(found.revision, 0);

        // Only the fence names the session. Continue here stores it again, with the pane's turns.
        let taken = take_back_panel_session(
            &store,
            write(0, SessionIdWrite::Keep, &[first], &[]),
            "sid-1",
            handoff,
        )
        .unwrap()
        .unwrap();
        assert_eq!(taken.session_id.as_deref(), Some("sid-1"));
        assert!(taken.context_sent);
        assert_eq!(taken.handoff_session_id, None);

        // A restart still resumes it, and the fence no longer holds it.
        let found = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(found.session_id.as_deref(), Some("sid-1"));
        assert_eq!(found.handoff_session_id, None);
        assert_eq!(prompts(&found), ["Q1"]);
        let generations = try_load_panel_generations(&store).unwrap();
        assert_eq!(
            panel_fence(&generations, "chat-1", "claude").map(|fence| fence.handoff_session_id),
            Some(None)
        );

        // A session the fence does not name is not stored.
        evict_all(&store);
        let other = take_back_panel_session(
            &store,
            write(0, SessionIdWrite::Keep, &[], &[]),
            "sid-other",
            handoff,
        )
        .unwrap();
        assert_eq!(other, None);
        let found = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(found.session_id, None);
        assert_eq!(found.revision, 0);
    }

    #[test]
    fn an_edited_agent_keeps_its_own_handoff_after_eviction_and_not_one_from_before_the_edit() {
        let at = |destination: &str, version: u64, session: SessionIdWrite| {
            let mut save = write(0, session, &[], &[turn("t1", "Q1", "A1")]);
            save.destination = Some(destination.to_owned());
            save.destination_version = version;
            save
        };
        let handed_off = || {
            let store = Store::open_in_memory().unwrap();
            let set = SessionIdWrite::Set("sid-1".to_owned());
            upsert_panel_session(&store, at("cli#1", 1, set)).unwrap();
            let mut handoff = detach("sid-1");
            handoff.destination = Some("cli#1".to_owned());
            handoff.destination_version = 1;
            commit_panel_handoff(&store, handoff, "sid-1").unwrap();
            evict_all(&store);
            store
        };

        // The agent as it was: the view reads its destination and takes the session back.
        let store = handed_off();
        let found = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(found.destination.as_deref(), Some("cli#1"));
        assert_eq!(found.destination_version, 1);
        assert_eq!(found.handoff_session_id.as_deref(), Some("sid-1"));
        let keep = || at("cli#1", 1, SessionIdWrite::Keep);
        let taken = take_back_panel_session(&store, keep(), "sid-1", found.handoff_number)
            .unwrap()
            .unwrap();
        assert_eq!(taken.session_id.as_deref(), Some("sid-1"));
        assert_eq!(taken.destination.as_deref(), Some("cli#1"));
        assert_eq!(prompts(&taken), ["Q1"]);

        // A handoff of the edited agent that fails to launch does not give it the old session.
        let hand_off = |store: &Store, destination: &str, version: u64| {
            let mut handoff = detach("sid-2");
            handoff.destination = Some(destination.to_owned());
            handoff.destination_version = version;
            commit_panel_handoff(store, handoff, "sid-2").unwrap()
        };
        let edited = hand_off(&handed_off(), "cli#2", 2);
        assert!(edited.fenced);
        assert_eq!(edited.previous_handoff_session_id, None);

        // Edited since: a save of the new agent does not get the session of the old one, and a
        // late save for the old one does not come back.
        let store = handed_off();
        let new = upsert_panel_session(&store, at("cli#2", 2, SessionIdWrite::Keep)).unwrap();
        assert_eq!(new.handoff_session_id, None);
        assert_eq!(new.destination_version, 2);
        evict_all(&store);
        let late = upsert_panel_session(&store, keep()).unwrap();
        assert_eq!(late.destination.as_deref(), Some("cli#2"));
        assert!(late.turns.is_empty());
        // Nor may a view still at the old one open a terminal.
        for evicted in [false, true] {
            if evicted {
                evict_all(&store);
            }
            let refused = hand_off(&store, "cli#1", 1);
            assert!(refused.superseded && !refused.fenced);
            assert_eq!(refused.saved.destination.as_deref(), Some("cli#2"));
        }
    }

    #[test]
    fn new_chat_elsewhere_does_not_push_out_a_handoff_only_the_fence_names() {
        let store = Store::open_in_memory().unwrap();
        let first = turn("t1", "Q1", "A1");
        upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Set("sid-1".to_owned()),
                &[],
                &[first.clone()],
            ),
        )
        .unwrap();
        let handoff = commit_panel_handoff(&store, detach("sid-1"), "sid-1")
            .unwrap()
            .saved
            .handoff_number;
        evict_all(&store);

        // Since the handoff, New chat ran in more other chats than the reset fences hold.
        let later = Utc::now() + chrono::Duration::seconds(1);
        let fence = |conversation_id: String, handoff_session_id: Option<String>| PanelGeneration {
            conversation_id,
            agent_id: "claude".to_owned(),
            generation: 1,
            handoff_session_id,
            handoff_number: 1,
            earlier_handoffs: Vec::new(),
            destination: None,
            destination_version: 0,
            updated_at: later,
        };
        let mut fences = try_load_panel_generations(&store).unwrap();
        fences.extend(
            (0..PANEL_GENERATIONS_LIMIT).map(|index| fence(format!("reset-{index}"), None)),
        );
        store
            .set_meta(
                PANEL_GENERATIONS_KEY,
                &serde_json::to_string(&fences).unwrap(),
            )
            .unwrap();
        reset_panel_session(&store, "chat-new", "claude", 1, None, 0).unwrap();
        let fences = try_load_panel_generations(&store).unwrap();
        assert_eq!(fences.len(), PANEL_GENERATIONS_LIMIT + 1);

        // After a restart the panel still knows the handoff, and Continue here resumes it.
        let found = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(found.handoff_session_id.as_deref(), Some("sid-1"));
        assert_eq!(found.handoff_number, handoff);
        let taken = take_back_panel_session(
            &store,
            write(0, SessionIdWrite::Keep, &[first], &[]),
            "sid-1",
            found.handoff_number,
        )
        .unwrap()
        .unwrap();
        assert_eq!(taken.session_id.as_deref(), Some("sid-1"));
    }

    #[test]
    fn newer_handoffs_elsewhere_do_not_push_out_an_outstanding_handoff() {
        let store = Store::open_in_memory().unwrap();
        let first = turn("t1", "Q1", "A1");
        upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Set("sid-1".to_owned()),
                &[],
                &[first.clone()],
            ),
        )
        .unwrap();
        let handoff = commit_panel_handoff(&store, detach("sid-1"), "sid-1")
            .unwrap()
            .saved
            .handoff_number;
        evict_all(&store);

        // Since the handoff, sessions of more other chats went to a terminal than reset fences
        // are kept, and New chat ran in as many.
        let later = Utc::now() + chrono::Duration::seconds(1);
        let fence = |conversation_id: String, handoff_session_id: Option<String>| PanelGeneration {
            conversation_id,
            agent_id: "claude".to_owned(),
            generation: 1,
            handoff_session_id,
            handoff_number: 1,
            earlier_handoffs: Vec::new(),
            destination: None,
            destination_version: 0,
            updated_at: later,
        };
        let mut fences = try_load_panel_generations(&store).unwrap();
        fences.extend((0..PANEL_GENERATIONS_LIMIT).flat_map(|index| {
            [
                fence(format!("handed-{index}"), Some(format!("sid-{index}"))),
                fence(format!("reset-{index}"), None),
            ]
        }));
        store
            .set_meta(
                PANEL_GENERATIONS_KEY,
                &serde_json::to_string(&fences).unwrap(),
            )
            .unwrap();
        let in_chat_2 = |mut write: PanelSessionWrite| {
            write.conversation_id = "chat-2".to_owned();
            write
        };
        upsert_panel_session(
            &store,
            in_chat_2(write(0, SessionIdWrite::Set("sid-2".to_owned()), &[], &[])),
        )
        .unwrap();
        commit_panel_handoff(&store, in_chat_2(detach("sid-2")), "sid-2").unwrap();
        reset_panel_session(&store, "chat-new", "claude", 1, None, 0).unwrap();

        // Every outstanding handoff is kept; only the resets are trimmed.
        let fences = try_load_panel_generations(&store).unwrap();
        let handed_off = fences
            .iter()
            .filter(|entry| entry.handoff_session_id.is_some())
            .count();
        assert_eq!(handed_off, PANEL_GENERATIONS_LIMIT + 2);
        assert_eq!(fences.len() - handed_off, PANEL_GENERATIONS_LIMIT);
        assert_eq!(panel_generation(&fences, "chat-new", "claude"), Some(1));

        // After a restart the panel still knows the handoff, and Continue here resumes it.
        let found = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(found.handoff_session_id.as_deref(), Some("sid-1"));
        assert_eq!(found.handoff_number, handoff);
        let taken = take_back_panel_session(
            &store,
            write(0, SessionIdWrite::Keep, &[first], &[]),
            "sid-1",
            found.handoff_number,
        )
        .unwrap()
        .unwrap();
        assert_eq!(taken.session_id.as_deref(), Some("sid-1"));
        let found = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(found.session_id.as_deref(), Some("sid-1"));
        assert_eq!(found.handoff_session_id, None);
    }

    #[test]
    fn a_session_not_confirmed_stopped_stays_marked_while_only_its_handoff_names_it() {
        let store = Store::open_in_memory().unwrap();
        let load = || load_panel_recovery(&store).unwrap().unconfirmed;
        let key = |session_id: &str| ("claude".to_owned(), session_id.to_owned());
        let hand_off = || {
            let started = write(0, SessionIdWrite::Set("sid-1".to_owned()), &[], &[]);
            upsert_panel_session(&store, started).unwrap();
            let commit = commit_panel_handoff(&store, detach("sid-1"), "sid-1").unwrap();
            // Newer chats push the transcript out: only the fence names the session.
            evict_all(&store);
            commit.saved.handoff_number
        };
        let handoff = hand_off();
        let other_agent = ("codex".to_owned(), "sid-1".to_owned());
        let marked = HashSet::from([key("sid-1"), key("sid-unnamed"), other_agent]);
        assert!(save_unconfirmed_panel_sessions(&store, &marked));
        // Continue here can still restore it after a restart, so it is still marked.
        let named = HashSet::from([key("sid-1")]);
        assert_eq!(load(), named);

        // Taken back, the transcript names it. Once New chat clears that, nothing does.
        take_back_panel_session(
            &store,
            write(0, SessionIdWrite::Keep, &[], &[]),
            "sid-1",
            handoff,
        )
        .unwrap();
        assert_eq!(load(), named);
        reset_panel_session(&store, "chat-1", "claude", 0, None, 0).unwrap();
        assert!(load().is_empty());

        // Nor does anything once its agent is deleted.
        hand_off();
        assert_eq!(load(), named);
        let settings = AgentSettings {
            agents: Vec::new(),
            retired_agent_ids: vec!["claude".to_owned()],
            ..AgentSettings::default()
        };
        forget_deleted_panel_agents(&store, &settings).unwrap();
        assert!(load().is_empty());

        // A list that cannot be read may name them: every marker is kept.
        store.set_meta(PANEL_GENERATIONS_KEY, "{not json").unwrap();
        assert_eq!(load(), marked);
    }

    #[test]
    fn a_session_handed_off_before_the_last_one_stays_marked() {
        let store = Store::open_in_memory().unwrap();
        for session_id in ["sid-1", "sid-2"] {
            let started = write(0, SessionIdWrite::Set(session_id.to_owned()), &[], &[]);
            upsert_panel_session(&store, started).unwrap();
            commit_panel_handoff(&store, detach(session_id), session_id).unwrap();
        }
        let named = ["sid-1", "sid-2"].map(|id| ("claude".to_owned(), id.to_owned()));
        let named = HashSet::from(named);
        assert!(save_unconfirmed_panel_sessions(&store, &named));
        assert_eq!(load_panel_recovery(&store).unwrap().unconfirmed, named);
        store.set_meta(PANEL_PROCESSES_KEY, "{not json").unwrap();
        store
            .set_meta(UNCONFIRMED_PANEL_SESSIONS_KEY, "{not json")
            .unwrap();
        assert_eq!(load_panel_recovery(&store).unwrap().unconfirmed, named);
    }

    #[test]
    fn damaged_recovery_records_leave_every_saved_session_unconfirmed() {
        let sessions = || HashSet::from([("claude".to_owned(), "sid-1".to_owned())]);
        let directory = tempfile::tempdir().unwrap();
        for key in [PANEL_PROCESSES_KEY, UNCONFIRMED_PANEL_SESSIONS_KEY] {
            let path = directory.path().join(key);
            let store = Store::open(&path).unwrap();
            let started = write(0, SessionIdWrite::Set("sid-1".to_owned()), &[], &[]);
            upsert_panel_session(&store, started).unwrap();
            let recovery = load_panel_recovery(&store).unwrap();
            assert!(recovery.unconfirmed.is_empty());
            store.set_meta(key, "{not json").unwrap();
            let recovery = load_panel_recovery(&store).unwrap();
            assert_eq!(recovery.unconfirmed, sessions());
            assert!(recovery.processes.is_empty());

            // While the store cannot tell the sessions, it is not known which to leave alone.
            let database = rusqlite::Connection::open(&path).unwrap();
            for list in [PANEL_SESSIONS_KEY, PANEL_GENERATIONS_KEY] {
                let kept = store.meta(list).unwrap().unwrap_or("[]".to_owned());
                let unreadable = "REPLACE INTO meta (key, value) VALUES (?1, x'00')";
                database.execute(unreadable, [list]).unwrap();
                assert!(load_panel_recovery(&store).is_err());
                store.set_meta(list, &kept).unwrap();
            }
            let recovery = load_panel_recovery(&store).unwrap();
            assert_eq!(recovery.unconfirmed, sessions());
        }
    }

    #[test]
    fn a_late_save_does_not_bring_back_a_handoff_that_was_taken_back() {
        let store = Store::open_in_memory().unwrap();
        let started = write(0, SessionIdWrite::Set("sid-1".to_owned()), &[], &[]);
        upsert_panel_session(&store, started).unwrap();
        let handoff = commit_panel_handoff(&store, detach("sid-1"), "sid-1").unwrap();
        let taken = write(0, SessionIdWrite::Keep, &[], &[]);
        let number = handoff.saved.handoff_number;
        take_back_panel_session(&store, taken, "sid-1", number).unwrap();
        evict_all(&store);
        // A view that still shows the handoff saves its transcript again.
        let mut late = write(0, SessionIdWrite::Keep, &[], &[]);
        late.handoff = HandoffWrite::Observed("sid-1".to_owned());
        let saved = upsert_panel_session(&store, late).unwrap();
        assert_eq!(saved.handoff_session_id, None);
    }

    #[test]
    fn deleting_an_agent_drops_its_transcripts_and_handoffs_only() {
        let store = Store::open_in_memory().unwrap();
        let of = |agent_id: &str, conversation_id: &str, mut write: PanelSessionWrite| {
            write.agent_id = agent_id.to_owned();
            write.conversation_id = conversation_id.to_owned();
            write
        };
        // "claude" is in use, "gone" was deleted, and "back" was deleted but an agent has its id
        // again. Each hands a session to a terminal in two chats, and starts a New chat in a third.
        for agent_id in ["claude", "gone", "back"] {
            for conversation_id in ["chat-1", "chat-2"] {
                let session_id = format!("{agent_id}-{conversation_id}");
                let started = write(
                    0,
                    SessionIdWrite::Set(session_id.clone()),
                    &[],
                    &[turn("t1", "Q1", "A1")],
                );
                upsert_panel_session(&store, of(agent_id, conversation_id, started)).unwrap();
                let handoff = of(agent_id, conversation_id, detach(&session_id));
                commit_panel_handoff(&store, handoff, &session_id).unwrap();
            }
            reset_panel_session(&store, "chat-3", agent_id, 1, None, 0).unwrap();
        }
        // In chat-2 only the fence names the handoff.
        let mut sessions = try_load_panel_sessions(&store).unwrap();
        sessions.retain(|session| session.conversation_id != "chat-2");
        save_panel_sessions(&store, &sessions).unwrap();

        let profile = |id: &str| agents::AgentProfile {
            id: id.to_owned(),
            ..agents::AgentProfile::default()
        };
        let settings = AgentSettings {
            agents: vec![profile("claude"), profile("back")],
            retired_agent_ids: vec!["gone".to_owned(), "back".to_owned()],
            ..AgentSettings::default()
        };
        forget_deleted_panel_agents(&store, &settings).unwrap();

        for conversation_id in ["chat-1", "chat-2", "chat-3"] {
            assert_eq!(find_panel_session(&store, conversation_id, "gone"), None);
        }
        let fences = try_load_panel_generations(&store).unwrap();
        assert!(fences.iter().all(|entry| entry.agent_id != "gone"));
        // The handoffs of the agents that exist stay, also those only a fence names.
        for agent_id in ["claude", "back"] {
            for conversation_id in ["chat-1", "chat-2"] {
                let found = find_panel_session(&store, conversation_id, agent_id).unwrap();
                assert_eq!(
                    found.handoff_session_id,
                    Some(format!("{agent_id}-{conversation_id}"))
                );
                assert_eq!(found.turns.is_empty(), conversation_id == "chat-2");
            }
            assert_eq!(panel_generation(&fences, "chat-3", agent_id), Some(1));
        }
        // Once dropped, nothing changes: without deleted agents, nothing is touched.
        forget_deleted_panel_agents(&store, &settings).unwrap();
        forget_deleted_panel_agents(&store, &AgentSettings::default()).unwrap();
        assert_eq!(try_load_panel_generations(&store).unwrap(), fences);
    }

    #[test]
    fn a_save_that_ends_after_its_agent_was_deleted_stores_nothing() {
        let store = Store::open_in_memory().unwrap();
        let of = |agent_id: &str, mut write: PanelSessionWrite| {
            write.agent_id = agent_id.to_owned();
            write
        };
        let first = turn("t1", "Q1", "A1");
        let second = turn("t2", "Q2", "A2");
        for agent_id in ["claude", "gone"] {
            let started = write(
                0,
                SessionIdWrite::Set(format!("{agent_id}-sid")),
                &[],
                &[first.clone()],
            );
            upsert_panel_session(&store, of(agent_id, started)).unwrap();
        }
        // As Settings deletes "gone": the settings are stored, then the forget runs.
        let profile = |id: &str| agents::AgentProfile {
            id: id.to_owned(),
            ..agents::AgentProfile::default()
        };
        let mut settings = AgentSettings {
            agents: vec![profile("claude")],
            retired_agent_ids: vec!["gone".to_owned()],
            ..AgentSettings::default()
        };
        save_settings(&store, &settings);
        forget_deleted_panel_agents(&store, &settings).unwrap();
        let stored = (
            try_load_panel_sessions(&store).unwrap(),
            try_load_panel_generations(&store).unwrap(),
        );

        // A pane that still showed "gone" saves the turn it finished, hands its session to a
        // terminal and starts a New chat, each after the forget.
        let late = write(
            0,
            SessionIdWrite::Observed("gone-sid".to_owned()),
            &[first.clone()],
            &[second.clone()],
        );
        // The pane gets what it saved, and the terminal does not start.
        let saved = upsert_panel_session(&store, of("gone", late)).unwrap();
        assert_eq!(prompts(&saved), ["Q1", "Q2"]);
        let handoff = commit_panel_handoff(&store, of("gone", detach("gone-sid")), "gone-sid");
        assert!(handoff.is_err());
        let (cleared, _) = reset_panel_session(&store, "chat-1", "gone", 1, None, 0).unwrap();
        assert_eq!(cleared.generation, 1);
        // None of it was stored.
        assert_eq!(find_panel_session(&store, "chat-1", "gone"), None);
        assert_eq!(
            (
                try_load_panel_sessions(&store).unwrap(),
                try_load_panel_generations(&store).unwrap(),
            ),
            stored
        );

        // The agent that exists saves, hands off and starts a New chat as before.
        upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Observed("claude-sid".to_owned()),
                &[first],
                &[second.clone()],
            ),
        )
        .unwrap();
        let found = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(prompts(&found), ["Q1", "Q2"]);
        let commit = commit_panel_handoff(&store, detach("claude-sid"), "claude-sid").unwrap();
        assert!(commit.fenced && !commit.superseded);
        let found = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(found.handoff_session_id.as_deref(), Some("claude-sid"));
        reset_panel_session(&store, "chat-2", "claude", 1, None, 0).unwrap();
        let found = find_panel_session(&store, "chat-2", "claude").unwrap();
        assert_eq!(found.generation, 1);

        // An agent that has the id again stores its records.
        settings.agents.push(profile("gone"));
        save_settings(&store, &settings);
        let started = write(
            0,
            SessionIdWrite::Set("gone-sid".to_owned()),
            &[],
            &[second],
        );
        upsert_panel_session(&store, of("gone", started)).unwrap();
        let found = find_panel_session(&store, "chat-1", "gone").unwrap();
        assert_eq!(prompts(&found), ["Q2"]);
    }

    #[test]
    fn a_failed_launch_keeps_the_earlier_handoff_after_the_record_is_evicted() {
        let store = Store::open_in_memory().unwrap();
        for id in ["sid-1", "sid-2"] {
            upsert_panel_session(
                &store,
                write(0, SessionIdWrite::Set(id.to_owned()), &[], &[]),
            )
            .unwrap();
            if id == "sid-1" {
                commit_panel_handoff(&store, detach(id), id).unwrap();
            }
        }
        evict_all(&store);
        let commit = commit_panel_handoff(&store, detach("sid-2"), "sid-2").unwrap();
        assert_eq!(commit.previous_handoff_session_id.as_deref(), Some("sid-1"));
        let restored = rollback_panel_handoff(
            &store,
            write(0, SessionIdWrite::Keep, &[], &[]),
            0,
            "sid-2",
            commit.saved.handoff_number,
            commit.detached_session,
            true,
            commit.previous_handoff_session_id.as_deref(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(restored.session_id.as_deref(), Some("sid-2"));
        assert_eq!(restored.handoff_session_id.as_deref(), Some("sid-1"));
    }

    #[test]
    fn a_failed_launch_after_the_record_is_evicted_stores_the_session_again() {
        let store = Store::open_in_memory().unwrap();
        let first = turn("t1", "Q1", "A1");
        upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Set("sid-1".to_owned()),
                &[],
                &[first.clone()],
            ),
        )
        .unwrap();
        // The write the pane commits, which it keeps for the rollback.
        let mut handoff = write(
            0,
            SessionIdWrite::Detach {
                expected: "sid-1".to_owned(),
            },
            &[first],
            &[],
        );
        handoff.handoff = HandoffWrite::Set("sid-1".to_owned());
        handoff.context_sent = false;
        let commit = commit_panel_handoff(&store, handoff.clone(), "sid-1").unwrap();
        assert!(commit.fenced && commit.detached_session);
        // Newer records evicted the transcript before the launch failed: only the fence names
        // the session.
        evict_all(&store);

        // A rollback of another handoff of the session, or of another generation, takes nothing.
        let other = rollback_panel_handoff(
            &store,
            handoff.clone(),
            0,
            "sid-1",
            commit.saved.handoff_number + 1,
            true,
            true,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(other.session_id, None);
        assert_eq!(other.handoff_session_id.as_deref(), Some("sid-1"));
        let stale = rollback_panel_handoff(
            &store,
            handoff.clone(),
            1,
            "sid-1",
            commit.saved.handoff_number,
            true,
            true,
            None,
        )
        .unwrap();
        assert_eq!(stale, None);

        let restored = rollback_panel_handoff(
            &store,
            handoff.clone(),
            0,
            "sid-1",
            commit.saved.handoff_number,
            commit.detached_session,
            true,
            commit.previous_handoff_session_id.as_deref(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(restored.session_id.as_deref(), Some("sid-1"));
        assert!(restored.context_sent);
        assert_eq!(restored.handoff_session_id, None);

        // A restart resumes the session with its transcript, and the fence no longer holds it.
        let found = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(found.session_id.as_deref(), Some("sid-1"));
        assert_eq!(found.handoff_session_id, None);
        assert_eq!(prompts(&found), ["Q1"]);
        let generations = try_load_panel_generations(&store).unwrap();
        assert_eq!(
            panel_fence(&generations, "chat-1", "claude").map(|fence| fence.handoff_session_id),
            Some(None)
        );

        // A rollback that does not restore the session (its commit had not detached it) only
        // clears the marker: no record is stored.
        let commit = commit_panel_handoff(&store, handoff.clone(), "sid-1").unwrap();
        evict_all(&store);
        rollback_panel_handoff(
            &store,
            handoff,
            0,
            "sid-1",
            commit.saved.handoff_number,
            false,
            true,
            None,
        )
        .unwrap();
        let found = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(found.session_id, None);
        assert_eq!(found.handoff_session_id, None);
        assert_eq!(found.revision, 0);
    }

    #[test]
    fn a_session_handed_to_a_terminal_stays_fenced_after_its_record_is_evicted() {
        let store = Store::open_in_memory().unwrap();
        upsert_panel_session(
            &store,
            write(0, SessionIdWrite::Set("sid-1".to_owned()), &[], &[]),
        )
        .unwrap();
        let mut handoff = write(
            0,
            SessionIdWrite::Detach {
                expected: "sid-1".to_owned(),
            },
            &[],
            &[],
        );
        handoff.handoff = HandoffWrite::Set("sid-1".to_owned());
        let commit = commit_panel_handoff(&store, handoff, "sid-1").unwrap();
        assert!(commit.fenced);
        evict_all(&store);

        // A fresh view learns the marker without the record.
        let found = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(found.handoff_session_id.as_deref(), Some("sid-1"));

        // A pop-out that never heard of the handoff still runs the session and saves it.
        let saved = upsert_panel_session(
            &store,
            write(
                0,
                SessionIdWrite::Set("sid-1".to_owned()),
                &[],
                &[turn("t2", "Q2", "A2")],
            ),
        )
        .unwrap();
        assert_eq!(saved.session_id, None);
        assert_eq!(saved.handoff_session_id.as_deref(), Some("sid-1"));
        assert_eq!(prompts(&saved), ["Q2"]);

        // Rolling the handoff back clears the marker from the fence too, and stores the session
        // again: nothing else would name it after a restart.
        evict_all(&store);
        let handoff = commit.saved.handoff_number;
        rollback_panel_handoff(
            &store,
            write(0, SessionIdWrite::Keep, &[], &[]),
            0,
            "sid-1",
            handoff,
            true,
            false,
            None,
        )
        .unwrap();
        let found = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(found.handoff_session_id, None);
        assert_eq!(found.session_id.as_deref(), Some("sid-1"));
        let again = upsert_panel_session(
            &store,
            write(0, SessionIdWrite::Set("sid-1".to_owned()), &[], &[]),
        )
        .unwrap();
        assert_eq!(again.session_id.as_deref(), Some("sid-1"));
    }

    #[test]
    fn a_handoff_of_a_session_another_view_replaced_writes_nothing() {
        let store = Store::open_in_memory().unwrap();
        upsert_panel_session(
            &store,
            write(0, SessionIdWrite::Set("sid-new".to_owned()), &[], &[]),
        )
        .unwrap();
        let mut detach = write(
            0,
            SessionIdWrite::Detach {
                expected: "sid-old".to_owned(),
            },
            &[],
            &[],
        );
        detach.handoff = HandoffWrite::Set("sid-old".to_owned());
        let commit = commit_panel_handoff(&store, detach, "sid-old").unwrap();
        assert!(commit.superseded && !commit.fenced);
        let stored = find_panel_session(&store, "chat-1", "claude").unwrap();
        assert_eq!(stored.session_id.as_deref(), Some("sid-new"));
        assert_eq!(stored.handoff_session_id, None);
    }

    #[test]
    fn clearing_handoff_fence_allows_rolling_back_failed_terminal_launch() {
        let store = Store::open_in_memory().unwrap();
        upsert_panel_session(
            &store,
            write(0, SessionIdWrite::Set("sid-1".to_owned()), &[], &[]),
        )
        .unwrap();
        let mut detach = write(
            0,
            SessionIdWrite::Detach {
                expected: "sid-1".to_owned(),
            },
            &[],
            &[],
        );
        detach.handoff = HandoffWrite::Set("sid-1".to_owned());
        let detached = upsert_panel_session(&store, detach).unwrap();
        assert_eq!(detached.session_id, None);
        assert_eq!(detached.handoff_session_id.as_deref(), Some("sid-1"));

        let mut rollback = write(0, SessionIdWrite::Set("sid-1".to_owned()), &[], &[]);
        rollback.handoff = HandoffWrite::Clear {
            expected: "sid-1".to_owned(),
        };
        let restored = upsert_panel_session(&store, rollback).unwrap();
        assert_eq!(restored.session_id.as_deref(), Some("sid-1"));
        assert_eq!(restored.handoff_session_id, None);
    }

    #[test]
    fn stale_generation_write_cannot_replace_a_newer_destination_record() {
        let store = Store::open_in_memory().unwrap();
        // Pane B runs New chat (generation 7) and saves an API answer for the new destination.
        reset_panel_session(&store, "chat-1", "claude", 7, None, 0).unwrap();
        let mut api_write = write(
            7,
            SessionIdWrite::Keep,
            &[],
            &[turn("t-api", "API Q", "API A")],
        );
        api_write.destination = Some("openai:https://api.example/v1".to_owned());
        upsert_panel_session(&store, api_write).unwrap();

        // Pane A's stale CLI save (generation 0, destination None) arrives late.
        let stale_cli = write(
            0,
            SessionIdWrite::Set("sid-old".to_owned()),
            &[],
            &[turn("t-old", "CLI Q", "CLI A")],
        );
        let result = upsert_panel_session(&store, stale_cli).unwrap();
        assert_eq!(result.generation, 7);
        assert_eq!(
            result.destination.as_deref(),
            Some("openai:https://api.example/v1")
        );
        assert_eq!(result.session_id, None);
        assert_eq!(prompts(&result), ["API Q"]);
    }

    #[test]
    fn conditional_handoff_rollback_preserves_other_panes_sessions_and_resets() {
        let store = Store::open_in_memory().unwrap();

        // Case 1: Pane A tries to hand off S while SQLite already holds T from Pane B.
        upsert_panel_session(
            &store,
            write(0, SessionIdWrite::Set("sid-T".to_owned()), &[], &[]),
        )
        .unwrap();
        let mut detach_s = write(
            0,
            SessionIdWrite::Detach {
                expected: "sid-S".to_owned(),
            },
            &[],
            &[],
        );
        detach_s.handoff = HandoffWrite::Set("sid-S".to_owned());
        // The store refuses the handoff of a session another pane replaced: nothing is fenced.
        let commit_t = commit_panel_handoff(&store, detach_s, "sid-S").unwrap();
        assert!(commit_t.superseded);
        assert!(!commit_t.fenced);
        assert!(!commit_t.detached_session);
        assert_eq!(commit_t.saved.session_id.as_deref(), Some("sid-T"));

        let after_rollback = rollback_panel_handoff(
            &store,
            write(0, SessionIdWrite::Keep, &[], &[]),
            commit_t.saved.generation,
            "sid-S",
            commit_t.saved.handoff_number,
            commit_t.detached_session,
            true,
            commit_t.previous_handoff_session_id.as_deref(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(after_rollback.session_id.as_deref(), Some("sid-T"));
        assert_eq!(after_rollback.handoff_session_id, None);

        // Case 2: Normal detach of T followed by rollback restores T when still None.
        let mut detach_t = write(
            0,
            SessionIdWrite::Detach {
                expected: "sid-T".to_owned(),
            },
            &[],
            &[],
        );
        detach_t.handoff = HandoffWrite::Set("sid-T".to_owned());
        let commit_real = commit_panel_handoff(&store, detach_t, "sid-T").unwrap();
        assert!(commit_real.fenced);
        assert!(commit_real.detached_session);
        assert_eq!(commit_real.saved.session_id, None);

        let restored = rollback_panel_handoff(
            &store,
            write(0, SessionIdWrite::Keep, &[], &[]),
            commit_real.saved.generation,
            "sid-T",
            commit_real.saved.handoff_number,
            commit_real.detached_session,
            true,
            commit_real.previous_handoff_session_id.as_deref(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(restored.session_id.as_deref(), Some("sid-T"));
        assert!(restored.context_sent);
        assert_eq!(restored.handoff_session_id, None);

        // Case 2b: Sequential handoff (S handed off, then T2 started and its handoff rolled back)
        // restores T2 as session_id AND preserves S as the prior handoff marker.
        let mut handoff_s = write(
            0,
            SessionIdWrite::Detach {
                expected: "sid-T".to_owned(),
            },
            &[],
            &[],
        );
        handoff_s.handoff = HandoffWrite::Set("sid-S-prev".to_owned());
        upsert_panel_session(&store, handoff_s).unwrap();
        upsert_panel_session(
            &store,
            write(0, SessionIdWrite::Set("sid-T2".to_owned()), &[], &[]),
        )
        .unwrap();
        let mut detach_t2 = write(
            0,
            SessionIdWrite::Detach {
                expected: "sid-T2".to_owned(),
            },
            &[],
            &[],
        );
        detach_t2.handoff = HandoffWrite::Set("sid-T2".to_owned());
        let commit_t2 = commit_panel_handoff(&store, detach_t2, "sid-T2").unwrap();
        assert_eq!(
            commit_t2.previous_handoff_session_id.as_deref(),
            Some("sid-S-prev")
        );
        let restored_t2 = rollback_panel_handoff(
            &store,
            write(0, SessionIdWrite::Keep, &[], &[]),
            0,
            "sid-T2",
            commit_t2.saved.handoff_number,
            commit_t2.detached_session,
            true,
            commit_t2.previous_handoff_session_id.as_deref(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(restored_t2.session_id.as_deref(), Some("sid-T2"));
        assert_eq!(
            restored_t2.handoff_session_id.as_deref(),
            Some("sid-S-prev")
        );

        // Case 3: If another pane saves U or New chat bumps generation before rollback runs,
        // rollback neither overwrites U nor undoes New chat.
        let mut detach_again = write(
            0,
            SessionIdWrite::Detach {
                expected: "sid-T2".to_owned(),
            },
            &[],
            &[],
        );
        detach_again.handoff = HandoffWrite::Set("sid-T2".to_owned());
        let commit_again = commit_panel_handoff(&store, detach_again, "sid-T2").unwrap();
        assert!(commit_again.detached_session);
        upsert_panel_session(
            &store,
            write(0, SessionIdWrite::Set("sid-U".to_owned()), &[], &[]),
        )
        .unwrap();
        let again = commit_again.saved.handoff_number;
        let kept_u = rollback_panel_handoff(
            &store,
            write(0, SessionIdWrite::Keep, &[], &[]),
            0,
            "sid-T2",
            again,
            true,
            true,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(kept_u.session_id.as_deref(), Some("sid-U"));
        assert_eq!(kept_u.handoff_session_id, None);

        // Case 4: New chat advances generation: rollback is a complete no-op.
        reset_panel_session(&store, "chat-1", "claude", 9, None, 0).unwrap();
        let kept_reset = rollback_panel_handoff(
            &store,
            write(0, SessionIdWrite::Keep, &[], &[]),
            0,
            "sid-T2",
            again,
            true,
            true,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(kept_reset.generation, 9);
        assert_eq!(kept_reset.session_id, None);

        // Case 5: Evicted transcript with a matching reset fence (generation 9) still marks
        // `detached_session = true` so a failed launch restores the session, while a mismatched
        // fence keeps `detached_session = false`.
        store.set_meta(PANEL_SESSIONS_KEY, "[]").unwrap();
        let mut detach_evicted = write(
            9,
            SessionIdWrite::Detach {
                expected: "sid-evicted".to_owned(),
            },
            &[],
            &[],
        );
        detach_evicted.handoff = HandoffWrite::Set("sid-evicted".to_owned());
        let commit_evicted = commit_panel_handoff(&store, detach_evicted, "sid-evicted").unwrap();
        assert!(commit_evicted.fenced);
        assert!(commit_evicted.detached_session);
        let restored_evicted = rollback_panel_handoff(
            &store,
            write(9, SessionIdWrite::Keep, &[], &[]),
            9,
            "sid-evicted",
            commit_evicted.saved.handoff_number,
            commit_evicted.detached_session,
            true,
            commit_evicted.previous_handoff_session_id.as_deref(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(restored_evicted.session_id.as_deref(), Some("sid-evicted"));
        assert_eq!(restored_evicted.handoff_session_id, None);
    }

    #[test]
    fn stale_destination_version_cannot_replace_a_newer_destination_record() {
        let store = Store::open_in_memory().unwrap();
        // Initial save at destination X (version 0).
        let mut x_initial = write(0, SessionIdWrite::Keep, &[], &[turn("t1", "X1", "A1")]);
        x_initial.destination = Some("openai:https://x.example/v1".to_owned());
        let saved_x = upsert_panel_session(&store, x_initial).unwrap();
        assert_eq!(saved_x.destination_version, 0);

        // User switches endpoint to Y: Pane B saves for Y (bumps version to 1).
        let mut y_write = write(0, SessionIdWrite::Keep, &[], &[turn("t2", "Y1", "B1")]);
        y_write.destination = Some("openai:https://y.example/v1".to_owned());
        y_write.destination_version = 1;
        let saved_y = upsert_panel_session(&store, y_write).unwrap();
        assert_eq!(saved_y.destination_version, 1);
        assert_eq!(prompts(&saved_y), ["Y1"]);

        // Pane A's stale queued save for X (same generation 0, older version 0) arrives late and
        // must NOT replace Y's saved record.
        let mut stale_x = write(0, SessionIdWrite::Keep, &[], &[turn("t3", "X2", "A2")]);
        stale_x.destination = Some("openai:https://x.example/v1".to_owned());
        stale_x.destination_version = 0;
        let after_stale = upsert_panel_session(&store, stale_x).unwrap();
        assert_eq!(
            after_stale.destination.as_deref(),
            Some("openai:https://y.example/v1")
        );
        assert_eq!(after_stale.destination_version, 1);
        assert_eq!(prompts(&after_stale), ["Y1"]);

        // Back to X (version 2): a new transcript. A save and a handoff queued in the first X
        // period name X too, but an older version, and change nothing.
        let mut x_again = write(0, SessionIdWrite::Keep, &[], &[turn("t4", "X3", "A3")]);
        x_again.destination = Some("openai:https://x.example/v1".to_owned());
        x_again.destination_version = 2;
        let saved_again = upsert_panel_session(&store, x_again).unwrap();
        assert_eq!(saved_again.destination_version, 2);
        assert_eq!(prompts(&saved_again), ["X3"]);
        let mut late_save = write(
            0,
            SessionIdWrite::Keep,
            &[],
            &[turn("t5", "X-old", "A-old")],
        );
        late_save.destination = Some("openai:https://x.example/v1".to_owned());
        late_save.destination_version = 0;
        let after_save = upsert_panel_session(&store, late_save).unwrap();
        assert_eq!(prompts(&after_save), ["X3"]);
        let mut late_handoff = write(0, SessionIdWrite::Keep, &[], &[]);
        late_handoff.destination = Some("openai:https://x.example/v1".to_owned());
        late_handoff.destination_version = 0;
        late_handoff.handoff = HandoffWrite::Set("old-session".to_owned());
        let after_handoff = upsert_panel_session(&store, late_handoff).unwrap();
        assert_eq!(after_handoff.handoff_session_id, None);
        assert_eq!(after_handoff.destination_version, 2);
        // The current version still saves.
        let mut current = write(0, SessionIdWrite::Keep, &[], &[turn("t6", "X4", "A4")]);
        current.destination = Some("openai:https://x.example/v1".to_owned());
        current.destination_version = 2;
        let after_current = upsert_panel_session(&store, current).unwrap();
        assert_eq!(prompts(&after_current), ["X3", "X4"]);
    }
}
