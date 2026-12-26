use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::agents::errors::localize_agent_message;
use crate::agents::store::{
    HandoffWrite, PanelCutShort, PanelProcesses, PanelSessionWrite, PanelTurnWrite,
    SavedPanelSession, SavedPanelTurn, SessionIdWrite, commit_panel_handoff, find_panel_session,
    forget_deleted_panel_agents, load_panel_recovery, load_panel_session, reset_panel_session,
    rollback_panel_handoff, save_panel_processes, save_unconfirmed_panel_sessions,
    take_back_panel_session, try_find_panel_session, upsert_panel_session,
};
use chrono::Utc;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Selectable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::ConversationView;
use crate::agents::message_context;
use crate::agents::settings_controls::{Choice, MenuEntry};
use crate::i18n::{tr, tr_with};
use crate::render::{Block, layout_card_blocks, render_blocks};
use crate::runtime;
use crate::theme;
use crate::views::scroll_edge::with_top_edge;
use crate::views::widgets::icon;

pub const AGENTS_PANE_TAG: &str = "shell/islands/agents-chat";
pub const AGENTS_CHAT_BUTTON_TAG: &str = "chat-header-agents";
const AGENTS_SCROLL_DIVIDER: &str = "shell/islands/agents-chat/divider-scroll";
const GREETING: &str = "conversation.agents.greeting";
const RECOVERING_KEY: &str = "conversation.agents.recovering";
const SUGGESTIONS: [&str; 3] = [
    "conversation.agents.suggest_summary",
    "conversation.agents.suggest_open",
    "conversation.agents.suggest_decisions",
];
const LOGO_BUTTON: f32 = 18.;
const LOGO_TITLE: f32 = 20.;
const INPUT_MIN_HEIGHT: f32 = 72.;
const INPUT_RADIUS: f32 = 12.;
const CHIP_RADIUS: f32 = 8.;
const PANE_WIDTH: f32 = 400.;
const ISLAND_RADIUS: f32 = 10.;
const PANE_PADDING: f32 = 16.;
const HEADER_HEIGHT: f32 = 48.;
const BUTTON_SIZE: f32 = 32.;
const BUBBLE_RADIUS: f32 = 8.;
const AT_BOTTOM_SLACK: f32 = 24.;
const MODEL_MENU_MAX_HEIGHT: f32 = 320.;
const ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);
/// Hard upper bound after sending a graceful interrupt (either via Stop or `ANSWER_TIMEOUT`)
/// before force-shutting down a wedged transport and settling the pane.
const INTERRUPT_FALLBACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
/// How long a shut-down session may take to finish its own teardown before its task is aborted.
/// The orderly teardown (interrupt grace, process-tree kill, then the WSL stop helper) is bounded
/// at about 32 seconds, so the abort is a last resort that only a stuck actor reaches. Nothing
/// reuses the native session sooner.
const RETIRE_GRACE: std::time::Duration = std::time::Duration::from_secs(45);

const CHAT_UNREAD_KEY: &str = "conversation.agents.chat_unread";
const HANDOFF_IN_PROGRESS_KEY: &str = "conversation.agents.handoff_in_progress";
const RESET_IN_PROGRESS_KEY: &str = "conversation.agents.reset_in_progress";
const STOP_UNCONFIRMED_KEY: &str = "conversation.agents.stop_unconfirmed";
const SESSION_BUSY_ELSEWHERE_KEY: &str = "conversation.agents.session_busy_elsewhere";
const SESSION_ALREADY_HANDED_OFF_KEY: &str = "conversation.agents.session_already_handed_off";
const SESSION_REPLACED_ELSEWHERE_KEY: &str = "conversation.agents.session_replaced_elsewhere";

/// Whether the panel hands the read-only Teams MCP endpoint to this agent. An API agent calls the
/// tools from inside the app, so the token never leaves it. A CLI agent's own process gets the
/// token only when its profile opted in: an MCP config flag, or ACP output chosen in Settings,
/// whose sessions are opened with the MCP servers the app names. A command that is merely
/// recognized as Codex or ACP (`codex`, `agy`) does not count.
fn panel_gets_mcp(profile: &agents::AgentProfile) -> bool {
    profile.is_chat()
        || !profile.mcp_config_flag.trim().is_empty()
        || profile.output == agents::OutputFormat::Acp
}

/// A failed handoff rollback queued for safe conditional retry on reopen or next action.
#[derive(Clone, Debug)]
struct PendingHandoffRollback {
    generation: u64,
    session_id: String,
    /// The `handoff_number` the commit stored: a later handoff of the session is not undone.
    handoff_number: u64,
    restore_session: bool,
    restore_context_sent: bool,
    previous_handoff_session_id: Option<String>,
    /// What the commit stored, stored again with the session if only the fence still names it.
    transcript: PanelSessionWrite,
}

/// Native panel sessions, keyed by `(agent id, session id)` and shared by the main window and
/// every pop-out (all panes of one app run).
#[derive(Default)]
struct PanelSessionRegistry {
    /// Cleared by New chat: no pane resumes them again. Each holds the tokens of the New chats
    /// that cleared it, so a failed reset withdraws only its own claim, not another pane's.
    retired: HashMap<(String, String), HashSet<u64>>,
    /// Handed to a terminal: no pane runs them any more.
    handed_off: HashSet<(String, String)>,
    /// Being handed to a terminal right now (the old processes are stopping). No pane starts a
    /// turn on them meanwhile; the entry goes when the handoff succeeds or is abandoned.
    handing_off: HashSet<(String, String)>,
    /// Their process could not be confirmed stopped: not even a terminal opens them, nor does the
    /// app after a restart (see [`Self::record_unconfirmed`]).
    unconfirmed: HashSet<(String, String)>,
    /// The processes of each live actor, by [`LivePanelSession::actor`], for the next start of the
    /// app: this one may end (or crash) before it stopped them.
    actors: HashMap<String, PanelProcesses>,
    /// What an earlier start of the app left behind, while it is being stopped. No pane asks on
    /// these sessions meanwhile, but they are not lost.
    recovering: HashMap<String, PanelProcesses>,
    /// What an earlier start left behind and could not be stopped, while its sessions could not
    /// be saved as unconfirmed either. It stays among the saved processes: the next start has
    /// to know of them one way or the other.
    left_unmarked: HashMap<String, PanelProcesses>,
    /// `unconfirmed` holds something its last save did not store.
    unconfirmed_unsaved: bool,
    /// The last save of the actors' processes failed: some store holds older ones. The next
    /// [`Self::note_actor`] or [`Self::harvest`] saves them again.
    processes_unsaved: bool,
    /// Every store a pane of this run used. Each org keeps its own, and `unconfirmed` is saved
    /// to all of them.
    stores: Vec<Arc<store::Store>>,
    /// Stores a pane of this run uses that could not tell yet what an earlier start of the app
    /// left ([`Self::follow_store`]). Nothing is saved over that.
    unread_stores: Vec<Arc<store::Store>>,
    /// The store of the org each actor of `actors`, `recovering` and `left_unmarked` runs for:
    /// its processes are kept there, where the next start of that org looks.
    homes: HashMap<String, Arc<store::Store>>,
    /// The sessions each live actor of any pane ran, one entry each: a resumed session may go on
    /// under another id, and the actor counts as holding the first one too. A handoff can stop
    /// every process that holds the session.
    live: Vec<(String, String, agents::PanelInterruptHandle)>,
    /// Native sessions currently executing an in-flight turn, mapped to `(owning pane, turn token)`
    /// so a sibling window cannot drive the same session concurrently and a stale turn finishing
    /// cannot release a newer turn's reservation on the same pane.
    active_turns: HashMap<(String, String), (EntityId, u64)>,
    /// What the panes of each org share about its chats, by the org's store. Orgs name some chats
    /// alike: each has its own notes (`48:notes`).
    chats: Vec<(Arc<store::Store>, PanelChats)>,
}

impl Global for PanelSessionRegistry {}

/// What the panes of one org share about its chats.
#[derive(Default)]
struct PanelChats {
    /// The generation of the New chat the store took last for each `(chat id, agent id)` in this
    /// run. A pane that still shows another drops the cleared transcript and session before it
    /// asks or saves. A reset that is not stored yet is not published: a pane does not drop its
    /// history for a reset that may still fail (other panes do not ask meanwhile).
    generations: HashMap<(String, String), u64>,
    /// The New chats of each `(chat id, agent id)` in this run, which `generations` follows.
    resets: HashMap<(String, String), ResetState>,
    /// The session each chat last ran, by `(chat id, agent id, generation)`, from the moment its
    /// answer ends. A sibling pane that asks before the store holds it continues it too.
    started: HashMap<(String, String, u64), StartedSession>,
    /// Failed handoff rollbacks keyed by `(chat id, agent id)` so reopening the chat or retrying
    /// can conditionally clear the stale fence without overwriting any newer session.
    pending_handoff_rollbacks: HashMap<(String, String), PendingHandoffRollback>,
    /// Recently rolled-back handoffs keyed by `(chat id, agent id)` -> `(generation, session_id)`
    /// so sibling panes that loaded the temporary detach refresh their session before asking.
    rolled_back_handoffs: HashMap<(String, String), (u64, String)>,
    /// The address the agent of a `(chat id, agent id)` was last seen with there, and its
    /// version: one more for every edit of the address, however many panes see the edit. A save from before an edit names an older
    /// version and is not taken (see `merge_panel_session`).
    destination_versions: HashMap<(String, String), (Option<String>, u64)>,
}

#[derive(Clone)]
struct StartedSession {
    session_id: String,
    destination: Option<String>,
    context_sent: bool,
}

/// The New chats of one `(chat id, agent id)` in this run of the app.
#[derive(Default)]
struct ResetState {
    /// Not stored yet, in the order they were clicked: each token and the pane that runs it.
    /// Other panes do not ask meanwhile, or a reset would erase their answer.
    pending: Vec<(u64, EntityId)>,
    /// The generation of the reset the store took last, and its place in the store's order.
    stored: Option<(u64, u64)>,
    /// One for each store write of a New chat, closed once that write ended, stored or failed.
    writes: ResetWrites,
    /// The resets that failed: each token and the generation its pane had before. That can be the
    /// token of another one that fails too, which the store never held.
    failed: HashMap<u64, u64>,
}

/// Lets the registry remember in `store`, and stops what an earlier start of the app left running
/// there.
pub(super) fn follow_panel_store(store: &Arc<store::Store>, cx: &mut App) {
    let registry = cx.default_global::<PanelSessionRegistry>();
    let first = !registry
        .stores
        .iter()
        .any(|known| Arc::ptr_eq(known, store));
    let left = registry.follow_store(store);
    // Deleting an agent drops its transcripts and handoffs from the home org's store at once. What
    // another org's store, or an earlier start of the app, kept of deleted agents goes now.
    if first && let Some(runs) = crate::agents::runs_handle(cx) {
        let settings = runs.read(cx).settings().clone();
        let store = Arc::clone(store);
        cx.background_executor()
            .spawn(async move {
                let _ = forget_deleted_panel_agents(&store, &settings);
            })
            .detach();
    }
    for (actor, left) in left {
        cx.spawn(async move |cx| {
            let mut confirmed = true;
            for process in &left.processes {
                confirmed &= crate::agents::kills::execute(process.stop()).await.is_ok();
            }
            cx.update(|cx| {
                cx.default_global::<PanelSessionRegistry>()
                    .recovered(&actor, confirmed);
            });
        })
        .detach();
    }
}

impl PanelSessionRegistry {
    fn key(agent_id: &str, session_id: &str) -> (String, String) {
        (agent_id.to_owned(), session_id.to_owned())
    }

    /// What the panes of the org that keeps `store` share about its chats, when they do.
    fn chats(&self, store: &Arc<store::Store>) -> Option<&PanelChats> {
        self.chats
            .iter()
            .find(|(known, _)| Arc::ptr_eq(known, store))
            .map(|(_, chats)| chats)
    }

    fn chats_mut(&mut self, store: &Arc<store::Store>) -> &mut PanelChats {
        let known = self
            .chats
            .iter()
            .position(|(known, _)| Arc::ptr_eq(known, store));
        let index = known.unwrap_or_else(|| {
            self.chats.push((Arc::clone(store), PanelChats::default()));
            self.chats.len() - 1
        });
        &mut self.chats[index].1
    }

    /// No pane may resume the session.
    fn is_retired(&self, agent_id: &str, session_id: &str) -> bool {
        let key = Self::key(agent_id, session_id);
        self.retired.contains_key(&key) || self.must_stop(agent_id, session_id)
    }

    /// A process that runs the session must stop: a terminal owns it, or may soon.
    fn must_stop(&self, agent_id: &str, session_id: &str) -> bool {
        let key = Self::key(agent_id, session_id);
        self.handed_off.contains(&key)
            || self.handing_off.contains(&key)
            || self.unconfirmed.contains(&key)
    }

    /// Keeps the lasting part of the actors of `store`'s org there from now on, together with what
    /// an earlier start of the app left there. Returns the processes of that one, which must be
    /// stopped. A store that cannot tell what was left is asked again the next time.
    fn follow_store(&mut self, store: &Arc<store::Store>) -> HashMap<String, PanelProcesses> {
        if self.stores.iter().any(|known| Arc::ptr_eq(known, store)) {
            return HashMap::new();
        }
        let unread = self
            .unread_stores
            .iter()
            .position(|known| Arc::ptr_eq(known, store));
        let recovery = match load_panel_recovery(store) {
            Ok(recovery) => recovery,
            Err(error) => {
                if unread.is_none() {
                    log::warn!("agents: what the panel left running could not be read: {error}");
                    self.unread_stores.push(Arc::clone(store));
                }
                return HashMap::new();
            }
        };
        self.stores.push(Arc::clone(store));
        if let Some(index) = unread {
            self.unread_stores.remove(index);
            // What this run has to remember there was not saved yet.
            self.processes_unsaved = true;
            self.unconfirmed_unsaved = true;
        }
        self.record_unconfirmed(recovery.unconfirmed);
        let mut left = recovery.processes;
        left.retain(|actor, _| !self.actors.contains_key(actor));
        for actor in left.keys() {
            self.homes.insert(actor.clone(), Arc::clone(store));
        }
        self.recovering.extend(left.clone());
        left
    }

    /// `actor` runs for a pane of the org that keeps `store`.
    fn set_home(&mut self, actor: &str, store: &Arc<store::Store>) {
        self.homes.insert(actor.to_owned(), Arc::clone(store));
    }

    fn home_of(&self, actor: &str) -> Option<&Arc<store::Store>> {
        self.homes.get(actor).or_else(|| self.stores.first())
    }

    fn forget_home(&mut self, actor: &str) {
        if !self.actors.contains_key(actor)
            && !self.recovering.contains_key(actor)
            && !self.left_unmarked.contains_key(actor)
        {
            self.homes.remove(actor);
        }
    }

    /// The processes `actor` left behind were stopped, or (`confirmed` is false) may still run.
    fn recovered(&mut self, actor: &str, confirmed: bool) {
        let Some(left) = self.recovering.remove(actor) else {
            return;
        };
        if !confirmed {
            let saved = self.record_unconfirmed(
                left.session_ids
                    .iter()
                    .map(|session| Self::key(&left.agent_id, session)),
            );
            if !saved {
                self.left_unmarked.insert(actor.to_owned(), left);
            }
        }
        self.save_processes();
        self.forget_home(actor);
    }

    /// A session of the org that keeps `store` waits for what an earlier start of the app left.
    fn is_recovering(&self, store: &Arc<store::Store>, agent_id: &str, session_id: &str) -> bool {
        let names = |known: &PanelProcesses| {
            known.agent_id == agent_id && known.session_ids.iter().any(|known| known == session_id)
        };
        self.recovering.values().any(names)
            // One of this run is not what the store cannot tell of.
            || self.unread_stores.iter().any(|unread| Arc::ptr_eq(unread, store))
                && !self.actors.values().any(names)
    }

    /// Changes what is known of a live actor, and saves it when that matters after a crash: while a
    /// process runs, also before its agent has named the session.
    fn note_actor(&mut self, actor: &str, change: impl FnOnce(&mut PanelProcesses)) {
        let lasting = |known: &PanelProcesses| (!known.processes.is_empty()).then(|| known.clone());
        let known = self.actors.entry(actor.to_owned()).or_default();
        let before = lasting(known);
        change(known);
        if lasting(known) != before || self.processes_unsaved {
            self.save_processes();
        }
    }

    fn note_actor_session(&mut self, actor: &str, session_id: &str) {
        self.note_actor(actor, |known| {
            if !known
                .session_ids
                .iter()
                .any(|session| session == session_id)
            {
                known.session_ids.push(session_id.to_owned());
            }
        });
    }

    fn save_processes(&mut self) {
        let mut saved = true;
        for store in &self.stores {
            let lasting = self
                .actors
                .iter()
                .chain(&self.recovering)
                .chain(&self.left_unmarked)
                .filter(|(actor, known)| {
                    !known.processes.is_empty()
                        && self
                            .home_of(actor)
                            .is_some_and(|home| Arc::ptr_eq(home, store))
                })
                .collect();
            saved &= save_panel_processes(store, &lasting);
        }
        self.processes_unsaved = !saved;
    }

    /// Returns whether all of `unconfirmed` is saved now. Without a store there is nothing to
    /// save it to, and nothing a later start could read.
    fn record_unconfirmed(&mut self, found: impl IntoIterator<Item = (String, String)>) -> bool {
        let known = self.unconfirmed.len();
        self.unconfirmed.extend(found);
        if (self.unconfirmed.len() != known || self.unconfirmed_unsaved) && !self.stores.is_empty()
        {
            // Each store keeps only the sessions it has transcripts of when it is read again.
            let mut saved = true;
            for store in &self.stores {
                saved &= save_unconfirmed_panel_sessions(store, &self.unconfirmed);
            }
            self.unconfirmed_unsaved = !saved;
        }
        !self.unconfirmed_unsaved
    }

    /// Records the sessions the registered actors could not confirm stopped, and drops the actors
    /// that have finished. Also saves the processes again when their last save failed.
    fn harvest(&mut self) {
        let mut found = Vec::new();
        self.live.retain(|(agent, session, handle)| {
            let closed = handle.is_closed();
            for session in unconfirmed_of(Some(session), handle) {
                found.push((agent.clone(), session));
            }
            !closed
        });
        self.record_unconfirmed(found);
        if self.processes_unsaved {
            self.save_processes();
        }
    }

    fn register_live(
        &mut self,
        agent_id: &str,
        session_id: &str,
        handle: agents::PanelInterruptHandle,
    ) {
        let known = self.live.iter().any(|(agent, session, known)| {
            agent == agent_id && session == session_id && known.same_session(&handle)
        });
        if !known {
            self.live
                .push((agent_id.to_owned(), session_id.to_owned(), handle));
        }
    }

    /// Actors that ran the session and are going away (or are gone and not harvested yet), other
    /// than `own`. Only the tests read it: panes go through `claim_other_handles`, which also
    /// retires idle siblings.
    #[cfg(test)]
    fn retiring_elsewhere(
        &self,
        agent_id: &str,
        session_id: &str,
        own: &agents::PanelInterruptHandle,
    ) -> Vec<agents::PanelInterruptHandle> {
        self.live_handles(agent_id, session_id)
            .into_iter()
            .filter(|handle| {
                (handle.is_shutting_down() || handle.is_closed()) && !handle.same_session(own)
            })
            .collect()
    }

    /// Claims exclusive ownership of `(agent_id, session_id)` for `own`: returns every other
    /// live/retiring actor running that session and immediately signals shutdown on any idle
    /// sibling actor so at most one process ever drives the native session across windows.
    fn claim_other_handles(
        &self,
        agent_id: &str,
        session_id: &str,
        own: &agents::PanelInterruptHandle,
    ) -> Vec<agents::PanelInterruptHandle> {
        let others: Vec<agents::PanelInterruptHandle> = self
            .live_handles(agent_id, session_id)
            .into_iter()
            .filter(|handle| !handle.same_session(own))
            .collect();
        for handle in &others {
            if !handle.is_shutting_down() && !handle.is_closed() {
                retire_in_background(handle);
            }
        }
        others
    }

    /// Whether an actor that holds the session answers a question of another pane, on whatever id
    /// its session goes by now.
    fn answers_elsewhere(&self, agent_id: &str, session_id: &str, pane: EntityId) -> bool {
        self.live_handles(agent_id, session_id)
            .iter()
            .filter(|holder| !holder.is_shutting_down() && !holder.is_closed())
            .any(|holder| {
                self.live
                    .iter()
                    .filter(|(_, _, handle)| handle.same_session(holder))
                    .filter_map(|(agent, session, _)| {
                        self.active_turns.get(&Self::key(agent, session))
                    })
                    .any(|(owner, _)| *owner != pane)
            })
    }

    /// The `active_turns` key of a question starting the first native session of a chat's
    /// generation in the org that keeps `store` (no session id exists yet). Session ids never
    /// contain NUL.
    fn start_key(
        store: &Arc<store::Store>,
        chat_id: &str,
        agent_id: &str,
        generation: u64,
    ) -> (String, String) {
        let org = Arc::as_ptr(store);
        (
            agent_id.to_owned(),
            format!("\u{0}start\u{0}{org:p}\u{0}{chat_id}\u{0}{generation}"),
        )
    }

    fn release_active_turn(&mut self, pane: EntityId, turn_token: u64) {
        self.active_turns
            .retain(|_, owner| *owner != (pane, turn_token));
    }

    fn release_pane_active_turns(&mut self, pane: EntityId) {
        self.active_turns.retain(|_, (owner, _)| *owner != pane);
    }

    fn live_handles(&self, agent_id: &str, session_id: &str) -> Vec<agents::PanelInterruptHandle> {
        self.live
            .iter()
            // Closed ones too: one may have closed since the last harvest, and its stop result
            // must still be read. Waiting for a closed actor returns at once.
            .filter(|(agent, session, _)| agent == agent_id && session == session_id)
            .map(|(_, _, handle)| handle.clone())
            .collect()
    }
}

impl PanelChats {
    /// The version for a pane of `chat_id` that held `held` for another address and now sees
    /// `destination`. Every pane of the chat that sees the same edit gets the same version. With
    /// one of its own each, the store would take the completed answer of the pane with the lower
    /// one for a save from before the edit, and drop it. Counted per chat, like the saved record:
    /// the version another chat was saved with says nothing about this one, and a pane that
    /// took it over would be ahead of the panes that show the chat already.
    fn destination_changed_to(
        &mut self,
        chat_id: &str,
        agent_id: &str,
        destination: &Option<String>,
        held: u64,
    ) -> u64 {
        let key = (chat_id.to_owned(), agent_id.to_owned());
        let next = match self.destination_versions.get(&key) {
            // Another pane saw this edit first.
            Some((seen, version)) if seen == destination && *version > held => *version,
            known => known
                .map_or(0, |(_, version)| *version)
                .max(held)
                .saturating_add(1),
        };
        self.destination_versions
            .insert(key, (destination.clone(), next));
        next
    }

    /// The version for a pane whose saved record of `chat_id` is for `destination`, at `held`.
    fn destination_version(
        &mut self,
        chat_id: &str,
        agent_id: &str,
        destination: &Option<String>,
        held: u64,
    ) -> u64 {
        let key = (chat_id.to_owned(), agent_id.to_owned());
        let version = match self.destination_versions.get(&key) {
            Some((seen, version)) if seen == destination => (*version).max(held),
            // Another address was seen since this chat was saved: the agent was edited back to
            // this one, which is an edit like any other.
            Some((_, version)) if *version >= held => version.saturating_add(1),
            _ => held,
        };
        self.destination_versions
            .insert(key, (destination.clone(), version));
        version
    }

    /// New chat starts. Other panes learn it once it is stored.
    fn begin_reset(&mut self, key: (String, String), token: u64, pane: EntityId) {
        self.resets
            .entry(key)
            .or_default()
            .pending
            .push((token, pane));
    }

    /// The store writes of the New chats clicked so far that have not ended.
    fn reset_writes(&self, key: &(String, String)) -> ResetWrites {
        self.resets
            .get(key)
            .map(|state| state.writes.clone())
            .unwrap_or_default()
    }

    /// The store write of a New chat is queued. `write` closes when it has ended.
    fn track_reset_write(
        &mut self,
        key: (String, String),
        write: tokio::sync::watch::Receiver<()>,
    ) {
        let writes = &mut self.resets.entry(key).or_default().writes;
        writes.retain(|write| write.has_changed().is_ok());
        writes.push(write);
    }

    /// A New chat's result arrived; `stored` is its generation and place in the store's order
    /// when it was stored. Results can arrive in another order than the store took the resets:
    /// the panes follow the reset the store took last. A failed reset publishes nothing.
    fn settle_reset(&mut self, key: &(String, String), token: u64, stored: Option<(u64, u64)>) {
        let Some(state) = self.resets.get_mut(key) else {
            return;
        };
        state.pending.retain(|(pending, _)| *pending != token);
        if let Some((generation, sequence)) = stored
            && state.stored.is_none_or(|(_, last)| sequence > last)
        {
            state.stored = Some((generation, sequence));
            self.generations.insert(key.clone(), generation);
        }
    }

    /// The New chat `token` failed, in a pane that had `previous` before. Gives the generation the
    /// pane goes back to: that of the last one before it that did not fail.
    fn reset_failed(&mut self, key: &(String, String), token: u64, previous: u64) -> u64 {
        let failed = &mut self.resets.entry(key.clone()).or_default().failed;
        failed.insert(token, previous);
        let mut generation = previous;
        while let Some(before) = failed.get(&generation) {
            generation = *before;
        }
        generation
    }

    /// The pane's own New chat for the key is not stored yet. Every reset stored so far is older
    /// than it, so the pane keeps its own generation.
    fn reset_pending_in(&self, key: &(String, String), pane: EntityId) -> bool {
        self.resets.get(key).is_some_and(|state| {
            state
                .pending
                .iter()
                .any(|(_, resetting_pane)| *resetting_pane == pane)
        })
    }

    /// `generation` is the token of a New chat whose result has not arrived yet. The store may
    /// already hold it (a pane restored its record), and it is newer than anything published.
    fn is_pending_generation(&self, key: &(String, String), generation: u64) -> bool {
        self.resets
            .get(key)
            .is_some_and(|state| state.pending.iter().any(|(token, _)| *token == generation))
    }

    /// Some New chat for the key, this pane's own included, is not settled yet.
    fn reset_pending(&self, key: &(String, String)) -> bool {
        self.resets
            .get(key)
            .is_some_and(|state| !state.pending.is_empty())
    }

    /// Another pane's New chat for the key is not stored yet.
    fn reset_pending_elsewhere(&self, key: &(String, String), pane: EntityId) -> bool {
        self.resets_elsewhere(key, pane).next().is_some()
    }

    /// The tokens of the New chats other panes clicked for the key that are not stored yet.
    fn resets_elsewhere(
        &self,
        key: &(String, String),
        pane: EntityId,
    ) -> impl Iterator<Item = u64> {
        let pending = self.resets.get(key).map(|state| state.pending.iter());
        pending
            .into_iter()
            .flatten()
            .filter(move |(_, resetting_pane)| *resetting_pane != pane)
            .map(|(token, _)| *token)
    }
}

/// The sessions a closed actor could not confirm stopped: those its stop helper named, and the
/// session it ran (`label`) when it did not finish its own teardown (it was aborted).
fn unconfirmed_of(label: Option<&str>, handle: &agents::PanelInterruptHandle) -> Vec<String> {
    let mut sessions = handle.unconfirmed_sessions();
    if handle.is_closed()
        && !handle.finished_cleanly()
        && let Some(label) = label
    {
        sessions.push(label.to_owned());
    }
    sessions
}

/// Shuts the handles (which ran `session_id`) down and waits for them. Returns the sessions whose
/// process could not be confirmed stopped.
async fn retire_handles(
    handles: Vec<agents::PanelInterruptHandle>,
    session_id: Option<String>,
) -> Vec<String> {
    let mut unconfirmed = Vec::new();
    for handle in handles {
        let confirmed = handle.shutdown_and_wait(RETIRE_GRACE).await;
        unconfirmed.extend(retire_result(
            session_id.as_deref(),
            confirmed,
            handle.finished_cleanly(),
            unconfirmed_of(session_id.as_deref(), &handle),
        ));
    }
    unconfirmed.sort();
    unconfirmed.dedup();
    unconfirmed
}

/// The sessions a retired actor leaves unconfirmed. `confirmed` is what its shutdown returned:
/// an actor that did not finish its own teardown (still running after the abort, or aborted) may
/// still hold the session it ran, closed or not.
fn retire_result(
    label: Option<&str>,
    confirmed: bool,
    finished_cleanly: bool,
    mut reported: Vec<String>,
) -> Vec<String> {
    if !confirmed
        && !finished_cleanly
        && let Some(label) = label
        && !reported.iter().any(|session| session == label)
    {
        reported.push(label.to_owned());
    }
    reported
}

/// Waits for `retire` unless Stop comes first; `None` when stopped. A Stop sent before the wait
/// began counts too (`notify_one` keeps a permit). Stopping drops only the wait: the retiring
/// actors keep their own bounded shutdown and stay registered, so nothing else resumes their
/// session before they are gone.
async fn retire_unless_stopped(
    retire: impl std::future::Future<Output = Vec<String>>,
    stop: &tokio::sync::Notify,
) -> Option<Vec<String>> {
    tokio::select! {
        unconfirmed = retire => Some(unconfirmed),
        _ = stop.notified() => None,
    }
}

/// Starts an actor's orderly shutdown with an abort deadline of its own, so a wedged actor is torn
/// down even when nothing later waits for it.
fn retire_in_background(handle: &agents::PanelInterruptHandle) {
    retire_with(handle, |wait| drop(runtime::spawn(wait)));
}

/// [`retire_in_background`] with the task spawner given, so a test can hold the wait back.
fn retire_with(
    handle: &agents::PanelInterruptHandle,
    spawn: impl FnOnce(std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>),
) {
    // Queued now, not in the task: another pane that checks the session before the task runs
    // already sees the actor going away and waits for it.
    handle.shutdown();
    let handle = handle.clone();
    spawn(Box::pin(async move {
        handle.shutdown_and_wait(RETIRE_GRACE).await;
    }));
}

/// What a click on "Open in terminal" agreed to open. A change of it before the terminal starts
/// calls the click off.
#[derive(PartialEq)]
struct TerminalTarget {
    command: String,
    open_session_command: String,
    /// With the default WSL distro by its name: the session is in the one it was then.
    environment: agents::Environment,
}

fn terminal_target(cx: &App) -> Option<TerminalTarget> {
    let profile = crate::agents::chat_agent_profile(cx)?;
    Some(TerminalTarget {
        command: profile.command,
        open_session_command: profile.open_session_command,
        environment: profile.environment.resolved(),
    })
}

/// A fresh, non-zero generation token for New chat.
/// What the panes share once the store took a session back from a terminal: it is the panel's again.
fn note_taken_back(
    store: &Arc<store::Store>,
    key: &(String, String),
    generation: u64,
    session_id: &str,
    cx: &mut App,
) {
    let registry = cx.default_global::<PanelSessionRegistry>();
    registry
        .handed_off
        .remove(&PanelSessionRegistry::key(&key.1, session_id));
    registry
        .chats_mut(store)
        .rolled_back_handoffs
        .insert(key.clone(), (generation, session_id.to_owned()));
}

fn new_generation_token() -> u64 {
    let bytes = uuid::Uuid::new_v4();
    let mut word = [0u8; 8];
    word.copy_from_slice(&bytes.as_bytes()[..8]);
    u64::from_le_bytes(word) | 1
}

struct ActiveTurnStop {
    token: u64,
    cancelled: Arc<AtomicBool>,
    stop_signal: Arc<tokio::sync::Notify>,
    stopping: bool,
    kind: AgentsStop,
}

enum AgentsStop {
    Panel(agents::PanelInterruptHandle),
    Api(tokio::task::AbortHandle),
}

enum ApiTurnOutcome {
    Ready(String),
    Stopped,
    Failed(String),
}

struct LivePanelSession {
    chat_id: String,
    agent_id: String,
    profile: agents::AgentProfile,
    model_override: Option<String>,
    mcp: Option<agents::McpEndpoint>,
    session: Arc<tokio::sync::Mutex<agents::PanelSession>>,
    interrupt: agents::PanelInterruptHandle,
    stateful: bool,
    /// The native session the actor was started to resume, or last reported. An actor that holds
    /// another session (or none) cannot serve a pane that adopted a different one: it would open a
    /// new session instead of loading the adopted one.
    native_session: Option<String>,
    /// The store generation the pane had when the actor started. After a New chat in another pane
    /// the actor still holds pre-reset context: its answer settles, but its session is not adopted.
    store_generation: u64,
    /// Names the actor in [`PanelSessionRegistry::actors`].
    actor: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModelLoadPolicy {
    /// Panel open / agent switch: retry a previously failed probe once, never duplicate a loading one.
    RetryFailed,
    /// Explicit Refresh click: always start a fresh probe.
    Force,
}

enum AgentModelsState {
    Loading,
    Loaded(Vec<agents::PanelModelOption>),
    Failed,
}

struct CachedAgentModels {
    token: u64,
    profile: agents::AgentProfile,
    state: AgentModelsState,
}

type PanelPersistJob = Box<dyn FnOnce() + Send>;
/// The store writes of New chats, see [`ResetState::writes`].
type ResetWrites = Vec<tokio::sync::watch::Receiver<()>>;

#[derive(Default)]
pub(super) struct AgentsChatPane {
    open: bool,
    loaded_key: Option<(String, String)>,
    /// The store could not be asked for the chat of `loaded_key`: it is read again, and no question
    /// is taken before that.
    unread: bool,
    loaded_destination: Option<String>,
    destination_version: u64,
    session_id: Option<String>,
    /// The native session the store held when this view last loaded or saved. A session this
    /// view did not change since is only reported, so a late save (say, a question stopped before
    /// it was sent) cannot replace a newer session another view stored.
    stored_session_id: Option<String>,
    /// The store generation this view loaded (bumped by New chat in any view).
    store_generation: u64,
    /// A native session this view left on purpose, until a save records the detach.
    detached_session: Option<String>,
    /// The native session last handed to a terminal, kept so a failed handoff can be retried.
    handoff_session_id: Option<String>,
    /// The store's `handoff_number` of that handoff. Continue here takes back only this one, not
    /// a later handoff of the session another pane made since.
    handoff_number: u64,
    /// A native session New chat (in another view) cleared while this view's answer was still
    /// streaming from it. It is retired when the turn settles and never adopted again.
    retire_after_turn: Option<String>,
    /// The queued write whose snapshot this pane restored, so its result still reaches the pane.
    loaded_snapshot_seq: Option<u64>,
    /// The last write queued before a question read the store, and the revision it read. A
    /// result of such a write with an older revision lacks what that read brought in.
    refreshed_revision: Option<(u64, u64)>,
    /// The last queued write whose result the pane reconciled. Each result comes back on a task
    /// of its own, so an older write's result can arrive after it, lacking what it stored.
    reconciled_seq: Option<u64>,
    live_session: Option<LivePanelSession>,
    /// Sessions shut down but maybe still tearing down, with the native session each one ran.
    /// Shut-down actors still tearing down: the session each ran, its agent, and its handle.
    retiring_sessions: Vec<(Option<String>, String, agents::PanelInterruptHandle)>,
    /// Identifies the latest Open in terminal. Closing the panel advances it, so a handoff that is
    /// still waiting never launches afterwards, even if the panel is reopened quickly.
    handoff_seq: u64,
    /// Another pane changed the selected agent: the Ask field's placeholder is refreshed on the
    /// next render, where a window is at hand.
    placeholder_stale: bool,
    /// The handed-off session the user asked to continue here, until they confirm that the
    /// terminal no longer uses it.
    taking_back: Option<(String, u64)>,
    /// The epoch in which Open in terminal waits for the panel's process to exit.
    handoff_pending: Option<u64>,
    model_cache: HashMap<String, CachedAgentModels>,
    next_model_probe_token: u64,
    sent_initial_context: bool,
    /// What the native session was given of the chat, to tell it only what is new or changed.
    /// Kept in memory only: a restored session gets the recent messages again.
    given_messages: message_context::GivenMessages,
    turns: Vec<AgentsChatTurn>,
    input: Option<Entity<InputState>>,
    scroll: ScrollHandle,
    generation: u64,
    next_turn_token: u64,
    next_persist_seq: u64,
    stop: Option<ActiveTurnStop>,
    persist_tx: Option<tokio::sync::mpsc::UnboundedSender<(ResetWrites, PanelPersistJob)>>,
    /// In-memory latest snapshot per `(chat_id, agent_id)` tagged with its monotonic `persist_seq`
    /// so synchronous restores never observe stale SQLite state while queued writes/deletes drain,
    /// and failed writes can evict only their own unconfirmed entry.
    session_snapshots: HashMap<(String, String), PanelSnapshot>,
    _input_events: Option<Subscription>,
    /// The Ask field of every chat left with a question typed but not sent. It comes back with its
    /// chat, and never shows in another one.
    unsent: HashMap<String, (Entity<InputState>, Option<Subscription>)>,
}

/// What a restore shows for a key while writes for it are queued or after they commit.
struct PanelSnapshot {
    seq: u64,
    session: Option<SavedPanelSession>,
    /// Turns in `session` the store has not confirmed yet, with their generations. A restore marks
    /// them uncommitted, so a later save still adds them if this write fails.
    pending: HashMap<String, Vec<u64>>,
    /// The native session the store confirmed holding. An optimistic snapshot can name a session
    /// whose save is still queued (and may fail): a restore must not treat that one as stored.
    confirmed_session_id: Option<String>,
}

impl PanelSnapshot {
    fn committed(seq: u64, session: SavedPanelSession) -> Self {
        Self {
            seq,
            confirmed_session_id: session.session_id.clone(),
            session: Some(session),
            pending: HashMap::new(),
        }
    }
}

struct AgentsChatTurn {
    /// Stable identity, shared with the stored copy, so saves from several views merge by turn.
    id: String,
    /// True once the store is known to hold this turn.
    committed: bool,
    /// The store generations the turn belongs to: the one it was asked in, and those of the New
    /// chats in other panes that its answer was still running for. Any of these can still fail,
    /// and then the one the store took last counts. A settled turn of no such generation was
    /// cleared with its chat, whether or not its save was confirmed.
    generations: Vec<u64>,
    prompt: String,
    answer: AgentsAnswer,
}

impl AgentsChatTurn {
    fn asked(prompt: String, generation: u64) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            committed: false,
            generations: vec![generation],
            prompt,
            answer: AgentsAnswer::Streaming {
                text: String::new(),
                step: None,
            },
        }
    }

    fn restored(turn: SavedPanelTurn, generation: u64) -> Self {
        let answer = match turn.cut_short {
            None => AgentsAnswer::ready(turn.answer),
            Some(PanelCutShort::Stopped) => AgentsAnswer::stopped(turn.answer, false),
            Some(PanelCutShort::TimedOut) => AgentsAnswer::stopped(turn.answer, true),
            Some(PanelCutShort::Failed(message)) => AgentsAnswer::Failed {
                blocks: Some(Arc::new(layout_markdown(&turn.answer))),
                partial: turn.answer,
                message,
            },
        };
        Self {
            id: turn.id,
            committed: true,
            generations: vec![generation],
            prompt: turn.prompt,
            answer,
        }
    }

    /// The copy a save stores, if the turn has an answer worth keeping.
    fn saved(&self) -> Option<SavedPanelTurn> {
        Some(SavedPanelTurn {
            id: self.id.clone(),
            prompt: self.prompt.clone(),
            answer: self.answer.settled_text()?.to_owned(),
            cut_short: self.answer.cut_short(),
        })
    }
}

enum AgentsAnswer {
    Streaming {
        text: String,
        step: Option<String>,
    },
    Ready {
        text: String,
        blocks: Arc<Vec<Block>>,
    },
    Stopped {
        partial: String,
        blocks: Option<Arc<Vec<Block>>>,
        timed_out: bool,
    },
    Failed {
        /// What the agent had said before it failed.
        partial: String,
        blocks: Option<Arc<Vec<Block>>>,
        message: String,
    },
}

impl AgentsAnswer {
    fn ready(text: String) -> Self {
        let blocks = Arc::new(layout_markdown(&text));
        Self::Ready { text, blocks }
    }

    fn stopped(partial: String, timed_out: bool) -> Self {
        let blocks = (!partial.is_empty()).then(|| Arc::new(layout_markdown(&partial)));
        Self::Stopped {
            partial,
            blocks,
            timed_out,
        }
    }

    /// The answer so far failed. The text it already showed stays, unless it is only the error:
    /// some agents say that as their answer too.
    fn failed(&self, message: String) -> Self {
        let partial = match self {
            Self::Streaming { text, .. } if !is_error_text(&message, text) => text.clone(),
            _ => String::new(),
        };
        let blocks = (!partial.is_empty()).then(|| Arc::new(layout_markdown(&partial)));
        Self::Failed {
            partial,
            blocks,
            message,
        }
    }

    /// What there is of an answer that is over, `None` without any text.
    fn settled_text(&self) -> Option<&str> {
        match self {
            Self::Ready { text, .. } => Some(text),
            Self::Stopped { partial, .. } | Self::Failed { partial, .. } => {
                (!partial.trim().is_empty()).then_some(partial)
            }
            Self::Streaming { .. } => None,
        }
    }

    fn cut_short(&self) -> Option<PanelCutShort> {
        match self {
            Self::Stopped {
                timed_out: true, ..
            } => Some(PanelCutShort::TimedOut),
            Self::Stopped { .. } => Some(PanelCutShort::Stopped),
            Self::Failed { message, .. } => Some(PanelCutShort::Failed(message.clone())),
            Self::Streaming { .. } | Self::Ready { .. } => None,
        }
    }

    fn is_running(&self) -> bool {
        matches!(self, Self::Streaming { .. })
    }
}

fn layout_markdown(text: &str) -> Vec<Block> {
    let spans = teams_core::html_to_spans(&teams_core::markdown_to_html(text));
    layout_card_blocks(&spans)
}

fn scroll_to_bottom_if_at_bottom(scroll: &ScrollHandle) {
    let offset = scroll.offset().y;
    let reach = scroll.max_offset().y;
    if f32::from(offset + reach) <= AT_BOTTOM_SLACK {
        scroll.scroll_to_bottom();
    }
}

fn input_placeholder(cx: &App) -> String {
    match crate::agents::chat_agent_profile(cx) {
        Some(profile) => tr_with("conversation.agents.message_to", &[("name", &profile.name)]),
        None => tr("conversation.agents.choose_agent"),
    }
}

/// Returns only messages in `current` whose stable `message_id` was not given on an earlier turn.
fn newly_arrived_messages(
    given: &message_context::GivenMessages,
    current: &[(String, agents::ThreadMessage)],
) -> Vec<agents::ThreadMessage> {
    current
        .iter()
        .filter(|(id, _)| !given.contains_key(id))
        .map(|(_, message)| message.clone())
        .collect()
}

fn build_stateful_prompt(
    chat: &str,
    conversation_id: &str,
    thread_with_ids: &[(String, agents::ThreadMessage)],
    sent_initial_context: bool,
    given: &message_context::GivenMessages,
    changed: &agents::ChangedMessages,
    question: &str,
) -> String {
    let thread: Vec<agents::ThreadMessage> = thread_with_ids
        .iter()
        .map(|(_, message)| message.clone())
        .collect();
    if !sent_initial_context {
        return agents::build_initial_chat_prompt(chat, conversation_id, &thread, question);
    }
    // After reopening or restarting the app, `given` is empty while the vendor session
    // already exists: send the recent messages labelled as possibly overlapping rather than "new".
    if given.is_empty() {
        return agents::build_restored_chat_prompt(&thread, &changed.deleted, question);
    }
    let delta = newly_arrived_messages(given, thread_with_ids);
    agents::build_followup_chat_prompt(changed, &delta, question)
}

fn build_fresh_fallback_prompt(
    chat: &str,
    conversation_id: &str,
    thread: &[agents::ThreadMessage],
    history: &[agents::ChatTurn],
    question: &str,
) -> String {
    if history.is_empty() {
        agents::build_initial_chat_prompt(chat, conversation_id, thread, question)
    } else {
        let mut prompt = agents::build_chat_prompt(chat, thread, history, question);
        if !conversation_id.trim().is_empty() {
            prompt = prompt.replacen(
                "<teams_content>\n",
                &format!(
                    "<teams_content>\nConversation ID: {}\n",
                    conversation_id.trim()
                ),
                1,
            );
        }
        prompt
    }
}

impl ConversationView {
    fn is_agents_chat_busy(&self) -> bool {
        self.agents_chat.handoff_pending == Some(self.agents_chat.generation)
            || self
                .agents_chat
                .turns
                .iter()
                .any(|turn| turn.answer.is_running())
    }

    /// The native session Open in terminal hands over: only the active session, never an already
    /// handed-off one (so clicking again cannot open a second terminal on the same live session).
    fn terminal_session_id(&self) -> Option<String> {
        self.agents_chat.session_id.clone()
    }

    /// Removes a cached snapshot only when it still represents the temporary detached handoff
    /// `(generation, session_id)` so a newer snapshot (e.g. a queued New chat or turn) is never
    /// discarded.
    fn clear_detached_handoff_snapshot(
        &mut self,
        key: &(String, String),
        generation: u64,
        session_id: &str,
    ) {
        let matches_detach = self
            .agents_chat
            .session_snapshots
            .get(key)
            .is_some_and(|snapshot| {
                snapshot.session.as_ref().is_some_and(|session| {
                    session.generation == generation
                        && session.session_id.is_none()
                        && session.handoff_session_id.as_deref() == Some(session_id)
                })
            });
        if matches_detach {
            self.agents_chat.session_snapshots.remove(key);
        }
    }

    /// Refreshes this pane if it loaded a temporary handoff detach that another pane (or a
    /// completed retry) subsequently rolled back in SQLite, without overwriting a newer session
    /// or undoing New chat.
    fn sync_rolled_back_handoff(&mut self, cx: &mut Context<Self>) {
        if self.agents_chat.session_id.is_some() {
            return;
        }
        let Some((chat_id, agent_id)) = self.agents_chat.loaded_key.clone() else {
            return;
        };
        let Some(detached_sid) = self.agents_chat.handoff_session_id.clone() else {
            return;
        };
        let key = (chat_id.clone(), agent_id.clone());
        let matches_rollback = self
            .panel_chats(cx)
            .and_then(|chats| chats.rolled_back_handoffs.get(&key))
            .is_some_and(|(generation, sid)| {
                *generation == self.agents_chat.store_generation && sid == &detached_sid
            });
        if !matches_rollback {
            return;
        }
        let store = self.app.read(cx).store.clone();
        if let Some(saved) = find_panel_session(&store, &chat_id, &agent_id)
            && saved.generation == self.agents_chat.store_generation
            && saved.handoff_session_id.as_deref() != Some(detached_sid.as_str())
        {
            self.clear_detached_handoff_snapshot(&key, saved.generation, &detached_sid);
            self.agents_chat.stored_session_id = saved.session_id.clone();
            self.agents_chat.session_id = saved.session_id;
            self.agents_chat.handoff_session_id = saved.handoff_session_id;
            self.agents_chat.handoff_number = saved.handoff_number;
            self.agents_chat.sent_initial_context =
                self.agents_chat.sent_initial_context || saved.context_sent;
        }
    }

    /// Retries any previously failed terminal-handoff rollback for `(chat_id, agent_id)`.
    /// The underlying store mutation is conditional on generation, matching handoff fence, and
    /// `session_id.is_none()`, so retrying is idempotent and cannot undo New chat or overwrite a
    /// newer session.
    fn retry_pending_handoff_rollback(
        &mut self,
        chat_id: &str,
        agent_id: &str,
        cx: &mut Context<Self>,
    ) {
        let key = (chat_id.to_owned(), agent_id.to_owned());
        let Some(pending) = self
            .panel_chats(cx)
            .and_then(|chats| chats.pending_handoff_rollbacks.get(&key).cloned())
        else {
            return;
        };
        let store = self.app.read(cx).store.clone();
        if let Ok(restored) = rollback_panel_handoff(
            &store,
            pending.transcript,
            pending.generation,
            &pending.session_id,
            pending.handoff_number,
            pending.restore_session,
            pending.restore_context_sent,
            pending.previous_handoff_session_id.as_deref(),
        ) {
            let chats = self.panel_chats_mut(cx);
            chats.pending_handoff_rollbacks.remove(&key);
            if let Some(saved) = restored {
                if saved.handoff_session_id.as_deref() != Some(pending.session_id.as_str()) {
                    chats
                        .rolled_back_handoffs
                        .insert(key.clone(), (saved.generation, pending.session_id.clone()));
                }
                self.clear_detached_handoff_snapshot(&key, saved.generation, &pending.session_id);
                if self.agents_chat.loaded_key.as_ref() == Some(&key)
                    && self.agents_chat.store_generation == saved.generation
                    && self.agents_chat.session_id.is_none()
                    && self.agents_chat.handoff_session_id.as_deref()
                        == Some(pending.session_id.as_str())
                {
                    self.agents_chat.stored_session_id = saved.session_id.clone();
                    self.agents_chat.session_id = saved.session_id;
                    self.agents_chat.handoff_session_id = saved.handoff_session_id;
                    self.agents_chat.handoff_number = saved.handoff_number;
                    self.agents_chat.sent_initial_context = saved.context_sent;
                }
            }
        }
    }

    /// The session a terminal may hold and this pane has not replaced: the user may take it back.
    /// The launcher only proves that a terminal opened, not that the agent started in it.
    fn handed_off_session(&self, cx: &App) -> Option<String> {
        let pane = &self.agents_chat;
        let session_id = pane.handoff_session_id.clone()?;
        let (_, agent_id) = pane.loaded_key.as_ref()?;
        let opening = cx
            .try_global::<PanelSessionRegistry>()
            .is_some_and(|registry| {
                registry
                    .handing_off
                    .contains(&PanelSessionRegistry::key(agent_id, &session_id))
            });
        (pane.session_id.is_none() && !opening && !self.is_agents_chat_busy()).then_some(session_id)
    }

    /// Makes a handed-off session the panel's again. Only called once the user confirmed that the
    /// terminal no longer uses it.
    fn take_back_session(
        &mut self,
        session_id: String,
        handoff_number: u64,
        cx: &mut Context<Self>,
    ) {
        self.agents_chat.taking_back = None;
        self.sync_reset_generation(cx);
        if self.handed_off_session(cx).as_deref() != Some(session_id.as_str())
            || self.agents_chat.handoff_number != handoff_number
        {
            cx.notify();
            return;
        }
        let Some(key) = self.agents_chat.loaded_key.clone() else {
            return;
        };
        let epoch = self.agents_chat.generation;
        let store_generation = self.agents_chat.store_generation;
        self.agents_chat.handoff_pending = Some(epoch);
        let store = self.app.read(cx).store.clone();
        let (result_tx, result_rx) = tokio::sync::oneshot::channel();
        let (chat_id, agent_id) = key.clone();
        let pane = &self.agents_chat;
        // Stored again with the session if newer records evicted the transcript.
        let transcript = PanelSessionWrite {
            conversation_id: chat_id,
            agent_id,
            generation: store_generation,
            session_id: SessionIdWrite::Set(session_id.clone()),
            context_sent: true,
            handoff: HandoffWrite::Keep,
            destination: pane.loaded_destination.clone(),
            destination_version: pane.destination_version,
            turns: pane
                .turns
                .iter()
                .filter_map(|turn| {
                    Some(PanelTurnWrite {
                        turn: turn.saved()?,
                        committed: turn.committed,
                        generations: turn.generations.clone(),
                    })
                })
                .collect(),
        };
        let taken = session_id.clone();
        let queue_store = store.clone();
        self.enqueue_panel_persist(
            Box::new(move || {
                let _ = result_tx.send(take_back_panel_session(
                    &queue_store,
                    transcript,
                    &taken,
                    handoff_number,
                ));
            }),
            cx,
        );
        cx.spawn(async move |this, cx| {
            let result = result_rx
                .await
                .unwrap_or_else(|_| Err("persistence queue closed".to_owned()));
            let taken = result.is_ok();
            let shown = this.update(cx, |this, cx| {
                if this.agents_chat.handoff_pending == Some(epoch) {
                    this.agents_chat.handoff_pending = None;
                }
                match result {
                    Ok(saved) => {
                        this.apply_take_back(&key, store_generation, &session_id, saved, cx)
                    }
                    Err(error) => this.say_take_back_failed(&error, cx),
                }
                cx.notify();
            });
            // The pane closed meanwhile. The next one of the chat goes on with the session.
            if shown.is_err() && taken {
                cx.update(|cx| {
                    let current = try_find_panel_session(&store, &key.0, &key.1);
                    if let Ok(Some(current)) = current
                        && current.generation == store_generation
                        && !current.is_handed_off(&session_id)
                    {
                        note_taken_back(&store, &key, store_generation, &session_id, cx);
                    }
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn say_take_back_failed(&self, error: &str, cx: &mut Context<Self>) {
        let notice = tr_with(
            "conversation.agents.history_save_failed",
            &[("error", error)],
        );
        self.app
            .update(cx, |state, cx| state.raise_notice(notice, None, cx));
    }

    /// `saved` is `None` when the store holds neither the record nor a fence that names the
    /// session in this generation, so nothing was written.
    fn apply_take_back(
        &mut self,
        key: &(String, String),
        generation: u64,
        session_id: &str,
        saved: Option<SavedPanelSession>,
        cx: &mut Context<Self>,
    ) {
        // The answer may come late: another pane can take the session back too and open it in a
        // terminal again first, and even start and hand off another one. The store holds that later
        // handoff now, and it stays.
        let store = self.app.read(cx).store.clone();
        let current = match try_find_panel_session(&store, &key.0, &key.1) {
            Ok(current) => current,
            // It may. The session stays handed off, for the user to try again.
            Err(error) => return self.say_take_back_failed(&error, cx),
        };
        let saved = current
            .filter(|current| {
                // Another pane may also have replaced it with a session of the panel.
                let replaced = current
                    .session_id
                    .as_ref()
                    .is_some_and(|current| current != session_id);
                current.generation == generation && (replaced || current.is_handed_off(session_id))
            })
            .or(saved);
        let still_fenced = saved
            .as_ref()
            .is_some_and(|saved| saved.generation != generation || saved.is_handed_off(session_id));
        if still_fenced {
            // Another pane took the session back and opened it in a terminal again since this
            // pane loaded the marker: the store kept that handoff. The pane shows it now, or the
            // session that replaced it, and the user confirms again that this terminal is closed.
            let pane = &mut self.agents_chat;
            if let Some(saved) = saved
                && saved.generation == generation
                && pane.loaded_key.as_ref() == Some(key)
                && pane.store_generation == generation
                && pane.handoff_session_id.as_deref() == Some(session_id)
                && pane.handoff_number != saved.handoff_number
            {
                pane.handoff_number = saved.handoff_number;
                pane.handoff_session_id = saved.handoff_session_id;
                if pane.session_id.is_none() && saved.session_id.is_some() {
                    pane.stored_session_id.clone_from(&saved.session_id);
                    pane.session_id = saved.session_id;
                    pane.sent_initial_context = saved.context_sent;
                    pane.given_messages.clear();
                }
                self.app.update(cx, |state, cx| {
                    state.raise_notice(tr(SESSION_ALREADY_HANDED_OFF_KEY), None, cx)
                });
            }
            return;
        }
        note_taken_back(&store, key, generation, session_id, cx);
        self.clear_detached_handoff_snapshot(key, generation, session_id);
        let pane = &mut self.agents_chat;
        if pane.loaded_key.as_ref() != Some(key)
            || pane.store_generation != generation
            || pane.session_id.is_some()
            || pane.handoff_session_id.as_deref() != Some(session_id)
        {
            return;
        }
        pane.handoff_session_id = None;
        pane.stored_session_id = saved.as_ref().and_then(|saved| saved.session_id.clone());
        pane.session_id = match saved {
            Some(saved) => saved.session_id,
            None => Some(session_id.to_owned()),
        };
        pane.sent_initial_context = true;
    }

    fn handed_off_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let session_id = self.handed_off_session(cx)?;
        // Asked again once the session went to another terminal meanwhile: the user said that of
        // the one before.
        let handoff = (session_id, self.agents_chat.handoff_number);
        let confirming = self.agents_chat.taking_back.as_ref() == Some(&handoff);
        let action = |id: &'static str, label: String| {
            Button::new(id)
                .label(label)
                .ghost()
                .compact()
                .rounded(px(8.))
        };
        let buttons = if confirming {
            let (taken, number) = handoff;
            h_flex()
                .gap(px(4.))
                .child(
                    action("agents-chat-take-back-cancel", tr("common.cancel")).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.agents_chat.taking_back = None;
                            cx.notify();
                        }),
                    ),
                )
                .child(
                    action(
                        "agents-chat-take-back-confirm",
                        tr("conversation.agents.take_back_confirm"),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.take_back_session(taken.clone(), number, cx)
                    })),
                )
        } else {
            h_flex().child(
                action("agents-chat-take-back", tr("conversation.agents.take_back")).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.agents_chat.taking_back = Some(handoff.clone());
                        cx.notify();
                    }),
                ),
            )
        };
        let note = if confirming {
            tr("conversation.agents.take_back_warning")
        } else {
            tr("conversation.agents.in_terminal_note")
        };
        Some(
            v_flex()
                .w_full()
                .flex_none()
                .px(px(PANE_PADDING))
                .pb(px(8.))
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme::text_muted())
                        .child(note),
                )
                .child(h_flex().w_full().justify_end().child(buttons))
                .into_any_element(),
        )
    }

    /// Hands the native session to the user's terminal. The panel's own process is shut down and
    /// awaited first (aborted after `RETIRE_GRACE`), so two processes never drive one session.
    fn open_agents_chat_in_terminal(
        &mut self,
        agent_id: String,
        session_id: String,
        cx: &mut Context<Self>,
    ) {
        if !agents::can_open_session_id(&session_id) || self.is_agents_chat_busy() {
            return;
        }
        if let Some((chat_id, loaded_agent)) = self.agents_chat.loaded_key.clone() {
            self.retry_pending_handoff_rollback(&chat_id, &loaded_agent, cx);
            self.sync_rolled_back_handoff(cx);
        }
        // New chat in another pane cleared the session the button still showed.
        self.sync_reset_generation(cx);
        let registry_key = PanelSessionRegistry::key(&agent_id, &session_id);
        if cx
            .default_global::<PanelSessionRegistry>()
            .handed_off
            .contains(&registry_key)
        {
            if self.agents_chat.session_id.as_deref() == Some(session_id.as_str()) {
                // The handoff the store holds for the session: Continue here takes back that one.
                // This pane ran the session, so it never loaded its marker.
                let store = self.app.read(cx).store.clone();
                let handoff_number = self
                    .agents_chat
                    .loaded_key
                    .as_ref()
                    .and_then(|(chat_id, agent)| find_panel_session(&store, chat_id, agent))
                    .filter(|saved| {
                        saved.generation == self.agents_chat.store_generation
                            && saved.handoff_session_id.as_deref() == Some(session_id.as_str())
                    })
                    .map(|saved| saved.handoff_number);
                self.agents_chat.session_id = None;
                self.agents_chat.detached_session = None;
                self.agents_chat.sent_initial_context = false;
                self.agents_chat.given_messages.clear();
                self.agents_chat.handoff_session_id = Some(session_id);
                if let Some(handoff_number) = handoff_number {
                    self.agents_chat.handoff_number = handoff_number;
                }
            }
            self.app.update(cx, |state, cx| {
                state.raise_notice(tr(SESSION_ALREADY_HANDED_OFF_KEY), None, cx)
            });
            cx.notify();
            return;
        }
        if self.terminal_session_id().as_deref() != Some(session_id.as_str())
            || cx
                .default_global::<PanelSessionRegistry>()
                .retired
                .contains_key(&registry_key)
        {
            cx.notify();
            return;
        }
        // Another pane's New chat for this chat and agent is not stored yet: it may clear the
        // session this pane shows.
        if self.reset_pending_elsewhere(cx) {
            self.app.update(cx, |state, cx| {
                state.raise_notice(tr(RESET_IN_PROGRESS_KEY), None, cx)
            });
            return;
        }
        // The distro is read before the address of the shown session is compared: should the user
        // make another one the default in between, the addresses differ.
        let authorized_target = terminal_target(cx);
        if crate::agents::chat_agent_profile(cx)
            .is_some_and(|profile| profile.destination() != self.agents_chat.loaded_destination)
        {
            // Nothing told the pane that the agent runs elsewhere now: the session is not there.
            self.sync_agents_chat_selection(cx);
            self.app.update(cx, |state, cx| {
                state.raise_notice(tr("agent_run.agent_changed"), None, cx)
            });
            cx.notify();
            return;
        }
        self.harvest_closed_sessions(cx);
        let store = self.app.read(cx).store.clone();
        if cx
            .default_global::<PanelSessionRegistry>()
            .is_recovering(&store, &agent_id, &session_id)
        {
            self.app.update(cx, |state, cx| {
                state.raise_notice(tr(RECOVERING_KEY), None, cx)
            });
            return;
        }
        if cx
            .default_global::<PanelSessionRegistry>()
            .unconfirmed
            .contains(&registry_key)
        {
            self.app.update(cx, |state, cx| {
                state.raise_notice(tr(STOP_UNCONFIRMED_KEY), None, cx)
            });
            return;
        }
        // From now on no pane starts a turn on the session, and a pane whose resume reports it
        // ready stops. Another pane's handoff of the same session is already doing this.
        if !cx
            .default_global::<PanelSessionRegistry>()
            .handing_off
            .insert(registry_key.clone())
        {
            self.app.update(cx, |state, cx| {
                state.raise_notice(tr(HANDOFF_IN_PROGRESS_KEY), None, cx)
            });
            return;
        }
        self.shutdown_live_session();
        // Every process that holds the session stops first, also one a pop-out runs.
        let mut retiring = self.retiring_handles_for(&agent_id, Some(&session_id));
        retiring.extend(
            cx.default_global::<PanelSessionRegistry>()
                .live_handles(&agent_id, &session_id),
        );
        let epoch = self.agents_chat.generation;
        let key = self.agents_chat.loaded_key.clone();
        self.agents_chat.handoff_pending = Some(epoch);
        self.agents_chat.handoff_seq += 1;
        let handoff_seq = self.agents_chat.handoff_seq;
        cx.notify();
        cx.spawn(async move |this, cx| {
            // Wait until no process holds the session, collecting again after each round: a pane
            // whose resume began before the click registers its process only when it is ready.
            let mut unconfirmed = Vec::new();
            let mut handles = retiring;
            let mut rounds = 0;
            while !handles.is_empty() && rounds < 3 {
                rounds += 1;
                let waited = runtime::spawn(retire_handles(
                    std::mem::take(&mut handles),
                    Some(session_id.clone()),
                ));
                unconfirmed.extend(waited.await.unwrap_or_else(|_| vec![session_id.clone()]));
                let collected = this.update(cx, |this, cx| {
                    this.harvest_closed_sessions(cx);
                    let mut open = this.retiring_handles_for(&agent_id, Some(&session_id));
                    open.extend(
                        cx.default_global::<PanelSessionRegistry>()
                            .live_handles(&agent_id, &session_id),
                    );
                    open
                });
                match collected {
                    Ok(open) => handles = open,
                    Err(_) => break,
                }
            }
            // Left after the last round: a closed one has its result, a running one still holds
            // the session.
            for handle in &handles {
                if handle.is_closed() {
                    unconfirmed.extend(unconfirmed_of(Some(&session_id), handle));
                } else {
                    unconfirmed.push(session_id.clone());
                }
            }
            // Phase 1: after all processes holding `session_id` have stopped, verify state and
            // durably commit the detach fence to SQLite *before* spawning the terminal so a crash
            // or quit after launch cannot resurrect the session on restart.
            let detach_rx = this.update(cx, |this, cx| {
                this.harvest_closed_sessions(cx);
                this.sync_reset_generation(cx);
                let cleared = this.terminal_session_id().as_deref() != Some(session_id.as_str());
                let reset_pending = this.reset_pending_elsewhere(cx);
                let registry = cx.default_global::<PanelSessionRegistry>();
                registry.record_unconfirmed(
                    unconfirmed
                        .iter()
                        .map(|session| PanelSessionRegistry::key(&agent_id, session)),
                );
                if cleared
                    || registry.retired.contains_key(&registry_key)
                    || registry.handed_off.contains(&registry_key)
                {
                    registry.handing_off.remove(&registry_key);
                    if this.agents_chat.handoff_pending == Some(epoch) {
                        this.agents_chat.handoff_pending = None;
                    }
                    cx.notify();
                    return None;
                }
                if reset_pending {
                    registry.handing_off.remove(&registry_key);
                    if this.agents_chat.handoff_pending == Some(epoch) {
                        this.agents_chat.handoff_pending = None;
                    }
                    this.app.update(cx, |state, cx| {
                        state.raise_notice(tr(RESET_IN_PROGRESS_KEY), None, cx)
                    });
                    cx.notify();
                    return None;
                }
                if registry.unconfirmed.contains(&registry_key) {
                    registry.handing_off.remove(&registry_key);
                    if this.agents_chat.handoff_pending == Some(epoch) {
                        this.agents_chat.handoff_pending = None;
                    }
                    if this.agents_chat.session_id.as_deref() == Some(session_id.as_str())
                        && let Some((chat_id, loaded_agent)) = this.agents_chat.loaded_key.clone()
                    {
                        this.forget_unconfirmed_session(&chat_id, &loaded_agent, &session_id, cx);
                    }
                    this.app.update(cx, |state, cx| {
                        state.raise_notice(tr(STOP_UNCONFIRMED_KEY), None, cx)
                    });
                    cx.notify();
                    return None;
                }
                if this.agents_chat.generation != epoch
                    || this.agents_chat.loaded_key != key
                    || this.agents_chat.handoff_seq != handoff_seq
                {
                    registry.handing_off.remove(&registry_key);
                    if this.agents_chat.handoff_pending == Some(epoch) {
                        this.agents_chat.handoff_pending = None;
                    }
                    cx.notify();
                    return None;
                }
                let Some((chat_id, loaded_agent)) = this.agents_chat.loaded_key.clone() else {
                    registry.handing_off.remove(&registry_key);
                    if this.agents_chat.handoff_pending == Some(epoch) {
                        this.agents_chat.handoff_pending = None;
                    }
                    return None;
                };
                let store = this.app.read(cx).store.clone();
                let pane = &this.agents_chat;
                let restore_context_sent = pane.sent_initial_context;
                let write = PanelSessionWrite {
                    conversation_id: chat_id.clone(),
                    agent_id: loaded_agent.clone(),
                    generation: pane.store_generation,
                    session_id: SessionIdWrite::Detach {
                        expected: session_id.clone(),
                    },
                    context_sent: false,
                    handoff: HandoffWrite::Set(session_id.clone()),
                    destination: pane.loaded_destination.clone(),
                    destination_version: pane.destination_version,
                    turns: pane
                        .turns
                        .iter()
                        .filter_map(|turn| {
                            Some(PanelTurnWrite {
                                turn: turn.saved()?,
                                committed: turn.committed,
                                generations: turn.generations.clone(),
                            })
                        })
                        .collect(),
                };
                // A rollback stores it again if newer records evict the transcript meanwhile.
                let transcript = write.clone();
                let (result_tx, result_rx) = tokio::sync::oneshot::channel();
                let commit_store = store.clone();
                let expected_sid = session_id.clone();
                this.enqueue_panel_persist(
                    Box::new(move || {
                        let _ = result_tx.send(commit_panel_handoff(
                            &commit_store,
                            write,
                            &expected_sid,
                        ));
                    }),
                    cx,
                );
                Some((
                    store,
                    chat_id,
                    loaded_agent,
                    restore_context_sent,
                    transcript,
                    result_rx,
                ))
            });

            let Some((store, chat_id, loaded_agent, restore_context_sent, transcript, result_rx)) =
                (match detach_rx {
                    Ok(Some(tuple)) => Some(tuple),
                    Ok(None) => None,
                    Err(_) => {
                        let _ = cx.update(|cx| {
                            let registry = cx.default_global::<PanelSessionRegistry>();
                            registry.handing_off.remove(&registry_key);
                            registry.record_unconfirmed(
                                unconfirmed
                                    .iter()
                                    .map(|session| PanelSessionRegistry::key(&agent_id, session)),
                            );
                        });
                        None
                    }
                })
            else {
                return;
            };

            let commit_outcome = result_rx
                .await
                .unwrap_or_else(|_| Err("persistence queue closed".to_owned()));

            let commit = match commit_outcome {
                Ok(commit) => commit,
                Err(error) => {
                    let updated = this.update(cx, |this, cx| {
                        if this.agents_chat.handoff_pending == Some(epoch) {
                            this.agents_chat.handoff_pending = None;
                        }
                        cx.default_global::<PanelSessionRegistry>()
                            .handing_off
                            .remove(&registry_key);
                        this.app.update(cx, |state, cx| {
                            state.raise_notice(
                                tr_with(
                                    "conversation.agents.handoff_save_failed",
                                    &[("error", error.as_str())],
                                ),
                                None,
                                cx,
                            )
                        });
                        cx.notify();
                    });
                    if updated.is_err() {
                        let _ = cx.update(|cx| {
                            cx.default_global::<PanelSessionRegistry>()
                                .handing_off
                                .remove(&registry_key);
                        });
                    }
                    return;
                }
            };

            if commit.superseded {
                // Another pane replaced the session or its agent after this click: the store kept
                // what it had and wrote no fence. Nothing launches; the pane follows the store.
                let saved = commit.saved;
                let _ = this.update(cx, |this, cx| {
                    if this.agents_chat.handoff_pending == Some(epoch) {
                        this.agents_chat.handoff_pending = None;
                    }
                    cx.default_global::<PanelSessionRegistry>()
                        .handing_off
                        .remove(&registry_key);
                    if this.agents_chat.loaded_key.as_ref()
                        == Some(&(saved.conversation_id.clone(), saved.agent_id.clone()))
                        && this.agents_chat.store_generation == saved.generation
                        && this.agents_chat.loaded_destination == saved.destination
                    {
                        this.reconcile_with_commit(saved);
                    }
                    this.app.update(cx, |state, cx| {
                        state.raise_notice(tr(SESSION_REPLACED_ELSEWHERE_KEY), None, cx)
                    });
                    cx.notify();
                });
                return;
            }

            enum HandoffPhase2 {
                Launched,
                Rollback {
                    launch_failed: bool,
                    rx: Option<
                        tokio::sync::oneshot::Receiver<Result<Option<SavedPanelSession>, String>>,
                    >,
                },
            }

            // Phase 2: launch the terminal only after the durable detach succeeded. If the
            // handoff is cancelled before launch (agent/chat switch, pane close, sibling reset)
            // or launch fails immediately, conditionally roll back only what this commit changed.
            let rollback_store = store.clone();
            let rollback_transcript = transcript.clone();
            let rollback_sid = session_id.clone();
            let commit_gen = commit.saved.generation;
            let commit_number = commit.saved.handoff_number;
            let detached_session = commit.detached_session;
            let fenced = commit.fenced;
            let previous_handoff = commit.previous_handoff_session_id.clone();
            let rollback_prev_handoff = previous_handoff.clone();
            let phase2 = this.update(cx, |this, cx| {
                if this.agents_chat.handoff_pending == Some(epoch) {
                    this.agents_chat.handoff_pending = None;
                }
                this.harvest_closed_sessions(cx);
                this.sync_reset_generation(cx);
                let cleared = this.terminal_session_id().as_deref() != Some(session_id.as_str());
                let reset_pending = this.reset_pending_elsewhere(cx);
                let target_changed = terminal_target(cx) != authorized_target;
                let already_gone = {
                    let registry = cx.default_global::<PanelSessionRegistry>();
                    registry.retired.contains_key(&registry_key)
                        || registry.handed_off.contains(&registry_key)
                };
                if cleared
                    || reset_pending
                    || target_changed
                    || already_gone
                    || this.agents_chat.generation != epoch
                    || this.agents_chat.loaded_key != key
                    || this.agents_chat.handoff_seq != handoff_seq
                {
                    let rx = fenced.then(|| {
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        this.enqueue_panel_persist(
                            Box::new(move || {
                                let _ = tx.send(rollback_panel_handoff(
                                    &rollback_store,
                                    rollback_transcript,
                                    commit_gen,
                                    &rollback_sid,
                                    commit_number,
                                    detached_session,
                                    restore_context_sent,
                                    rollback_prev_handoff.as_deref(),
                                ));
                            }),
                            cx,
                        );
                        rx
                    });
                    cx.notify();
                    return HandoffPhase2::Rollback {
                        launch_failed: false,
                        rx,
                    };
                }
                let opened = authorized_target.as_ref().is_some_and(|target| {
                    crate::agents::open_panel_session(
                        &agent_id,
                        &session_id,
                        &target.environment,
                        cx,
                    )
                });
                if !opened {
                    let rx = fenced.then(|| {
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        this.enqueue_panel_persist(
                            Box::new(move || {
                                let _ = tx.send(rollback_panel_handoff(
                                    &rollback_store,
                                    rollback_transcript,
                                    commit_gen,
                                    &rollback_sid,
                                    commit_number,
                                    detached_session,
                                    restore_context_sent,
                                    rollback_prev_handoff.as_deref(),
                                ));
                            }),
                            cx,
                        );
                        rx
                    });
                    cx.notify();
                    return HandoffPhase2::Rollback {
                        launch_failed: true,
                        rx,
                    };
                }
                let registry = cx.default_global::<PanelSessionRegistry>();
                registry.handing_off.remove(&registry_key);
                registry.handed_off.insert(registry_key.clone());
                let chats = registry.chats_mut(&store);
                let key = (chat_id.clone(), loaded_agent.clone());
                chats.pending_handoff_rollbacks.remove(&key);
                chats.rolled_back_handoffs.remove(&key);
                this.agents_chat.session_id = None;
                this.agents_chat.detached_session = None;
                this.agents_chat.sent_initial_context = false;
                this.agents_chat.given_messages.clear();
                this.agents_chat.handoff_session_id = Some(session_id.clone());
                this.reconcile_with_commit(commit.saved);
                cx.notify();
                HandoffPhase2::Launched
            });

            let (launch_failed, rollback_result) = match phase2 {
                Ok(HandoffPhase2::Launched) => return,
                Ok(HandoffPhase2::Rollback { launch_failed, rx }) => {
                    let res = match rx {
                        Some(rx) => rx
                            .await
                            .unwrap_or_else(|_| Err("persistence queue closed".to_owned())),
                        None => Ok(None),
                    };
                    (launch_failed, res)
                }
                Err(_) => {
                    // The pane closed after the durable detach committed and before launch: run
                    // conditional rollback independently of the pane's lifetime so the session is
                    // not left fenced with no terminal launched.
                    let res = if fenced {
                        let bg_store = store.clone();
                        let bg_transcript = transcript.clone();
                        let bg_sid = session_id.clone();
                        let bg_prev_handoff = previous_handoff.clone();
                        runtime::spawn(async move {
                            rollback_panel_handoff(
                                &bg_store,
                                bg_transcript,
                                commit_gen,
                                &bg_sid,
                                commit_number,
                                detached_session,
                                restore_context_sent,
                                bg_prev_handoff.as_deref(),
                            )
                        })
                        .await
                        .unwrap_or_else(|error| Err(error.to_string()))
                    } else {
                        Ok(None)
                    };
                    (false, res)
                }
            };

            let persist_key = (chat_id.clone(), loaded_agent.clone());
            match rollback_result {
                Ok(restored) => {
                    let rolled_back_entry = restored
                        .as_ref()
                        .filter(|saved| {
                            saved.handoff_session_id.as_deref() != Some(session_id.as_str())
                        })
                        .map(|saved| (saved.generation, session_id.clone()));
                    let updated = this.update(cx, |this, cx| {
                        let registry = cx.default_global::<PanelSessionRegistry>();
                        registry.handing_off.remove(&registry_key);
                        let chats = registry.chats_mut(&store);
                        chats.pending_handoff_rollbacks.remove(&persist_key);
                        if let Some(entry) = rolled_back_entry.clone() {
                            chats
                                .rolled_back_handoffs
                                .insert(persist_key.clone(), entry);
                        }
                        if let Some(saved) = restored {
                            this.clear_detached_handoff_snapshot(
                                &persist_key,
                                saved.generation,
                                &session_id,
                            );
                            if this.agents_chat.loaded_key.as_ref() == Some(&persist_key)
                                && this.agents_chat.store_generation == saved.generation
                                && this.agents_chat.session_id.is_none()
                                && this.agents_chat.handoff_session_id.as_deref()
                                    == Some(session_id.as_str())
                            {
                                this.agents_chat.stored_session_id = saved.session_id.clone();
                                this.agents_chat.session_id = saved.session_id;
                                this.agents_chat.handoff_session_id = saved.handoff_session_id;
                                this.agents_chat.handoff_number = saved.handoff_number;
                                this.agents_chat.sent_initial_context = saved.context_sent;
                                cx.notify();
                            }
                        }
                    });
                    if updated.is_err() {
                        let _ = cx.update(|cx| {
                            let registry = cx.default_global::<PanelSessionRegistry>();
                            registry.handing_off.remove(&registry_key);
                            let chats = registry.chats_mut(&store);
                            chats.pending_handoff_rollbacks.remove(&persist_key);
                            if let Some(entry) = rolled_back_entry {
                                chats.rolled_back_handoffs.insert(persist_key, entry);
                            }
                        });
                    }
                }
                Err(rollback_error) => {
                    let pending = PendingHandoffRollback {
                        generation: commit_gen,
                        session_id: session_id.clone(),
                        handoff_number: commit_number,
                        restore_session: detached_session,
                        restore_context_sent,
                        previous_handoff_session_id: previous_handoff,
                        transcript,
                    };
                    let notice = if launch_failed {
                        tr_with(
                            "conversation.agents.handoff_rollback_failed",
                            &[("error", rollback_error.as_str())],
                        )
                    } else {
                        tr_with(
                            "conversation.agents.handoff_cancel_rollback_failed",
                            &[("error", rollback_error.as_str())],
                        )
                    };
                    let updated = this.update(cx, |this, cx| {
                        let registry = cx.default_global::<PanelSessionRegistry>();
                        registry.handing_off.remove(&registry_key);
                        registry
                            .chats_mut(&store)
                            .pending_handoff_rollbacks
                            .insert(persist_key.clone(), pending.clone());
                        this.app
                            .update(cx, |state, cx| state.raise_notice(notice, None, cx));
                        cx.notify();
                    });
                    if updated.is_err() {
                        let _ = cx.update(|cx| {
                            let registry = cx.default_global::<PanelSessionRegistry>();
                            registry.handing_off.remove(&registry_key);
                            registry
                                .chats_mut(&store)
                                .pending_handoff_rollbacks
                                .insert(persist_key, pending);
                        });
                    }
                }
            }
        })
        .detach();
    }

    fn ensure_agents_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.agents_chat.input.is_none()
            && let Some(chat_id) = self.copilot_chat_id()
            && let Some((input, events)) = self.agents_chat.unsent.remove(&chat_id)
        {
            self.agents_chat.input = Some(input);
            self.agents_chat._input_events = events;
        }
        if let Some(input) = &self.agents_chat.input {
            let placeholder = input_placeholder(cx);
            input.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx)
            });
            return;
        }
        let placeholder = input_placeholder(cx);
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    if this.is_agents_chat_busy() {
                        return;
                    }
                    let prompt = input.read(cx).value().trim().to_owned();
                    if !prompt.is_empty() && this.ask_agents_chat(prompt, cx) {
                        input.update(cx, |input, cx| input.set_value("", window, cx));
                    }
                }
            },
        );
        self.agents_chat.input = Some(input);
        self.agents_chat._input_events = Some(subscription);
    }

    pub(super) fn agents_chat_label(&self, _cx: &App) -> String {
        if self.agents_chat.open {
            tr("conversation.agents.close")
        } else {
            tr("conversation.agents.open")
        }
    }

    pub(super) fn agents_chat_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.copilot_chat_id()?;
        let open = self.agents_chat.open;
        let label = self.agents_chat_label(cx);
        Some(
            Button::new("agents-chat-toggle")
                .child(icon(IconName::Bot, LOGO_BUTTON, theme::text_muted()))
                .ghost()
                .size(px(BUTTON_SIZE))
                .rounded(px(8.))
                .when(open, |button| button.selected(true))
                .tooltip(label)
                .debug_selector(|| AGENTS_CHAT_BUTTON_TAG.into())
                .on_click(cx.listener(|this, _, window, cx| this.toggle_agents_chat(window, cx)))
                .into_any_element(),
        )
    }

    /// Without listing the models of its agent, which the tests of the app cannot wait for.
    #[cfg(any(test, feature = "test-support"))]
    pub fn mark_agents_chat_open(&mut self) {
        self.agents_chat.open = true;
    }

    /// A turn of an API agent that never ends by itself. Returns what tells that it was stopped.
    #[cfg(test)]
    pub fn mark_agents_turn_running(&mut self) -> Arc<AtomicBool> {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        self.agents_chat.stop = Some(ActiveTurnStop {
            token: 1,
            cancelled: cancelled.clone(),
            stop_signal: Arc::new(tokio::sync::Notify::new()),
            stopping: false,
            kind: AgentsStop::Api(runtime.spawn(std::future::pending::<()>()).abort_handle()),
        });
        cancelled
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn is_agents_chat_open(&self) -> bool {
        self.agents_chat.open
    }

    pub(super) fn toggle_agents_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.agents_chat.open = !self.agents_chat.open;
        if self.agents_chat.open {
            self.restore_agents_chat_if_needed(cx);
            self.ensure_agents_chat_models(ModelLoadPolicy::RetryFailed, cx);
            self.ensure_agents_input(window, cx);
            self.channel_details_open = false;
            self.find_panel = None;
            self.find_subscription = None;
            if let Some(input) = &self.agents_chat.input {
                input.update(cx, |input, cx| input.focus(window, cx));
            }
        } else {
            self.interrupt_agents_chat();
            self.cancel_pending_handoff();
        }
        cx.notify();
    }

    pub(super) fn close_agents_chat(&mut self) {
        self.agents_chat.open = false;
        self.interrupt_agents_chat();
        self.cancel_pending_handoff();
    }

    /// The pane is hidden and may come back: its panel stays open with what it shows, but no agent
    /// goes on where nobody can stop it.
    pub fn stop_agents_turn(&mut self, cx: &mut Context<Self>) {
        self.interrupt_agents_chat();
        self.cancel_pending_handoff();
        cx.notify();
    }

    /// The pane's window is closing, or stops showing its chat. What streamed so far is saved as a stopped answer, the turn
    /// is interrupted, its actor retired, and the pane's claims on native sessions released.
    /// The actors still tearing down are handed to the shared registry, so the other panes wait
    /// for them before they reuse a session and record the ones that could not be stopped.
    pub fn dispose_agents_chat(&mut self, cx: &mut Context<Self>) {
        self.persist_in_flight_partial(cx);
        self.agents_chat.open = false;
        self.interrupt_agents_chat();
        self.cancel_pending_handoff();
        self.shutdown_live_session();
        self.harvest_closed_sessions(cx);
        let retiring = std::mem::take(&mut self.agents_chat.retiring_sessions);
        let pane = cx.entity_id();
        let registry = cx.default_global::<PanelSessionRegistry>();
        registry.release_pane_active_turns(pane);
        for (session, agent, handle) in retiring {
            if let Some(session) = session {
                registry.register_live(&agent, &session, handle);
            }
        }
    }

    /// The app quits. Like [`Self::dispose_agents_chat`]; the future ends once the answer so far is
    /// saved and the agents are stopped, and the app waits a moment for it.
    pub(super) fn quit_agents_chat(
        &mut self,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = ()> + use<> {
        let pane = &self.agents_chat;
        let closing: Vec<_> = pane
            .live_session
            .iter()
            .map(|live| live.interrupt.clone())
            .chain(
                pane.retiring_sessions
                    .iter()
                    .map(|(_, _, handle)| handle.clone()),
            )
            .collect();
        self.dispose_agents_chat(cx);
        let (saved_tx, saved_rx) = tokio::sync::oneshot::channel();
        if self.agents_chat.persist_tx.is_some() {
            let saved = Box::new(move || {
                let _ = saved_tx.send(());
            });
            self.enqueue_panel_persist(saved, cx);
        }
        async move {
            // An error means there was nothing to save.
            let _ = saved_rx.await;
            for handle in closing {
                handle.wait_closed().await;
            }
        }
    }

    /// Closing the panel cancels an Open in terminal that has not launched yet. Its next phase sees
    /// the new sequence and stops; if its detach was already stored, it is rolled back.
    fn cancel_pending_handoff(&mut self) {
        if self.agents_chat.handoff_pending.take().is_some() {
            self.agents_chat.handoff_seq += 1;
        }
    }

    /// Called when agent settings change so editing `chat_agent_id` in Settings updates an open panel.
    pub(super) fn sync_agents_chat_selection(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.agents_chat.open && self.agents_chat.loaded_key.is_none() {
            return false;
        }
        let shown = self.agents_chat.loaded_key.clone();
        let changed = self.restore_agents_chat_if_needed(cx);
        if changed {
            self.agents_chat.placeholder_stale = true;
        }
        // Only for another agent. Listing the models runs the agent's command, or sends its key,
        // and an edit of the shown one arrives here letter by letter: its models are listed when
        // the panel is opened again, or on Refresh.
        if self.agents_chat.open && self.agents_chat.loaded_key != shown {
            self.ensure_agents_chat_models(ModelLoadPolicy::RetryFailed, cx);
        }
        changed
    }

    /// Names the agent the next question goes to, keeping whatever the user typed.
    pub(super) fn refresh_agents_placeholder(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !std::mem::take(&mut self.agents_chat.placeholder_stale) {
            return;
        }
        if let Some(input) = &self.agents_chat.input {
            let placeholder = input_placeholder(cx);
            input.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx)
            });
        }
    }

    fn ensure_agents_chat_models(&mut self, policy: ModelLoadPolicy, cx: &mut Context<Self>) {
        // Avoid spawning host CLIs or external Tokio threads under GPUI's deterministic TestScheduler.
        if cfg!(test) {
            return;
        }
        let Some(profile) = crate::agents::chat_agent_profile(cx) else {
            return;
        };
        if let Some(cached) = self.agents_chat.model_cache.get(&profile.id)
            && lists_same_models(&cached.profile, &profile)
        {
            match policy {
                ModelLoadPolicy::RetryFailed
                    if !matches!(cached.state, AgentModelsState::Failed) =>
                {
                    return;
                }
                ModelLoadPolicy::RetryFailed | ModelLoadPolicy::Force => {}
            }
        }
        // Listing models sends the key: never in cleartext to another computer.
        if crate::agents::cleartext_endpoint(&profile).is_some() {
            self.agents_chat.next_model_probe_token += 1;
            self.agents_chat.model_cache.insert(
                profile.id.clone(),
                CachedAgentModels {
                    token: self.agents_chat.next_model_probe_token,
                    profile,
                    state: AgentModelsState::Failed,
                },
            );
            cx.notify();
            return;
        }
        let agent_id = profile.id.clone();
        let expected_profile = profile.clone();
        self.agents_chat.next_model_probe_token += 1;
        let token = self.agents_chat.next_model_probe_token;
        self.agents_chat.model_cache.insert(
            agent_id.clone(),
            CachedAgentModels {
                token,
                profile: expected_profile.clone(),
                state: AgentModelsState::Loading,
            },
        );
        cx.notify();
        let app = self.app.downgrade();
        cx.spawn(async move |this, cx| {
            let outcome =
                runtime::spawn(async move { agents::list_panel_models(&profile).await }).await;
            // Also when the list is no longer wanted or its window was closed: the agent may be
            // running either way.
            if outcome.as_ref().is_ok_and(|listed| listed.stop_unconfirmed) {
                let _ = app.update(cx, |state, cx| {
                    state.raise_notice(tr("conversation.agents.models_stop_unconfirmed"), None, cx)
                });
            }
            let _ = this.update(cx, |this, cx| {
                let matches = this
                    .agents_chat
                    .model_cache
                    .get(&agent_id)
                    .is_some_and(|cached| {
                        cached.token == token && cached.profile == expected_profile
                    });
                if !matches {
                    return;
                }
                // The list stands when the stop is unconfirmed: the notice above says so.
                let state = match outcome {
                    Ok(agents::ProbeOutcome {
                        result: Ok(models), ..
                    }) => AgentModelsState::Loaded(models),
                    _ => AgentModelsState::Failed,
                };
                this.agents_chat.model_cache.insert(
                    agent_id,
                    CachedAgentModels {
                        token,
                        profile: expected_profile,
                        state,
                    },
                );
                cx.notify();
            });
        })
        .detach();
    }

    fn select_agents_chat_model(
        &mut self,
        agent_id: String,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        // For API agents, choosing the profile's own configured model clears the override so
        // later model edits in Settings take effect instead of staying shadowed.
        let normalized = match model {
            Some(chosen) => {
                let matches_profile_default = crate::agents::chat_agents(cx)
                    .into_iter()
                    .find(|agent| agent.id == agent_id)
                    .and_then(|agent| api_configured_model(&agent))
                    .is_some_and(|configured| configured == chosen);
                (!matches_profile_default).then_some(chosen)
            }
            None => None,
        };
        crate::agents::set_chat_agent_model(agent_id, normalized, cx);
        cx.notify();
    }

    fn interrupt_agents_chat(&mut self) {
        let Some(active) = self.agents_chat.stop.as_mut() else {
            return;
        };
        active.cancelled.store(true, Ordering::SeqCst);
        // `notify_one` stores a permit when the worker is not waiting yet, so a Stop that lands
        // between its `cancelled` check and its `notified()` still arms the fallback. Only this
        // turn's worker waits on this `Notify`.
        active.stop_signal.notify_one();
        if active.stopping {
            return;
        }
        active.stopping = true;
        match &active.kind {
            AgentsStop::Panel(handle) => handle.interrupt(),
            AgentsStop::Api(handle) => handle.abort(),
        }
    }

    /// Queues the live session's shutdown and remembers it until its teardown has finished, so
    /// nothing reuses its native session while the old process may still hold it.
    fn shutdown_live_session(&mut self) {
        // Closed entries are pruned by `harvest_closed_sessions`, which first records the
        // sessions they could not confirm stopped.
        if let Some(live) = self.agents_chat.live_session.take() {
            retire_in_background(&live.interrupt);
            // The session the process holds: the one it was started on or reported, which can
            // differ from the pane's after it followed the store to another one. A session New
            // chat cleared mid-answer is still the one the process holds.
            let ran = live
                .native_session
                .clone()
                .or_else(|| self.agents_chat.session_id.clone())
                .or_else(|| self.agents_chat.retire_after_turn.clone());
            self.agents_chat
                .retiring_sessions
                .push((ran, live.agent_id.clone(), live.interrupt));
        }
    }

    /// Records in the shared registry every session an actor could not confirm stopped (a running
    /// actor reports them too), then drops the actors that have finished. Runs before a session
    /// is reused or handed off, and when a turn reports or settles a session.
    fn harvest_closed_sessions(&mut self, cx: &mut Context<Self>) {
        let mut found = Vec::new();
        if let Some(live) = &self.agents_chat.live_session {
            for session in live.interrupt.unconfirmed_sessions() {
                found.push((live.agent_id.clone(), session));
            }
        }
        self.agents_chat
            .retiring_sessions
            .retain(|(label, agent, handle)| {
                // Closure is read first: an actor that closes after it is kept is read again at
                // the next harvest, so a stop it fails on its way out is never lost.
                let closed = handle.is_closed();
                for session in unconfirmed_of(label.as_deref(), handle) {
                    found.push((agent.clone(), session));
                }
                !closed
            });
        let store = self.app.read(cx).store.clone();
        follow_panel_store(&store, cx);
        let registry = cx.default_global::<PanelSessionRegistry>();
        registry.record_unconfirmed(found);
        registry.harvest();
    }

    /// What the panes of this org share about its chats.
    fn panel_chats<'a>(&self, cx: &'a App) -> Option<&'a PanelChats> {
        cx.try_global::<PanelSessionRegistry>()?
            .chats(&self.app.read(cx).store)
    }

    fn panel_chats_mut<'a>(&self, cx: &'a mut App) -> &'a mut PanelChats {
        let store = self.app.read(cx).store.clone();
        cx.default_global::<PanelSessionRegistry>()
            .chats_mut(&store)
    }

    /// Another pane's New chat for this pane's chat and agent is not stored yet.
    fn reset_pending_elsewhere(&self, cx: &Context<Self>) -> bool {
        let Some(key) = &self.agents_chat.loaded_key else {
            return false;
        };
        self.panel_chats(cx)
            .is_some_and(|chats| chats.reset_pending_elsewhere(key, cx.entity_id()))
    }

    /// New chat ran for this pane's chat and agent in another pane of this app: drop the cleared
    /// transcript and session before asking or saving, as a commit of the reset would.
    fn sync_reset_generation(&mut self, cx: &Context<Self>) {
        let Some((chat_id, agent_id)) = self.agents_chat.loaded_key.clone() else {
            return;
        };
        let pane = cx.entity_id();
        let Some(generation) = self.panel_chats(cx).and_then(|chats| {
            let key = (chat_id.clone(), agent_id.clone());
            // The pane's own reset is not settled, or it restored the record of a reset that
            // is stored but not published yet: it holds a newer generation than the shared
            // one and keeps it.
            if chats.reset_pending_in(&key, pane)
                || chats.is_pending_generation(&key, self.agents_chat.store_generation)
            {
                return None;
            }
            chats.generations.get(&key).copied()
        }) else {
            return;
        };
        if generation == self.agents_chat.store_generation {
            return;
        }
        self.reconcile_with_commit(SavedPanelSession {
            conversation_id: chat_id,
            agent_id,
            session_id: None,
            context_sent: false,
            revision: 0,
            generation,
            handoff_session_id: None,
            handoff_number: 0,
            earlier_handoffs: Vec::new(),
            destination: self.agents_chat.loaded_destination.clone(),
            destination_version: self.agents_chat.destination_version,
            turns: Vec::new(),
            updated_at: Utc::now(),
        });
    }

    /// Called right before a running answer settles, however it ends. An answer New chat in
    /// another pane did not cut off stays, unlike those that were settled before it. The pane may
    /// not know of that New chat yet: one that is stored is adopted now, while the answer still
    /// counts as running; for each that is not stored yet the turn notes that it belongs to it too.
    fn settling_agents_chat_turn(&mut self, cx: &Context<Self>) {
        self.sync_reset_generation(cx);
        let Some(key) = &self.agents_chat.loaded_key else {
            return;
        };
        let Some(chats) = self.panel_chats(cx) else {
            return;
        };
        for token in chats.resets_elsewhere(key, cx.entity_id()) {
            for turn in &mut self.agents_chat.turns {
                if turn.answer.is_running() {
                    turn.generations.push(token);
                }
            }
        }
    }

    /// Handles of retired actors (still tearing down, or closed and not harvested yet) that ran
    /// `session_id`.
    fn retiring_handles_for(
        &self,
        agent_id: &str,
        session_id: Option<&str>,
    ) -> Vec<agents::PanelInterruptHandle> {
        let Some(session_id) = session_id else {
            return Vec::new();
        };
        self.agents_chat
            .retiring_sessions
            .iter()
            // Closed ones too, as in `PanelSessionRegistry::live_handles`. Two agents can name
            // their sessions alike: only this agent's count.
            .filter(|(retired, agent, _)| {
                agent == agent_id && retired.as_deref() == Some(session_id)
            })
            .map(|(_, _, handle)| handle.clone())
            .collect()
    }

    fn persist_in_flight_partial(&mut self, cx: &mut Context<Self>) {
        let Some((chat_id, agent_id)) = self.agents_chat.loaded_key.clone() else {
            return;
        };
        self.settling_agents_chat_turn(cx);
        let mut converted = false;
        for turn in &mut self.agents_chat.turns {
            if let AgentsAnswer::Streaming { text, .. } = &turn.answer
                && !text.trim().is_empty()
            {
                let partial = text.clone();
                turn.answer = AgentsAnswer::stopped(partial, false);
                converted = true;
            }
        }
        if converted {
            self.persist_agents_chat_tracked(&chat_id, &agent_id, cx);
        }
    }

    fn enqueue_panel_persist(&mut self, job: PanelPersistJob, cx: &App) {
        self.enqueue_panel_persist_after(ResetWrites::new(), job, cx);
    }

    /// Queues `job` to run once `resets` have ended. Every pane has a queue of its own, so only
    /// this orders a write behind another pane's. A write waits only for resets queued before it:
    /// two queues never wait for each other.
    fn enqueue_panel_persist_after(&mut self, resets: ResetWrites, job: PanelPersistJob, cx: &App) {
        let mut job = (resets, job);
        if let Some(tx) = &self.agents_chat.persist_tx {
            match tx.send(job) {
                Ok(()) => return,
                Err(error) => job = error.0,
            }
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(ResetWrites, PanelPersistJob)>();
        let _ = tx.send(job);
        self.agents_chat.persist_tx = Some(tx);
        cx.background_executor()
            .spawn(async move {
                while let Some((resets, job)) = rx.recv().await {
                    for mut reset in resets {
                        while reset.changed().await.is_ok() {}
                    }
                    job();
                }
            })
            .detach();
    }

    pub(super) fn reset_agents_chat(&mut self, cx: &mut Context<Self>) {
        self.persist_in_flight_partial(cx);
        self.interrupt_agents_chat();
        self.shutdown_live_session();
        let pane_id = cx.entity_id();
        cx.default_global::<PanelSessionRegistry>()
            .release_pane_active_turns(pane_id);
        let mut unsent = std::mem::take(&mut self.agents_chat.unsent);
        let shown_chat = self
            .agents_chat
            .loaded_key
            .take()
            .map(|(chat_id, _)| chat_id);
        if let Some(input) = self.agents_chat.input.take()
            && let Some(chat_id) = shown_chat.or_else(|| self.copilot_chat_id())
            && !input.read(cx).value().trim().is_empty()
        {
            let events = self.agents_chat._input_events.take();
            unsent.insert(chat_id, (input, events));
        }
        let model_cache = std::mem::take(&mut self.agents_chat.model_cache);
        let persist_tx = self.agents_chat.persist_tx.take();
        let session_snapshots = std::mem::take(&mut self.agents_chat.session_snapshots);
        let retiring_sessions = std::mem::take(&mut self.agents_chat.retiring_sessions);
        self.agents_chat = AgentsChatPane {
            unsent,
            model_cache,
            retiring_sessions,
            next_model_probe_token: self.agents_chat.next_model_probe_token,
            generation: self.agents_chat.generation + 1,
            next_turn_token: self.agents_chat.next_turn_token + 1,
            next_persist_seq: self.agents_chat.next_persist_seq,
            persist_tx,
            session_snapshots,
            ..AgentsChatPane::default()
        };
    }

    fn new_agents_chat(&mut self, cx: &mut Context<Self>) {
        self.interrupt_agents_chat();
        self.shutdown_live_session();
        let pane_id = cx.entity_id();
        cx.default_global::<PanelSessionRegistry>()
            .release_pane_active_turns(pane_id);
        self.agents_chat.generation += 1;
        // The reset below stores this fresh generation, so saves queued after it carry the one
        // the store will hold without waiting for its result.
        let previous_generation = self.agents_chat.store_generation;
        let generation_token = new_generation_token();
        self.agents_chat.store_generation = generation_token;
        // Every pane of this app learns the reset at once. Both entries are undone if the store
        // keeps the old record.
        let mut newly_retired = Vec::new();
        let pane = cx.entity_id();
        if let Some((chat_id, agent_id)) = &self.agents_chat.loaded_key {
            let key = (chat_id.clone(), agent_id.clone());
            self.panel_chats_mut(cx)
                .begin_reset(key, generation_token, pane);
            let registry = cx.default_global::<PanelSessionRegistry>();
            for session in [
                self.agents_chat.session_id.clone(),
                self.agents_chat.retire_after_turn.clone(),
            ]
            .into_iter()
            .flatten()
            {
                let key = PanelSessionRegistry::key(agent_id, &session);
                registry
                    .retired
                    .entry(key.clone())
                    .or_default()
                    .insert(generation_token);
                newly_retired.push(key);
            }
        }
        if let Some((chat_id, agent_id)) = self.agents_chat.loaded_key.clone().or_else(|| {
            Some((
                self.copilot_chat_id()?,
                crate::agents::chat_agent_profile(cx)?.id,
            ))
        }) {
            self.agents_chat.next_persist_seq += 1;
            let seq = self.agents_chat.next_persist_seq;
            let epoch = self.agents_chat.generation;
            let key = (chat_id.clone(), agent_id.clone());
            let cleared = SavedPanelSession {
                conversation_id: chat_id.clone(),
                agent_id: agent_id.clone(),
                session_id: None,
                context_sent: false,
                revision: 0,
                generation: self.agents_chat.store_generation,
                handoff_session_id: None,
                handoff_number: 0,
                earlier_handoffs: Vec::new(),
                destination: self.agents_chat.loaded_destination.clone(),
                destination_version: self.agents_chat.destination_version,
                turns: Vec::new(),
                updated_at: Utc::now(),
            };
            self.agents_chat
                .session_snapshots
                .insert(key.clone(), PanelSnapshot::committed(seq, cleared));
            let store = self.app.read(cx).store.clone();
            let destination = self.agents_chat.loaded_destination.clone();
            let destination_version = self.agents_chat.destination_version;
            let (result_tx, result_rx) = tokio::sync::oneshot::channel();
            let (writing, write) = tokio::sync::watch::channel(());
            // Stored in the order they were clicked, also from other panes: an earlier one that
            // came last would clear what was asked since.
            let chats = self.panel_chats_mut(cx);
            let earlier = chats.reset_writes(&key);
            chats.track_reset_write(key.clone(), write);
            let org = store.clone();
            self.enqueue_panel_persist_after(
                earlier,
                Box::new(move || {
                    let _ = result_tx.send(reset_panel_session(
                        &store,
                        &chat_id,
                        &agent_id,
                        generation_token,
                        destination,
                        destination_version,
                    ));
                    drop(writing);
                }),
                cx,
            );
            cx.spawn(async move |this, cx| {
                let result = result_rx.await;
                // The shared state is settled even when this pane closed meanwhile.
                let mut previous_generation = previous_generation;
                let superseded = cx.update(|cx| {
                    let registry = cx.default_global::<PanelSessionRegistry>();
                    let stored = match &result {
                        Ok(Ok((committed, sequence))) => Some((committed.generation, *sequence)),
                        _ => None,
                    };
                    let chats = registry.chats_mut(&org);
                    chats.settle_reset(&key, generation_token, stored);
                    match &result {
                        // Another New chat is now the one the panes follow: this result is
                        // stale and must not take the pane back to this reset's generation.
                        Ok(Ok((committed, _))) => {
                            return chats.generations.get(&key) != Some(&committed.generation);
                        }
                        _ => {
                            previous_generation =
                                chats.reset_failed(&key, generation_token, previous_generation);
                            // The store kept the old record and its session: so does this app.
                            // Only this reset's claim goes: a session another New chat cleared
                            // too stays cleared.
                            for retired in &newly_retired {
                                if let Some(claims) = registry.retired.get_mut(retired) {
                                    claims.remove(&generation_token);
                                    if claims.is_empty() {
                                        registry.retired.remove(retired);
                                    }
                                }
                            }
                        }
                    }
                    false
                });
                let Ok(outcome) = result else {
                    return;
                };
                let outcome = outcome.map(|(committed, _)| committed);
                let _ = this.update(cx, |this, cx| {
                    if superseded {
                        // Only the bookkeeping of this write; the pane follows the newer reset.
                        if this
                            .agents_chat
                            .session_snapshots
                            .get(&key)
                            .is_some_and(|snapshot| snapshot.seq == seq)
                        {
                            this.agents_chat.session_snapshots.remove(&key);
                        }
                        this.sync_reset_generation(cx);
                        cx.notify();
                        return;
                    }
                    if outcome.is_err()
                        && this.agents_chat.store_generation == generation_token
                        && this.agents_chat.loaded_key.as_ref() == Some(&key)
                    {
                        this.agents_chat.store_generation = previous_generation;
                        if this.agents_chat.generation == epoch
                            || this.agents_chat.loaded_snapshot_seq == Some(seq)
                        {
                            let store = this.app.read(cx).store.clone();
                            let expected_dest = this.agents_chat.loaded_destination.clone();
                            let restored =
                                find_panel_session(&store, &key.0, &key.1).filter(|record| {
                                    record.generation == previous_generation
                                        && (record.destination == expected_dest
                                            || (record.destination.is_none()
                                                && expected_dest.is_none()))
                                });
                            if let Some(saved) = restored {
                                this.load_saved_panel_session(Some(saved));
                                cx.notify();
                            }
                        }
                    }
                    this.apply_panel_commit(&key, seq, epoch, outcome, cx)
                });
            })
            .detach();
        }
        self.agents_chat.session_id = None;
        self.agents_chat.retire_after_turn = None;
        self.agents_chat.loaded_snapshot_seq = None;
        self.agents_chat.detached_session = None;
        self.agents_chat.handoff_session_id = None;
        self.agents_chat.sent_initial_context = false;
        self.agents_chat.given_messages.clear();
        self.agents_chat.turns.clear();
        cx.notify();
    }

    /// Ensures the pane's loaded transcript and live session match the current `(chat, agent)`.
    /// Returns true if the loaded key changed.
    fn restore_agents_chat_if_needed(&mut self, cx: &mut Context<Self>) -> bool {
        let (Some(chat_id), Some(profile)) = (
            self.copilot_chat_id(),
            crate::agents::chat_agent_profile(cx),
        ) else {
            if self.agents_chat.loaded_key.is_some() {
                self.persist_in_flight_partial(cx);
                self.interrupt_agents_chat();
                self.shutdown_live_session();
                self.agents_chat.loaded_key = None;
                self.load_saved_panel_session(None);
                self.agents_chat.generation += 1;
                return true;
            }
            return false;
        };
        let key = (chat_id.clone(), profile.id.clone());
        let expected_destination = profile.destination();
        self.retry_pending_handoff_rollback(&chat_id, &profile.id, cx);
        self.sync_rolled_back_handoff(cx);
        if std::mem::take(&mut self.agents_chat.unread) {
            self.agents_chat.loaded_key = None;
        }
        if self.agents_chat.loaded_key.as_ref() == Some(&key) {
            if self.agents_chat.loaded_destination == expected_destination {
                self.sync_reset_generation(cx);
                return false;
            }
            // The API profile's destination (`base_url` / backend) changed in place in Settings:
            // clear in-memory history and advance the shared destination version so prior
            // Teams-derived Q&A is never replayed to the new URL and stale sibling saves cannot
            // overwrite the new destination's record.
            self.interrupt_agents_chat();
            self.shutdown_live_session();
            let store_gen = self.agents_chat.store_generation;
            let held = self.agents_chat.destination_version;
            let next_ver = self.panel_chats_mut(cx).destination_changed_to(
                &chat_id,
                &profile.id,
                &expected_destination,
                held,
            );
            self.load_saved_panel_session(None);
            self.agents_chat.store_generation = store_gen;
            self.agents_chat.loaded_destination = expected_destination;
            self.agents_chat.destination_version = next_ver;
            self.agents_chat.generation += 1;
            return true;
        }
        if self.agents_chat.loaded_key.is_some() {
            self.persist_in_flight_partial(cx);
            self.interrupt_agents_chat();
            self.shutdown_live_session();
            self.agents_chat.generation += 1;
        }
        self.agents_chat.loaded_key = Some(key.clone());
        let (saved, pending, snapshot_seq, confirmed_session) =
            match self.agents_chat.session_snapshots.get(&key) {
                Some(snapshot) => (
                    snapshot.session.clone(),
                    snapshot.pending.clone(),
                    Some(snapshot.seq),
                    Some(snapshot.confirmed_session_id.clone()),
                ),
                None => {
                    let store = self.app.read(cx).store.clone();
                    // A handoff the app quit in the middle of stays one: the terminal may have
                    // opened. The user can take the session back (`take_back_session`).
                    let saved = load_panel_session(&store, &chat_id, &profile.id);
                    let saved = saved.unwrap_or_else(|error| {
                        log::warn!("agents: a saved chat could not be read: {error}");
                        self.agents_chat.unread = true;
                        None
                    });
                    (saved, HashMap::new(), None, None)
                }
            };
        let (saved, mismatched_destination) = match saved {
            Some(record)
                if record.destination != expected_destination
                    && (record.destination.is_some() || expected_destination.is_some()) =>
            {
                let next_ver = self.panel_chats_mut(cx).destination_changed_to(
                    &chat_id,
                    &profile.id,
                    &expected_destination,
                    record.destination_version,
                );
                (
                    Some(SavedPanelSession {
                        session_id: None,
                        context_sent: false,
                        handoff_session_id: None,
                        destination: expected_destination.clone(),
                        destination_version: next_ver,
                        turns: Vec::new(),
                        ..record
                    }),
                    true,
                )
            }
            other => (other, false),
        };
        self.load_saved_panel_session(saved);
        if let Some(confirmed) = confirmed_session.filter(|_| !mismatched_destination) {
            self.agents_chat.stored_session_id = confirmed;
        }
        let held = self.agents_chat.destination_version;
        self.agents_chat.destination_version = self.panel_chats_mut(cx).destination_version(
            &chat_id,
            &profile.id,
            &expected_destination,
            held,
        );
        self.agents_chat.loaded_destination = expected_destination;
        self.agents_chat.loaded_snapshot_seq = if mismatched_destination {
            None
        } else {
            snapshot_seq
        };
        for turn in &mut self.agents_chat.turns {
            if let Some(generations) = pending.get(&turn.id) {
                turn.committed = false;
                turn.generations.clone_from(generations);
            }
        }
        // The store may not hold a reset another pane queued yet.
        self.sync_reset_generation(cx);
        self.agents_chat.scroll.scroll_to_bottom();
        true
    }

    /// Replaces the pane's transcript and session state with `saved` (or an empty chat).
    fn load_saved_panel_session(&mut self, saved: Option<SavedPanelSession>) {
        let pane = &mut self.agents_chat;
        pane.detached_session = None;
        pane.retire_after_turn = None;
        pane.loaded_snapshot_seq = None;
        pane.refreshed_revision = None;
        pane.reconciled_seq = None;
        pane.given_messages.clear();
        match saved {
            Some(saved) => {
                pane.sent_initial_context =
                    saved.context_sent || (!saved.turns.is_empty() && saved.session_id.is_some());
                pane.stored_session_id = saved.session_id.clone();
                pane.session_id = saved.session_id;
                pane.store_generation = saved.generation;
                pane.handoff_session_id = saved.handoff_session_id;
                pane.handoff_number = saved.handoff_number;
                pane.destination_version = saved.destination_version;
                pane.turns = saved
                    .turns
                    .into_iter()
                    .map(|turn| AgentsChatTurn::restored(turn, saved.generation))
                    .collect();
            }
            None => {
                pane.session_id = None;
                pane.stored_session_id = None;
                pane.store_generation = 0;
                pane.handoff_session_id = None;
                pane.handoff_number = 0;
                pane.destination_version = 0;
                pane.sent_initial_context = false;
                pane.turns.clear();
            }
        }
    }

    /// Queues a save of the loaded transcript and reconciles the pane and its snapshot with
    /// whatever the store commits (which may include turns other views saved).
    fn persist_agents_chat_tracked(
        &mut self,
        chat_id: &str,
        agent_id: &str,
        cx: &mut Context<Self>,
    ) {
        if self
            .agents_chat
            .loaded_key
            .as_ref()
            .is_some_and(|(chat, agent)| chat == chat_id && agent == agent_id)
        {
            self.sync_reset_generation(cx);
        }
        let Some((key, seq, result_rx)) = self.enqueue_upsert_agents_chat(chat_id, agent_id, cx)
        else {
            return;
        };
        let epoch = self.agents_chat.generation;
        cx.spawn(async move |this, cx| {
            let Ok(outcome) = result_rx.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.apply_panel_commit(&key, seq, epoch, outcome, cx)
            });
        })
        .detach();
    }

    /// Applies the result of a queued store write. The snapshot for `key` is replaced (success) or
    /// dropped (failure) only if no newer write has replaced it since. The live pane is reconciled
    /// only while it still shows `key` in the same epoch (no chat switch or New chat since).
    fn apply_panel_commit(
        &mut self,
        key: &(String, String),
        seq: u64,
        epoch: u64,
        outcome: Result<SavedPanelSession, String>,
        cx: &mut Context<Self>,
    ) {
        let latest_write = self
            .agents_chat
            .session_snapshots
            .get(key)
            .is_some_and(|snapshot| snapshot.seq == seq);
        let committed = match outcome {
            Ok(committed) => committed,
            Err(error) => {
                if latest_write {
                    // Disk stays authoritative: the next restore reads it again.
                    self.agents_chat.session_snapshots.remove(key);
                }
                self.app.update(cx, |state, cx| {
                    state.raise_notice(
                        tr_with(
                            "conversation.agents.history_save_failed",
                            &[("error", error.as_str())],
                        ),
                        None,
                        cx,
                    )
                });
                return;
            }
        };
        if latest_write {
            // Nothing is pending for the key any more: restores read the store, which also holds
            // what other windows saved (or cleared) since.
            self.agents_chat.session_snapshots.remove(key);
        }
        if self.agents_chat.loaded_key.as_ref() != Some(key) {
            return;
        }
        // A New chat was stored after this write: its result names the older generation and must
        // not bring back what the reset cleared. A reset that is stored but not published yet is
        // still pending and newer than anything published.
        if let Some(chats) = self.panel_chats(cx)
            && chats
                .generations
                .get(key)
                .is_some_and(|published| *published != committed.generation)
            && !chats.is_pending_generation(key, committed.generation)
        {
            self.sync_reset_generation(cx);
            cx.notify();
            return;
        }
        // The pane shows this write's result when it made the write in its current epoch, or
        // when it restored the snapshot of this write (it switched away and back meanwhile).
        let restored_this_write = self.agents_chat.loaded_snapshot_seq == Some(seq);
        if self.agents_chat.generation != epoch && !restored_this_write {
            return;
        }
        if restored_this_write {
            self.agents_chat.loaded_snapshot_seq = None;
        }
        // A stale write rejected for a mismatched destination returns the store's record for the
        // newer destination: never reconcile another endpoint's transcript into this pane.
        if committed.destination != self.agents_chat.loaded_destination
            && (committed.destination.is_some() || self.agents_chat.loaded_destination.is_some())
        {
            return;
        }
        // A question read a newer record after this write was queued: reconciling this older
        // result would drop the answers other views saved in between.
        if self
            .agents_chat
            .refreshed_revision
            .is_some_and(|(queued, revision)| seq <= queued && committed.revision < revision)
        {
            return;
        }
        // The writes run in the order they were queued, but each result reaches the pane on a
        // task of its own: a newer write's result can come first. This older one lacks what the
        // newer write stored and would drop it from the pane.
        if self
            .agents_chat
            .reconciled_seq
            .is_some_and(|reconciled| seq < reconciled)
        {
            return;
        }
        self.agents_chat.reconciled_seq = Some(seq);
        self.reconcile_with_commit(committed);
        cx.notify();
    }

    /// Reconciles the loaded transcript with what the store holds now, when it is still the same
    /// chat, agent, generation and destination.
    fn refresh_agents_chat_from_store(&mut self, cx: &mut Context<Self>) {
        let Some((chat_id, agent_id)) = self.agents_chat.loaded_key.clone() else {
            return;
        };
        let store = self.app.read(cx).store.clone();
        let Some(saved) = find_panel_session(&store, &chat_id, &agent_id) else {
            return;
        };
        if saved.generation != self.agents_chat.store_generation
            || saved.destination != self.agents_chat.loaded_destination
            || saved.destination_version < self.agents_chat.destination_version
        {
            return;
        }
        self.agents_chat.refreshed_revision =
            Some((self.agents_chat.next_persist_seq, saved.revision));
        self.reconcile_with_commit(saved);
    }

    fn reconcile_with_commit(&mut self, committed: SavedPanelSession) {
        let pane = &mut self.agents_chat;
        // New chat ran in another view (this view's native session and context are gone), or
        // another view handed this view's session to a terminal.
        let cleared_elsewhere = committed.generation != pane.store_generation;
        let handed_off =
            pane.session_id.is_some() && committed.handoff_session_id == pane.session_id;
        // Only the fence of the record is left (`find_panel_session`): newer records pushed it
        // out, nobody cleared it. That is no empty transcript to follow. The pane keeps what it
        // shows and the session it runs, as it does when nothing at all is stored.
        let evicted = committed.revision == 0 && !cleared_elsewhere;
        if cleared_elsewhere {
            pane.store_generation = committed.generation;
        }
        pane.destination_version = pane.destination_version.max(committed.destination_version);
        if cleared_elsewhere || handed_off {
            if pane.session_id.is_some() && (handed_off || pane.session_id != committed.session_id)
            {
                let retired = pane.session_id.take();
                pane.sent_initial_context = committed.context_sent;
                pane.given_messages.clear();
                if pane.turns.iter().any(|turn| turn.answer.is_running()) {
                    // Let the answer that is streaming finish; the session goes when it settles.
                    pane.retire_after_turn = retired;
                } else if let Some(live) = pane.live_session.take() {
                    retire_in_background(&live.interrupt);
                    pane.retiring_sessions
                        .push((retired, live.agent_id.clone(), live.interrupt));
                }
            }
        }
        // This view still runs the session it last saw stored, and another view has replaced or
        // detached it since: follow the store (a new actor loads its session on the next question).
        // A running answer keeps its session until it settles.
        let running = pane.turns.iter().any(|turn| turn.answer.is_running());
        if !cleared_elsewhere
            && !handed_off
            && !evicted
            && pane.session_id.is_some()
            && pane.session_id == pane.stored_session_id
            && committed.session_id != pane.session_id
            && !running
        {
            pane.session_id = committed.session_id.clone();
            pane.sent_initial_context = committed.context_sent;
            pane.given_messages.clear();
        }
        // While an answer still runs on the session this view last saw stored, that session stays
        // the one it reports: its settling save must stay an observation, not replace the newer
        // session another view stored meanwhile. The view follows the store once it settles.
        let observing_while_running = running
            && pane.session_id.is_some()
            && pane.session_id == pane.stored_session_id
            && committed.session_id != pane.session_id;
        // A fence-only read keeps the session the view last saw stored, as a read of nothing does:
        // its next save only reports that session, and it follows one a sibling stores since.
        if !observing_while_running && !evicted {
            pane.stored_session_id = committed.session_id.clone();
        }
        if pane.detached_session.is_some() && committed.session_id != pane.detached_session {
            // The store no longer holds the detached session: the detach is done (or moot).
            pane.detached_session = None;
        }
        pane.handoff_session_id = committed.handoff_session_id.clone();
        pane.handoff_number = committed.handoff_number;
        if evicted {
            return;
        }

        // Committed turns in the store's order, keeping the live copy (which may carry rendered
        // blocks). A turn the store has not seen (still running, failed, or saved by a write that
        // is still queued) stays right after the turn it followed here. A turn the view knew as
        // committed but the store no longer holds was trimmed or cleared: it is dropped. After New
        // chat in another view every settled turn goes, also one whose save is still queued or
        // failed: it would reach the next prompt and save. Only an answer that was still running
        // when New chat was clicked outlives it.
        let mut local: HashMap<String, AgentsChatTurn> = HashMap::new();
        let mut leading = Vec::new();
        let mut after: HashMap<String, Vec<AgentsChatTurn>> = HashMap::new();
        let mut running = Vec::new();
        let mut anchor: Option<String> = None;
        for mut turn in std::mem::take(&mut pane.turns) {
            if committed.turns.iter().any(|saved| saved.id == turn.id) {
                anchor = Some(turn.id.clone());
                local.insert(turn.id.clone(), turn);
                continue;
            }
            if turn.answer.is_running() {
                // The question being answered stays last, below anything another view saved.
                turn.generations = vec![committed.generation];
                running.push(turn);
                continue;
            }
            if cleared_elsewhere {
                if !turn.generations.contains(&committed.generation) {
                    continue;
                }
                // The reset erased the copy a save stored before it.
                turn.committed = false;
            }
            if !turn.committed {
                match &anchor {
                    Some(anchor) => after.entry(anchor.clone()).or_default().push(turn),
                    None => leading.push(turn),
                }
            }
        }
        let mut turns = leading;
        for saved in committed.turns {
            let id = saved.id.clone();
            turns.push(match local.remove(&id) {
                Some(mut turn) => {
                    turn.committed = true;
                    turn
                }
                None => AgentsChatTurn::restored(saved, committed.generation),
            });
            turns.extend(after.remove(&id).unwrap_or_default());
        }
        turns.extend(running);
        pane.turns = turns;
    }

    /// The old process of the pane's session could not be confirmed stopped: the session is never
    /// reopened, and the store forgets it, so the next question starts a new one.
    fn forget_unconfirmed_session(
        &mut self,
        chat_id: &str,
        agent_id: &str,
        session_id: &str,
        cx: &mut Context<Self>,
    ) {
        cx.default_global::<PanelSessionRegistry>()
            .record_unconfirmed([PanelSessionRegistry::key(agent_id, session_id)]);
        let shows_key = self
            .agents_chat
            .loaded_key
            .as_ref()
            .is_some_and(|(chat, agent)| chat == chat_id && agent == agent_id);
        if !shows_key || self.agents_chat.session_id.as_deref() != Some(session_id) {
            return;
        }
        self.agents_chat.session_id = None;
        // The live session was created to resume it (its process never started): replace it.
        self.shutdown_live_session();
        self.agents_chat.detached_session = Some(session_id.to_owned());
        self.agents_chat.sent_initial_context = false;
        self.agents_chat.given_messages.clear();
        self.persist_agents_chat_tracked(chat_id, agent_id, cx);
    }

    /// Retires a session New chat cleared while this view's answer was still streaming from it.
    /// Returns its id so the settling turn does not adopt it again.
    /// `ran` is the session the settling turn reports, which is the one its process holds.
    fn retire_session_after_turn(&mut self, ran: Option<&str>) -> Option<String> {
        let retired = self.agents_chat.retire_after_turn.take()?;
        if let Some(live) = self.agents_chat.live_session.take() {
            retire_in_background(&live.interrupt);
            let label = ran.map(str::to_owned).unwrap_or_else(|| retired.clone());
            self.agents_chat.retiring_sessions.push((
                Some(label),
                live.agent_id.clone(),
                live.interrupt,
            ));
        }
        Some(retired)
    }

    fn enqueue_upsert_agents_chat(
        &mut self,
        chat_id: &str,
        agent_id: &str,
        cx: &App,
    ) -> Option<(
        (String, String),
        u64,
        tokio::sync::oneshot::Receiver<Result<SavedPanelSession, String>>,
    )> {
        let pane = &self.agents_chat;
        let turns: Vec<PanelTurnWrite> = pane
            .turns
            .iter()
            .filter_map(|turn| {
                Some(PanelTurnWrite {
                    turn: turn.saved()?,
                    committed: turn.committed,
                    generations: turn.generations.clone(),
                })
            })
            .collect();
        let session_id = match (&pane.session_id, &pane.detached_session) {
            (Some(id), _) if pane.stored_session_id.as_ref() == Some(id) => {
                SessionIdWrite::Observed(id.clone())
            }
            (Some(id), _) => SessionIdWrite::Set(id.clone()),
            (None, Some(expected)) => SessionIdWrite::Detach {
                expected: expected.clone(),
            },
            (None, None) => SessionIdWrite::Keep,
        };
        if turns.is_empty() && session_id == SessionIdWrite::Keep {
            return None;
        }
        let write = PanelSessionWrite {
            conversation_id: chat_id.to_owned(),
            agent_id: agent_id.to_owned(),
            generation: pane.store_generation,
            session_id,
            context_sent: pane.sent_initial_context,
            handoff: match &pane.handoff_session_id {
                Some(id) => HandoffWrite::Observed(id.clone()),
                None => HandoffWrite::Keep,
            },
            destination: pane.loaded_destination.clone(),
            destination_version: pane.destination_version,
            turns,
        };
        // What a restore shows until the store answers: this view's own state.
        let optimistic = SavedPanelSession {
            conversation_id: chat_id.to_owned(),
            agent_id: agent_id.to_owned(),
            session_id: pane.session_id.clone(),
            context_sent: pane.sent_initial_context,
            revision: 0,
            generation: pane.store_generation,
            handoff_session_id: pane.handoff_session_id.clone(),
            handoff_number: pane.handoff_number,
            earlier_handoffs: Vec::new(),
            destination: pane.loaded_destination.clone(),
            destination_version: pane.destination_version,
            turns: write.turns.iter().map(|turn| turn.turn.clone()).collect(),
            updated_at: Utc::now(),
        };
        let store = self.app.read(cx).store.clone();
        self.agents_chat.next_persist_seq += 1;
        let seq = self.agents_chat.next_persist_seq;
        let key = (chat_id.to_owned(), agent_id.to_owned());
        let pending = write
            .turns
            .iter()
            .filter(|turn| !turn.committed)
            .map(|turn| (turn.turn.id.clone(), turn.generations.clone()))
            .collect();
        self.agents_chat.session_snapshots.insert(
            key.clone(),
            PanelSnapshot {
                seq,
                session: Some(optimistic),
                pending,
                confirmed_session_id: self.agents_chat.stored_session_id.clone(),
            },
        );
        // After every New chat clicked before, also in another pane: such a reset would clear what
        // is stored here. If the reset fails, the answers join the record that stayed.
        let resets = self
            .panel_chats(cx)
            .map(|chats| chats.reset_writes(&key))
            .unwrap_or_default();
        let (result_tx, result_rx) = tokio::sync::oneshot::channel();
        self.enqueue_panel_persist_after(
            resets,
            Box::new(move || {
                let _ = result_tx.send(upsert_panel_session(&store, write));
            }),
            cx,
        );
        Some((key, seq, result_rx))
    }

    fn select_agents_chat_agent(
        &mut self,
        agent_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = crate::agents::runs_handle(cx)
            .map(|runs| runs.read(cx).settings().chat_agent_id.clone())
            .unwrap_or_default();
        if current == agent_id {
            return;
        }
        if let Some(runs) = crate::agents::runs_handle(cx) {
            runs.update(cx, |runs, cx| {
                runs.update_settings(|settings| settings.chat_agent_id = agent_id.clone(), cx)
            });
        }
        self.restore_agents_chat_if_needed(cx);
        self.ensure_agents_chat_models(ModelLoadPolicy::RetryFailed, cx);
        if let Some(input) = &self.agents_chat.input {
            let placeholder = input_placeholder(cx);
            input.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx)
            });
        }
        cx.notify();
    }

    /// Why a question cannot be asked for now, as a locale key; checked before it becomes a turn.
    /// For an agent that runs a native session this first settles which session the question
    /// would resume, as asking does.
    fn agents_chat_refusal(
        &mut self,
        chat_id: &str,
        profile: &agents::AgentProfile,
        cx: &mut Context<Self>,
    ) -> Option<&'static str> {
        let agent_id = profile.id.as_str();
        if self.agents_chat.unread {
            return Some(CHAT_UNREAD_KEY);
        }
        // A New chat for this chat and agent is not settled yet. Another pane's save could land
        // before it and be erased; and until this pane's own reset is settled, its place among
        // the resets is unknown (another one may be stored after it), so its generation might
        // be stale. API agents save to the same record, so this comes first.
        let key = (chat_id.to_owned(), agent_id.to_owned());
        if self
            .panel_chats(cx)
            .is_some_and(|chats| chats.reset_pending(&key))
        {
            return Some(RESET_IN_PROGRESS_KEY);
        }
        // API agents have no native session, and a Codex profile or provider the panel cannot
        // apply fails the question for good: that failure is its answer.
        if profile.is_chat()
            || agents::ignored_panel_profile(profile).is_some()
            || agents::ignored_panel_provider(profile).is_some()
        {
            return None;
        }

        // Another window cleared this session (New chat) or handed it to a terminal, or its old
        // process could not be confirmed stopped: start a new one instead of resuming it.
        self.harvest_closed_sessions(cx);
        self.retry_pending_handoff_rollback(chat_id, agent_id, cx);
        self.sync_rolled_back_handoff(cx);
        // If this pane has no session id yet, check whether a sibling pane already saved one for
        // the same generation and destination so this pane reuses it instead of starting a second
        // native session.
        let store = self.app.read(cx).store.clone();
        if self.agents_chat.session_id.is_none()
            && self.agents_chat.detached_session.is_none()
            && let Some(saved) = find_panel_session(&store, chat_id, agent_id)
            && saved.generation == self.agents_chat.store_generation
            && saved.destination == self.agents_chat.loaded_destination
        {
            // A sibling may be handing the stored session to a terminal: before its detach commits
            // the record still holds it, after that only the handoff marker does. Either way the
            // question waits instead of starting a fresh session the failed launch would orphan.
            let registry = cx.default_global::<PanelSessionRegistry>();
            if let Some(stored_sid) = &saved.session_id
                && registry.is_recovering(&store, agent_id, stored_sid)
            {
                return Some(RECOVERING_KEY);
            }
            let in_handoff = [
                saved.session_id.as_deref(),
                saved.handoff_session_id.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|sid| {
                registry
                    .handing_off
                    .contains(&PanelSessionRegistry::key(agent_id, sid))
            });
            if in_handoff {
                return Some(HANDOFF_IN_PROGRESS_KEY);
            }
            if let Some(stored_sid) = saved.session_id
                && !registry.is_retired(agent_id, &stored_sid)
            {
                self.agents_chat.stored_session_id = Some(stored_sid.clone());
                self.agents_chat.session_id = Some(stored_sid);
                self.agents_chat.sent_initial_context =
                    self.agents_chat.sent_initial_context || saved.context_sent;
            }
        }
        self.adopt_started_session(chat_id, agent_id, cx);
        let pane_id = cx.entity_id();
        let store = self.app.read(cx).store.clone();
        let registry = cx.default_global::<PanelSessionRegistry>();
        let pending_handoff_sid = self
            .agents_chat
            .session_id
            .clone()
            .or_else(|| self.agents_chat.handoff_session_id.clone());
        if let Some(session_id) = pending_handoff_sid
            && registry
                .handing_off
                .contains(&PanelSessionRegistry::key(agent_id, &session_id))
        {
            // Another pane is opening this session in a terminal. If that fails the session is
            // still this chat's, so it is not dropped: the user asks again once it settles.
            return Some(HANDOFF_IN_PROGRESS_KEY);
        }
        if let Some(session_id) = &self.agents_chat.session_id
            && registry.is_recovering(&store, agent_id, session_id)
        {
            return Some(RECOVERING_KEY);
        }
        // A question that starts the chat's first native session reserves the start, so a sibling
        // pane asking before this one's session is stored waits instead of starting a second
        // session whose answers the stored one would never see.
        let busy_elsewhere = |key: &(String, String)| {
            registry
                .active_turns
                .get(key)
                .is_some_and(|(owner, _)| *owner != pane_id)
        };
        let busy = match &self.agents_chat.session_id {
            Some(session_id) => {
                busy_elsewhere(&PanelSessionRegistry::key(agent_id, session_id))
                    || registry.answers_elsewhere(agent_id, session_id, pane_id)
            }
            None => busy_elsewhere(&PanelSessionRegistry::start_key(
                &store,
                chat_id,
                agent_id,
                self.agents_chat.store_generation,
            )),
        };
        busy.then_some(SESSION_BUSY_ELSEWHERE_KEY)
    }

    /// Asks the agent. False when the question was not taken for now (a New chat that is still
    /// saved, a session on its way to a terminal or busy in another window): whoever typed it
    /// keeps it and can ask again.
    fn ask_agents_chat(&mut self, prompt: String, cx: &mut Context<Self>) -> bool {
        let Some(chat_id) = self.copilot_chat_id() else {
            return false;
        };
        // Every entry point (Enter, a suggested prompt) waits while the session goes to a
        // terminal, so the panel never starts a turn on the session the terminal opens.
        if self.agents_chat.handoff_pending == Some(self.agents_chat.generation) {
            return false;
        }
        self.restore_agents_chat_if_needed(cx);
        // Turns New chat cleared in another pane must not reach the prompt.
        self.sync_reset_generation(cx);
        // Answers another pane saved since are part of the history this question builds on, and
        // a session another pane stored since replaces one this pane only observed.
        self.refresh_agents_chat_from_store(cx);
        let profile = crate::agents::chat_agent_profile(cx);
        // A question the panel cannot take for now is no turn: a notice says why, and asking
        // again does not stack failed copies of it in the transcript.
        if let Some(profile) = &profile
            && let Some(refusal) = self.agents_chat_refusal(&chat_id, profile, cx)
        {
            self.app
                .update(cx, |state, cx| state.raise_notice(tr(refusal), None, cx));
            return false;
        }
        let history = chat_history(&self.agents_chat.turns);
        self.interrupt_agents_chat();
        let generation = self.agents_chat.generation;
        self.agents_chat.next_turn_token += 1;
        let turn_token = self.agents_chat.next_turn_token;
        // The running turn is found by id: a save can reorder or trim the list while it streams.
        let asked = AgentsChatTurn::asked(prompt.clone(), self.agents_chat.store_generation);
        let turn_id = asked.id.clone();
        self.agents_chat.turns.push(asked);
        self.agents_chat.scroll.scroll_to_bottom();
        cx.notify();

        let Some(profile) = profile else {
            self.settle_agents_chat_failed(
                generation,
                turn_token,
                &turn_id,
                tr("conversation.agents.no_agents"),
                cx,
            );
            return true;
        };
        let agent_id = profile.id.clone();
        let model_override = crate::agents::chat_agent_model(&agent_id, cx);
        let failed = failed_answer(&profile.name);
        let (chat, thread_with_ids) = {
            let state = self.app.read(cx);
            (
                message_context::chat_title(state, &chat_id),
                message_context::recent_thread_with_ids(state, &chat_id),
            )
        };
        let thread: Vec<agents::ThreadMessage> = thread_with_ids
            .iter()
            .map(|(_, message)| message.clone())
            .collect();
        let store = self.app.read(cx).store.clone();
        let endpoint = panel_gets_mcp(&profile)
            .then(|| crate::agents::mcp_bridge::read_only_endpoint_for(&agent_id, &store, cx))
            .flatten();

        // `codex app-server` takes no profile: the question would go to whatever model and
        // provider Codex uses without it, not the one the profile names.
        if let Some(ignored) = agents::ignored_panel_profile(&profile) {
            self.settle_agents_chat_failed(
                generation,
                turn_token,
                &turn_id,
                tr_with(
                    "conversation.agents.codex_profile_unsupported",
                    &[
                        ("name", profile.name.as_str()),
                        ("profile", ignored.as_str()),
                    ],
                ),
                cx,
            );
            return true;
        }

        // Nor does it take the provider a command picks, which may be a model on this computer.
        if let Some(ignored) = agents::ignored_panel_provider(&profile) {
            self.settle_agents_chat_failed(
                generation,
                turn_token,
                &turn_id,
                tr_with(
                    "conversation.agents.codex_provider_unsupported",
                    &[
                        ("name", profile.name.as_str()),
                        ("option", ignored.as_str()),
                    ],
                ),
                cx,
            );
            return true;
        }

        if profile.is_chat() {
            let effective_profile = apply_api_model_override(profile, model_override.as_deref());
            // Plain http:// to another computer would carry the key and the chat in cleartext.
            if let Some(url) = crate::agents::cleartext_endpoint(&effective_profile) {
                self.settle_agents_chat_failed(
                    generation,
                    turn_token,
                    &turn_id,
                    crate::agents::cleartext_blocked_message(&effective_profile, &url),
                    cx,
                );
                return true;
            }
            self.ask_api_agent(
                effective_profile,
                chat_id,
                agent_id,
                failed,
                agents::build_chat_prompt(&chat, &thread, &history, &prompt),
                endpoint,
                generation,
                turn_token,
                &turn_id,
                cx,
            );
            return true;
        }

        let pane_id = cx.entity_id();
        // Reserved below by a question that starts the chat's first native session; a sibling
        // that asks meanwhile waits (`agents_chat_refusal`).
        let start_key = PanelSessionRegistry::start_key(
            &self.app.read(cx).store,
            &chat_id,
            &agent_id,
            self.agents_chat.store_generation,
        );
        if let Some(session_id) = self.agents_chat.session_id.clone()
            && cx
                .default_global::<PanelSessionRegistry>()
                .is_retired(&agent_id, &session_id)
        {
            self.shutdown_live_session();
            self.agents_chat.session_id = None;
            // Saved now, so the store forgets it even if this turn fails before a new session.
            self.agents_chat.detached_session = Some(session_id);
            self.agents_chat.sent_initial_context = false;
            self.agents_chat.given_messages.clear();
            self.persist_agents_chat_tracked(&chat_id, &agent_id, cx);
        }
        let needs_new_live = self.agents_chat.live_session.as_ref().is_none_or(|live| {
            live.interrupt.is_closed()
                || live.interrupt.is_shutting_down()
                || live.chat_id != chat_id
                || live.agent_id != agent_id
                || live.profile != profile
                || live.model_override != model_override
                || live.mcp != endpoint
                || live.native_session != self.agents_chat.session_id
                || live.store_generation != self.agents_chat.store_generation
        });
        if needs_new_live {
            self.shutdown_live_session();
            let config = agents::PanelSessionConfig {
                profile: profile.clone(),
                working_dir: agents::ANSWER_WORKING_DIR.to_owned(),
                system_prompt: agents::CHAT_ASK_SYSTEM.to_owned(),
                resume_session_id: self.agents_chat.session_id.clone(),
                model_override: model_override.clone(),
                mcp: endpoint.clone(),
                mcp_config_directory: crate::agents::mcp_config_directory(),
            };
            let _guard = app_base::runtime::handle().enter();
            let session = agents::PanelSession::start(config);
            let interrupt = session.interrupt_handle();
            let stateful = session.is_stateful();
            let actor = agents::new_session_id();
            let home = self.app.read(cx).store.clone();
            let registry = cx.default_global::<PanelSessionRegistry>();
            registry.set_home(&actor, &home);
            registry.note_actor(&actor, |known| {
                known.agent_id = agent_id.clone();
                known
                    .session_ids
                    .extend(self.agents_chat.session_id.clone());
            });
            // Whether it could be stopped is known only when it has closed, which may be long
            // after this pane last looked, or after the pane itself.
            let closing = interrupt.clone();
            let mut running = interrupt.processes();
            let watched = actor.clone();
            cx.spawn(async move |this, cx| {
                loop {
                    let closed = tokio::select! {
                        changed = running.changed() => changed.is_err(),
                        () = closing.wait_closed() => true,
                    };
                    let processes = running.borrow_and_update().clone();
                    cx.update(|cx| {
                        cx.default_global::<PanelSessionRegistry>()
                            .note_actor(&watched, |known| known.processes = processes);
                    });
                    if closed {
                        cx.update(|cx| {
                            let registry = cx.default_global::<PanelSessionRegistry>();
                            // What could not be stopped stays saved: the next start tries again.
                            registry.actors.retain(|actor, known| {
                                *actor != watched || !known.processes.is_empty()
                            });
                            registry.forget_home(&watched);
                        });
                        break;
                    }
                }
                let harvested = this.update(cx, |this, cx| this.harvest_closed_sessions(cx));
                if harvested.is_err() {
                    cx.update(|cx| cx.default_global::<PanelSessionRegistry>().harvest());
                }
            })
            .detach();
            self.agents_chat.live_session = Some(LivePanelSession {
                chat_id: chat_id.clone(),
                agent_id: agent_id.clone(),
                profile: profile.clone(),
                model_override,
                mcp: endpoint,
                session: Arc::new(tokio::sync::Mutex::new(session)),
                interrupt,
                stateful,
                native_session: self.agents_chat.session_id.clone(),
                store_generation: self.agents_chat.store_generation,
                actor,
            });
        }

        let live = self
            .agents_chat
            .live_session
            .as_ref()
            .expect("live session created above");
        let fresh_prompt = build_fresh_fallback_prompt(&chat, &chat_id, &thread, &history, &prompt);
        let mut told = message_context::ToldMessages {
            recent: thread_with_ids
                .iter()
                .map(|(id, message)| (id.clone(), Some(message.text.clone())))
                .collect(),
            ..Default::default()
        };
        let turn_prompt = if live.stateful {
            let changed = if self.agents_chat.sent_initial_context {
                let (changed, changes_told) = message_context::changed_messages(
                    self.app.read(cx),
                    &chat_id,
                    &self.agents_chat.given_messages,
                );
                told.changed = changes_told;
                told.only_new = true;
                changed
            } else {
                agents::ChangedMessages::default()
            };
            build_stateful_prompt(
                &chat,
                &chat_id,
                &thread_with_ids,
                self.agents_chat.sent_initial_context,
                &self.agents_chat.given_messages,
                &changed,
                &prompt,
            )
        } else {
            fresh_prompt.clone()
        };

        let session_arc = Arc::clone(&live.session);
        let interrupt_handle = live.interrupt.clone();
        // Known before the process opens the session, so a handoff that starts meanwhile stops
        // this process too instead of missing it until it reports ready. Also reserve exclusive
        // active-turn ownership across windows so a sibling pane cannot resume concurrently.
        if let Some(session_id) = self.agents_chat.session_id.clone() {
            let registry = cx.default_global::<PanelSessionRegistry>();
            registry.register_live(&agent_id, &session_id, interrupt_handle.clone());
            registry.active_turns.insert(
                PanelSessionRegistry::key(&agent_id, &session_id),
                (pane_id, turn_token),
            );
        } else {
            // Held until this turn settles: by then its session is stored for siblings to adopt.
            cx.default_global::<PanelSessionRegistry>()
                .active_turns
                .insert(start_key, (pane_id, turn_token));
        }
        // A session shut down earlier may still be tearing down its process, or another window may
        // hold an idle live actor for the same native session. Retire and await all of them before
        // resuming so at most one process ever drives the native session.
        let waited_session = self.agents_chat.session_id.clone();
        let mut retiring = self.retiring_handles_for(&agent_id, waited_session.as_deref());
        if let Some(session_id) = waited_session.as_deref() {
            for handle in cx
                .default_global::<PanelSessionRegistry>()
                .claim_other_handles(&agent_id, session_id, &interrupt_handle)
            {
                if !retiring.iter().any(|known| known.same_session(&handle)) {
                    retiring.push(handle);
                }
            }
        }
        let task_waited_session = waited_session.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let task_cancelled = Arc::clone(&cancelled);
        let stop_signal = Arc::new(tokio::sync::Notify::new());
        let task_stop_signal = Arc::clone(&stop_signal);
        self.agents_chat.stop = Some(ActiveTurnStop {
            token: turn_token,
            cancelled,
            stop_signal,
            stopping: false,
            kind: AgentsStop::Panel(interrupt_handle.clone()),
        });

        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
        let stop_unconfirmed_msg = tr(STOP_UNCONFIRMED_KEY);
        let outcome_rx = runtime::spawn(async move {
            // Wait for an older process of this session to exit. Stop ends the wait (the handles
            // stay registered, so nothing else resumes the session before it is gone).
            let unconfirmed = if retiring.is_empty() {
                Vec::new()
            } else {
                match retire_unless_stopped(
                    retire_handles(retiring, task_waited_session.clone()),
                    &task_stop_signal,
                )
                .await
                {
                    Some(unconfirmed) => unconfirmed,
                    None => {
                        return (
                            agents::PanelTurnOutcome::Interrupted {
                                partial_text: String::new(),
                                session_id: None,
                            },
                            false,
                            false,
                            Vec::new(),
                        );
                    }
                }
            };
            if task_waited_session
                .as_ref()
                .is_some_and(|session| unconfirmed.contains(session))
            {
                return (
                    agents::PanelTurnOutcome::Failed {
                        message: stop_unconfirmed_msg,
                        session_id: None,
                    },
                    false,
                    false,
                    unconfirmed,
                );
            }
            let mut session = session_arc.lock().await;
            if task_cancelled.load(Ordering::SeqCst) {
                return (
                    agents::PanelTurnOutcome::Interrupted {
                        partial_text: String::new(),
                        session_id: session.session_id().map(str::to_owned),
                    },
                    false,
                    false,
                    unconfirmed,
                );
            }
            let ask = session.ask_cancellable(
                turn_prompt,
                fresh_prompt,
                event_tx,
                Arc::clone(&task_cancelled),
            );
            tokio::pin!(ask);
            let timeout = tokio::time::sleep(ANSWER_TIMEOUT);
            tokio::pin!(timeout);
            let mut timed_out = false;
            let mut fallback_deadline: Option<tokio::time::Instant> = None;
            let mut hard_timed_out = false;
            let outcome = loop {
                let fallback_sleep = async {
                    match fallback_deadline {
                        Some(deadline) => tokio::time::sleep_until(deadline).await,
                        None => std::future::pending::<()>().await,
                    }
                };
                tokio::select! {
                    outcome = &mut ask => break outcome,
                    _ = &mut timeout, if !timed_out => {
                        timed_out = true;
                        interrupt_handle.interrupt();
                        if fallback_deadline.is_none() {
                            fallback_deadline = Some(tokio::time::Instant::now() + INTERRUPT_FALLBACK_TIMEOUT);
                        }
                    }
                    _ = task_stop_signal.notified(), if fallback_deadline.is_none() => {
                        fallback_deadline = Some(tokio::time::Instant::now() + INTERRUPT_FALLBACK_TIMEOUT);
                    }
                    _ = fallback_sleep => {
                        // A wedged CLI that stops reading stdin or ignores graceful cancellation
                        // is force-terminated so the pane settles and the next question reconnects.
                        hard_timed_out = true;
                        interrupt_handle.shutdown();
                        break agents::PanelTurnOutcome::Interrupted {
                            partial_text: String::new(),
                            session_id: None,
                        };
                    }
                }
            };
            (outcome, timed_out, hard_timed_out, unconfirmed)
        });

        cx.spawn(async move |this, cx| {
            let mut outcome_rx = outcome_rx;
            let mut events_open = true;
            let mut outcome_result: Option<(agents::PanelTurnOutcome, bool, bool, Vec<String>)> =
                None;

            loop {
                tokio::select! {
                    maybe_event = event_rx.recv(), if events_open => {
                        match maybe_event {
                            Some(event) => {
                                let keep_going = this.update(cx, |this, cx| {
                                    this.apply_panel_event(
                                        generation,
                                        turn_token,
                                        &turn_id,
                                        &chat_id,
                                        &agent_id,
                                        event,
                                        cx,
                                    );
                                });
                                if keep_going.is_err() {
                                    let _ = cx.update(|cx| {
                                        cx.default_global::<PanelSessionRegistry>()
                                            .release_active_turn(pane_id, turn_token);
                                    });
                                    return;
                                }
                            }
                            None => {
                                events_open = false;
                                if outcome_result.is_some() {
                                    break;
                                }
                            }
                        }
                    }
                    result = &mut outcome_rx, if outcome_result.is_none() => {
                        match result {
                            Ok(triple) => {
                                let hard = triple.2;
                                outcome_result = Some(triple);
                                if hard && events_open {
                                    // The actor may never drop its sender. Stop new sends and
                                    // apply what is already buffered (such as a last text delta)
                                    // before settling.
                                    event_rx.close();
                                    while let Ok(event) = event_rx.try_recv() {
                                        let applied = this.update(cx, |this, cx| {
                                            this.apply_panel_event(
                                                generation,
                                                turn_token,
                                                &turn_id,
                                                &chat_id,
                                                &agent_id,
                                                event,
                                                cx,
                                            );
                                        });
                                        if applied.is_err() {
                                            let _ = cx.update(|cx| {
                                                cx.default_global::<PanelSessionRegistry>()
                                                    .release_active_turn(pane_id, turn_token);
                                            });
                                            return;
                                        }
                                    }
                                    events_open = false;
                                }
                                if !events_open {
                                    break;
                                }
                            }
                            Err(error) => {
                                let updated = this.update(cx, |this, cx| {
                                    this.settle_agents_chat_failed(
                                        generation,
                                        turn_token,
                                        &turn_id,
                                        format!("{failed} {error}"),
                                        cx,
                                    );
                                });
                                if updated.is_err() {
                                    let _ = cx.update(|cx| {
                                        cx.default_global::<PanelSessionRegistry>()
                                            .release_active_turn(pane_id, turn_token);
                                    });
                                }
                                return;
                            }
                        }
                    }
                }
            }

            if let Some((outcome, timed_out, hard_timed_out, unconfirmed)) = outcome_result {
                let updated = this.update(cx, |this, cx| {
                    // Recorded whatever the pane shows now: no pane reopens these sessions.
                    for session in &unconfirmed {
                        this.forget_unconfirmed_session(&chat_id, &agent_id, session, cx);
                    }
                    this.finish_panel_turn(
                        generation,
                        turn_token,
                        &turn_id,
                        &chat_id,
                        &agent_id,
                        &failed,
                        told,
                        outcome,
                        timed_out,
                        hard_timed_out,
                        cx,
                    );
                });
                if updated.is_err() {
                    let _ = cx.update(|cx| {
                        cx.default_global::<PanelSessionRegistry>()
                            .release_active_turn(pane_id, turn_token);
                    });
                }
            } else {
                let _ = cx.update(|cx| {
                    cx.default_global::<PanelSessionRegistry>()
                        .release_active_turn(pane_id, turn_token);
                });
            }
        })
        .detach();
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn ask_api_agent(
        &mut self,
        profile: agents::AgentProfile,
        chat_id: String,
        agent_id: String,
        failed: String,
        user_prompt: String,
        endpoint: Option<agents::McpEndpoint>,
        generation: u64,
        turn_token: u64,
        turn_id: &str,
        cx: &mut Context<Self>,
    ) {
        let turn_id = turn_id.to_owned();
        let (step_tx, mut step_rx) = tokio::sync::mpsc::unbounded_channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let task_cancelled = Arc::clone(&cancelled);
        let (receiver, abort) = runtime::spawn_abortable(async move {
            match tokio::time::timeout(
                ANSWER_TIMEOUT,
                crate::agents::ask_chat(profile, user_prompt, endpoint, Some(step_tx)),
            )
            .await
            {
                Ok(Ok(text)) => ApiTurnOutcome::Ready(text),
                Ok(Err(error)) => ApiTurnOutcome::Failed(localize_agent_message(&error)),
                Err(_) => ApiTurnOutcome::Failed(tr("conversation.agents.timed_out")),
            }
        });
        self.agents_chat.stop = Some(ActiveTurnStop {
            token: turn_token,
            cancelled,
            stop_signal: Arc::new(tokio::sync::Notify::new()),
            stopping: false,
            kind: AgentsStop::Api(abort),
        });
        cx.spawn(async move |this, cx| {
            let mut receiver = receiver;
            let mut steps_open = true;
            let mut final_outcome: Option<ApiTurnOutcome> = None;

            loop {
                tokio::select! {
                    step = step_rx.recv(), if steps_open => {
                        match step {
                            Some(name) => {
                                let _ = this.update(cx, |this, cx| {
                                    this.apply_panel_event(
                                        generation,
                                        turn_token,
                                        &turn_id,
                                        &chat_id,
                                        &agent_id,
                                        agents::PanelSessionEvent::Step(
                                            agents::panel_session_step(&name),
                                        ),
                                        cx,
                                    );
                                });
                            }
                            None => {
                                steps_open = false;
                                if final_outcome.is_some() {
                                    break;
                                }
                            }
                        }
                    }
                    result = &mut receiver, if final_outcome.is_none() => {
                        final_outcome = Some(match result {
                            Ok(outcome) => outcome,
                            Err(error) => {
                                if task_cancelled.load(Ordering::SeqCst) {
                                    ApiTurnOutcome::Stopped
                                } else {
                                    ApiTurnOutcome::Failed(error.to_string())
                                }
                            }
                        });
                        if !steps_open {
                            break;
                        }
                    }
                }
            }

            if let Some(outcome) = final_outcome {
                let _ = this.update(cx, |this, cx| {
                    this.clear_stop_if_matching(turn_token);
                    if generation == this.agents_chat.generation {
                        this.settling_agents_chat_turn(cx);
                    }
                    match outcome {
                        ApiTurnOutcome::Ready(text) => {
                            if generation == this.agents_chat.generation
                                && let Some(turn) = this
                                    .agents_chat
                                    .turns
                                    .iter_mut()
                                    .find(|turn| turn.id == turn_id)
                            {
                                turn.answer = AgentsAnswer::ready(text);
                                this.persist_agents_chat_tracked(&chat_id, &agent_id, cx);
                                scroll_to_bottom_if_at_bottom(&this.agents_chat.scroll);
                                cx.notify();
                            }
                        }
                        ApiTurnOutcome::Stopped => {
                            if generation == this.agents_chat.generation
                                && let Some(turn) = this
                                    .agents_chat
                                    .turns
                                    .iter_mut()
                                    .find(|turn| turn.id == turn_id)
                            {
                                turn.answer = AgentsAnswer::stopped(String::new(), false);
                                cx.notify();
                            }
                        }
                        ApiTurnOutcome::Failed(error) => {
                            this.settle_agents_chat_failed(
                                generation,
                                turn_token,
                                &turn_id,
                                format!("{failed} {error}"),
                                cx,
                            );
                        }
                    }
                });
            }
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_panel_event(
        &mut self,
        generation: u64,
        turn_token: u64,
        turn_id: &str,
        chat_id: &str,
        agent_id: &str,
        event: agents::PanelSessionEvent,
        cx: &mut Context<Self>,
    ) {
        if generation != self.agents_chat.generation {
            return;
        }
        match event {
            agents::PanelSessionEvent::SessionReady(session_id) => {
                self.harvest_closed_sessions(cx);
                let pane_id = cx.entity_id();
                let is_busy = self.is_agents_chat_busy();
                if let Some(live) = &mut self.agents_chat.live_session
                    && live.agent_id == agent_id
                {
                    live.native_session = Some(session_id.clone());
                    let handle = live.interrupt.clone();
                    let registry = cx.default_global::<PanelSessionRegistry>();
                    registry.note_actor_session(&live.actor, &session_id);
                    registry.register_live(agent_id, &session_id, handle);
                    if is_busy {
                        registry.active_turns.insert(
                            PanelSessionRegistry::key(agent_id, &session_id),
                            (pane_id, turn_token),
                        );
                    }
                }
                let registry = cx.default_global::<PanelSessionRegistry>();
                if registry.must_stop(agent_id, &session_id) {
                    // A terminal took the session (or is about to) while this turn resumed it:
                    // stop this process instead of driving the session alongside the terminal.
                    if let Some(live) = self.agents_chat.live_session.take() {
                        retire_in_background(&live.interrupt);
                        self.agents_chat.retiring_sessions.push((
                            Some(session_id),
                            live.agent_id.clone(),
                            live.interrupt,
                        ));
                    }
                    return;
                }
                let predates_reset =
                    self.agents_chat.live_session.as_ref().is_some_and(|live| {
                        live.store_generation != self.agents_chat.store_generation
                    });
                if predates_reset {
                    // A New chat in another pane ran after this actor started: whatever session it
                    // reports (a resumed one, or the fresh one it fell back to) holds pre-reset
                    // context. The answer settles; the actor is retired and no id is adopted.
                    if self.agents_chat.retire_after_turn.is_none() {
                        self.agents_chat.retire_after_turn = Some(session_id);
                    }
                    return;
                }
                let registry = cx.default_global::<PanelSessionRegistry>();
                if self.agents_chat.retire_after_turn.as_deref() == Some(session_id.as_str())
                    || registry.is_retired(agent_id, &session_id)
                {
                    // New chat cleared this session in another view; it is not adopted again.
                    return;
                }
                self.agents_chat.session_id = Some(session_id);
                self.agents_chat.detached_session = None;
                self.persist_agents_chat_tracked(chat_id, agent_id, cx);
                cx.notify();
            }
            agents::PanelSessionEvent::SessionReset => {
                // The actor may have forgotten the session because its stop was unconfirmed.
                self.harvest_closed_sessions(cx);
                if let Some(live) = &mut self.agents_chat.live_session
                    && live.agent_id == agent_id
                {
                    live.native_session = None;
                }
                // The agent could not resume the saved session. Record the detach so a save
                // clears it, but only while the store still holds that session.
                if let Some(previous) = self.agents_chat.session_id.take() {
                    // Nor does a pane that opens now take it from what this one published.
                    self.forget_started_session(chat_id, agent_id, &previous, cx);
                    self.agents_chat.detached_session = Some(previous);
                    // Saved now: the turn may still fail, and a turn that fails without text saves nothing.
                    self.persist_agents_chat_tracked(chat_id, agent_id, cx);
                }
                self.agents_chat.sent_initial_context = false;
                self.agents_chat.given_messages.clear();
                // The session the agent starts instead is the chat's first again. A sibling pane
                // that follows the detach has no session to wait on, so this turn reserves the
                // start until it settles, as a question starting the first session does (a turn
                // that holds it already keeps it). Not an actor from before a New chat in another
                // pane: its session is not adopted.
                let predates_reset =
                    self.agents_chat.live_session.as_ref().is_some_and(|live| {
                        live.store_generation != self.agents_chat.store_generation
                    });
                if self.is_agents_chat_busy() && !predates_reset {
                    let pane_id = cx.entity_id();
                    let start_key = PanelSessionRegistry::start_key(
                        &self.app.read(cx).store,
                        chat_id,
                        agent_id,
                        self.agents_chat.store_generation,
                    );
                    cx.default_global::<PanelSessionRegistry>()
                        .active_turns
                        .entry(start_key)
                        .or_insert((pane_id, turn_token));
                }
            }
            agents::PanelSessionEvent::Step(step) => {
                if let Some(turn) = self
                    .agents_chat
                    .turns
                    .iter_mut()
                    .find(|turn| turn.id == turn_id)
                    && let AgentsAnswer::Streaming {
                        step: current_step, ..
                    } = &mut turn.answer
                {
                    *current_step = Some(step);
                    cx.notify();
                }
            }
            agents::PanelSessionEvent::TextDelta(delta) => {
                if let Some(turn) = self
                    .agents_chat
                    .turns
                    .iter_mut()
                    .find(|turn| turn.id == turn_id)
                    && let AgentsAnswer::Streaming { text, step } = &mut turn.answer
                {
                    text.push_str(&delta);
                    *step = None;
                    scroll_to_bottom_if_at_bottom(&self.agents_chat.scroll);
                    cx.notify();
                }
            }
            agents::PanelSessionEvent::TurnCompleted { .. }
            | agents::PanelSessionEvent::TurnInterrupted
            | agents::PanelSessionEvent::TurnFailed(_) => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_panel_turn(
        &mut self,
        generation: u64,
        turn_token: u64,
        turn_id: &str,
        chat_id: &str,
        agent_id: &str,
        failed_prefix: &str,
        told: message_context::ToldMessages,
        outcome: agents::PanelTurnOutcome,
        timed_out: bool,
        hard_timed_out: bool,
        cx: &mut Context<Self>,
    ) {
        self.clear_stop_if_matching(turn_token);
        let pane_id = cx.entity_id();
        cx.default_global::<PanelSessionRegistry>()
            .release_active_turn(pane_id, turn_token);
        if generation != self.agents_chat.generation {
            return;
        }
        self.settling_agents_chat_turn(cx);
        // A session whose old process could not be confirmed stopped is not adopted below.
        self.harvest_closed_sessions(cx);
        // An actor started before a New chat in another pane settles its answer, but its session
        // (reported or not) is never adopted or saved as the new chat's resume target.
        let predates_reset = self
            .agents_chat
            .live_session
            .as_ref()
            .is_some_and(|live| live.store_generation != self.agents_chat.store_generation);
        if predates_reset && self.agents_chat.retire_after_turn.is_none() {
            match outcome.session_id() {
                Some(id) => self.agents_chat.retire_after_turn = Some(id.to_owned()),
                None => {
                    if let Some(live) = self.agents_chat.live_session.take() {
                        retire_in_background(&live.interrupt);
                        self.agents_chat.retiring_sessions.push((
                            None,
                            live.agent_id.clone(),
                            live.interrupt,
                        ));
                    }
                }
            }
        }
        let retired = self.retire_session_after_turn(outcome.session_id());
        if hard_timed_out {
            // Detach the wedged transport so the next question reconnects cleanly.
            self.shutdown_live_session();
        }
        if let Some(session_id) = outcome.session_id()
            && !predates_reset
            && retired.as_deref() != Some(session_id)
            && !cx
                .default_global::<PanelSessionRegistry>()
                .is_retired(agent_id, session_id)
        {
            self.agents_chat.session_id = Some(session_id.to_owned());
            // The actor holds the id it reported, even without a `SessionReady` (a Claude turn
            // stopped before `system/init`), so the next question keeps using it. Registered as
            // `SessionReady` would: a sibling pane that adopts the id waits for this actor.
            if let Some(live) = &mut self.agents_chat.live_session
                && live.agent_id == agent_id
            {
                live.native_session = Some(session_id.to_owned());
                let handle = live.interrupt.clone();
                let registry = cx.default_global::<PanelSessionRegistry>();
                registry.note_actor_session(&live.actor, session_id);
                registry.register_live(agent_id, session_id, handle);
            }
        }
        // The chat context reached a session this pane keeps only when the turn ran on it: a
        // session retired after the turn (New chat elsewhere, or a pre-reset actor) took it along,
        // and the next session must get the context again.
        let context_kept = !predates_reset && retired.is_none();
        let Some(turn) = self
            .agents_chat
            .turns
            .iter_mut()
            .find(|turn| turn.id == turn_id)
        else {
            return;
        };
        match outcome {
            agents::PanelTurnOutcome::Completed { final_text, .. } => {
                turn.answer = AgentsAnswer::ready(final_text);
                if context_kept {
                    self.agents_chat.sent_initial_context = true;
                    told.add_to(&mut self.agents_chat.given_messages);
                }
                self.persist_agents_chat_tracked(chat_id, agent_id, cx);
            }
            agents::PanelTurnOutcome::Interrupted { partial_text, .. } => {
                let effective_partial = if partial_text.is_empty()
                    && let AgentsAnswer::Streaming { text, .. } = &turn.answer
                    && !text.is_empty()
                {
                    text.clone()
                } else {
                    partial_text
                };
                let had_partial = !effective_partial.trim().is_empty();
                turn.answer = AgentsAnswer::stopped(effective_partial, timed_out);
                if context_kept && had_partial {
                    self.agents_chat.sent_initial_context = true;
                    told.add_to(&mut self.agents_chat.given_messages);
                } else if context_kept && timed_out {
                    // On an unacknowledged timeout before any output the agent may or may not
                    // have read the messages. Forgetting what was sent makes the next prompt
                    // send them again as possibly overlapping, never as "new since last turn".
                    self.agents_chat.sent_initial_context = true;
                    self.agents_chat.given_messages.clear();
                }
                self.persist_agents_chat_tracked(chat_id, agent_id, cx);
            }
            agents::PanelTurnOutcome::Failed { message, .. } => {
                let text = if timed_out {
                    tr("conversation.agents.timed_out")
                } else {
                    localize_agent_message(&message)
                };
                turn.answer = turn.answer.failed(format!("{failed_prefix} {text}"));
                if turn.answer.settled_text().is_some() {
                    self.persist_agents_chat_tracked(chat_id, agent_id, cx);
                }
            }
        }
        self.publish_started_session(chat_id, agent_id, cx);
        // After the turn's own save, which a detach replaces. The stop of this session's process
        // failed (a turn that failed after the session was reported, say): the store forgets it
        // now, so a restart does not resume it either.
        if let Some(session_id) = self.agents_chat.session_id.clone()
            && cx
                .default_global::<PanelSessionRegistry>()
                .unconfirmed
                .contains(&PanelSessionRegistry::key(agent_id, &session_id))
        {
            self.forget_unconfirmed_session(chat_id, agent_id, &session_id, cx);
        }
        scroll_to_bottom_if_at_bottom(&self.agents_chat.scroll);
        cx.notify();
    }

    /// The turn's reservation is gone, but its save is only queued (and may fail): sibling panes
    /// learn the session here.
    fn publish_started_session(&self, chat_id: &str, agent_id: &str, cx: &mut App) {
        let pane = &self.agents_chat;
        let Some(session_id) = pane.session_id.clone() else {
            return;
        };
        let started = StartedSession {
            session_id,
            destination: pane.loaded_destination.clone(),
            context_sent: pane.sent_initial_context,
        };
        let key = (
            chat_id.to_owned(),
            agent_id.to_owned(),
            pane.store_generation,
        );
        self.panel_chats_mut(cx).started.insert(key, started);
    }

    /// The agent could not resume `session_id`: it is no longer what a sibling pane starts with.
    /// Another session a sibling published since stays.
    fn forget_started_session(
        &self,
        chat_id: &str,
        agent_id: &str,
        session_id: &str,
        cx: &mut App,
    ) {
        let key = (
            chat_id.to_owned(),
            agent_id.to_owned(),
            self.agents_chat.store_generation,
        );
        let chats = self.panel_chats_mut(cx);
        if chats
            .started
            .get(&key)
            .is_some_and(|started| started.session_id == session_id)
        {
            chats.started.remove(&key);
        }
    }

    fn adopt_started_session(&mut self, chat_id: &str, agent_id: &str, cx: &mut App) {
        let store = self.app.read(cx).store.clone();
        let pane = &mut self.agents_chat;
        if pane.session_id.is_some() || pane.detached_session.is_some() {
            return;
        }
        let registry = cx.default_global::<PanelSessionRegistry>();
        let key = (
            chat_id.to_owned(),
            agent_id.to_owned(),
            pane.store_generation,
        );
        let started = registry
            .chats(&store)
            .and_then(|chats| chats.started.get(&key));
        let Some(started) = started.filter(|started| {
            started.destination == pane.loaded_destination
                && pane.handoff_session_id.as_deref() != Some(started.session_id.as_str())
                && !registry.is_retired(agent_id, &started.session_id)
        }) else {
            return;
        };
        pane.session_id = Some(started.session_id.clone());
        pane.sent_initial_context |= started.context_sent;
    }

    fn clear_stop_if_matching(&mut self, turn_token: u64) {
        if self
            .agents_chat
            .stop
            .as_ref()
            .is_some_and(|active| active.token == turn_token)
        {
            self.agents_chat.stop = None;
        }
    }

    fn settle_agents_chat_failed(
        &mut self,
        generation: u64,
        turn_token: u64,
        turn_id: &str,
        error: String,
        cx: &mut Context<Self>,
    ) {
        self.clear_stop_if_matching(turn_token);
        let pane_id = cx.entity_id();
        cx.default_global::<PanelSessionRegistry>()
            .release_active_turn(pane_id, turn_token);
        if generation != self.agents_chat.generation {
            return;
        }
        self.settling_agents_chat_turn(cx);
        self.retire_session_after_turn(None);
        let Some(turn) = self
            .agents_chat
            .turns
            .iter_mut()
            .find(|turn| turn.id == turn_id)
        else {
            return;
        };
        turn.answer = turn.answer.failed(error);
        if turn.answer.settled_text().is_some()
            && let Some((chat_id, agent_id)) = self.agents_chat.loaded_key.clone()
        {
            self.persist_agents_chat_tracked(&chat_id, &agent_id, cx);
        }
        scroll_to_bottom_if_at_bottom(&self.agents_chat.scroll);
        cx.notify();
    }

    pub(super) fn render_agents_chat(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.agents_chat.open {
            return None;
        }
        self.copilot_chat_id()?;
        let agents = crate::agents::chat_agents(cx);
        let selected = crate::agents::chat_agent_profile(cx);
        let selected_id = selected.as_ref().map(|profile| profile.id.clone());
        let name = selected
            .as_ref()
            .map(|profile| profile.name.clone())
            .unwrap_or_else(|| tr("conversation.agents.title"));
        let working = tr_with("conversation.agents.reading", &[("name", &name)]);
        let busy = self.is_agents_chat_busy();
        let can_open_terminal = selected_id.as_deref().is_some_and(|agent_id| {
            self.terminal_session_id()
                .as_deref()
                .is_some_and(|session_id| {
                    let already_gone = cx
                        .try_global::<PanelSessionRegistry>()
                        .is_some_and(|registry| registry.is_retired(agent_id, session_id));
                    !already_gone
                        && crate::agents::can_open_panel_session(agent_id, Some(session_id), cx)
                })
        });
        let input_box = || {
            self.agents_chat.input.as_ref().map(|input| {
                div()
                    .w_full()
                    .min_h(px(INPUT_MIN_HEIGHT))
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(px(INPUT_RADIUS))
                    .bg(theme::surface_raised())
                    .child(Input::new(input).appearance(false).bordered(false))
            })
        };
        let suggestions =
            v_flex()
                .w_full()
                .gap(px(8.))
                .children(SUGGESTIONS.iter().enumerate().map(|(index, prompt)| {
                    div()
                        .id(("agents-chat-suggestion", index))
                        .w_full()
                        .px(px(12.))
                        .py(px(10.))
                        .rounded(px(CHIP_RADIUS))
                        .bg(theme::surface_raised())
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .cursor_pointer()
                        .hover(|chip| chip.bg(theme::row_hover()))
                        .child(tr(prompt))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.ask_agents_chat(tr(prompt), cx);
                        }))
                }));
        let hint = match selected {
            None => Some("conversation.agents.no_agents"),
            Some(_) => self.agents_chat.unread.then_some(CHAT_UNREAD_KEY),
        };
        let content = if self.agents_chat.turns.is_empty() {
            v_flex()
                .flex_1()
                .min_h_0()
                .px(px(PANE_PADDING))
                .pb(px(PANE_PADDING))
                .justify_center()
                .gap(px(16.))
                .child(
                    div()
                        .px(px(4.))
                        .text_size(px(24.))
                        .text_color(theme::text())
                        .child(tr(GREETING)),
                )
                .when_some(hint, |column, hint| {
                    column.child(
                        div()
                            .px(px(4.))
                            .text_size(px(13.))
                            .text_color(theme::text_muted())
                            .child(tr(hint)),
                    )
                })
                .when(selected.is_some(), |column| {
                    column
                        .children(input_box())
                        .child(
                            div()
                                .px(px(4.))
                                .text_size(px(11.))
                                .text_color(theme::text_faint())
                                .child(tr("conversation.agents.note")),
                        )
                        .child(suggestions)
                })
                .into_any_element()
        } else {
            let mut body = v_flex()
                .w_full()
                .px(px(PANE_PADDING))
                .pb(px(PANE_PADDING))
                .gap(px(12.));
            for (index, turn) in self.agents_chat.turns.iter().enumerate() {
                body = body.child(prompt_bubble(&turn.prompt)).child(answer_view(
                    index,
                    &turn.answer,
                    &working,
                    cx,
                ));
            }
            v_flex()
                .flex_1()
                .min_h_0()
                .child(with_top_edge(
                    div()
                        .id("agents-chat-body")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .track_scroll(&self.agents_chat.scroll)
                        .child(body),
                    &self.agents_chat.scroll,
                    AGENTS_SCROLL_DIVIDER,
                ))
                .child(
                    v_flex()
                        .flex_none()
                        .px(px(PANE_PADDING))
                        .pb(px(PANE_PADDING))
                        .gap(px(8.))
                        .when(self.agents_chat.stop.is_some(), |footer| {
                            footer.child(
                                h_flex().w_full().justify_end().child(
                                    Button::new("agents-chat-stop")
                                        .icon(IconName::Square)
                                        .label(tr("conversation.agents.stop"))
                                        .ghost()
                                        .compact()
                                        .rounded(px(8.))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.interrupt_agents_chat();
                                            cx.notify();
                                        })),
                                ),
                            )
                        })
                        .child(
                            div()
                                .w_full()
                                .when(busy, |box_div| box_div.opacity(0.6))
                                .children(input_box()),
                        ),
                )
                .into_any_element()
        };
        let agent_selector = if agents.is_empty() {
            None
        } else {
            let this = cx.entity();
            let agent_entries: Vec<MenuEntry> = agents
                .iter()
                .map(|agent| {
                    let this = this.clone();
                    let agent_id = agent.id.clone();
                    let choose: Choice = Rc::new(move |window, cx| {
                        let agent_id = agent_id.clone();
                        this.update(cx, |this, cx| {
                            this.select_agents_chat_agent(agent_id, window, cx)
                        })
                    });
                    MenuEntry {
                        label: agent.name.clone(),
                        selected: selected_id.as_deref() == Some(agent.id.as_str()),
                        choose,
                    }
                })
                .collect();
            let agent_label = selected
                .as_ref()
                .map(|profile| profile.name.clone())
                .unwrap_or_else(|| tr("conversation.agents.choose_agent"));

            let (model_label, model_entries, refresh_choice, models_loading) =
                self.build_model_selector(selected.as_ref(), cx);
            // A menu keeps the items it opened with: one opened while the list loads would show
            // none of the models that arrive. It opens once they are there.
            let model_selector = if models_loading {
                Button::new("agents-chat-model-loading")
                    .outline()
                    .w_full()
                    .label(model_label)
                    .icon(IconName::ChevronDown)
                    .disabled(true)
                    .into_any_element()
            } else {
                panel_dropdown(
                    "agents-chat-model",
                    model_label,
                    model_entries,
                    refresh_choice,
                    Anchor::TopRight,
                )
                .into_any_element()
            };

            Some(
                h_flex()
                    .w_full()
                    .px(px(PANE_PADDING))
                    .pb(px(8.))
                    .gap(px(8.))
                    .flex_none()
                    .child(div().flex_1().min_w_0().child(panel_dropdown(
                        "agents-chat-agent",
                        agent_label,
                        agent_entries,
                        None,
                        Anchor::TopLeft,
                    )))
                    .child(div().flex_1().min_w_0().child(model_selector)),
            )
        };
        let open_session_button = (can_open_terminal && !busy).then(|| {
            let agent_id = selected_id.clone().unwrap_or_default();
            let session_id = self.terminal_session_id().unwrap_or_default();
            Button::new("agents-chat-open-session")
                .icon(IconName::ExternalLink)
                .ghost()
                .size(px(BUTTON_SIZE))
                .rounded(px(8.))
                .tooltip(tr("conversation.agents.open_session"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_agents_chat_in_terminal(agent_id.clone(), session_id.clone(), cx);
                }))
        });
        let new_chat_button = (!self.agents_chat.turns.is_empty()
            || self.agents_chat.session_id.is_some())
        .then(|| {
            Button::new("agents-chat-new")
                .icon(IconName::Plus)
                .ghost()
                .size(px(BUTTON_SIZE))
                .rounded(px(8.))
                .tooltip(tr("conversation.agents.new_chat"))
                .on_click(cx.listener(|this, _, _, cx| this.new_agents_chat(cx)))
        });
        Some(
            h_flex()
                .h_full()
                .flex_none()
                .child(
                    v_flex()
                        .debug_selector(|| AGENTS_PANE_TAG.into())
                        .w(px(PANE_WIDTH))
                        .h_full()
                        .rounded(px(ISLAND_RADIUS))
                        .overflow_hidden()
                        .bg(theme::surface())
                        .child(
                            h_flex()
                                .h(px(HEADER_HEIGHT))
                                .flex_none()
                                .px(px(PANE_PADDING))
                                .items_center()
                                .justify_between()
                                .child(
                                    h_flex()
                                        .gap(px(8.))
                                        .items_center()
                                        .child(icon(IconName::Bot, LOGO_TITLE, theme::text()))
                                        .child(
                                            div()
                                                .text_size(px(15.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme::text())
                                                .child(tr("conversation.agents.title")),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .gap(px(4.))
                                        .items_center()
                                        .children(open_session_button)
                                        .children(new_chat_button)
                                        .child(
                                            Button::new("agents-chat-close")
                                                .icon(IconName::X)
                                                .ghost()
                                                .size(px(BUTTON_SIZE))
                                                .rounded(px(8.))
                                                .tooltip(tr("conversation.agents.close"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.close_agents_chat();
                                                    cx.notify();
                                                })),
                                        ),
                                ),
                        )
                        .children(agent_selector)
                        .children(self.handed_off_row(cx))
                        .child(content),
                )
                .into_any_element(),
        )
    }

    fn build_model_selector(
        &self,
        selected: Option<&agents::AgentProfile>,
        cx: &mut Context<Self>,
    ) -> (String, Vec<MenuEntry>, Option<(String, Choice)>, bool) {
        let Some(profile) = selected else {
            return (
                tr("conversation.agents.model_default"),
                Vec::new(),
                None,
                false,
            );
        };
        let this = cx.entity();
        let agent_id = profile.id.clone();
        let selected_override = crate::agents::chat_agent_model(&agent_id, cx);
        let api_default_model = api_configured_model(profile);
        let cached = self
            .agents_chat
            .model_cache
            .get(&agent_id)
            .filter(|entry| lists_same_models(&entry.profile, profile));
        let loading = cached.is_some_and(|entry| matches!(entry.state, AgentModelsState::Loading));
        let options: &[agents::PanelModelOption] = match cached.map(|entry| &entry.state) {
            Some(AgentModelsState::Loaded(options)) => options.as_slice(),
            _ => &[],
        };

        let mut entries = Vec::new();
        let default_label = match &api_default_model {
            Some(model) => format!("{} ({model})", tr("conversation.agents.model_default")),
            None => tr("conversation.agents.model_default"),
        };
        {
            let this_default = this.clone();
            let agent_id_default = agent_id.clone();
            entries.push(MenuEntry {
                label: default_label,
                selected: selected_override.is_none(),
                choose: Rc::new(move |_, cx| {
                    let agent_id = agent_id_default.clone();
                    this_default.update(cx, |this, cx| {
                        this.select_agents_chat_model(agent_id, None, cx)
                    });
                }),
            });
        }

        let mut override_in_list = false;
        for option in options {
            if api_default_model.as_deref() == Some(option.id.as_str()) {
                continue;
            }
            let is_selected = selected_override.as_deref() == Some(option.id.as_str());
            if is_selected {
                override_in_list = true;
            }
            let this_item = this.clone();
            let agent_id_item = agent_id.clone();
            let model_id = option.id.clone();
            entries.push(MenuEntry {
                label: option.label.clone(),
                selected: is_selected,
                choose: Rc::new(move |_, cx| {
                    let agent_id = agent_id_item.clone();
                    let model_id = model_id.clone();
                    this_item.update(cx, |this, cx| {
                        this.select_agents_chat_model(agent_id, Some(model_id), cx)
                    });
                }),
            });
        }

        if let Some(active) = selected_override.as_deref()
            && !override_in_list
        {
            let this_active = this.clone();
            let agent_id_active = agent_id.clone();
            let model_id = active.to_owned();
            entries.push(MenuEntry {
                label: active.to_owned(),
                selected: true,
                choose: Rc::new(move |_, cx| {
                    let agent_id = agent_id_active.clone();
                    let model_id = model_id.clone();
                    this_active.update(cx, |this, cx| {
                        this.select_agents_chat_model(agent_id, Some(model_id), cx)
                    });
                }),
            });
        }

        let button_label = if let Some(override_id) = selected_override.as_deref() {
            options
                .iter()
                .find(|option| option.id == override_id)
                .map(|option| option.label.clone())
                .unwrap_or_else(|| override_id.to_owned())
        } else if let Some(api_model) = api_default_model {
            api_model
        } else if loading {
            tr("conversation.agents.model_loading")
        } else {
            tr("conversation.agents.model_default")
        };

        let refresh_choice = {
            let this_refresh = this.clone();
            Some((
                tr("conversation.agents.model_refresh"),
                Rc::new(move |_: &mut Window, cx: &mut App| {
                    this_refresh.update(cx, |this, cx| {
                        this.ensure_agents_chat_models(ModelLoadPolicy::Force, cx)
                    });
                }) as Choice,
            ))
        };

        (button_label, entries, refresh_choice, loading)
    }
}

/// Whether the models listed for `listed` are those of `profile`: its name and how its session
/// opens in a terminal do not matter.
fn lists_same_models(listed: &agents::AgentProfile, profile: &agents::AgentProfile) -> bool {
    let relevant = agents::AgentProfile {
        name: listed.name.clone(),
        open_session_command: listed.open_session_command.clone(),
        ..profile.clone()
    };
    *listed == relevant
}

fn api_configured_model(profile: &agents::AgentProfile) -> Option<String> {
    match &profile.backend {
        agents::AgentBackend::OpenAi { model, .. }
        | agents::AgentBackend::Anthropic { model, .. } => {
            let trimmed = model.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        agents::AgentBackend::Command => None,
    }
}

fn panel_dropdown(
    id: &'static str,
    label: String,
    entries: Vec<MenuEntry>,
    footer: Option<(String, Choice)>,
    anchor: Anchor,
) -> impl IntoElement {
    Button::new(id)
        .outline()
        .w_full()
        .label(label)
        .icon(IconName::ChevronDown)
        .dropdown_menu_with_anchor(anchor, move |menu, _, _| {
            let menu = menu.max_h(px(MODEL_MENU_MAX_HEIGHT)).scrollable(true);
            let menu = entries.iter().fold(menu, |menu, entry| {
                let choose = entry.choose.clone();
                menu.item(
                    PopupMenuItem::new(entry.label.clone())
                        .checked(entry.selected)
                        .on_click(move |_, window, cx| choose(window, cx)),
                )
            });
            if let Some((footer_label, footer_choose)) = &footer {
                let choose = footer_choose.clone();
                menu.separator().item(
                    PopupMenuItem::new(footer_label.clone())
                        .on_click(move |_, window, cx| choose(window, cx)),
                )
            } else {
                menu
            }
        })
        .listbox()
}

fn apply_api_model_override(
    mut profile: agents::AgentProfile,
    model_override: Option<&str>,
) -> agents::AgentProfile {
    let Some(model) = model_override.map(str::trim).filter(|m| !m.is_empty()) else {
        return profile;
    };
    match &mut profile.backend {
        agents::AgentBackend::OpenAi { model: current, .. }
        | agents::AgentBackend::Anthropic { model: current, .. } => {
            *current = model.to_owned();
        }
        agents::AgentBackend::Command => {}
    }
    profile
}

fn chat_history(turns: &[AgentsChatTurn]) -> Vec<agents::ChatTurn> {
    turns
        .iter()
        .filter_map(|turn| {
            Some(agents::ChatTurn {
                question: turn.prompt.clone(),
                answer: turn.answer.settled_text()?.to_owned(),
            })
        })
        .collect()
}

/// Whether `text` is all that `message` has to say, after "X could not answer:" and the like. Not
/// when it only occurs in there: "42" is an answer, also beside "HTTP 429".
fn is_error_text(message: &str, text: &str) -> bool {
    let text = text.trim();
    let before = message.trim().strip_suffix(text).map(str::trim_end);
    text.is_empty()
        || before.is_some_and(|before| before.is_empty() || before.ends_with([':', '：']))
}

fn failed_answer(name: &str) -> String {
    tr_with("conversation.agents.failed", &[("name", name)])
}

fn prompt_bubble(prompt: &str) -> Div {
    h_flex().w_full().justify_end().child(
        div()
            .max_w(px(PANE_WIDTH * 0.8))
            .px(px(10.))
            .py(px(6.))
            .rounded(px(BUBBLE_RADIUS))
            .bg(theme::row_hover())
            .text_size(px(13.))
            .text_color(theme::text())
            .child(prompt.to_owned()),
    )
}

fn render_cached_blocks(index: usize, blocks: &[Block], cx: &App) -> Div {
    div().w_full().text_size(px(13.)).child(render_blocks(
        blocks,
        &format!("agents-chat-answer-{index}"),
        false,
        cx,
    ))
}

fn render_streaming_markdown(index: usize, text: &str, cx: &App) -> Div {
    let blocks = layout_markdown(text);
    render_cached_blocks(index, &blocks, cx)
}

fn answer_view(index: usize, answer: &AgentsAnswer, working: &str, cx: &App) -> AnyElement {
    match answer {
        AgentsAnswer::Streaming { text, step } => {
            let status = step.as_deref().unwrap_or(working);
            v_flex()
                .w_full()
                .gap(px(6.))
                .when(!text.is_empty(), |column| {
                    column.child(render_streaming_markdown(index, text, cx))
                })
                .when(text.is_empty() || step.is_some(), |column| {
                    column.child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme::text_muted())
                            .child(status.to_owned()),
                    )
                })
                .into_any_element()
        }
        AgentsAnswer::Stopped {
            blocks, timed_out, ..
        } => {
            let note = if *timed_out {
                tr("conversation.agents.timed_out")
            } else {
                tr("conversation.agents.stopped")
            };
            v_flex()
                .w_full()
                .gap(px(4.))
                .children(
                    blocks
                        .as_ref()
                        .map(|blocks| render_cached_blocks(index, blocks, cx)),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(if *timed_out {
                            theme::red()
                        } else {
                            theme::text_muted()
                        })
                        .child(note),
                )
                .into_any_element()
        }
        AgentsAnswer::Failed {
            blocks, message, ..
        } => v_flex()
            .w_full()
            .gap(px(4.))
            .children(
                blocks
                    .as_ref()
                    .map(|blocks| render_cached_blocks(index, blocks, cx)),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(theme::red())
                    .child(message.clone()),
            )
            .into_any_element(),
        AgentsAnswer::Ready { blocks, .. } => {
            render_cached_blocks(index, blocks, cx).into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use crate::agents::store::{
        HandoffWrite, PanelCutShort, PanelSessionWrite, PanelTurnWrite, SavedPanelSession,
        SavedPanelTurn, SessionIdWrite, upsert_panel_session,
    };
    use chrono::Utc;
    use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};
    use store::Store;

    use super::{
        AgentsAnswer, AgentsChatTurn, PanelChats, PanelSessionRegistry,
        build_fresh_fallback_prompt, build_stateful_prompt, chat_history, input_placeholder,
        newly_arrived_messages,
    };
    use crate::agents::message_context;
    use crate::app_state::{AppState, Mode};
    use crate::views::conversation::ConversationView;

    #[test]
    fn every_pane_that_sees_an_address_edit_gets_the_same_version() {
        let (x, y) = (Some("x".to_owned()), Some("y".to_owned()));
        let mut chats = PanelChats::default();
        // Two panes show the agent at X, as saved.
        assert_eq!(chats.destination_version("chat", "api", &x, 0), 0);
        assert_eq!(chats.destination_version("chat", "api", &x, 0), 0);
        // The address is edited to Y: both see it, one after the other.
        assert_eq!(chats.destination_changed_to("chat", "api", &y, 0), 1);
        assert_eq!(chats.destination_changed_to("chat", "api", &y, 0), 1);
        // A pane that opens the chat only now, saved for X, sees the same edit.
        assert_eq!(chats.destination_changed_to("chat", "api", &y, 0), 1);
        // Back to X is another edit, also for a pane that was hidden while Y was there and
        // still holds what it had for X: its saves from then stay older than this.
        assert_eq!(chats.destination_changed_to("chat", "api", &x, 1), 2);
        assert_eq!(chats.destination_changed_to("chat", "api", &x, 1), 2);
        assert_eq!(chats.destination_version("chat", "api", &x, 0), 2);
        // Edited back while no pane looked: a chat saved for Y is newer than what was seen.
        assert_eq!(chats.destination_version("chat", "api", &y, 1), 3);
        // After a restart nothing is known but what the chat was saved with.
        let mut chats = PanelChats::default();
        assert_eq!(chats.destination_version("chat", "api", &y, 3), 3);
        assert_eq!(chats.destination_changed_to("chat", "api", &x, 3), 4);
        // Another agent has its own.
        assert_eq!(chats.destination_version("chat", "other", &x, 0), 0);
    }

    #[test]
    fn a_chat_saved_with_a_higher_version_does_not_move_the_panes_of_another() {
        let y = Some("y".to_owned());
        let mut chats = PanelChats::default();
        // Two panes show chat A, saved at 12.
        assert_eq!(chats.destination_version("a", "api", &y, 12), 12);
        assert_eq!(chats.destination_version("a", "api", &y, 12), 12);
        // One of them visits chat B, saved for the same address at 37, and comes back.
        assert_eq!(chats.destination_version("b", "api", &y, 37), 37);
        // It is where the pane that stayed is: a save of either is as new as the other's.
        assert_eq!(chats.destination_version("a", "api", &y, 12), 12);
        // An edit seen in chat B counts for chat B.
        let x = Some("x".to_owned());
        assert_eq!(chats.destination_changed_to("b", "api", &x, 37), 38);
        assert_eq!(chats.destination_changed_to("a", "api", &x, 12), 13);
        assert_eq!(chats.destination_changed_to("a", "api", &x, 12), 13);
    }

    fn turn(question: &str, answer: AgentsAnswer) -> AgentsChatTurn {
        AgentsChatTurn {
            id: question.to_owned(),
            committed: false,
            generations: vec![0],
            prompt: question.to_owned(),
            answer,
        }
    }

    fn streaming() -> AgentsAnswer {
        AgentsAnswer::Streaming {
            text: String::new(),
            step: None,
        }
    }

    fn saved_turn(id: &str, prompt: &str) -> SavedPanelTurn {
        SavedPanelTurn {
            id: id.to_owned(),
            prompt: prompt.to_owned(),
            answer: "answer".to_owned(),
            cut_short: None,
        }
    }

    fn msg(id: &str, sender: &str, time: &str, text: &str) -> (String, agents::ThreadMessage) {
        (
            id.to_owned(),
            agents::ThreadMessage {
                sender: sender.to_owned(),
                time: time.to_owned(),
                text: text.to_owned(),
            },
        )
    }

    fn given(messages: &[(&str, &str)]) -> message_context::GivenMessages {
        messages
            .iter()
            .map(|(id, text)| ((*id).to_owned(), Some((*text).to_owned())))
            .collect()
    }

    #[test]
    fn only_profiles_that_opted_in_get_the_read_only_teams_tools() {
        use agents::{AgentProfile, OutputFormat};
        assert!(super::panel_gets_mcp(&AgentProfile::claude_host()));
        assert!(super::panel_gets_mcp(&AgentProfile::openai()));
        assert!(super::panel_gets_mcp(&AgentProfile::codex_host()));
        assert!(!super::panel_gets_mcp(&AgentProfile {
            mcp_config_flag: String::new(),
            ..AgentProfile::codex_host()
        }));
        assert!(!super::panel_gets_mcp(&AgentProfile::agy_host()));
        let acp = AgentProfile {
            output: OutputFormat::Acp,
            ..AgentProfile::agy_host()
        };
        assert!(super::panel_gets_mcp(&acp));
    }

    #[test]
    fn history_keeps_completed_and_partial_turns_in_order() {
        let said = |text: &str| AgentsAnswer::Streaming {
            text: text.to_owned(),
            step: None,
        };
        let turns = vec![
            turn("first", AgentsAnswer::ready("one".to_owned())),
            turn("failed", said("").failed("boom".to_owned())),
            turn("only-error", said("boom\n").failed("Fake: boom".to_owned())),
            turn("in-error", said("42").failed("Fake: HTTP 429".to_owned())),
            turn("failed-late", said("most of it").failed("boom".to_owned())),
            turn(
                "streaming",
                AgentsAnswer::Streaming {
                    text: "half".to_owned(),
                    step: Some("Reading Teams".to_owned()),
                },
            ),
            turn(
                "stopped-with-text",
                AgentsAnswer::stopped("partial".to_owned(), false),
            ),
            turn("stopped-empty", AgentsAnswer::stopped(String::new(), false)),
            turn("second", AgentsAnswer::ready("two".to_owned())),
        ];
        let history = chat_history(&turns);
        let kept: Vec<(&str, &str)> = history
            .iter()
            .map(|turn| (turn.question.as_str(), turn.answer.as_str()))
            .collect();
        assert_eq!(
            kept,
            [
                ("first", "one"),
                ("in-error", "42"),
                ("failed-late", "most of it"),
                ("stopped-with-text", "partial"),
                ("second", "two"),
            ]
        );
    }

    #[test]
    fn newly_arrived_messages_tracks_by_id_even_when_earlier_messages_are_edited_or_deleted() {
        let seen = given(&[("m1", "a"), ("m2", "b")]);
        // m1 was deleted, m2 was edited in place (`changed_messages` finds both), m3 is new.
        let current = vec![
            msg("m2", "Ben", "10:01", "edited b"),
            msg("m3", "Ada", "10:02", "new c"),
        ];
        let delta = newly_arrived_messages(&seen, &current);
        assert_eq!(delta.len(), 1);
        assert_eq!(delta[0].text, "new c");
    }

    #[test]
    fn stateful_prompt_handles_initial_followup_restored_and_fallback_cases() {
        let initial_thread = vec![msg("m1", "Ada", "10:00", "Deploy today?")];
        let first = build_stateful_prompt(
            "Ops",
            "19:ops@thread.v2",
            &initial_thread,
            false,
            &given(&[]),
            &agents::ChangedMessages::default(),
            "Summarize",
        );
        assert!(first.contains("Conversation ID: 19:ops@thread.v2"));
        assert!(first.contains("Deploy today?"));
        assert!(first.ends_with("Question: Summarize"));

        let seen = given(&[("m1", "Deploy today?")]);
        let same_followup = build_stateful_prompt(
            "Ops",
            "19:ops@thread.v2",
            &initial_thread,
            true,
            &seen,
            &agents::ChangedMessages::default(),
            "Who asked?",
        );
        assert_eq!(same_followup, "Who asked?");

        // An edit of a message the session was given is told even when nothing new came.
        let edited = build_stateful_prompt(
            "Ops",
            "19:ops@thread.v2",
            &initial_thread,
            true,
            &seen,
            &agents::ChangedMessages {
                edited: vec![msg("m1", "Ada", "10:00", "Deploy on Monday?").1],
                ..Default::default()
            },
            "When?",
        );
        assert!(edited.contains("Ada (10:00): Deploy on Monday?"));
        assert!(!edited.contains("New messages"));

        // Restored session (sent_initial_context = true, nothing known as given): uses overlap wording.
        let restored = build_stateful_prompt(
            "Ops",
            "19:ops@thread.v2",
            &initial_thread,
            true,
            &given(&[]),
            &agents::ChangedMessages::default(),
            "What happened?",
        );
        assert!(restored.contains("may overlap what you saw earlier"));
        assert!(!restored.contains("since the previous turn"));

        // Fresh fallback prompt carries both Conversation ID and prior history.
        let history = vec![agents::ChatTurn {
            question: "Summarize".to_owned(),
            answer: "Ada asked about deploy.".to_owned(),
        }];
        let fallback = build_fresh_fallback_prompt(
            "Ops",
            "19:ops@thread.v2",
            &[initial_thread[0].1.clone()],
            &history,
            "When?",
        );
        assert!(fallback.contains("Conversation ID: 19:ops@thread.v2"));
        assert!(fallback.contains("Ada asked about deploy."));
        assert!(fallback.ends_with("Question: When?"));
    }

    fn agent_mode_view(
        cx: &mut TestAppContext,
    ) -> (
        gpui_kit::AnyWindowHandle,
        gpui_kit::Entity<ConversationView>,
        gpui_kit::Entity<crate::agents::AgentRuns>,
        Arc<Store>,
    ) {
        agent_mode_view_of(Arc::new(Store::open_in_memory().unwrap()), cx)
    }

    fn agent_mode_view_of(
        store: Arc<Store>,
        cx: &mut TestAppContext,
    ) -> (
        gpui_kit::AnyWindowHandle,
        gpui_kit::Entity<ConversationView>,
        gpui_kit::Entity<crate::agents::AgentRuns>,
        Arc<Store>,
    ) {
        cx.update(gpui_kit::init);
        crate::demo::seed(&store);
        let (app, runs) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store.clone(), Mode::default());
                crate::demo::seed_directory(&mut state);
                state.selection = Some(crate::demo::first_selection());
                state
            });
            let runs = cx.new(|cx| crate::agents::AgentRuns::new(app.clone(), cx));
            runs.update(cx, |runs, cx| {
                runs.update_settings(
                    |settings| {
                        settings.show_agents_instead_of_copilot = true;
                        settings.agents = vec![
                            agents::AgentProfile {
                                id: "mine".to_owned(),
                                name: "Mine".to_owned(),
                                command: "true".to_owned(),
                                ..agents::AgentProfile::default()
                            },
                            agents::AgentProfile {
                                id: "other".to_owned(),
                                name: "Other".to_owned(),
                                command: "true".to_owned(),
                                ..agents::AgentProfile::default()
                            },
                        ];
                        settings.chat_agent_id = "mine".to_owned();
                    },
                    cx,
                )
            });
            cx.set_global(crate::agents::AgentRunsHandle(runs.clone()));
            (app, runs)
        });
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        (handle, view, runs, store)
    }

    #[gpui_kit::test]
    fn the_header_swaps_to_agents_syncs_settings_and_persists_sessions(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (handle, view, runs, store) = agent_mode_view(cx);
        cx.run_until_parked();
        assert_eq!(
            cx.update(|cx| view.read(cx).copilot_label(cx)),
            "Open Agents"
        );
        assert_eq!(
            cx.update(|cx| input_placeholder(cx)),
            "Ask Mine about this chat"
        );

        let chat_id = cx.update(|cx| view.read(cx).copilot_chat_id().unwrap());
        // A saved session with a session_id but `context_sent: false` and no turns must NOT mark
        // `sent_initial_context = true` on restore.
        let _ = upsert_panel_session(
            &store,
            PanelSessionWrite {
                conversation_id: chat_id.clone(),
                agent_id: "other".to_owned(),
                generation: 0,
                session_id: SessionIdWrite::Set("sid-empty".to_owned()),
                context_sent: false,
                handoff: HandoffWrite::Keep,
                destination: None,
                destination_version: 0,
                turns: Vec::new(),
            },
        );
        let _ = upsert_panel_session(
            &store,
            PanelSessionWrite {
                conversation_id: chat_id.clone(),
                agent_id: "mine".to_owned(),
                generation: 0,
                session_id: SessionIdWrite::Set("sid-mine".to_owned()),
                context_sent: true,
                handoff: HandoffWrite::Keep,
                destination: None,
                destination_version: 0,
                turns: vec![PanelTurnWrite {
                    turn: saved_turn("t-earlier", "earlier"),
                    committed: false,
                    generations: vec![0],
                }],
            },
        );

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |this, cx| this.toggle_agents_chat(window, cx));
        })
        .unwrap();
        cx.update(|cx| {
            let pane = &view.read(cx).agents_chat;
            assert!(pane.open);
            assert_eq!(pane.session_id.as_deref(), Some("sid-mine"));
            assert!(pane.sent_initial_context);
            assert_eq!(pane.turns.len(), 1);
            assert_eq!(view.read(cx).copilot_label(cx), "Close Agents");
        });

        // Changing chat_agent_id from Settings (not just the panel dropdown) syncs the open panel.
        let generation_before = cx.update(|cx| view.read(cx).agents_chat.generation);
        runs.update(cx, |runs, cx| {
            runs.update_settings(|settings| settings.chat_agent_id = "other".to_owned(), cx)
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let pane = &view.read(cx).agents_chat;
            assert_eq!(pane.generation, generation_before + 1);
            assert_eq!(pane.session_id.as_deref(), Some("sid-empty"));
            assert!(!pane.sent_initial_context);
            assert!(pane.turns.is_empty());
        });

        // Stale-generation events are ignored by apply_panel_event.
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.apply_panel_event(
                    generation_before,
                    0,
                    "",
                    &chat_id,
                    "mine",
                    agents::PanelSessionEvent::SessionReady("stale-sid".to_owned()),
                    cx,
                );
            })
        });
        cx.update(|cx| {
            assert_eq!(
                view.read(cx).agents_chat.session_id.as_deref(),
                Some("sid-empty")
            );
        });

        // Switching back via dropdown restores "mine", and New chat clears it.
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |this, cx| {
                this.select_agents_chat_agent("mine".to_owned(), window, cx)
            });
        })
        .unwrap();
        cx.update(|cx| {
            let pane = &view.read(cx).agents_chat;
            assert_eq!(pane.session_id.as_deref(), Some("sid-mine"));
            assert_eq!(pane.turns.len(), 1);
        });
        cx.update(|cx| {
            view.update(cx, |this, cx| this.new_agents_chat(cx));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let pane = &view.read(cx).agents_chat;
            assert!(pane.turns.is_empty());
            assert!(pane.session_id.is_none());
            assert!(!pane.sent_initial_context);
            // New chat gave the key a fresh generation token.
            assert_ne!(pane.store_generation, 0);
        });
        // A pop-out that still shows the old transcript cannot save it back after New chat.
        let stale = upsert_panel_session(
            &store,
            PanelSessionWrite {
                conversation_id: chat_id.clone(),
                agent_id: "mine".to_owned(),
                generation: 0,
                session_id: SessionIdWrite::Set("sid-mine".to_owned()),
                context_sent: true,
                handoff: HandoffWrite::Keep,
                destination: None,
                destination_version: 0,
                turns: vec![PanelTurnWrite {
                    turn: saved_turn("t-earlier", "earlier"),
                    committed: true,
                    generations: vec![0],
                }],
            },
        )
        .unwrap();
        assert!(stale.turns.is_empty());
        assert_eq!(stale.session_id, None);

        // Switching the setting off returns the header to Copilot and closes the panel.
        runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| settings.show_agents_instead_of_copilot = false,
                cx,
            )
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(!view.agents_chat.open);
            assert!(view.copilot_label(cx).contains("Copilot"));
        });
    }

    #[gpui_kit::test]
    fn a_commit_reconciles_the_pane_with_turns_other_windows_saved(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, _store) = agent_mode_view(cx);
        let committed_turn = |id: &str| AgentsChatTurn {
            committed: true,
            ..turn(id, AgentsAnswer::ready("answer".to_owned()))
        };
        let record = |generation: u64, session_id: Option<&str>, ids: &[&str]| SavedPanelSession {
            conversation_id: "chat".to_owned(),
            agent_id: "mine".to_owned(),
            session_id: session_id.map(str::to_owned),
            context_sent: true,
            revision: 3,
            generation,
            handoff_session_id: None,
            handoff_number: 0,
            earlier_handoffs: Vec::new(),
            destination: None,
            destination_version: 0,
            turns: ids.iter().map(|id| saved_turn(id, id)).collect(),
            updated_at: Utc::now(),
        };
        let ids = |this: &ConversationView| {
            this.agents_chat
                .turns
                .iter()
                .map(|turn| (turn.id.clone(), turn.committed))
                .collect::<Vec<_>>()
        };
        cx.update(|cx| {
            view.update(cx, |this, _| {
                this.agents_chat.session_id = Some("sid".to_owned());
                this.agents_chat.turns = vec![
                    committed_turn("trimmed"),
                    committed_turn("t0"),
                    turn("mine", AgentsAnswer::ready("mine".to_owned())),
                    turn(
                        "streaming",
                        AgentsAnswer::Streaming {
                            text: String::new(),
                            step: None,
                        },
                    ),
                ];
                // The store kept another window's turn and trimmed the oldest one.
                this.reconcile_with_commit(record(0, Some("sid"), &["t0", "other", "mine"]));
                let own = |id: &str| (id.to_owned(), true);
                assert_eq!(
                    ids(this),
                    [
                        own("t0"),
                        own("other"),
                        own("mine"),
                        ("streaming".to_owned(), false)
                    ]
                );

                // Newer records pushed this one out of the store, and only its fence is left:
                // the pane keeps its turns and its session.
                let before = ids(this);
                this.reconcile_with_commit(SavedPanelSession {
                    revision: 0,
                    context_sent: false,
                    ..record(0, None, &[])
                });
                assert_eq!(ids(this), before);
                assert_eq!(this.agents_chat.session_id.as_deref(), Some("sid"));

                // New chat in another view: the old native session is dropped with its turns.
                // The answer still streaming is not cut off: its session is retired when it settles
                // and is not adopted again.
                this.reconcile_with_commit(record(1, None, &["mine"]));
                assert_eq!(this.agents_chat.store_generation, 1);
                assert_eq!(this.agents_chat.session_id, None);
                assert_eq!(this.agents_chat.retire_after_turn.as_deref(), Some("sid"));
                assert_eq!(
                    ids(this),
                    [("mine".to_owned(), true), ("streaming".to_owned(), false)]
                );

                // A failed turn (never saved) stays where it was asked, not after later turns.
                this.agents_chat.turns = vec![
                    committed_turn("a"),
                    turn("failed", streaming().failed("no".to_owned())),
                    turn("b", AgentsAnswer::ready("b".to_owned())),
                ];
                this.reconcile_with_commit(record(1, None, &["a", "b"]));
                assert_eq!(
                    ids(this),
                    [
                        ("a".to_owned(), true),
                        ("failed".to_owned(), false),
                        ("b".to_owned(), true)
                    ]
                );

                // The question being answered stays last even when another view saved a turn
                // after the one it followed, so the pane stays busy and Stop keeps working.
                this.agents_chat.retire_after_turn = None;
                this.agents_chat.turns = vec![
                    committed_turn("a"),
                    turn(
                        "asking",
                        AgentsAnswer::Streaming {
                            text: String::new(),
                            step: None,
                        },
                    ),
                ];
                this.reconcile_with_commit(record(1, None, &["a", "from-popout"]));
                assert_eq!(
                    ids(this),
                    [
                        ("a".to_owned(), true),
                        ("from-popout".to_owned(), true),
                        ("asking".to_owned(), false)
                    ]
                );
                assert!(this.is_agents_chat_busy());

                // A pop-out handed this pane's session to a terminal: the pane stops using it
                // (after the running answer settles) instead of resuming it next time.
                this.agents_chat.turns = vec![committed_turn("a")];
                this.agents_chat.session_id = Some("sid-2".to_owned());
                let mut handed = record(1, None, &["a"]);
                handed.handoff_session_id = Some("sid-2".to_owned());
                this.reconcile_with_commit(handed);
                assert_eq!(this.agents_chat.session_id, None);
                assert_eq!(
                    this.agents_chat.handoff_session_id.as_deref(),
                    Some("sid-2")
                );
            })
        });
    }

    #[gpui_kit::test]
    fn a_pane_whose_record_was_evicted_follows_a_session_a_sibling_stored_since(
        cx: &mut TestAppContext,
    ) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, store) = agent_mode_view(cx);
        let set = |session_id: &str| {
            upsert_panel_session(
                &store,
                PanelSessionWrite {
                    conversation_id: "chat".to_owned(),
                    agent_id: "mine".to_owned(),
                    generation: 1,
                    session_id: SessionIdWrite::Set(session_id.to_owned()),
                    context_sent: true,
                    handoff: HandoffWrite::Keep,
                    destination: None,
                    destination_version: 0,
                    turns: Vec::new(),
                },
            )
            .unwrap()
        };
        // New chat stored a fence for the key, apart from its record; then this pane saved sid-s.
        crate::agents::store::reset_panel_session(&store, "chat", "mine", 1, None, 0).unwrap();
        set("sid-s");
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.agents_chat.loaded_key = Some(("chat".to_owned(), "mine".to_owned()));
                this.agents_chat.store_generation = 1;
                this.agents_chat.session_id = Some("sid-s".to_owned());
                this.agents_chat.stored_session_id = Some("sid-s".to_owned());

                // Newer records pushed the record out, and only its fence is left. The pane keeps
                // the session it last saw stored, so its next save only reports sid-s.
                store.set_meta("agents.panel_sessions", "[]").unwrap();
                this.refresh_agents_chat_from_store(cx);
                assert_eq!(this.agents_chat.session_id.as_deref(), Some("sid-s"));
                assert_eq!(this.agents_chat.stored_session_id.as_deref(), Some("sid-s"));

                // A sibling stored another session since: the pane follows it instead of saving
                // sid-s over it.
                set("sid-t");
                this.refresh_agents_chat_from_store(cx);
                assert_eq!(this.agents_chat.session_id.as_deref(), Some("sid-t"));
                assert_eq!(this.agents_chat.stored_session_id.as_deref(), Some("sid-t"));
            })
        });
    }

    #[gpui_kit::test]
    fn an_older_save_result_keeps_the_answers_a_question_read_since(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, store) = agent_mode_view(cx);
        let chat_id = cx.update(|cx| view.read(cx).copilot_chat_id().unwrap());
        let key = (chat_id.clone(), "mine".to_owned());
        let save = |committed: &[&str], started: &[&str]| {
            let turns = committed
                .iter()
                .map(|id| (id, true))
                .chain(started.iter().map(|id| (id, false)))
                .map(|(id, committed)| PanelTurnWrite {
                    turn: saved_turn(id, id),
                    committed,
                    generations: vec![0],
                })
                .collect();
            upsert_panel_session(
                &store,
                PanelSessionWrite {
                    conversation_id: chat_id.clone(),
                    agent_id: "mine".to_owned(),
                    generation: 0,
                    session_id: SessionIdWrite::Keep,
                    context_sent: false,
                    handoff: HandoffWrite::Keep,
                    destination: None,
                    destination_version: 0,
                    turns,
                },
            )
            .unwrap()
        };
        // This pane's save of its answer is stored first, another window's answer after it.
        let own = save(&[], &["a"]);
        save(&["a"], &["x"]);
        let ids = |this: &ConversationView| {
            this.agents_chat
                .turns
                .iter()
                .map(|turn| turn.id.clone())
                .collect::<Vec<_>>()
        };
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.agents_chat.loaded_key = Some(key.clone());
                this.agents_chat.turns = vec![turn("a", AgentsAnswer::ready("a".to_owned()))];
                // The save is write 1, and its result has not arrived when a question reads the
                // store.
                this.agents_chat.next_persist_seq = 1;
                let epoch = this.agents_chat.generation;
                this.refresh_agents_chat_from_store(cx);
                assert_eq!(ids(this), ["a", "x"]);

                // The result lacks the other window's answer, which stays.
                this.apply_panel_commit(&key, 1, epoch, Ok(own), cx);
                assert_eq!(ids(this), ["a", "x"]);

                // The result of a write queued after the read is reconciled.
                this.agents_chat.next_persist_seq = 2;
                let later = save(&["a", "x"], &["b"]);
                this.apply_panel_commit(&key, 2, epoch, Ok(later), cx);
                assert_eq!(ids(this), ["a", "x", "b"]);
            })
        });
    }

    #[gpui_kit::test]
    fn a_save_result_that_arrives_after_a_newer_one_keeps_its_answer(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, store) = agent_mode_view(cx);
        let chat_id = cx.update(|cx| view.read(cx).copilot_chat_id().unwrap());
        let key = (chat_id.clone(), "mine".to_owned());
        let save = |committed: &[&str], started: &[&str]| {
            let turns = committed
                .iter()
                .map(|id| (id, true))
                .chain(started.iter().map(|id| (id, false)))
                .map(|(id, committed)| PanelTurnWrite {
                    turn: saved_turn(id, id),
                    committed,
                    generations: vec![0],
                })
                .collect();
            upsert_panel_session(
                &store,
                PanelSessionWrite {
                    conversation_id: chat_id.clone(),
                    agent_id: "mine".to_owned(),
                    generation: 0,
                    session_id: SessionIdWrite::Keep,
                    context_sent: false,
                    handoff: HandoffWrite::Keep,
                    destination: None,
                    destination_version: 0,
                    turns,
                },
            )
            .unwrap()
        };
        // Write 1 is stored while the second answer still runs (say, the save when its session
        // is ready), write 2 when that answer is done.
        let first = save(&[], &["a"]);
        let second = save(&["a"], &["b"]);
        let ids = |this: &ConversationView| {
            this.agents_chat
                .turns
                .iter()
                .map(|turn| turn.id.clone())
                .collect::<Vec<_>>()
        };
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.agents_chat.loaded_key = Some(key.clone());
                this.agents_chat.turns = vec![
                    turn("a", AgentsAnswer::ready("a".to_owned())),
                    turn("b", AgentsAnswer::ready("b".to_owned())),
                ];
                this.agents_chat.next_persist_seq = 2;
                let epoch = this.agents_chat.generation;

                // The result of write 2 reaches the pane first.
                this.apply_panel_commit(&key, 2, epoch, Ok(second), cx);
                assert_eq!(ids(this), ["a", "b"]);

                // The result of write 1 lacks the answer write 2 stored, which stays.
                this.apply_panel_commit(&key, 1, epoch, Ok(first), cx);
                assert_eq!(ids(this), ["a", "b"]);
                assert!(this.agents_chat.turns.iter().all(|turn| turn.committed));
            })
        });
    }

    #[gpui_kit::test]
    fn a_failed_partial_save_on_a_chat_switch_leaves_no_unsaved_snapshot(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (handle, view, runs, store) = agent_mode_view(cx);
        cx.run_until_parked();
        let chat_id = cx.update(|cx| view.read(cx).copilot_chat_id().unwrap());
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |this, cx| this.toggle_agents_chat(window, cx));
        })
        .unwrap();
        cx.update(|cx| {
            view.update(cx, |this, _| {
                this.agents_chat.turns.push(turn(
                    "half",
                    AgentsAnswer::Streaming {
                        text: "partial answer".to_owned(),
                        step: None,
                    },
                ));
            })
        });
        // The saved transcripts cannot be read, so the partial save on the switch fails.
        store
            .set_meta("agents.panel_sessions", "{not json")
            .unwrap();
        runs.update(cx, |runs, cx| {
            runs.update_settings(|settings| settings.chat_agent_id = "other".to_owned(), cx)
        });
        cx.run_until_parked();
        let key = (chat_id.clone(), "mine".to_owned());
        cx.update(|cx| {
            assert!(
                !view
                    .read(cx)
                    .agents_chat
                    .session_snapshots
                    .contains_key(&key)
            );
        });

        // Back on the first agent, the restore reads the store, not the unsaved partial answer.
        runs.update(cx, |runs, cx| {
            runs.update_settings(|settings| settings.chat_agent_id = "mine".to_owned(), cx)
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let pane = &view.read(cx).agents_chat;
            assert_eq!(pane.loaded_key.as_ref(), Some(&key));
            assert!(pane.turns.is_empty());
        });
    }

    #[test]
    fn an_actor_is_remembered_in_the_store_of_its_own_org() {
        use crate::agents::store::load_panel_processes;
        let home = Arc::new(Store::open_in_memory().unwrap());
        let guest = Arc::new(Store::open_in_memory().unwrap());
        let mut registry = PanelSessionRegistry::default();
        registry.follow_store(&home);
        registry.set_home("actor", &home);
        registry.note_actor("actor", |known| {
            known.agent_id = "mine".to_owned();
            known.session_ids = vec!["sid".to_owned()];
        });
        // A pane of the guest org opens: the home actor's process starts after that.
        registry.follow_store(&guest);
        registry.note_actor("actor", |known| {
            known.processes = vec![agents::PanelProcess::default()];
        });
        assert!(load_panel_processes(&home).contains_key("actor"));
        assert!(load_panel_processes(&guest).is_empty());
        // The home pane again: its own record is not taken for one an earlier start left.
        assert!(registry.follow_store(&home).is_empty());
        assert!(!registry.is_recovering(&home, "mine", "sid"));
    }

    #[test]
    fn a_store_that_can_not_tell_what_was_left_is_asked_again() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        let store = Arc::new(Store::open(&path).unwrap());
        let of = |session_id: &str| crate::agents::store::PanelProcesses {
            agent_id: "mine".to_owned(),
            session_ids: vec![session_id.to_owned()],
            processes: vec![agents::PanelProcess::default()],
        };
        let mut earlier = PanelSessionRegistry::default();
        earlier.follow_store(&store);
        earlier.note_actor("earlier", |known| *known = of("sid-earlier"));

        let database = rusqlite::Connection::open(&path).unwrap();
        let rename = |from: &str, to: &str| {
            let rename = format!("ALTER TABLE {from} RENAME TO {to};");
            database.execute_batch(&rename).unwrap();
        };
        rename("meta", "unreadable");
        let mut registry = PanelSessionRegistry::default();
        assert!(registry.follow_store(&store).is_empty());
        assert!(registry.is_recovering(&store, "mine", "sid-earlier"));
        // The chats of another org do not wait for it.
        let other = Arc::new(Store::open_in_memory().unwrap());
        registry.follow_store(&other);
        assert!(!registry.is_recovering(&other, "mine", "sid-earlier"));
        // A session this run starts meanwhile goes on.
        registry.set_home("actor", &store);
        registry.note_actor("actor", |known| *known = of("sid-new"));
        assert!(!registry.is_recovering(&store, "mine", "sid-new"));
        rename("unreadable", "meta");
        // Nothing was saved over what the store could not tell.
        registry.save_processes();
        let left = registry.follow_store(&store);
        assert_eq!(left.keys().collect::<Vec<_>>(), ["earlier"]);
        assert!(registry.is_recovering(&store, "mine", "sid-earlier"));
        assert!(!registry.is_recovering(&store, "mine", "sid-other"));
        registry.recovered("earlier", true);
        let saved = crate::agents::store::load_panel_processes(&store);
        assert_eq!(saved.keys().collect::<Vec<_>>(), ["actor"]);
    }

    #[test]
    fn processes_that_could_not_be_saved_are_saved_at_the_next_harvest() {
        use crate::agents::store::load_panel_processes;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        let store = Arc::new(Store::open(&path).unwrap());
        let database = rusqlite::Connection::open(&path).unwrap();
        let refuse_writes = || {
            database
                .execute_batch(
                    "CREATE TRIGGER refuse_processes BEFORE INSERT ON meta
                     WHEN NEW.key = 'agents.panel_processes'
                     BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
                )
                .unwrap();
        };
        let accept_writes = || {
            database
                .execute_batch("DROP TRIGGER refuse_processes;")
                .unwrap();
        };
        let mut registry = PanelSessionRegistry::default();
        registry.follow_store(&store);

        refuse_writes();
        registry.note_actor("actor", |known| {
            known.agent_id = "mine".to_owned();
            known.session_ids = vec!["sid".to_owned()];
            known.processes = vec![agents::PanelProcess::default()];
        });
        assert!(load_panel_processes(&store).is_empty());
        accept_writes();
        // Nothing about the actor changed since.
        registry.harvest();
        assert!(load_panel_processes(&store).contains_key("actor"));

        // The same for the save after its last process ended.
        refuse_writes();
        registry.note_actor("actor", |known| known.processes.clear());
        assert!(load_panel_processes(&store).contains_key("actor"));
        accept_writes();
        registry.note_actor("actor", |_| {});
        assert!(load_panel_processes(&store).is_empty());
    }

    #[gpui_kit::test]
    fn a_store_the_panel_first_reads_drops_what_deleted_agents_left(cx: &mut TestAppContext) {
        use crate::agents::store::{find_panel_session, reset_panel_session, save_settings};
        cx.executor().allow_parking();
        let home = Arc::new(Store::open_in_memory().unwrap());
        let guest = Arc::new(Store::open_in_memory().unwrap());
        // "gone" was deleted at an earlier start of the app, or while another org was shown.
        let settings = agents::AgentSettings {
            agents: vec![agents::AgentProfile {
                id: "mine".to_owned(),
                ..agents::AgentProfile::default()
            }],
            retired_agent_ids: vec!["gone".to_owned()],
            ..agents::AgentSettings::default()
        };
        // Stored before the deletion: once it is stored, nothing of "gone" is stored again.
        for store in [&home, &guest] {
            for agent_id in ["mine", "gone"] {
                reset_panel_session(store, "chat", agent_id, 1, None, 0).unwrap();
            }
        }
        save_settings(&home, &settings);
        cx.update(|cx| {
            let app = cx.new(|_| AppState::new(home.clone(), Mode::default()));
            let runs = cx.new(|cx| crate::agents::AgentRuns::new(app, cx));
            cx.set_global(crate::agents::AgentRunsHandle(runs));
            super::follow_panel_store(&home, cx);
            super::follow_panel_store(&guest, cx);
        });
        cx.run_until_parked();
        for store in [&home, &guest] {
            assert_eq!(find_panel_session(store, "chat", "gone"), None);
            assert!(find_panel_session(store, "chat", "mine").is_some());
        }
    }

    #[test]
    fn a_retired_actor_that_did_not_finish_its_teardown_leaves_its_session_unconfirmed() {
        use super::retire_result;
        // Still running after the abort wait (or aborted): the old process may hold the session.
        assert_eq!(
            retire_result(Some("sid"), false, false, Vec::new()),
            ["sid"]
        );
        // Named once, when the stop helper reported it as well.
        assert_eq!(
            retire_result(Some("sid"), false, false, vec!["sid".to_owned()]),
            ["sid"]
        );
        // A clean teardown whose stop helper failed reports just what the helper named.
        assert_eq!(
            retire_result(Some("sid"), false, true, vec!["other".to_owned()]),
            ["other"]
        );
        // Confirmed: nothing is left.
        assert!(retire_result(Some("sid"), true, true, Vec::new()).is_empty());
        // A fresh session that never had an id names nothing.
        assert!(retire_result(None, false, false, Vec::new()).is_empty());
    }

    #[test]
    fn a_pane_resuming_a_session_waits_for_an_actor_another_pane_retires() {
        use super::{PanelSessionRegistry, retire_with};
        let _runtime = app_base::runtime::handle().enter();
        // One-shot actors start no process until they are asked.
        let start = || {
            agents::PanelSession::start(agents::PanelSessionConfig {
                profile: agents::AgentProfile {
                    id: "one-shot".to_owned(),
                    name: "One shot".to_owned(),
                    command: "one-shot-agent {prompt}".to_owned(),
                    ..agents::AgentProfile::default()
                },
                working_dir: ".".to_owned(),
                system_prompt: String::new(),
                resume_session_id: Some("sid".to_owned()),
                model_override: None,
                mcp: None,
                mcp_config_directory: None,
            })
        };
        let (other_pane, this_pane) = (start(), start());
        let mut registry = PanelSessionRegistry::default();
        registry.register_live("agent", "sid", other_pane.interrupt_handle());
        registry.register_live("agent", "sid", this_pane.interrupt_handle());
        let own = this_pane.interrupt_handle();
        // Idle in another pane: nothing to wait for.
        assert!(registry.retiring_elsewhere("agent", "sid", &own).is_empty());

        // The other pane retires its actor while a running turn still holds the session object.
        // Its background wait is held back until after the check, so only what retiring does at
        // once can make the other pane wait; never this pane's own actor.
        let mut held = None;
        retire_with(&other_pane.interrupt_handle(), |wait| held = Some(wait));
        let waited = registry.retiring_elsewhere("agent", "sid", &own);
        assert_eq!(waited.len(), 1);
        assert!(waited[0].same_session(&other_pane.interrupt_handle()));
        assert!(
            registry
                .retiring_elsewhere("agent", "other", &own)
                .is_empty()
        );
        // Now the wait runs, and the actor goes away within its grace.
        app_base::runtime::handle().block_on(held.expect("the wait was spawned"));
        assert!(other_pane.interrupt_handle().is_closed());
        drop((other_pane, this_pane));
    }

    #[test]
    fn claiming_a_session_retires_an_idle_sibling_actor_in_another_window() {
        use super::PanelSessionRegistry;
        let _runtime = app_base::runtime::handle().enter();
        let start = || {
            agents::PanelSession::start(agents::PanelSessionConfig {
                profile: agents::AgentProfile {
                    id: "one-shot".to_owned(),
                    name: "One shot".to_owned(),
                    command: "one-shot-agent {prompt}".to_owned(),
                    ..agents::AgentProfile::default()
                },
                working_dir: ".".to_owned(),
                system_prompt: String::new(),
                resume_session_id: Some("sid".to_owned()),
                model_override: None,
                mcp: None,
                mcp_config_directory: None,
            })
        };
        let (other_pane, this_pane) = (start(), start());
        let mut registry = PanelSessionRegistry::default();
        registry.register_live("agent", "sid", other_pane.interrupt_handle());
        registry.register_live("agent", "sid", this_pane.interrupt_handle());
        let own = this_pane.interrupt_handle();

        // The sibling's session went on under another id. It still holds the first one, and is
        // registered once for each however often its turns name them.
        registry.register_live("agent", "sid-2", other_pane.interrupt_handle());
        registry.register_live("agent", "sid-2", other_pane.interrupt_handle());
        assert_eq!(registry.live_handles("agent", "sid-2").len(), 1);
        // While it answers there, a pane that still shows the first id does not ask, and so does
        // not end that answer.
        let (own_id, other_id) = (gpui_kit::EntityId::from(1), gpui_kit::EntityId::from(2));
        assert!(!registry.answers_elsewhere("agent", "sid", own_id));
        let turn = PanelSessionRegistry::key("agent", "sid-2");
        registry.active_turns.insert(turn.clone(), (other_id, 1));
        assert!(registry.answers_elsewhere("agent", "sid", own_id));
        assert!(!registry.answers_elsewhere("agent", "sid", other_id));
        assert!(!registry.answers_elsewhere("agent", "sid-3", own_id));
        registry.active_turns.remove(&turn);

        // Even while the sibling actor is idle (not yet retiring), claiming the session shuts it
        // down immediately and returns it so the caller waits for it before resuming.
        let claimed = registry.claim_other_handles("agent", "sid", &own);
        assert_eq!(claimed.len(), 1);
        assert!(claimed[0].same_session(&other_pane.interrupt_handle()));
        assert!(other_pane.interrupt_handle().is_shutting_down());
        assert!(!own.is_shutting_down());
        drop((other_pane, this_pane));
    }

    #[gpui_kit::test]
    fn a_session_only_the_answer_names_is_claimed_from_the_actor_that_holds_it(
        cx: &mut TestAppContext,
    ) {
        use super::LivePanelSession;
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, _store) = agent_mode_view(cx);
        let _runtime = app_base::runtime::handle().enter();
        let start = || {
            agents::PanelSession::start(agents::PanelSessionConfig {
                profile: agents::AgentProfile {
                    id: "one-shot".to_owned(),
                    name: "One shot".to_owned(),
                    command: "one-shot-agent {prompt}".to_owned(),
                    ..agents::AgentProfile::default()
                },
                working_dir: ".".to_owned(),
                system_prompt: String::new(),
                resume_session_id: None,
                model_override: None,
                mcp: None,
                mcp_config_directory: None,
            })
        };
        let sibling = start();
        let own = cx.update(|cx| {
            view.update(cx, |this, cx| {
                let session = start();
                let interrupt = session.interrupt_handle();
                let generation = this.agents_chat.generation;
                this.agents_chat.live_session = Some(LivePanelSession {
                    chat_id: "chat".to_owned(),
                    agent_id: "mine".to_owned(),
                    profile: agents::AgentProfile::default(),
                    model_override: None,
                    mcp: None,
                    session: Arc::new(tokio::sync::Mutex::new(session)),
                    interrupt: interrupt.clone(),
                    stateful: true,
                    native_session: None,
                    store_generation: this.agents_chat.store_generation,
                    actor: "actor".to_owned(),
                });
                // Stop came before the first question reached Claude: only the answer names the
                // session the process was launched with, no `SessionReady` did.
                this.finish_panel_turn(
                    generation,
                    1,
                    "turn",
                    "chat",
                    "mine",
                    "Failed:",
                    Default::default(),
                    agents::PanelTurnOutcome::Interrupted {
                        partial_text: String::new(),
                        session_id: Some("sid-launch".to_owned()),
                    },
                    false,
                    false,
                    cx,
                );
                interrupt
            })
        });
        cx.update(|cx| {
            // A sibling pane that adopts the session waits for this pane's actor to go first.
            let claimed = cx
                .default_global::<PanelSessionRegistry>()
                .claim_other_handles("mine", "sid-launch", &sibling.interrupt_handle());
            assert_eq!(claimed.len(), 1);
            assert!(claimed[0].same_session(&own));
            assert!(own.is_shutting_down());
        });
        drop(sibling);
    }

    #[gpui_kit::test]
    fn editing_an_api_profile_endpoint_in_place_clears_prior_transcript_from_pane(
        cx: &mut TestAppContext,
    ) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (handle, view, runs, store) = agent_mode_view(cx);
        cx.run_until_parked();
        let chat_id = cx.update(|cx| view.read(cx).copilot_chat_id().unwrap());
        runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    settings.agents.push(agents::AgentProfile {
                        id: "custom-api".to_owned(),
                        name: "Custom API".to_owned(),
                        backend: agents::AgentBackend::OpenAi {
                            base_url: "https://old.example/v1".to_owned(),
                            model: "m1".to_owned(),
                            api_key: String::new(),
                        },
                        ..agents::AgentProfile::default()
                    });
                    settings.chat_agent_id = "custom-api".to_owned();
                },
                cx,
            )
        });
        let _ = upsert_panel_session(
            &store,
            PanelSessionWrite {
                conversation_id: chat_id,
                agent_id: "custom-api".to_owned(),
                generation: 0,
                session_id: SessionIdWrite::Keep,
                context_sent: false,
                handoff: HandoffWrite::Keep,
                destination: Some("openai:https://old.example/v1".to_owned()),
                destination_version: 0,
                turns: vec![PanelTurnWrite {
                    turn: saved_turn("t-secret", "Confidential question"),
                    committed: false,
                    generations: vec![0],
                }],
            },
        );
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |this, cx| this.toggle_agents_chat(window, cx));
        })
        .unwrap();
        cx.update(|cx| {
            assert_eq!(view.read(cx).agents_chat.turns.len(), 1);
        });

        // Editing only the host case keeps the saved history intact.
        runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    if let Some(agent) = settings
                        .agents
                        .iter_mut()
                        .find(|agent| agent.id == "custom-api")
                    {
                        agent.backend = agents::AgentBackend::OpenAi {
                            base_url: "HTTPS://OLD.Example/v1/".to_owned(),
                            model: "m1".to_owned(),
                            api_key: String::new(),
                        };
                    }
                },
                cx,
            )
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let pane = &view.read(cx).agents_chat;
            assert_eq!(pane.turns.len(), 1);
            assert_eq!(
                pane.loaded_destination.as_deref(),
                Some("openai:https://old.example/v1")
            );
        });

        // Editing only the URL path case clears the loaded transcript so a case-sensitive route
        // change never replays prior Teams-derived Q&A to a different route.
        runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    if let Some(agent) = settings
                        .agents
                        .iter_mut()
                        .find(|agent| agent.id == "custom-api")
                    {
                        agent.backend = agents::AgentBackend::OpenAi {
                            base_url: "https://old.example/V1".to_owned(),
                            model: "m1".to_owned(),
                            api_key: String::new(),
                        };
                    }
                },
                cx,
            )
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let pane = &view.read(cx).agents_chat;
            assert!(pane.turns.is_empty());
            assert_eq!(
                pane.loaded_destination.as_deref(),
                Some("openai:https://old.example/V1")
            );
        });

        // Editing the API base_url host in place also keeps the pane clear on the new destination.
        runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| {
                    if let Some(agent) = settings
                        .agents
                        .iter_mut()
                        .find(|agent| agent.id == "custom-api")
                    {
                        agent.backend = agents::AgentBackend::OpenAi {
                            base_url: "https://new.example/v1".to_owned(),
                            model: "m1".to_owned(),
                            api_key: String::new(),
                        };
                    }
                },
                cx,
            )
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let pane = &view.read(cx).agents_chat;
            assert!(pane.turns.is_empty());
            assert_eq!(
                pane.loaded_destination.as_deref(),
                Some("openai:https://new.example/v1")
            );
        });
    }

    #[test]
    fn stop_ends_the_wait_for_an_old_process_before_and_during_it() {
        use super::retire_unless_stopped;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let never = || std::future::pending::<Vec<String>>();
            // Stop before the wait began.
            let stop = tokio::sync::Notify::new();
            stop.notify_one();
            assert_eq!(retire_unless_stopped(never(), &stop).await, None);

            // Stop while it waits.
            let stop = std::sync::Arc::new(tokio::sync::Notify::new());
            let stopper = std::sync::Arc::clone(&stop);
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                stopper.notify_one();
            });
            assert_eq!(retire_unless_stopped(never(), &stop).await, None);

            // No Stop: the retirement's result.
            let stop = tokio::sync::Notify::new();
            let done = async { vec!["sid".to_owned()] };
            assert_eq!(
                retire_unless_stopped(done, &stop).await,
                Some(vec!["sid".to_owned()])
            );
        });
    }

    #[test]
    fn overlapping_new_chats_follow_the_store_and_block_other_panes() {
        use gpui_kit::EntityId;
        let key = ("chat".to_owned(), "agent".to_owned());
        let (a, b, c) = (EntityId::from(1), EntityId::from(2), EntityId::from(3));
        let mut chats = PanelChats::default();
        chats.begin_reset(key.clone(), 11, a);
        chats.begin_reset(key.clone(), 22, b);
        // Both pending: no pane asks, not even one of the two that clicked. Nothing is published
        // yet, so no pane drops its history for a reset that may still fail.
        assert!(chats.reset_pending_elsewhere(&key, a));
        assert!(chats.reset_pending_elsewhere(&key, b));
        assert!(chats.reset_pending_elsewhere(&key, c));
        assert!(chats.reset_pending(&key));
        assert!(!chats.generations.contains_key(&key));

        // A is stored first and published. B is still pending: B keeps its own generation (its
        // reset is stored after A's) and may ask; the third pane may not.
        chats.settle_reset(&key, 11, Some((11, 1)));
        assert_eq!(chats.generations[&key], 11);
        assert!(chats.reset_pending_in(&key, b));
        assert!(!chats.reset_pending_elsewhere(&key, b));
        assert!(chats.reset_pending_elsewhere(&key, c));

        // B is stored after A: B counts.
        // B's own pending reset still holds B's questions: its place among the resets is unknown.
        assert!(chats.reset_pending(&key));
        chats.settle_reset(&key, 22, Some((22, 2)));
        assert_eq!(chats.generations[&key], 22);
        assert!(!chats.reset_pending_elsewhere(&key, c));
        assert!(!chats.reset_pending(&key));
        assert!(!chats.reset_pending_in(&key, b));

        // A late result of an earlier reset does not win over the store's last one.
        chats.begin_reset(key.clone(), 33, a);
        chats.begin_reset(key.clone(), 44, b);
        chats.settle_reset(&key, 44, Some((44, 4)));
        chats.settle_reset(&key, 33, Some((33, 3)));
        assert_eq!(chats.generations[&key], 44);

        // A pane that restored the stored record of a reset not published yet keeps it.
        chats.begin_reset(key.clone(), 50, b);
        assert!(chats.is_pending_generation(&key, 50));
        assert!(!chats.is_pending_generation(&key, 44));
        chats.settle_reset(&key, 50, Some((50, 5)));
        assert!(!chats.is_pending_generation(&key, 50));
        assert_eq!(chats.generations[&key], 50);

        // A failed reset publishes nothing: the panes keep what the store holds.
        chats.begin_reset(key.clone(), 55, a);
        chats.settle_reset(&key, 55, None);
        assert_eq!(chats.generations[&key], 50);
        assert!(!chats.reset_pending_elsewhere(&key, c));
        assert_eq!(chats.reset_failed(&key, 55, 50), 50);
        // The next one was clicked before the pane went back, and fails too: the store never
        // held the generation of the first.
        assert_eq!(chats.reset_failed(&key, 66, 55), 50);
    }

    #[test]
    fn the_session_registry_separates_cleared_handed_off_and_unconfirmed_sessions() {
        use super::PanelSessionRegistry;
        let mut registry = PanelSessionRegistry::default();
        registry
            .retired
            .entry(PanelSessionRegistry::key("mine", "cleared"))
            .or_default()
            .insert(1);
        registry
            .handed_off
            .insert(PanelSessionRegistry::key("mine", "terminal"));
        registry
            .unconfirmed
            .insert(PanelSessionRegistry::key("mine", "orphan"));
        // New chat: never resumed, but a streaming answer is left to finish.
        assert!(registry.is_retired("mine", "cleared"));
        assert!(!registry.must_stop("mine", "cleared"));
        // Terminal or unconfirmed: never resumed, and a process running it stops.
        for session in ["terminal", "orphan"] {
            assert!(registry.is_retired("mine", session));
            assert!(registry.must_stop("mine", session));
        }
        // Keys are per agent.
        assert!(!registry.is_retired("other", "terminal"));
        assert!(!registry.is_retired("mine", "fresh"));
    }

    #[gpui_kit::test]
    fn a_session_whose_process_may_still_run_stays_closed_after_a_restart(cx: &mut TestAppContext) {
        use super::PanelSessionRegistry;
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, store) = agent_mode_view(cx);
        upsert_panel_session(
            &store,
            PanelSessionWrite {
                conversation_id: "chat".to_owned(),
                agent_id: "mine".to_owned(),
                generation: 0,
                session_id: SessionIdWrite::Set("sid-orphan".to_owned()),
                context_sent: true,
                handoff: HandoffWrite::Keep,
                destination: None,
                destination_version: 0,
                turns: Vec::new(),
            },
        )
        .unwrap();
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.harvest_closed_sessions(cx);
                cx.default_global::<PanelSessionRegistry>()
                    .record_unconfirmed([
                        PanelSessionRegistry::key("mine", "sid-orphan"),
                        PanelSessionRegistry::key("mine", "sid-forgotten"),
                    ]);
                let registry = cx.default_global::<PanelSessionRegistry>();
                registry.note_actor("actor", |known| {
                    known.agent_id = "mine".to_owned();
                    known.session_ids = vec!["sid-running".to_owned()];
                });
                // Saved only while a process runs.
                assert!(crate::agents::store::load_panel_processes(&store).is_empty());
                let process = agents::PanelProcess::default();
                // This one's agent has not named its session yet.
                registry.note_actor("first turn", |known| {
                    known.agent_id = "mine".to_owned();
                    known.processes = vec![process.clone()];
                });
                registry.note_actor("actor", |known| known.processes = vec![process]);
                // The app starts again: only the store remembers.
                cx.set_global(PanelSessionRegistry::default());
                this.harvest_closed_sessions(cx);
                let registry = cx.global::<PanelSessionRegistry>();
                assert!(registry.is_retired("mine", "sid-orphan"));
                assert!(registry.must_stop("mine", "sid-orphan"));
                // No transcript names this one, so nothing would reopen it.
                assert!(!registry.is_retired("mine", "sid-forgotten"));
                // The process the app left behind is stopped first. The session is not lost.
                assert!(registry.is_recovering(&store, "mine", "sid-running"));
                assert!(registry.recovering.contains_key("first turn"));
                assert!(!registry.is_retired("mine", "sid-running"));
            })
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let registry = cx.global::<PanelSessionRegistry>();
            assert!(registry.recovering.is_empty());
            assert!(!registry.is_retired("mine", "sid-running"));
            assert!(crate::agents::store::load_panel_processes(&store).is_empty());
            // One that cannot be stopped is not opened again.
            let registry = cx.default_global::<PanelSessionRegistry>();
            let left = registry.actors.remove("actor").unwrap_or_default();
            registry.recovering.insert(
                "other".to_owned(),
                crate::agents::store::PanelProcesses {
                    agent_id: "mine".to_owned(),
                    session_ids: vec!["sid-running".to_owned()],
                    ..left
                },
            );
            registry.recovered("other", false);
            assert!(registry.is_retired("mine", "sid-running"));
        });
    }

    #[gpui_kit::test]
    fn an_unsent_question_stays_with_its_chat(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (handle, view, _runs, _store) = agent_mode_view(cx);
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |this, cx| {
                let question = |this: &ConversationView, cx: &gpui_kit::App| {
                    let input = this.agents_chat.input.as_ref().unwrap();
                    input.read(cx).value().to_string()
                };
                this.toggle_agents_chat(window, cx);
                let chat = this.agents_chat.loaded_key.clone().unwrap().0;
                let input = this.agents_chat.input.clone().unwrap();
                input.update(cx, |input, cx| input.set_value("About Ada", window, cx));

                // The panel opens in another chat.
                this.reset_agents_chat(cx);
                this.agents_chat.loaded_key = Some(("another".to_owned(), "mine".to_owned()));
                assert!(this.agents_chat.input.is_none());
                assert!(this.agents_chat.unsent.contains_key(&chat));
                this.reset_agents_chat(cx);
                assert_eq!(this.agents_chat.unsent.len(), 1);

                // Back in the first one the question is there again.
                this.toggle_agents_chat(window, cx);
                assert_eq!(question(this, cx), "About Ada");
                assert!(this.agents_chat.unsent.is_empty());

                // An empty field is not kept.
                let input = this.agents_chat.input.clone().unwrap();
                input.update(cx, |input, cx| input.set_value("", window, cx));
                this.reset_agents_chat(cx);
                assert!(this.agents_chat.unsent.is_empty());
            })
        })
        .unwrap();
    }

    #[test]
    fn a_renamed_agent_keeps_its_model_list_and_another_command_does_not() {
        let listed = agents::AgentProfile::claude_host();
        let renamed = agents::AgentProfile {
            name: "Renamed".to_owned(),
            open_session_command: "other {session}".to_owned(),
            ..listed.clone()
        };
        assert!(super::lists_same_models(&listed, &renamed));
        let changed = agents::AgentProfile {
            command: "claude-other -p".to_owned(),
            ..listed.clone()
        };
        assert!(!super::lists_same_models(&listed, &changed));
    }

    #[gpui_kit::test]
    fn new_chat_in_another_pane_clears_this_pane_before_it_asks(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, _store) = agent_mode_view(cx);
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.agents_chat.loaded_key = Some(("chat".to_owned(), "mine".to_owned()));
                this.agents_chat.session_id = Some("sid-old".to_owned());
                this.agents_chat.sent_initial_context = true;
                this.agents_chat.turns = vec![
                    AgentsChatTurn {
                        committed: true,
                        ..turn("cleared", AgentsAnswer::ready("old".to_owned()))
                    },
                    // Its save is still queued, or failed.
                    turn("unsaved", AgentsAnswer::ready("old".to_owned())),
                    turn("failed", streaming().failed("no".to_owned())),
                    turn("running", streaming()),
                ];
                // The pop-out pressed New chat.
                this.panel_chats_mut(cx)
                    .generations
                    .insert(("chat".to_owned(), "mine".to_owned()), 42);
                this.sync_reset_generation(cx);
                let pane = &this.agents_chat;
                assert_eq!(pane.store_generation, 42);
                assert_eq!(pane.session_id, None);
                assert!(!pane.sent_initial_context);
                let ids: Vec<_> = pane.turns.iter().map(|turn| turn.id.as_str()).collect();
                assert_eq!(ids, ["running"]);
            })
        });
    }

    /// Orgs name some chats alike: each has its own notes (`48:notes`).
    #[gpui_kit::test]
    fn panes_of_two_orgs_share_nothing_about_chats_of_the_same_id(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, home, _runs, home_store) = agent_mode_view(cx);
        let guest_store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&guest_store);
        let (_guest_handle, guest) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(guest_store.clone(), Mode::default());
                state.selection = Some(crate::demo::first_selection());
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        cx.update(|cx| {
            let chat_id = home.read(cx).copilot_chat_id().unwrap();
            assert_eq!(guest.read(cx).copilot_chat_id(), Some(chat_id.clone()));
            let key = (chat_id.clone(), "mine".to_owned());
            for view in [&home, &guest] {
                view.update(cx, |this, cx| {
                    this.restore_agents_chat_if_needed(cx);
                });
            }
            let refusal = |view: &gpui_kit::Entity<ConversationView>, cx: &mut gpui_kit::App| {
                view.update(cx, |this, cx| {
                    let profile = crate::agents::chat_agent_profile(cx).unwrap();
                    this.agents_chat_refusal(&chat_id, &profile, cx)
                })
            };
            let elsewhere = gpui_kit::EntityId::from(u64::MAX);

            // A first question runs in the home org, then a New chat is being saved there.
            let start_key = PanelSessionRegistry::start_key(&home_store, &chat_id, "mine", 0);
            let registry = cx.default_global::<PanelSessionRegistry>();
            registry
                .active_turns
                .insert(start_key.clone(), (elsewhere, 1));
            assert_eq!(refusal(&home, cx), Some(super::SESSION_BUSY_ELSEWHERE_KEY));
            assert_eq!(refusal(&guest, cx), None);
            let registry = cx.default_global::<PanelSessionRegistry>();
            registry.active_turns.remove(&start_key);
            let chats = registry.chats_mut(&home_store);
            chats.begin_reset(key.clone(), 7, elsewhere);
            assert_eq!(refusal(&home, cx), Some(super::RESET_IN_PROGRESS_KEY));
            assert_eq!(refusal(&guest, cx), None);
            let registry = cx.default_global::<PanelSessionRegistry>();
            let chats = registry.chats_mut(&home_store);
            chats.settle_reset(&key, 7, None);

            // The home org's session is no session of the guest org's chat.
            home.update(cx, |this, cx| {
                this.agents_chat.session_id = Some("sid-home".to_owned());
                this.publish_started_session(&chat_id, "mine", cx);
            });
            assert_eq!(refusal(&guest, cx), None);
            assert_eq!(guest.read(cx).agents_chat.session_id, None);
        });
    }

    /// The other pane's New chat is stored, but its result has not arrived yet, or it failed.
    #[gpui_kit::test]
    fn an_answer_that_settles_while_new_chat_is_saved_outlives_only_that_new_chat(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::EntityId;
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, store) = agent_mode_view(cx);
        let chat_id = cx.update(|cx| view.read(cx).copilot_chat_id().unwrap());
        let key = (chat_id.clone(), "mine".to_owned());
        let popout = EntityId::from(u64::MAX);
        let ids = |view: &gpui_kit::Entity<ConversationView>, cx: &mut TestAppContext| {
            cx.update(|cx| {
                let pane = &view.read(cx).agents_chat;
                let ids = pane.turns.iter().map(|turn| turn.id.clone());
                ids.collect::<Vec<_>>()
            })
        };
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.restore_agents_chat_if_needed(cx);
                this.agents_chat.turns = vec![
                    turn("settled", AgentsAnswer::ready("old".to_owned())),
                    turn("running", streaming()),
                ];
                this.panel_chats_mut(cx)
                    .begin_reset(key.clone(), 42, popout);
                crate::agents::store::reset_panel_session(&store, &chat_id, "mine", 42, None, 0)
                    .unwrap();
                let epoch = this.agents_chat.generation;
                this.finish_panel_turn(
                    epoch,
                    1,
                    "running",
                    &chat_id,
                    "mine",
                    "",
                    Default::default(),
                    agents::PanelTurnOutcome::Completed {
                        final_text: "late".to_owned(),
                        session_id: None,
                    },
                    false,
                    false,
                    cx,
                );
                // The chat is left and opened again before the save's result arrives.
                this.reset_agents_chat(cx);
                this.restore_agents_chat_if_needed(cx);
            })
        });
        assert_eq!(ids(&view, cx), ["settled", "running"]);
        cx.run_until_parked();
        // The save came after the reset: the store took only the answer that outlived it.
        let stored = super::find_panel_session(&store, &chat_id, "mine").unwrap();
        assert_eq!(stored.generation, 42);
        assert_eq!(stored.turns.len(), 1);
        assert_eq!(ids(&view, cx), ["running"]);

        // A New chat that fails clears nothing, and what settled meanwhile goes with the next.
        let publish = |token: u64, stored: Option<(u64, u64)>, cx: &mut TestAppContext| {
            cx.update(|cx| {
                view.update(cx, |this, cx| {
                    this.panel_chats_mut(cx).settle_reset(&key, token, stored);
                    this.sync_reset_generation(cx);
                })
            })
        };
        publish(42, Some((42, 1)), cx);
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.panel_chats_mut(cx)
                    .begin_reset(key.clone(), 43, popout);
                this.agents_chat.turns.push(turn("second", streaming()));
                let epoch = this.agents_chat.generation;
                this.settle_agents_chat_failed(epoch, 2, "second", "no".to_owned(), cx);
            })
        });
        publish(43, None, cx);
        assert_eq!(ids(&view, cx), ["running", "second"]);
        cx.update(|cx| {
            cx.default_global::<super::PanelSessionRegistry>()
                .chats_mut(&store)
                .begin_reset(key.clone(), 44, popout);
        });
        publish(44, Some((44, 2)), cx);
        assert!(ids(&view, cx).is_empty());
    }

    /// Two other panes clicked New chat while the answer ran, and only one of the two is stored.
    #[gpui_kit::test]
    fn an_answer_that_outlives_two_new_chats_stays_whichever_of_them_fails(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::EntityId;
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, store) = agent_mode_view(cx);
        let chat_id = cx.update(|cx| view.read(cx).copilot_chat_id().unwrap());
        let key = (chat_id.clone(), "mine".to_owned());
        let ids = |view: &gpui_kit::Entity<ConversationView>, cx: &mut TestAppContext| {
            cx.update(|cx| {
                let turns = &view.read(cx).agents_chat.turns;
                turns.iter().map(|turn| turn.id.clone()).collect::<Vec<_>>()
            })
        };
        for (round, tokens, taken) in [(1, [42, 43], 42), (2, [52, 53], 53)] {
            let id = format!("running-{round}");
            let answer = AgentsAnswer::Streaming {
                text: "as far as it".to_owned(),
                step: None,
            };
            cx.update(|cx| {
                view.update(cx, |this, cx| {
                    this.restore_agents_chat_if_needed(cx);
                    this.agents_chat.turns = vec![
                        turn("settled", AgentsAnswer::ready("old".to_owned())),
                        turn(&id, answer),
                    ];
                    let chats = this.panel_chats_mut(cx);
                    for (pane, token) in tokens.into_iter().enumerate() {
                        let pane = EntityId::from(u64::MAX - pane as u64);
                        chats.begin_reset(key.clone(), token, pane);
                    }
                    crate::agents::store::reset_panel_session(
                        &store, &chat_id, "mine", taken, None, 0,
                    )
                    .unwrap();
                    let epoch = this.agents_chat.generation;
                    this.settle_agents_chat_failed(epoch, round, &id, "no".to_owned(), cx);
                })
            });
            cx.run_until_parked();
            let stored = super::find_panel_session(&store, &chat_id, "mine").unwrap();
            assert_eq!(stored.generation, taken);
            let prompts = stored.turns.iter().map(|turn| turn.id.as_str());
            assert_eq!(prompts.collect::<Vec<_>>(), [id.as_str()]);
            for token in tokens {
                cx.update(|cx| {
                    view.update(cx, |this, cx| {
                        let stored = (token == taken).then_some((token, round));
                        this.panel_chats_mut(cx).settle_reset(&key, token, stored);
                        this.sync_reset_generation(cx);
                    })
                });
                cx.run_until_parked();
            }
            assert_eq!(ids(&view, cx), [id]);
        }
    }

    #[gpui_kit::test]
    fn the_text_of_an_answer_is_stored_when_its_agent_fails(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, store) = agent_mode_view(cx);
        let chat_id = cx.update(|cx| view.read(cx).copilot_chat_id().unwrap());
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.restore_agents_chat_if_needed(cx);
                let answer = AgentsAnswer::Streaming {
                    text: "as far as it".to_owned(),
                    step: None,
                };
                this.agents_chat.turns = vec![turn("q", answer)];
                let epoch = this.agents_chat.generation;
                this.settle_agents_chat_failed(epoch, 1, "q", "gone".to_owned(), cx);
            })
        });
        cx.run_until_parked();
        let stored = super::find_panel_session(&store, &chat_id, "mine").unwrap();
        assert_eq!(stored.turns.len(), 1);
        assert_eq!(stored.turns[0].answer, "as far as it");

        // How an answer ended is still told once the chat is opened again.
        for cut_short in [
            PanelCutShort::Failed("gone".to_owned()),
            PanelCutShort::Stopped,
            PanelCutShort::TimedOut,
        ] {
            let saved = super::SavedPanelTurn {
                cut_short: Some(cut_short),
                ..stored.turns[0].clone()
            };
            let json = serde_json::to_string(&saved).unwrap();
            let read: super::SavedPanelTurn = serde_json::from_str(&json).unwrap();
            let restored = super::AgentsChatTurn::restored(read, 0);
            assert_eq!(restored.saved(), Some(saved));
        }
        let failed = Some(PanelCutShort::Failed("gone".to_owned()));
        assert_eq!(stored.turns[0].cut_short, failed);
        let whole = r#"{"prompt":"q","answer":"all of it"}"#;
        let whole: super::SavedPanelTurn = serde_json::from_str(whole).unwrap();
        assert!(matches!(
            super::AgentsChatTurn::restored(whole, 0).answer,
            AgentsAnswer::Ready { .. }
        ));
    }

    #[gpui_kit::test]
    fn an_answer_that_outlives_new_chat_is_stored_after_it_when_its_pane_leaves(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::EntityId;
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, store) = agent_mode_view(cx);
        let chat_id = cx.update(|cx| view.read(cx).copilot_chat_id().unwrap());
        let key = (chat_id.clone(), "mine".to_owned());
        let app = cx.update(|cx| view.read(cx).app.clone());
        let (_popout_handle, popout) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        let stored = || -> Vec<String> {
            super::find_panel_session(&store, &chat_id, "mine")
                .map(|saved| saved.turns.into_iter().map(|turn| turn.id).collect())
                .unwrap_or_default()
        };
        // The answer settles, then its pane leaves the chat.
        let settle_and_leave = |id: &str, cx: &mut TestAppContext| {
            cx.update(|cx| {
                view.update(cx, |this, cx| {
                    let epoch = this.agents_chat.generation;
                    this.finish_panel_turn(
                        epoch,
                        1,
                        id,
                        &chat_id,
                        "mine",
                        "",
                        Default::default(),
                        agents::PanelTurnOutcome::Completed {
                            final_text: "late".to_owned(),
                            session_id: None,
                        },
                        false,
                        false,
                        cx,
                    );
                    this.reset_agents_chat(cx);
                })
            });
            cx.run_until_parked();
        };

        // The pop-out's queue is held up, then New chat is clicked there twice.
        let (hold, held) = tokio::sync::watch::channel(());
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.restore_agents_chat_if_needed(cx);
                this.agents_chat.turns = vec![
                    turn("settled", AgentsAnswer::ready("old".to_owned())),
                    turn("running", streaming()),
                ];
            });
            popout.update(cx, |this, cx| {
                this.restore_agents_chat_if_needed(cx);
                this.enqueue_panel_persist_after(vec![held], Box::new(|| {}), cx);
                this.new_agents_chat(cx);
                this.new_agents_chat(cx);
            });
        });
        settle_and_leave("running", cx);
        assert!(stored().is_empty());
        drop(hold);
        cx.run_until_parked();
        assert_eq!(stored(), ["running"]);

        // A New chat that fails keeps the record, and the answer joins it.
        let (writing, write) = tokio::sync::watch::channel(());
        let other = EntityId::from(u64::MAX);
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.restore_agents_chat_if_needed(cx);
                this.agents_chat.turns.push(turn("second", streaming()));
                let chats = this.panel_chats_mut(cx);
                chats.begin_reset(key.clone(), 99, other);
                chats.track_reset_write(key.clone(), write);
            })
        });
        settle_and_leave("second", cx);
        assert_eq!(stored(), ["running"]);
        drop(writing);
        cx.run_until_parked();
        assert_eq!(stored(), ["running", "second"]);

        // New chat in both panes, and an answer to a question asked since: stored in the order
        // of the clicks, though the queue of the first pane is held up.
        let (hold, held) = tokio::sync::watch::channel(());
        cx.update(|cx| {
            popout.update(cx, |this, cx| {
                this.enqueue_panel_persist_after(vec![held], Box::new(|| {}), cx);
                this.new_agents_chat(cx);
            });
            view.update(cx, |this, cx| {
                this.restore_agents_chat_if_needed(cx);
                this.new_agents_chat(cx);
                let generation = this.agents_chat.store_generation;
                this.agents_chat.turns.push(super::AgentsChatTurn {
                    generations: vec![generation],
                    ..turn("third", streaming())
                });
            });
        });
        settle_and_leave("third", cx);
        assert_eq!(stored(), ["running", "second"]);
        drop(hold);
        cx.run_until_parked();
        assert_eq!(stored(), ["third"]);
    }

    #[test]
    fn releasing_a_stale_turn_keeps_a_newer_turns_reservation_on_the_same_pane() {
        use super::PanelSessionRegistry;
        use gpui_kit::EntityId;
        let pane = EntityId::from(1);
        let other = EntityId::from(2);
        let mut registry = PanelSessionRegistry::default();
        let old_key = PanelSessionRegistry::key("agent-a", "sid-1");
        let new_key = PanelSessionRegistry::key("agent-b", "sid-2");
        let other_key = PanelSessionRegistry::key("agent-c", "sid-3");
        registry.active_turns.insert(old_key.clone(), (pane, 10));
        registry.active_turns.insert(new_key.clone(), (pane, 11));
        registry.active_turns.insert(other_key.clone(), (other, 10));

        // Stale turn 10 finishing on `pane` must only release its own claim, not turn 11 or `other`.
        registry.release_active_turn(pane, 10);
        assert!(!registry.active_turns.contains_key(&old_key));
        assert_eq!(registry.active_turns.get(&new_key), Some(&(pane, 11)));
        assert_eq!(registry.active_turns.get(&other_key), Some(&(other, 10)));

        // Pane-wide disposal releases remaining claims for `pane` only.
        registry.release_pane_active_turns(pane);
        assert!(!registry.active_turns.contains_key(&new_key));
        assert_eq!(registry.active_turns.get(&other_key), Some(&(other, 10)));
    }

    #[gpui_kit::test]
    fn a_sibling_waits_for_the_session_a_turn_starts_in_place_of_one_it_could_not_resume(
        cx: &mut TestAppContext,
    ) {
        use super::{LivePanelSession, SESSION_BUSY_ELSEWHERE_KEY};
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, _store) = agent_mode_view(cx);
        let _runtime = app_base::runtime::handle().enter();
        let chat_id = cx.update(|cx| view.read(cx).copilot_chat_id().unwrap());
        // A pop-out of the same chat.
        let app = cx.update(|cx| view.read(cx).app.clone());
        let (_sibling_handle, sibling) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        let (pane, generation) = cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.restore_agents_chat_if_needed(cx);
                // One-shot actors start no process until they are asked.
                let session = agents::PanelSession::start(agents::PanelSessionConfig {
                    profile: agents::AgentProfile {
                        id: "one-shot".to_owned(),
                        name: "One shot".to_owned(),
                        command: "one-shot-agent {prompt}".to_owned(),
                        ..agents::AgentProfile::default()
                    },
                    working_dir: ".".to_owned(),
                    system_prompt: String::new(),
                    resume_session_id: Some("sid-old".to_owned()),
                    model_override: None,
                    mcp: None,
                    mcp_config_directory: None,
                });
                let interrupt = session.interrupt_handle();
                this.agents_chat.live_session = Some(LivePanelSession {
                    chat_id: chat_id.clone(),
                    agent_id: "mine".to_owned(),
                    profile: agents::AgentProfile::default(),
                    model_override: None,
                    mcp: None,
                    session: Arc::new(tokio::sync::Mutex::new(session)),
                    interrupt,
                    stateful: true,
                    native_session: Some("sid-old".to_owned()),
                    store_generation: this.agents_chat.store_generation,
                    actor: "actor".to_owned(),
                });
                this.agents_chat.session_id = Some("sid-old".to_owned());
                this.agents_chat.turns.push(turn(
                    "q",
                    AgentsAnswer::Streaming {
                        text: String::new(),
                        step: None,
                    },
                ));
                // As asking did: the turn holds only the session it resumes.
                let pane = cx.entity_id();
                cx.default_global::<PanelSessionRegistry>()
                    .active_turns
                    .insert(PanelSessionRegistry::key("mine", "sid-old"), (pane, 3));

                // The agent could not resume it and starts a fresh session instead.
                let generation = this.agents_chat.generation;
                this.apply_panel_event(
                    generation,
                    3,
                    "q",
                    &chat_id,
                    "mine",
                    agents::PanelSessionEvent::SessionReset,
                    cx,
                );
                assert_eq!(this.agents_chat.session_id, None);
                let start_key = PanelSessionRegistry::start_key(
                    &this.app.read(cx).store,
                    &chat_id,
                    "mine",
                    this.agents_chat.store_generation,
                );
                assert_eq!(
                    cx.default_global::<PanelSessionRegistry>()
                        .active_turns
                        .get(&start_key),
                    Some(&(pane, 3))
                );
                (pane, generation)
            })
        });

        // A pane that follows the detach has no session: it waits instead of starting a second
        // one, until the turn settles.
        let refusal = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                sibling.update(cx, |this, cx| {
                    this.restore_agents_chat_if_needed(cx);
                    assert_eq!(this.agents_chat.session_id, None);
                    let profile = crate::agents::chat_agent_profile(cx).unwrap();
                    this.agents_chat_refusal(&chat_id, &profile, cx)
                })
            })
        };
        assert_eq!(refusal(cx), Some(SESSION_BUSY_ELSEWHERE_KEY));
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.settle_agents_chat_failed(generation, 3, "q", "boom".to_owned(), cx);
            })
        });
        assert_eq!(refusal(cx), None);

        // An actor from before a New chat in another pane reserves nothing: its session is not
        // adopted.
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.agents_chat.store_generation += 1;
                this.agents_chat.turns.push(turn(
                    "q2",
                    AgentsAnswer::Streaming {
                        text: String::new(),
                        step: None,
                    },
                ));
                this.apply_panel_event(
                    generation,
                    4,
                    "q2",
                    &chat_id,
                    "mine",
                    agents::PanelSessionEvent::SessionReset,
                    cx,
                );
                assert!(
                    !cx.default_global::<PanelSessionRegistry>()
                        .active_turns
                        .values()
                        .any(|owner| *owner == (pane, 4))
                );
            })
        });
    }

    #[gpui_kit::test]
    fn stale_pane_rejects_second_terminal_handoff_for_already_handed_off_session(
        cx: &mut TestAppContext,
    ) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, _store) = agent_mode_view(cx);
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.agents_chat.loaded_key = Some(("chat".to_owned(), "mine".to_owned()));
                this.agents_chat.session_id = Some("sid-shared".to_owned());
                // Another pane already opened `sid-shared` in a terminal.
                cx.default_global::<super::PanelSessionRegistry>()
                    .handed_off
                    .insert(super::PanelSessionRegistry::key("mine", "sid-shared"));
                this.open_agents_chat_in_terminal("mine".to_owned(), "sid-shared".to_owned(), cx);
                assert_eq!(this.agents_chat.session_id, None);
                assert_eq!(
                    this.agents_chat.handoff_session_id.as_deref(),
                    Some("sid-shared")
                );
                assert!(
                    !cx.default_global::<super::PanelSessionRegistry>()
                        .handing_off
                        .contains(&super::PanelSessionRegistry::key("mine", "sid-shared"))
                );
            });
        });
    }

    /// The user made another WSL distro the default, which the app hears of at the click.
    #[gpui_kit::test]
    fn a_session_of_another_distro_is_not_opened_in_a_terminal(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, _store) = agent_mode_view(cx);
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.restore_agents_chat_if_needed(cx);
                let now = this.agents_chat.loaded_destination.clone();
                this.agents_chat.loaded_destination = Some("cli#0@Before".to_owned());
                this.agents_chat.session_id = Some("sid-1".to_owned());
                this.open_agents_chat_in_terminal("mine".to_owned(), "sid-1".to_owned(), cx);
                // The pane shows the chat of the agent as it runs now, and says why.
                assert_eq!(this.agents_chat.loaded_destination, now);
                assert_eq!(this.agents_chat.session_id, None);
                let notice = this.app.read(cx).notice.as_ref();
                assert_eq!(
                    notice.map(|notice| notice.text.clone()),
                    Some(crate::i18n::tr("agent_run.agent_changed"))
                );
                assert_eq!(this.agents_chat.handoff_pending, None);
                let registry = cx.default_global::<super::PanelSessionRegistry>();
                assert!(registry.handing_off.is_empty());
            });
        });
    }

    #[gpui_kit::test]
    fn a_session_in_a_terminal_comes_back_only_when_the_user_takes_it_back(
        cx: &mut TestAppContext,
    ) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, _store) = agent_mode_view(cx);
        let key = ("chat".to_owned(), "mine".to_owned());
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.agents_chat.loaded_key = Some(key.clone());
                this.agents_chat.store_generation = 4;
                this.agents_chat.handoff_session_id = Some("sid-1".to_owned());
                let fence = super::PanelSessionRegistry::key("mine", "sid-1");
                cx.default_global::<super::PanelSessionRegistry>()
                    .handed_off
                    .insert(fence.clone());
                // Neither Open in terminal nor a question runs it meanwhile.
                assert_eq!(this.terminal_session_id(), None);
                assert_eq!(this.handed_off_session(cx).as_deref(), Some("sid-1"));

                // The record was evicted, so the store had only the fence to clear.
                this.apply_take_back(&key, 4, "sid-1", None, cx);
                assert_eq!(this.agents_chat.session_id.as_deref(), Some("sid-1"));
                assert_eq!(this.handed_off_session(cx), None);
                assert!(
                    !cx.default_global::<super::PanelSessionRegistry>()
                        .handed_off
                        .contains(&fence)
                );
            });
        });
    }

    #[gpui_kit::test]
    fn an_edited_agent_can_take_its_session_back_after_the_transcript_was_evicted(
        cx: &mut TestAppContext,
    ) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, runs, store) = agent_mode_view(cx);
        cx.update(|cx| {
            let chat_id = view.read(cx).copilot_chat_id().unwrap();
            let edit = |revision: u64, cx: &mut gpui_kit::App| {
                runs.update(cx, |runs, cx| {
                    runs.update_settings(
                        |settings| settings.agents[0].destination_revision = revision,
                        cx,
                    )
                });
            };
            edit(1, cx);
            let write = PanelSessionWrite {
                conversation_id: chat_id,
                agent_id: "mine".to_owned(),
                generation: 0,
                session_id: SessionIdWrite::Detach {
                    expected: "sid-1".to_owned(),
                },
                context_sent: false,
                handoff: HandoffWrite::Set("sid-1".to_owned()),
                destination: Some("cli#1".to_owned()),
                destination_version: 0,
                turns: Vec::new(),
            };
            super::commit_panel_handoff(&store, write, "sid-1").unwrap();
            store.set_meta("agents.panel_sessions", "[]").unwrap();
            let reopened = |cx: &mut gpui_kit::App| {
                view.update(cx, |this, cx| {
                    this.agents_chat.loaded_key = None;
                    this.restore_agents_chat_if_needed(cx);
                    this.handed_off_session(cx)
                })
            };
            assert_eq!(reopened(cx).as_deref(), Some("sid-1"));
            // Edited again since: the session belongs to the agent before the edit.
            edit(2, cx);
            assert_eq!(reopened(cx), None);
        });
    }

    #[gpui_kit::test]
    fn a_pane_that_shows_an_earlier_handoff_does_not_take_back_a_later_one(
        cx: &mut TestAppContext,
    ) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, _store) = agent_mode_view(cx);
        let key = ("chat".to_owned(), "mine".to_owned());
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.agents_chat.loaded_key = Some(key.clone());
                this.agents_chat.store_generation = 4;
                this.agents_chat.handoff_session_id = Some("sid-1".to_owned());
                this.agents_chat.handoff_number = 1;
                let fence = super::PanelSessionRegistry::key("mine", "sid-1");
                cx.default_global::<super::PanelSessionRegistry>()
                    .handed_off
                    .insert(fence.clone());

                // Another pane took the session back and opened it in a terminal again: the
                // store kept that handoff and took nothing back.
                let kept = SavedPanelSession {
                    conversation_id: key.0.clone(),
                    agent_id: key.1.clone(),
                    session_id: None,
                    context_sent: false,
                    revision: 5,
                    generation: 4,
                    handoff_session_id: Some("sid-1".to_owned()),
                    handoff_number: 2,
                    earlier_handoffs: Vec::new(),
                    destination: None,
                    destination_version: 0,
                    turns: Vec::new(),
                    updated_at: Utc::now(),
                };
                this.apply_take_back(&key, 4, "sid-1", Some(kept), cx);
                assert_eq!(this.agents_chat.session_id, None);
                assert!(
                    cx.default_global::<super::PanelSessionRegistry>()
                        .handed_off
                        .contains(&fence)
                );
                // The pane shows the later handoff now: Continue here asks again for that one.
                assert_eq!(this.agents_chat.handoff_number, 2);
                assert_eq!(this.handed_off_session(cx).as_deref(), Some("sid-1"));
                assert_eq!(
                    this.app
                        .read(cx)
                        .notice
                        .as_ref()
                        .map(|notice| notice.text.clone()),
                    Some(crate::i18n::tr(super::SESSION_ALREADY_HANDED_OFF_KEY))
                );
            });
        });
    }

    #[gpui_kit::test]
    fn a_late_take_back_answer_leaves_a_session_that_was_handed_off_and_replaced_since(
        cx: &mut TestAppContext,
    ) {
        let (_handle, view, _runs, store) = agent_mode_view(cx);
        let key = ("chat".to_owned(), "mine".to_owned());
        let write = |session_id: SessionIdWrite, handoff: HandoffWrite| PanelSessionWrite {
            conversation_id: key.0.clone(),
            agent_id: key.1.clone(),
            generation: 4,
            session_id,
            context_sent: true,
            handoff,
            destination: None,
            destination_version: 0,
            turns: Vec::new(),
        };
        let start = |session_id: &str| {
            let started = SessionIdWrite::Set(session_id.to_owned());
            upsert_panel_session(&store, write(started, HandoffWrite::Keep)).unwrap();
        };
        let hand_off = |session_id: &str| {
            let expected = session_id.to_owned();
            let write = write(
                SessionIdWrite::Detach { expected },
                HandoffWrite::Set(session_id.to_owned()),
            );
            let commit = crate::agents::store::commit_panel_handoff(&store, write, session_id);
            commit.unwrap()
        };
        let take_back = |session_id: &str, number: u64| {
            let write = write(
                SessionIdWrite::Set(session_id.to_owned()),
                HandoffWrite::Keep,
            );
            crate::agents::store::take_back_panel_session(&store, write, session_id, number)
                .unwrap()
        };
        start("sid-1");
        let first = hand_off("sid-1").saved.handoff_number;
        let late = take_back("sid-1", first);
        // Before this pane applies the answer, another one opens the session in a terminal again,
        // then starts another session and opens that in a terminal too.
        assert!(hand_off("sid-1").fenced);
        start("sid-2");
        let last = hand_off("sid-2").saved.handoff_number;
        let apply = |answer: Option<SavedPanelSession>, cx: &mut TestAppContext| {
            cx.update(|cx| {
                view.update(cx, |this, cx| {
                    this.agents_chat.loaded_key = Some(key.clone());
                    this.agents_chat.store_generation = 4;
                    this.agents_chat.session_id = None;
                    this.agents_chat.handoff_session_id = Some("sid-1".to_owned());
                    this.agents_chat.handoff_number = first;
                    let fence = super::PanelSessionRegistry::key("mine", "sid-1");
                    cx.default_global::<super::PanelSessionRegistry>()
                        .handed_off
                        .insert(fence.clone());
                    this.apply_take_back(&key, 4, "sid-1", answer, cx);
                    let registry = cx.default_global::<super::PanelSessionRegistry>();
                    assert!(registry.handed_off.contains(&fence));
                    let chats = this.panel_chats_mut(cx);
                    assert!(!chats.rolled_back_handoffs.contains_key(&key));
                    let pane = &this.agents_chat;
                    (
                        pane.session_id.clone(),
                        pane.handoff_session_id.clone(),
                        pane.handoff_number,
                    )
                })
            })
        };
        // The pane shows the last handoff, also when the store knew of it before it answered.
        let shown = (None, Some("sid-2".to_owned()), last);
        assert_eq!(apply(late.clone(), cx), shown);
        assert_eq!(apply(take_back("sid-1", first), cx), shown);
        // Nor does the store give it to another terminal.
        let refused = hand_off("sid-1");
        assert!(refused.superseded && !refused.fenced);
        // Once the session after it is the panel's again, the pane goes on with that one.
        take_back("sid-2", last);
        let shown = (Some("sid-2".to_owned()), None, last);
        assert_eq!(apply(late, cx), shown);
        assert!(hand_off("sid-1").superseded);
    }

    #[gpui_kit::test]
    fn a_handoff_that_can_not_be_read_stays_until_it_can(cx: &mut TestAppContext) {
        const SESSIONS: &str = "agents.panel_sessions";
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, store) = agent_mode_view(cx);
        let key = ("chat".to_owned(), "mine".to_owned());
        let write = |session_id: SessionIdWrite, handoff: HandoffWrite| PanelSessionWrite {
            conversation_id: key.0.clone(),
            agent_id: key.1.clone(),
            generation: 4,
            session_id,
            context_sent: true,
            handoff,
            destination: None,
            destination_version: 0,
            turns: Vec::new(),
        };
        let session = || SessionIdWrite::Set("sid-1".to_owned());
        upsert_panel_session(&store, write(session(), HandoffWrite::Keep)).unwrap();
        let detach = SessionIdWrite::Detach {
            expected: "sid-1".to_owned(),
        };
        let hand_off = write(detach, HandoffWrite::Set("sid-1".to_owned()));
        let number = crate::agents::store::commit_panel_handoff(&store, hand_off, "sid-1")
            .unwrap()
            .saved
            .handoff_number;
        let take_back = || {
            let write = write(session(), HandoffWrite::Keep);
            crate::agents::store::take_back_panel_session(&store, write, "sid-1", number).unwrap()
        };
        let fence = super::PanelSessionRegistry::key("mine", "sid-1");
        let taken = take_back();
        let readable = store.meta(SESSIONS).unwrap().unwrap();
        store.set_meta(SESSIONS, "{not json").unwrap();
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.agents_chat.loaded_key = Some(key.clone());
                this.agents_chat.store_generation = 4;
                this.agents_chat.session_id = None;
                this.agents_chat.handoff_session_id = Some("sid-1".to_owned());
                this.agents_chat.handoff_number = number;
                cx.default_global::<super::PanelSessionRegistry>()
                    .handed_off
                    .insert(fence.clone());
                // Another pane may have opened it in a terminal again.
                this.apply_take_back(&key, 4, "sid-1", taken, cx);
                assert_eq!(this.agents_chat.session_id, None);
                assert_eq!(this.handed_off_session(cx).as_deref(), Some("sid-1"));
                assert!(this.app.read(cx).notice.is_some());
            });
        });
        store.set_meta(SESSIONS, &readable).unwrap();
        // The user clicks Continue here again.
        let taken = take_back();
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.apply_take_back(&key, 4, "sid-1", taken.clone(), cx);
                assert_eq!(this.agents_chat.session_id.as_deref(), Some("sid-1"));
                assert_eq!(this.handed_off_session(cx), None);
            });
        });

        // An answer that comes once another pane went on with another session.
        let next = SessionIdWrite::Set("sid-2".to_owned());
        upsert_panel_session(&store, write(next, HandoffWrite::Keep)).unwrap();
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.agents_chat.session_id = None;
                this.agents_chat.handoff_session_id = Some("sid-1".to_owned());
                this.apply_take_back(&key, 4, "sid-1", taken, cx);
                assert_eq!(this.agents_chat.session_id.as_deref(), Some("sid-2"));
            });
        });
    }

    /// The window may close before the store answers: the next pane of the chat goes on with the
    /// session all the same.
    #[gpui_kit::test]
    fn a_session_taken_back_by_a_pane_that_closed_is_the_panels_again(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (handle, view, _runs, store) = agent_mode_view(cx);
        cx.run_until_parked();
        let key = ("chat".to_owned(), "mine".to_owned());
        let write = |session_id: SessionIdWrite, handoff: HandoffWrite| PanelSessionWrite {
            conversation_id: key.0.clone(),
            agent_id: key.1.clone(),
            generation: 4,
            session_id,
            context_sent: true,
            handoff,
            destination: None,
            destination_version: 0,
            turns: Vec::new(),
        };
        let session = SessionIdWrite::Set("sid-1".to_owned());
        upsert_panel_session(&store, write(session, HandoffWrite::Keep)).unwrap();
        let detach = SessionIdWrite::Detach {
            expected: "sid-1".to_owned(),
        };
        let hand_off = write(detach, HandoffWrite::Set("sid-1".to_owned()));
        let number = crate::agents::store::commit_panel_handoff(&store, hand_off, "sid-1")
            .unwrap()
            .saved
            .handoff_number;
        let fence = super::PanelSessionRegistry::key("mine", "sid-1");
        let closed = view.downgrade();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |this, cx| {
                this.agents_chat.loaded_key = Some(key.clone());
                this.agents_chat.store_generation = 4;
                this.agents_chat.session_id = None;
                this.agents_chat.handoff_session_id = Some("sid-1".to_owned());
                this.agents_chat.handoff_number = number;
                cx.default_global::<super::PanelSessionRegistry>()
                    .handed_off
                    .insert(fence.clone());
                this.take_back_session("sid-1".to_owned(), number, cx);
                assert!(this.agents_chat.handoff_pending.is_some());
            });
            window.remove_window();
        })
        .unwrap();
        drop(view);
        cx.update(|_| {});
        assert!(closed.upgrade().is_none());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            let fenced = cx.update(|cx| {
                let registry = cx.default_global::<super::PanelSessionRegistry>();
                registry.handed_off.contains(&fence)
            });
            if !fenced {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "still handed off");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let saved = super::try_find_panel_session(&store, "chat", "mine");
        let saved = saved.unwrap().unwrap();
        assert_eq!(saved.session_id.as_deref(), Some("sid-1"));
    }

    /// The panel only shows in its chat, and its Stop button with it.
    #[gpui_kit::test]
    fn a_question_ends_when_its_chat_is_left_for_none(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        for new_chat in [true, false] {
            let (handle, view, _runs, _store) = agent_mode_view(cx);
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| {
                let app = view.read(cx).app.clone();
                view.update(cx, |this, cx| {
                    this.toggle_agents_chat(window, cx);
                    assert!(this.agents_chat.loaded_key.is_some());
                });
                let generation = view.read(cx).agents_chat.generation;
                app.update(cx, |state, cx| {
                    state.new_chat = new_chat;
                    state.selection = None;
                    cx.emit(crate::app_state::AppEvent::Selection);
                });
                (generation, ())
            })
            .map(|(generation, ())| {
                cx.run_until_parked();
                cx.update(|cx| {
                    let pane = &view.read(cx).agents_chat;
                    assert!(pane.loaded_key.is_none(), "{new_chat}");
                    // What a running question brings later is dropped, as when a chat is changed.
                    assert!(pane.generation > generation);
                });
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn continue_here_only_takes_back_the_handoff_the_user_confirmed(cx: &mut TestAppContext) {
        let (_handle, view, _runs, _store) = agent_mode_view(cx);
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.agents_chat.loaded_key = Some(("chat".to_owned(), "mine".to_owned()));
                this.agents_chat.handoff_session_id = Some("sid-1".to_owned());
                // The session went to another terminal while the question was open.
                this.agents_chat.taking_back = Some(("sid-1".to_owned(), 1));
                this.agents_chat.handoff_number = 2;
                this.take_back_session("sid-1".to_owned(), 1, cx);
                assert_eq!(this.agents_chat.taking_back, None);
                assert_eq!(this.agents_chat.handoff_pending, None);
                assert_eq!(this.handed_off_session(cx).as_deref(), Some("sid-1"));

                this.take_back_session("sid-1".to_owned(), 2, cx);
                assert!(this.agents_chat.handoff_pending.is_some());
            });
        });
    }

    #[gpui_kit::test]
    fn a_late_take_back_answer_leaves_a_later_handoff_of_the_session_in_place(
        cx: &mut TestAppContext,
    ) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, store) = agent_mode_view(cx);
        let key = ("chat".to_owned(), "mine".to_owned());
        let write = |session_id: SessionIdWrite, handoff: HandoffWrite| PanelSessionWrite {
            conversation_id: key.0.clone(),
            agent_id: key.1.clone(),
            generation: 4,
            session_id,
            context_sent: true,
            handoff,
            destination: None,
            destination_version: 0,
            turns: Vec::new(),
        };
        let hand_off = || {
            crate::agents::store::commit_panel_handoff(
                &store,
                write(
                    SessionIdWrite::Detach {
                        expected: "sid-1".to_owned(),
                    },
                    HandoffWrite::Set("sid-1".to_owned()),
                ),
                "sid-1",
            )
            .unwrap()
            .saved
            .handoff_number
        };
        upsert_panel_session(
            &store,
            write(SessionIdWrite::Set("sid-1".to_owned()), HandoffWrite::Keep),
        )
        .unwrap();
        let first = hand_off();
        // Both panes take the first handoff back, and the store answers this one first.
        let late = crate::agents::store::take_back_panel_session(
            &store,
            write(SessionIdWrite::Set("sid-1".to_owned()), HandoffWrite::Keep),
            "sid-1",
            first,
        )
        .unwrap();
        assert_eq!(
            late.as_ref().and_then(|saved| saved.session_id.as_deref()),
            Some("sid-1")
        );
        // The other pane applies its answer and opens the session in a terminal again before
        // this pane applies its own.
        let second = hand_off();
        assert_ne!(second, first);

        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.agents_chat.loaded_key = Some(key.clone());
                this.agents_chat.store_generation = 4;
                this.agents_chat.handoff_session_id = Some("sid-1".to_owned());
                this.agents_chat.handoff_number = first;
                let fence = super::PanelSessionRegistry::key("mine", "sid-1");
                cx.default_global::<super::PanelSessionRegistry>()
                    .handed_off
                    .insert(fence.clone());

                this.apply_take_back(&key, 4, "sid-1", late, cx);
                // The second terminal keeps the session: this pane neither runs it nor opens it
                // in a terminal, and the handoff stays known to every pane.
                assert_eq!(this.agents_chat.session_id, None);
                assert_eq!(this.terminal_session_id(), None);
                let registry = cx.default_global::<super::PanelSessionRegistry>();
                assert!(registry.handed_off.contains(&fence));
                let chats = this.panel_chats_mut(cx);
                assert!(!chats.rolled_back_handoffs.contains_key(&key));
                // The pane shows the later handoff, for the user to confirm again.
                assert_eq!(this.agents_chat.handoff_number, second);
                assert_eq!(this.handed_off_session(cx).as_deref(), Some("sid-1"));
                assert_eq!(
                    this.app
                        .read(cx)
                        .notice
                        .as_ref()
                        .map(|notice| notice.text.clone()),
                    Some(crate::i18n::tr(super::SESSION_ALREADY_HANDED_OFF_KEY))
                );
            });
        });
    }

    #[gpui_kit::test]
    fn a_sibling_pane_continues_a_first_session_the_store_does_not_hold_yet(
        cx: &mut TestAppContext,
    ) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, _store) = agent_mode_view(cx);
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.agents_chat.session_id = Some("sid-1".to_owned());
                this.agents_chat.sent_initial_context = true;
                this.publish_started_session("chat", "mine", cx);

                // As a sibling that loaded the chat before the first answer.
                let sibling = |this: &mut super::ConversationView| {
                    this.agents_chat.session_id = None;
                    this.agents_chat.sent_initial_context = false;
                };
                sibling(this);
                this.adopt_started_session("chat", "mine", cx);
                assert_eq!(this.agents_chat.session_id.as_deref(), Some("sid-1"));
                assert!(this.agents_chat.sent_initial_context);

                // Not after New chat, for another recipient, or once a terminal has it.
                sibling(this);
                this.agents_chat.store_generation += 1;
                this.adopt_started_session("chat", "mine", cx);
                assert_eq!(this.agents_chat.session_id, None);
                this.agents_chat.store_generation -= 1;
                this.agents_chat.loaded_destination = Some("cli#1".to_owned());
                this.adopt_started_session("chat", "mine", cx);
                assert_eq!(this.agents_chat.session_id, None);
                this.agents_chat.loaded_destination = None;
                cx.default_global::<super::PanelSessionRegistry>()
                    .handed_off
                    .insert(super::PanelSessionRegistry::key("mine", "sid-1"));
                this.adopt_started_session("chat", "mine", cx);
                assert_eq!(this.agents_chat.session_id, None);

                // Nor a session the agent could not resume since. Another one, which a sibling
                // published meanwhile, stays.
                cx.default_global::<super::PanelSessionRegistry>()
                    .handed_off
                    .clear();
                this.forget_started_session("chat", "mine", "sid-0", cx);
                this.adopt_started_session("chat", "mine", cx);
                assert_eq!(this.agents_chat.session_id.as_deref(), Some("sid-1"));
                sibling(this);
                this.forget_started_session("chat", "mine", "sid-1", cx);
                this.adopt_started_session("chat", "mine", cx);
                assert_eq!(this.agents_chat.session_id, None);
            });
        });
    }

    #[gpui_kit::test]
    fn sibling_pane_refreshes_after_handoff_rollback_and_keeps_newer_snapshots(
        cx: &mut TestAppContext,
    ) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, store) = agent_mode_view(cx);
        let chat_id = cx.update(|cx| view.read(cx).copilot_chat_id().unwrap());
        let key = (chat_id.clone(), "mine".to_owned());

        // SQLite now holds the restored session `sid-1` after Pane A rolled back its detach.
        let _ = upsert_panel_session(
            &store,
            PanelSessionWrite {
                conversation_id: chat_id.clone(),
                agent_id: "mine".to_owned(),
                generation: 0,
                session_id: SessionIdWrite::Set("sid-1".to_owned()),
                context_sent: true,
                handoff: HandoffWrite::Keep,
                destination: None,
                destination_version: 0,
                turns: Vec::new(),
            },
        );

        cx.update(|cx| {
            view.update(cx, |this, cx| {
                // Pane B loaded the temporary detach while Pane A was handing off `sid-1`.
                this.agents_chat.loaded_key = Some(key.clone());
                this.agents_chat.store_generation = 0;
                this.agents_chat.session_id = None;
                this.agents_chat.handoff_session_id = Some("sid-1".to_owned());
                // A newer snapshot (from a queued New chat with generation 5) must NOT be deleted.
                this.agents_chat.session_snapshots.insert(
                    key.clone(),
                    super::PanelSnapshot {
                        seq: 9,
                        session: None,
                        pending: HashMap::new(),
                        confirmed_session_id: None,
                    },
                );
                this.panel_chats_mut(cx)
                    .rolled_back_handoffs
                    .insert(key.clone(), (0, "sid-1".to_owned()));

                this.sync_rolled_back_handoff(cx);
                assert_eq!(this.agents_chat.session_id.as_deref(), Some("sid-1"));
                assert_eq!(this.agents_chat.handoff_session_id, None);
                assert!(this.agents_chat.sent_initial_context);
                assert!(this.agents_chat.session_snapshots.contains_key(&key));
            });
        });
    }

    #[gpui_kit::test]
    fn a_saved_chat_that_could_not_be_read_is_read_again_before_a_question(
        cx: &mut TestAppContext,
    ) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        let store = Arc::new(Store::open(&path).unwrap());
        let (_handle, view, _runs, store) = agent_mode_view_of(store, cx);
        let chat_id = cx.update(|cx| view.read(cx).copilot_chat_id().unwrap());
        // New chat was used here before: a turn of an older generation is not saved any more.
        crate::agents::store::reset_panel_session(&store, &chat_id, "mine", 42, None, 0).unwrap();
        let database = rusqlite::Connection::open(&path).unwrap();
        let rename = |from: &str, to: &str| {
            let rename = format!("ALTER TABLE {from} RENAME TO {to};");
            database.execute_batch(&rename).unwrap();
        };
        rename("meta", "unreadable");
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.restore_agents_chat_if_needed(cx);
                assert!(!this.ask_agents_chat("Summarize".to_owned(), cx));
                assert!(this.agents_chat.turns.is_empty());
                let notice = this.app.read(cx).notice.as_ref();
                assert_eq!(
                    notice.map(|notice| notice.text.clone()),
                    Some(crate::i18n::tr(super::CHAT_UNREAD_KEY))
                );
            })
        });
        rename("unreadable", "meta");
        let reopen = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                view.update(cx, |this, cx| {
                    this.restore_agents_chat_if_needed(cx);
                    let pane = &this.agents_chat;
                    (pane.unread, pane.store_generation)
                })
            })
        };
        assert_eq!(reopen(cx), (false, 42));

        // A list that is damaged stays so: the panel can be used without it.
        store
            .set_meta("agents.panel_sessions", "{not json")
            .unwrap();
        cx.update(|cx| view.update(cx, |this, cx| this.reset_agents_chat(cx)));
        assert_eq!(reopen(cx), (false, 42));
    }

    #[gpui_kit::test]
    fn a_question_the_panel_cannot_take_yet_adds_no_turn(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (_handle, view, _runs, _store) = agent_mode_view(cx);
        let chat_id = cx.update(|cx| view.read(cx).copilot_chat_id().unwrap());
        let key = (chat_id, "mine".to_owned());
        let notice = |this: &ConversationView, cx: &gpui_kit::App| {
            this.app
                .read(cx)
                .notice
                .as_ref()
                .map(|notice| notice.text.clone())
        };
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.restore_agents_chat_if_needed(cx);
                assert!(this.agents_chat.turns.is_empty());

                // A sibling's New chat for this chat and agent is still being saved. Every try
                // says so, and the pane keeps its suggested prompts.
                let sibling = gpui_kit::EntityId::from(u64::MAX);
                this.panel_chats_mut(cx)
                    .begin_reset(key.clone(), 7, sibling);
                for _ in 0..2 {
                    assert!(!this.ask_agents_chat("Summarize".to_owned(), cx));
                    assert!(this.agents_chat.turns.is_empty());
                    assert_eq!(
                        notice(this, cx),
                        Some(crate::i18n::tr(super::RESET_IN_PROGRESS_KEY))
                    );
                }
                this.panel_chats_mut(cx).settle_reset(&key, 7, None);

                // Another pane is opening this pane's session in a terminal.
                this.agents_chat.session_id = Some("sid-1".to_owned());
                cx.default_global::<super::PanelSessionRegistry>()
                    .handing_off
                    .insert(super::PanelSessionRegistry::key("mine", "sid-1"));
                assert!(!this.ask_agents_chat("Summarize".to_owned(), cx));
                assert!(this.agents_chat.turns.is_empty());
                assert_eq!(
                    notice(this, cx),
                    Some(crate::i18n::tr(super::HANDOFF_IN_PROGRESS_KEY))
                );
            });
        });
    }
}
