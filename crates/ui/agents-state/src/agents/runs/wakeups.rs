use chrono::Local;

use super::*;

const WAKEUPS_KEY: &str = "agents.wakeups";
/// The wakeups of the sessions in a terminal, and those a run already brings or keeps for Retry.
/// Not in `WAKEUPS_KEY`: an earlier version of the app knows nothing of the terminals, and would
/// start the agent beside the user. It starts a run that waits itself, and would wake the agent
/// twice, as it would one that may have had the wakeup.
const HELD_WAKEUPS_KEY: &str = "agents.wakeups_in_terminal";
/// `AgentRuns::woke_for`, always saved with the runs.
const WOKE_FOR_KEY: &str = "agents.woke_for";
const IN_TERMINAL_KEY: &str = "agents.in_terminal";
const OPENING_KEY: &str = "agents.opening_in_terminal";
const WAKEUPS_UNREAD: &str =
    "the saved wake-ups could not be read; the next start of rusty-teams tries again";
const RUNS_NOT_SAVED: &str = "the agent runs could not be saved";
/// The agent that asked for the wakeup reads these.
const WAKEUP_AFTER_RUN: &str = "this run has ended or is being stopped; nothing is scheduled";
const WAKEUP_BEFORE_PROMPT: &str =
    "this run has not taken up its prompt yet; nothing is scheduled, ask again then";
const WAKEUP_NOT_RESUMABLE: &str = "rusty-teams cannot resume this session; nothing is scheduled";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingWakeup {
    pub session_id: String,
    pub due_at: DateTime<Utc>,
    pub prompt: String,
    pub reason: String,
    /// It came due, and a run may have brought it that cannot be told (`load_carried`): it starts
    /// no run by itself, and runs once a run the app starts has its session (`held_wakeups`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waits_for_session: bool,
}

/// The wakeup of a run, once it must not be sent by itself any more. `due_at` tells which one it
/// is: a session has one at a time, and one it asks for later is due later than one a run brings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndedWakeup {
    due_at: DateTime<Utc>,
    /// Cancelled, or replaced by another one of the session. Otherwise the run's agent had it, or
    /// the run ended done or was stopped.
    cancelled: bool,
}

/// What the app did with a run, or with its session, while it could not read the saved wakeups:
/// the first start that reads them tells by it which still count, and forgets it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhileUnread {
    /// This version of the app started or changed the run. An earlier version that goes on with
    /// the runs drops this, as it does not know it.
    #[serde(default)]
    ours: bool,
    /// The user cancelled whatever wakeup its session has.
    #[serde(default)]
    cancelled: bool,
}

impl WhileUnread {
    pub(super) fn is_nothing(&self) -> bool {
        *self == WhileUnread::default()
    }
}

/// False when there was nothing.
pub(super) fn forget_unread(runs: &mut [AgentRun]) -> bool {
    let mut told = false;
    for run in runs {
        told |= !std::mem::take(&mut run.while_unread).is_nothing();
    }
    told
}

/// Feedback on a draft that waits for the session's running turn to end.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldRevision {
    pub conversation_id: String,
    pub proposal_id: String,
    pub prompt: String,
    pub step: String,
}

/// What Retry did with the wakeup or feedback a run carried.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Resend {
    /// Sent again, by this new run.
    Started(u64),
    /// Not now, with the notice that says why. The run keeps what it carries.
    Refused(String),
    /// The run was to send feedback no draft waits for any more, or a wakeup that was cancelled or
    /// replaced: nothing is left to do, as the notice says.
    Outdated(String),
    /// The run carried nothing: Retry asks the question again.
    Nothing,
}

impl PendingWakeup {
    fn step(&self) -> String {
        self.step_with("agent_run.wakes_up")
    }

    /// While its session is in a terminal: the wakeup waits for the app to run the session again.
    fn held_step(&self) -> String {
        self.step_with("agent_run.wakeup_held")
    }

    fn step_with(&self, key: &str) -> String {
        let time = app_base::format::clock_label(&self.due_at.with_timezone(&Local));
        tr_with(
            key,
            &[("time", time.as_str()), ("reason", self.reason.as_str())],
        )
    }

    pub(super) fn prompt_text(&self) -> String {
        agents::build_wakeup_prompt(&self.reason, &self.prompt)
    }

    /// One of the saved `runs` tells that it is spent or cancelled.
    fn has_ended(&self, runs: &[AgentRun]) -> bool {
        let session_id = &self.session_id;
        // It can still be stored under an id its session had before (`store_renames`).
        let now = runs
            .iter()
            .find(|run| run.renamed_from.contains(session_id))
            .map_or(session_id, |run| &run.session_id);
        runs.iter().any(|run| {
            let ended = run.ended_wakeup.as_ref();
            (run.while_unread.cancelled || ended.is_some_and(|ended| ended.due_at == self.due_at))
                && (run.session_id == *session_id
                    || run.session_id == *now
                    || run.launch_session_id.as_ref() == Some(session_id))
        })
    }
}

/// `None` when the store did not give them: they may still be there. A list that is damaged is
/// copied to another key, as the next save replaces it.
fn read_list(store: &store::Store, key: &str) -> Option<Vec<PendingWakeup>> {
    let json = match store.meta(key) {
        Ok(json) => json.unwrap_or_else(|| "[]".to_owned()),
        Err(error) => {
            log::warn!("agents: could not read {key}: {error}");
            return None;
        }
    };
    match serde_json::from_str(&json) {
        Ok(wakeups) => Some(wakeups),
        Err(error) => {
            log::warn!("agents: {key} is damaged, a copy is kept: {error}");
            let copied = store.set_meta(&format!("{key}.damaged"), &json);
            copied.is_ok().then(Vec::new)
        }
    }
}

/// The saved wakeups, and the held ones that no longer count. `runs` are the saved runs: they
/// tell which do. The third value is true when the store did not give some, or not what tells
/// whether the held ones count (`AgentRuns::wakeups_unread`).
pub(super) fn load(
    store: &store::Store,
    runs: &[AgentRun],
) -> (Vec<PendingWakeup>, Vec<PendingWakeup>, bool) {
    let ahead = read_list(store, WAKEUPS_KEY);
    let held = read_list(store, HELD_WAKEUPS_KEY);
    let known = run_store::SavedRuns::read(store);
    let unread = ahead.is_none() || held.is_none() || known.is_err();
    let mut wakeups = ahead.unwrap_or_default();
    wakeups.retain(|wakeup| !wakeup.has_ended(runs));
    let (held, mut outdated) = match (held, known) {
        (Some(held), Ok(known)) => still_held(held, known, runs),
        _ => (Vec::new(), Vec::new()),
    };
    for wakeup in held {
        // One its session asked an earlier version for since has replaced it.
        let replaced = wakeups
            .iter()
            .any(|known| known.session_id == wakeup.session_id);
        if replaced {
            outdated.push(wakeup);
        } else {
            wakeups.push(wakeup);
        }
    }
    (wakeups, outdated, unread)
}

/// `AgentRuns::woke_for` as it was saved: what a run still brings, or keeps for Retry.
///
/// When that cannot be read, a run in progress still tells by its prompt which of the `wakeups` it
/// was to bring. The second value is true then: one that is due may have been brought by a run
/// that failed since, so none starts by itself (`PendingWakeup::waits_for_session`).
pub(super) fn load_carried(
    store: &store::Store,
    runs: &[AgentRun],
    wakeups: &[PendingWakeup],
) -> (HashMap<u64, PendingWakeup>, bool) {
    let carriers = || runs.iter().filter(|run| run.can_carry_wakeup());
    match run_store::read_meta::<HashMap<u64, PendingWakeup>>(store, WOKE_FOR_KEY) {
        Ok(carried) => {
            let mut carried = carried.unwrap_or_default();
            carried.retain(|run_id, _| carriers().any(|run| run.id == *run_id));
            (carried, false)
        }
        Err(error) => {
            log::warn!("agents: could not read which run brings which wake-up: {error}");
            let brought = |run: &AgentRun| {
                let prompt = run.pending_prompt.as_ref();
                let prompt = prompt.or(run.unaccepted_prompt.as_ref())?;
                let of_run = |wakeup: &&PendingWakeup| {
                    wakeup.session_id == run.session_id && wakeup.prompt_text() == *prompt
                };
                Some((run.id, wakeups.iter().find(of_run)?.clone()))
            };
            (carriers().filter_map(brought).collect(), true)
        }
    }
}

/// The value of `WOKE_FOR_KEY`, saved with the `runs`: not what one of them no longer brings.
fn carried_record(
    runs: &[AgentRun],
    carried: &HashMap<u64, PendingWakeup>,
) -> Result<String, String> {
    let carried: HashMap<u64, &PendingWakeup> = runs
        .iter()
        .filter(|run| run.can_carry_wakeup() && !run.wakeup_cancelled())
        .filter_map(|run| Some((run.id, carried.get(&run.id)?)))
        .collect();
    serde_json::to_string(&carried).map_err(|error| error.to_string())
}

/// Those of the saved `held` wakeups that still count, and those that are out of date.
fn still_held(
    mut held: Vec<PendingWakeup>,
    known: Result<Option<run_store::SavedRuns>, String>,
    runs: &[AgentRun],
) -> (Vec<PendingWakeup>, Vec<PendingWakeup>) {
    held.retain(|wakeup| !wakeup.has_ended(runs));
    match known {
        Ok(Some(known)) => held
            .into_iter()
            .partition(|wakeup| !settled_by_earlier_version(runs, &wakeup.session_id, &known)),
        Ok(None) => (held, Vec::new()),
        // Nothing tells what an earlier version did.
        Err(_) => (Vec::new(), held),
    }
}

/// No run brings its agent a wakeup that no longer counts: one that waited with it is stopped,
/// and one that kept it for Retry has nothing left to send. True when there was one.
pub(super) fn end_outdated(
    runs: &mut [AgentRun],
    carried: &mut HashMap<u64, PendingWakeup>,
    outdated: &[PendingWakeup],
) -> bool {
    let ended: Vec<(u64, PendingWakeup)> = carried
        .extract_if(|_, wakeup| outdated.contains(wakeup))
        .collect();
    for (run_id, wakeup) in &ended {
        if let Some(run) = runs.iter_mut().find(|run| run.id == *run_id) {
            run.cancel_carried(wakeup);
        }
    }
    !ended.is_empty()
}

impl AgentRun {
    /// It waits or works, or failed and is kept for Retry.
    fn can_carry_wakeup(&self) -> bool {
        self.is_running() || matches!(self.state, RunState::Failed { .. }) && !self.dismissed
    }

    /// Its wakeup was cancelled or replaced. A run that waits with it does not start any more, and
    /// one that is starting or keeps it for Retry does not send it again.
    fn cancel_carried(&mut self, wakeup: &PendingWakeup) {
        self.end_wakeup(wakeup, true);
        self.forget_unaccepted();
        let queued = self.is_queued();
        self.pending_prompt = None;
        if queued {
            self.end_with(Some(stopped_outcome()), Utc::now(), None, false, false);
            self.current_step = tr("agent_run.wakeup_outdated");
        }
    }

    /// False when that was known.
    fn end_wakeup(&mut self, wakeup: &PendingWakeup, cancelled: bool) -> bool {
        let ended = Some(EndedWakeup {
            due_at: wakeup.due_at,
            cancelled,
        });
        let changed = self.ended_wakeup != ended;
        self.ended_wakeup = ended;
        changed
    }

    /// Retry says so.
    pub(super) fn wakeup_cancelled(&self) -> bool {
        self.ended_wakeup
            .as_ref()
            .is_some_and(|ended| ended.cancelled)
    }
}

fn stopped_outcome() -> RunOutcome {
    RunOutcome {
        status: RunStatus::Stopped,
        exit_code: None,
        stop_unconfirmed: false,
    }
}

/// Deletes the wakeups that no longer count, before the runs are saved: that ends what tells the
/// held ones apart. Not without runs, which may only not have been read. False when the store
/// did not give or take them.
pub(super) fn drop_outdated(store: &store::Store, runs: &[AgentRun]) -> bool {
    if runs.is_empty() {
        return true;
    }
    let (Some(mut ahead), Some(held), Ok(known)) = (
        read_list(store, WAKEUPS_KEY),
        read_list(store, HELD_WAKEUPS_KEY),
        run_store::SavedRuns::read(store),
    ) else {
        return false;
    };
    let saved_ahead = ahead.len();
    ahead.retain(|wakeup| !wakeup.has_ended(runs));
    let saved_held = held.len();
    let (held, _) = still_held(held, known, runs);
    let write = |key: &str, wakeups: &[PendingWakeup], saved: usize| {
        wakeups.len() == saved
            || serde_json::to_string(wakeups).is_ok_and(|json| store.set_meta(key, &json).is_ok())
    };
    let ahead_written = write(WAKEUPS_KEY, &ahead, saved_ahead);
    write(HELD_WAKEUPS_KEY, &held, saved_held) && ahead_written
}

/// An earlier version of the app went on with the session, or may have, or the user stopped or
/// dismissed a run of it there, which cancels its wakeup. That version knew nothing of the one
/// held for it: the session may also have asked for another one since, which is spent. The runs
/// after those `known` are its own. It numbers them without gaps, so a missing one has left its
/// history: nobody knows its session. Nor does anybody know what became of a `known` run of the
/// session that has left it. A known one that waited can have started there, or been stopped. What
/// this version did while it could not save that the runs are known (`WhileUnread`) does not count.
fn settled_by_earlier_version(
    runs: &[AgentRun],
    session_id: &str,
    known: &run_store::SavedRuns,
) -> bool {
    let since = || runs.iter().filter(|run| run.id > known.last);
    let newest = since().map(|run| run.id).max().unwrap_or(known.last);
    if since().count() as u64 != newest - known.last {
        return true;
    }
    let of_session = |run: &&AgentRun| {
        run.session_id == session_id || run.launch_session_id.as_deref() == Some(session_id)
    };
    since()
        .filter(of_session)
        .filter(|run| !run.while_unread.ours)
        .any(|run| run.launched || run.dismissed || matches!(run.state, RunState::Stopped))
        || known.runs.iter().any(|before| {
            let now = runs.iter().find(|run| run.id == before.id);
            match now {
                Some(now) if now.while_unread.ours => false,
                Some(now) if before.is_of(session_id) || of_session(&now) => {
                    now.dismissed && !before.dismissed
                        || now.launched && !before.launched
                        || matches!(now.state, RunState::Stopped) && !before.stopped
                }
                Some(_) => false,
                None => before.is_of(session_id),
            }
        })
}

/// The `runs`, with those that differ from what they were `at_start` marked (`WhileUnread::ours`).
fn marked_ours(runs: &[AgentRun], at_start: &run_store::SavedRuns) -> Vec<AgentRun> {
    let mut runs = runs.to_vec();
    for run in &mut runs {
        run.while_unread.ours |= !at_start.runs.contains(&run_store::SavedRun::of(run));
    }
    runs
}

/// The values of `WAKEUPS_KEY` and `HELD_WAKEUPS_KEY`. Both are always saved together: a wakeup is
/// in one of them.
fn wakeup_records(
    wakeups: &[PendingWakeup],
    apart: impl Fn(&PendingWakeup) -> bool,
) -> Result<(String, String), String> {
    let (held, ahead): (Vec<_>, Vec<_>) = wakeups.iter().partition(|wakeup| apart(wakeup));
    let json = |wakeups: &[&PendingWakeup]| {
        serde_json::to_string(wakeups).map_err(|error| error.to_string())
    };
    Ok((json(&ahead)?, json(&held)?))
}

#[cfg(test)]
pub(super) fn save(
    store: &store::Store,
    wakeups: &[PendingWakeup],
    apart: impl Fn(&PendingWakeup) -> bool,
) -> Result<(), String> {
    let (ahead, held) = wakeup_records(wakeups, apart)?;
    store
        .set_metas(&[
            (WAKEUPS_KEY, ahead.as_str()),
            (HELD_WAKEUPS_KEY, held.as_str()),
        ])
        .map_err(|error| error.to_string())
}

/// `AgentRuns::in_terminal` and `AgentRuns::opening`: the sessions opened in a terminal, and those
/// of them whose terminal is not known to have started, each with its last run at the handoff
/// before that one, if it was in a terminal already.
type InTerminal = (HashMap<String, u64>, HashMap<String, Option<u64>>);

/// Saved: the terminal outlives a restart of the app, and feedback kept for a session in one is
/// offered to it again then.
///
/// When what is saved cannot be read, every session of the `runs` may be in a terminal, and none
/// is known to be: nothing starts in one by itself until the user takes it back. One whose agent
/// ran in the app when that ended had been taken back with that run. The second value is true
/// then: that is not saved yet.
pub(super) fn load_terminals(store: &store::Store, runs: &[AgentRun]) -> (InTerminal, bool) {
    let in_terminal = run_store::read_meta(store, IN_TERMINAL_KEY);
    let opening = run_store::read_meta(store, OPENING_KEY);
    match (in_terminal, opening) {
        (Ok(in_terminal), Ok(opening)) => {
            let in_terminal = in_terminal.unwrap_or_default();
            ((in_terminal, opening.unwrap_or_default()), false)
        }
        (in_terminal, opening) => {
            let errors = [in_terminal.err(), opening.err()];
            let errors = errors.into_iter().flatten().collect::<Vec<_>>().join("; ");
            log::warn!("agents: could not read which sessions are in a terminal: {errors}");
            let mut last_runs = HashMap::new();
            for run in runs {
                let last = last_runs.entry(run.session_id.clone()).or_insert(run.id);
                *last = run.id.max(*last);
            }
            for run in runs.iter().filter(|run| run.is_running() && run.launched) {
                last_runs.insert(run.session_id.clone(), run.id.saturating_sub(1));
            }
            let opening = last_runs.keys().map(|id| (id.clone(), None)).collect();
            ((last_runs, opening), true)
        }
    }
}

/// The last run of the session at its last handoff whose terminal is known to have started.
fn known_handoff(
    in_terminal: &HashMap<String, u64>,
    opening: &HashMap<String, Option<u64>>,
    session_id: &str,
) -> Option<u64> {
    match opening.get(session_id) {
        Some(before) => *before,
        None => in_terminal.get(session_id).copied(),
    }
}

/// Ends each send saved as waiting in a session that went to a terminal after it was sent: it
/// would start beside the terminal. A send from after the handoff has a later id, and may take
/// the session back.
///
/// When the terminal started, the send is cancelled, as the handoff does
/// (`open_and_cancel_now`): the app ended before it saved that, or could not save it. A wakeup
/// it woke for is not spent: no run carries it now, so it is armed and held (`fire`). When it is
/// not known, the terminal may have been refused, and the app could not save that: the send fails
/// and keeps its prompt, and what that brings (`arm_wakeups`, `AgentRun::pending_revisions`), and
/// Retry sends it (`resend`).
pub(super) fn end_handed_off(
    runs: &mut [AgentRun],
    in_terminal: &HashMap<String, u64>,
    opening: &HashMap<String, Option<u64>>,
) {
    for run in runs.iter_mut().filter(|run| run.is_queued()) {
        let handed_off = in_terminal
            .get(&run.session_id)
            .is_some_and(|&last| run.id <= last);
        if !handed_off {
            continue;
        }
        let known =
            known_handoff(in_terminal, opening, &run.session_id).is_some_and(|last| run.id <= last);
        if !known {
            let not_sent = failed_outcome(tr("agent_run.waiting_not_sent"));
            run.end_with(Some(not_sent), Utc::now(), None, false, false);
            continue;
        }
        run.pending_prompt = None;
        run.end_with(Some(stopped_outcome()), Utc::now(), None, false, false);
        run.current_step = opened_notice();
    }
}

impl AgentRuns {
    /// Saves the wakeup a run asks for, and answers its agent, which waits for that. The Teams MCP
    /// server counts the call until then, so the run has not ended (`writes_settled`).
    pub fn wakeup_requested(&mut self, request: mcp::WakeupRequest, cx: &mut Context<Self>) {
        let saved = self
            .run_to_wake(&request.credential)
            .and_then(|run_id| self.schedule_wakeup(run_id, request.wakeup.clone(), cx));
        request.answer(saved);
    }

    /// The run whose agent was given the token `credential`, when it may have a wakeup: not once
    /// the user stopped it, which cancelled the one it had. Nor an ACP run before it has the
    /// session: its adapter can call before `session/load` is answered, and when that fails the
    /// session must still have the wakeup it had.
    fn run_to_wake(&self, credential: &str) -> Result<u64, String> {
        let run = self
            .run_tokens
            .iter()
            .find(|(_, token)| *token == credential)
            .and_then(|(run_id, _)| self.get(*run_id))
            .filter(|run| !self.stopping.contains(&run.id))
            .ok_or(WAKEUP_AFTER_RUN)?;
        if !is_app_session(run) {
            return Err(WAKEUP_NOT_RESUMABLE.to_owned());
        }
        let waits_for_prompt = run.is_acp() && run.unaccepted_prompt.is_some();
        if waits_for_prompt || self.is_in_terminal(&run.session_id) {
            return Err(WAKEUP_BEFORE_PROMPT.to_owned());
        }
        Ok(run.id)
    }

    /// When it cannot be saved, the session keeps the wakeup it had.
    pub(super) fn schedule_wakeup(
        &mut self,
        run_id: u64,
        wakeup: mcp::Wakeup,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.rename_unsaved {
            return Err(RUNS_NOT_SAVED.to_owned());
        }
        // As the session is called now: its CLI may have named it after the call.
        let session_id = self
            .get(run_id)
            .map(|run| run.session_id.clone())
            .ok_or(WAKEUP_AFTER_RUN)?;
        let pending = PendingWakeup {
            session_id: session_id.clone(),
            due_at: wakeup.due_at,
            prompt: wakeup.prompt,
            reason: wakeup.reason,
            waits_for_session: false,
        };
        let mut wakeups = self.wakeups.clone();
        wakeups.retain(|existing| existing.session_id != session_id);
        wakeups.push(pending.clone());
        let replaced = self.wakeup_of(&session_id).cloned();
        self.save_replacing(&wakeups, replaced.as_ref(), cx)
            .map_err(|error| format!("could not save the wake-up: {error}"))?;
        self.wakeups = wakeups;
        if let Some(replaced) = replaced {
            self.forget_copies(&replaced, cx);
        }
        self.held_wakeups.remove(&session_id);
        if let Some(step) = self.wakeup_step(&session_id)
            && let Some(run) = self.run_mut(run_id)
        {
            run.push_step(step);
        }
        self.arm(pending, cx);
        self.persist(cx);
        cx.notify();
        Ok(())
    }

    /// Saves `wakeups`, and in the same step the runs without the `replaced` one: an app that ends
    /// in between must neither send that from a run that waits with it, nor lose the new one.
    pub(super) fn save_replacing(
        &self,
        wakeups: &[PendingWakeup],
        replaced: Option<&PendingWakeup>,
        cx: &App,
    ) -> Result<(), String> {
        let carries = |run: &AgentRun| replaced.is_some() && self.woke_for.get(&run.id) == replaced;
        let Some(replaced) = replaced.filter(|_| self.runs.iter().any(carries)) else {
            return self.save_list(wakeups, cx);
        };
        let mut runs = self.runs.clone();
        for run in runs.iter_mut().filter(|run| carries(run)) {
            if self.startup_stop_of(run) {
                run.mark_stop_pending();
            }
            run.cancel_carried(replaced);
        }
        self.save_as(&runs, wakeups, cx)
    }

    pub fn wakeup_of(&self, session_id: &str) -> Option<&PendingWakeup> {
        self.wakeups
            .iter()
            .find(|wakeup| wakeup.session_id == session_id)
    }

    pub(super) fn wakeup_step(&self, session_id: &str) -> Option<String> {
        // One a run woke for is no longer ahead.
        let wakeup = self
            .wakeup_of(session_id)
            .filter(|wakeup| !wakeup.waits_for_session)
            .filter(|wakeup| !self.woke_for.values().any(|carried| carried == *wakeup))?;
        Some(if self.is_in_terminal(session_id) {
            wakeup.held_step()
        } else {
            wakeup.step()
        })
    }

    pub(super) fn app_session_ids(&self) -> HashSet<String> {
        self.app_sessions().into_keys().collect()
    }

    /// The sessions the Teams MCP server treats as started by the app: a draft written in them is
    /// attributed to them, and feedback on it resumes them. An ACP run is one of them when it was
    /// given Teams tools and its adapter can load the session again. Whether one may schedule
    /// wakeups also goes by its agent as it is set up now.
    pub(super) fn app_sessions(&self) -> HashMap<String, mcp::AppSession> {
        self.runs
            .iter()
            .filter(|run| is_app_session(run))
            .map(|run| {
                let session = mcp::AppSession {
                    agent: launched_agent(run),
                    can_be_woken: self.profile_of(run).is_some_and(|agent| {
                        agents::can_be_woken(agent) && launched_like(run, agent)
                    }),
                };
                (run.session_id.clone(), session)
            })
            .collect()
    }

    /// It is not known which runs bring one (`load_carried`): each that is due and that no run is
    /// known to bring waits for the next run of its session. To be saved.
    pub(super) fn hold_due_wakeups(&mut self) {
        for wakeup in &mut self.wakeups {
            let carried = self.woke_for.values().any(|carried| carried == wakeup);
            wakeup.waits_for_session |= !carried && wakeup.due_at <= Utc::now();
        }
    }

    pub(super) fn arm_wakeups(&mut self, cx: &mut Context<Self>) {
        for wakeup in self.wakeups.clone() {
            // A run that waited with it when the app ended still brings it to the agent, and one
            // that failed, or whose agent may have had it, does once the user retries it.
            if self.woke_for.values().any(|carried| *carried == wakeup) {
                continue;
            }
            if wakeup.waits_for_session {
                self.held_wakeups.insert(wakeup.session_id);
                continue;
            }
            self.arm(wakeup, cx);
        }
    }

    /// A terminal is about to start with the session. Saved before it does: an app that ends
    /// while it starts must not continue the session beside it at its next start. Saved as not
    /// known to have started: the terminal can still be refused, and what waits in the session
    /// must not be cancelled for it then (`end_handed_off`).
    ///
    /// Gives which sessions were in a terminal before, for `take_back_from_terminal`. When it
    /// cannot be saved, nothing is marked and the store's error is given: the terminal must not
    /// start then. Nor while the saved wakeups are unread: one of the session would stay among
    /// those an earlier version of the app wakes the agent for, as it knows of no terminals.
    pub(super) fn mark_opening(
        &mut self,
        session_id: &str,
        cx: &App,
    ) -> Result<InTerminal, String> {
        if self.wakeups_unread.is_some() {
            return Err(WAKEUPS_UNREAD.to_owned());
        }
        let before = (self.in_terminal.clone(), self.opening.clone());
        if let Some(run_id) = self.latest_run_of(session_id) {
            let known = self.known_handoff_of(session_id);
            self.opening.insert(session_id.to_owned(), known);
            self.in_terminal.insert(session_id.to_owned(), run_id);
        }
        if let Err(error) = self.save_in_terminal(cx) {
            (self.in_terminal, self.opening) = before;
            return Err(error);
        }
        Ok(before)
    }

    /// The terminal did not start: the sessions are where they were before `mark_opening`.
    pub(super) fn take_back_from_terminal(&mut self, before: InTerminal, cx: &mut Context<Self>) {
        (self.in_terminal, self.opening) = before;
        self.save_terminals(cx);
        // No run need be in progress to have the save tried again.
        self.ensure_ticking(cx);
    }

    /// The terminal started: the session is the user's from now on. A wakeup would start the
    /// agent beside them, also one that comes in later. It is held, not cancelled: a terminal
    /// that started need not have loaded the session, and the next run the app starts in it lets
    /// the wakeup run (`release_held_wakeup`).
    pub(super) fn mark_in_terminal(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if let Some(run_id) = self.latest_run_of(session_id) {
            self.in_terminal.insert(session_id.to_owned(), run_id);
        }
        self.opening.remove(session_id);
        self.save_terminals(cx);
        self.ensure_ticking(cx);
    }

    /// Saves which sessions are in a terminal after one started, was refused, or lost its session
    /// to the app. Until that is saved, a start of the app takes a session whose terminal was
    /// about to start for one that may be in it: nothing runs beside it by itself. A save that
    /// failed is tried again with the runs (`persist`).
    pub(super) fn save_terminals(&mut self, cx: &App) {
        let saved = self.save_in_terminal(cx);
        if let Err(error) = &saved
            && !self.in_terminal_unsaved
        {
            log::warn!("agents: could not save which sessions are in a terminal: {error}");
        }
        self.in_terminal_unsaved = saved.is_err();
    }

    fn known_handoff_of(&self, session_id: &str) -> Option<u64> {
        if !self.is_in_terminal(session_id) {
            return None;
        }
        known_handoff(&self.in_terminal, &self.opening, session_id)
    }

    /// The session is known to have gone to a terminal after `run_id`, and is still there: Retry
    /// of that run would start the agent beside the user. When the terminal is not known to have
    /// started, Retry is the user taking the session back, as a new message to it is.
    pub(super) fn handed_off_since(&self, run_id: u64, session_id: &str) -> bool {
        self.known_handoff_of(session_id)
            .is_some_and(|last| run_id <= last)
    }

    /// The terminal started, with the session marked as its own (`mark_in_terminal`).
    pub(super) fn terminal_started(&mut self, session_id: &str, cx: &mut Context<Self>) {
        // The run that said when the agent wakes up says now that it waits. The sends waiting in
        // the session are not finished yet, and are cancelled after this.
        if let Some(step) = self.wakeup_step(session_id)
            && let Some(run) = self
                .runs
                .iter_mut()
                .rev()
                .find(|run| run.session_id == session_id && run.is_finished())
        {
            run.push_step(step);
            self.persist(cx);
            cx.notify();
        }
    }

    /// A run the app started in the session has it back from the terminal: a wakeup that came due
    /// while held there runs now. One not due yet still has its timer.
    pub(super) fn release_held_wakeup(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if self.is_in_terminal(session_id) || !self.held_wakeups.remove(session_id) {
            return;
        }
        let mut waiting = self.wakeups.iter_mut();
        let Some(wakeup) = waiting.find(|wakeup| wakeup.session_id == session_id) else {
            return;
        };
        let was_waiting = std::mem::take(&mut wakeup.waits_for_session);
        let wakeup = wakeup.clone();
        if was_waiting && !self.save_wakeups(cx) {
            self.held_outdated = true;
            self.ensure_ticking(cx);
        }
        self.arm(wakeup, cx);
    }

    /// The session went to a terminal, and no run the app started in it since has loaded it. A
    /// command's run counts once it started: a command that cannot resume the session does not
    /// run the prompt in it, and a later one could not resume it either. An ACP adapter
    /// that started can still fail `session/load`, and a later load may work: its run counts only
    /// once the adapter took up the prompt, which ends the handoff (`session_loaded`). A run that
    /// only waits in the session, or ended before, leaves it the user's.
    pub(super) fn is_in_terminal(&self, session_id: &str) -> bool {
        self.in_terminal.get(session_id).is_some_and(|&last| {
            !self.runs.iter().any(|run| {
                run.session_id == session_id && run.id > last && run.launched && !run.is_acp()
            })
        })
    }

    /// The agent of `run_id` has loaded its session. Started after the session went to a
    /// terminal, it takes it back: the handoff ends, also in the store, and a wakeup held for the
    /// session runs.
    fn session_loaded(&mut self, run_id: u64, cx: &mut Context<Self>) {
        let Some(session_id) = self.get(run_id).map(|run| run.session_id.clone()) else {
            return;
        };
        if self
            .in_terminal
            .get(&session_id)
            .is_some_and(|&last| run_id > last)
        {
            self.in_terminal.remove(&session_id);
            self.opening.remove(&session_id);
            self.save_terminals(cx);
        }
        self.release_held_wakeup(&session_id, cx);
    }

    /// The waiting runs `drained` are cancelled because their session went to a terminal. A
    /// wakeup one of them woke for is not spent: the user did not stop it. It is held like one
    /// still ahead, for the next run the app starts in the session.
    pub(super) fn hold_drained_wakeups(&mut self, drained: &[u64]) {
        for run_id in drained {
            if let Some(wakeup) = self.woke_for.remove(run_id)
                && self.wakeups.contains(&wakeup)
            {
                self.held_wakeups.insert(wakeup.session_id);
            }
        }
    }

    /// The runs that keep a wakeup still saved for Retry: they failed before their agent had it.
    /// And those that something still to be sent needs to continue its session (`continued_from`):
    /// a saved wakeup, or a run that waits or keeps it for Retry.
    /// All runs while the saved wakeups are not known.
    pub(super) fn wakeup_carriers(&self) -> HashSet<u64> {
        if self.wakeups_unread.is_some() {
            return self.runs.iter().map(|run| run.id).collect();
        }
        let carriers = self.woke_for.iter();
        let carriers = carriers.filter(|(_, wakeup)| self.wakeups.contains(wakeup));
        let keeps = |run: &&AgentRun| {
            self.resuming_revisions.contains_key(&run.id)
                || run.keeps_prompt() && run.sent_to.is_some()
        };
        let kept_for = self.runs.iter().filter(keeps);
        let sessions: HashSet<&str> = kept_for
            .map(|run| run.session_id.as_str())
            .chain(self.wakeups.iter().map(|wakeup| wakeup.session_id.as_str()))
            .collect();
        let continued = sessions
            .into_iter()
            .flat_map(|session_id| self.continued_from(session_id));
        carriers
            .map(|(run_id, _)| *run_id)
            .chain(continued)
            .collect()
    }

    /// The run `run_id` is gone from the list, and what it carried for Retry with it. A wakeup it
    /// carried is no longer saved: the history keeps a run that carries a saved one
    /// (`prune_finished`).
    pub(super) fn forget_carried(&mut self, run_id: u64) {
        self.resuming_revisions.remove(&run_id);
        self.woke_for.remove(&run_id);
    }

    /// The wakeup is cancelled, or its session asked for another one. A run that waits with it is
    /// stopped, and one that keeps it for Retry must not send it any more, also after a restart.
    fn forget_copies(&mut self, wakeup: &PendingWakeup, cx: &mut Context<Self>) {
        let carriers: Vec<u64> = self
            .woke_for
            .extract_if(|_, carried| carried == wakeup)
            .map(|(run_id, _)| run_id)
            .collect();
        if carriers.is_empty() {
            return;
        }
        for run_id in carriers {
            let session_id = wakeup.session_id.as_str();
            let queued = self.get(run_id).is_some_and(AgentRun::is_queued);
            let next_in_lane = self
                .lanes
                .get(session_id)
                .is_some_and(|lane| lane.active.contains(&run_id));
            self.keep_startup_stop(run_id);
            if queued && next_in_lane {
                // It waits for an earlier stop: the session goes to the run after it.
                if let Some(run) = self.run_mut(run_id) {
                    run.pending_prompt = None;
                }
                self.finish(run_id, Some(stopped_outcome()), cx);
                if let Some(run) = self.run_mut(run_id) {
                    run.current_step = tr("agent_run.wakeup_outdated");
                }
            } else {
                self.lanes.remove_waiting(session_id, run_id);
            }
            if let Some(run) = self.run_mut(run_id) {
                run.cancel_carried(wakeup);
            }
        }
        self.persist(cx);
        cx.notify();
    }

    /// The agent goes on with the session `from` as `to` (`move_lane`). Its wakeup goes with it,
    /// and so does the copy a run carries, so that it still names the saved one. The timer armed
    /// for the wakeup holds the old id, which `fire` passes by: it is armed again under the new
    /// one. One a run carries has no timer, and one held stays held.
    pub(super) fn rename_wakeups(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        for carried in self.woke_for.values_mut() {
            if carried.session_id == from {
                carried.session_id = to.to_owned();
            }
        }
        let held = self.held_wakeups.remove(from);
        if held {
            self.held_wakeups.insert(to.to_owned());
        }
        let mut renamed = Vec::new();
        for wakeup in &mut self.wakeups {
            if wakeup.session_id == from {
                wakeup.session_id = to.to_owned();
                renamed.push(wakeup.clone());
            }
        }
        for wakeup in renamed {
            if !held && !self.woke_for.values().any(|carried| *carried == wakeup) {
                self.arm(wakeup, cx);
            }
        }
    }

    pub(super) fn cancel_wakeup(&mut self, session_id: &str, cx: &mut Context<Self>) {
        self.held_wakeups.remove(session_id);
        if self.wakeups_unread.is_some() {
            self.cancel_unread_wakeup(session_id, cx);
        }
        if let Some(wakeup) = self.wakeup_of(session_id).cloned() {
            self.wakeups.retain(|kept| *kept != wakeup);
            // Saved before it is deleted: a run that waits with it would still bring it otherwise.
            self.forget_copies(&wakeup, cx);
            self.delete_wakeup(&wakeup, cx);
        }
    }

    /// The wakeup of the session that could not be read, if it has one. A run can still bring it,
    /// or keep it for Retry.
    fn cancel_unread_wakeup(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if let Some(run_id) = self.latest_run_of(session_id)
            && let Some(run) = self.run_mut(run_id)
            && !std::mem::replace(&mut run.while_unread.cancelled, true)
        {
            self.persist(cx);
        }
        let carried = self.woke_for.iter().filter(|(run_id, wakeup)| {
            // Not one its agent has.
            let ended = self.get(**run_id).and_then(|run| run.ended_wakeup.as_ref());
            wakeup.session_id == session_id
                && !self.wakeups.contains(wakeup)
                && ended.is_none_or(|ended| ended.due_at != wakeup.due_at)
        });
        let carried: Vec<PendingWakeup> = carried.map(|(_, wakeup)| wakeup.clone()).collect();
        for wakeup in carried {
            self.forget_copies(&wakeup, cx);
        }
    }

    /// Deletes this wakeup only: one its session asked for since stays.
    fn delete_wakeup(&mut self, wakeup: &PendingWakeup, cx: &mut Context<Self>) {
        self.wakeups.retain(|kept| kept != wakeup);
        // With the runs: one that waits must not be saved without what became of its wakeup.
        if self.save_wakeups_with_runs(cx) {
            return;
        }
        // A restart would wake the agent: tried again with the runs.
        self.held_outdated = true;
        self.ensure_ticking(cx);
    }

    /// The agent has the prompt it was started with, and what that brings. False when that was
    /// known. To be saved.
    pub(super) fn prompt_taken(&mut self, run_id: u64) -> bool {
        let taken = self
            .run_mut(run_id)
            .is_some_and(AgentRun::forget_unaccepted);
        self.spend_wakeup(run_id) || taken
    }

    /// The run's agent has the wakeup it woke for, or the run needs it no more. To be saved with
    /// the runs before the wakeup is deleted. False when that was known, or it woke for none.
    pub(super) fn spend_wakeup(&mut self, run_id: u64) -> bool {
        let Some(wakeup) = self.woke_for.get(&run_id).cloned() else {
            return false;
        };
        self.run_mut(run_id)
            .is_some_and(|run| run.end_wakeup(&wakeup, false))
    }

    fn arm(&self, wakeup: PendingWakeup, cx: &mut Context<Self>) {
        let delay = (wakeup.due_at - Utc::now()).to_std().unwrap_or_default();
        cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            // Read when the wakeup is due: the agent or the MCP setting may have changed since.
            let needs_mcp = this
                .update(cx, |runs, cx| {
                    runs.uses_mcp(&wakeup.session_id) && crate::agent_api::policy(cx).enabled
                })
                .unwrap_or(false);
            let mut waited = Duration::ZERO;
            while needs_mcp
                && waited < MCP_WAIT_LIMIT
                && !cx.update(|cx| mcp_bridge::endpoint(cx).is_some())
            {
                cx.background_executor().timer(MCP_POLL_INTERVAL).await;
                waited += MCP_POLL_INTERVAL;
            }
            this.update(cx, |runs, cx| runs.fire(&wakeup, cx)).ok();
        })
        .detach();
    }

    pub(super) fn fire(&mut self, wakeup: &PendingWakeup, cx: &mut Context<Self>) {
        // The run could not be saved with it, and its agent would not start (`persist_carried`).
        // The next start of the app arms it again.
        if self.wakeups_unread.is_some() {
            return;
        }
        // Nor one a run already brings its agent, or kept for Retry by one that failed.
        if !self.wakeups.contains(wakeup) || self.woke_for.values().any(|carried| carried == wakeup)
        {
            return;
        }
        // Also one kept while the session is in a terminal must not start the agent beside the
        // user. It stays, held for the next run the app starts in the session: nothing says the
        // terminal took the session, and opening another terminal would not bring it back.
        if self.is_in_terminal(&wakeup.session_id) {
            self.held_wakeups.insert(wakeup.session_id.clone());
            return;
        }
        if self.latest_run_of(&wakeup.session_id).is_none() {
            // No run is left to continue the session.
            self.cancel_wakeup(&wakeup.session_id, cx);
            return;
        }
        // Saved until the agent of the run it starts, the next one, has the prompt (`accept`): a
        // run that fails before keeps it for Retry.
        self.woke_for.insert(self.next_id, wakeup.clone());
        let step = tr_with("agent_run.woke_up", &[("reason", wakeup.reason.as_str())]);
        self.resume_session(
            &wakeup.session_id,
            wakeup.prompt_text(),
            step,
            Vec::new(),
            cx,
        );
    }

    /// The agent of `run_id` has its prompt: the wakeup it woke for is spent, and the feedback it
    /// sends need not reach it again as an unseen outcome. It has its session too.
    pub(super) fn accept(&mut self, run_id: u64, cx: &mut Context<Self>) {
        let taken = self.prompt_taken(run_id);
        let carried = self.woke_for.get(&run_id);
        let wakeup = carried.filter(|carried| self.wakeups.contains(carried));
        if let Some(wakeup) = wakeup.cloned() {
            self.wakeups.retain(|kept| *kept != wakeup);
            if !self.save_wakeups_with_runs(cx) {
                self.held_outdated = true;
                self.ensure_ticking(cx);
            }
        } else if taken {
            self.persist(cx);
        }
        self.forget_resumed_revision_outcomes(run_id, cx);
        self.session_loaded(run_id, cx);
    }

    /// Has the Teams MCP server keep the feedback the prompt of the ACP run `run_id` carries out
    /// of the results of its agent's calls until the run ends. Only the adapter tells that its
    /// agent has the prompt (`PromptSent`): it can call before it loaded the session, so a call
    /// spends nothing.
    pub(super) fn withhold_carried(&self, run_id: u64, cx: &App) {
        let Some(revisions) = self.resuming_revisions.get(&run_id) else {
            return;
        };
        let carried = revisions
            .iter()
            .map(|revision| revision.proposal_id.clone())
            .collect();
        crate::agent_api::withhold_carried(run_id, carried, cx);
    }

    /// The run ended done or was stopped: it needs the wakeup it woke for no more.
    pub(super) fn end_wakeup_of(&mut self, run_id: u64, cx: &mut Context<Self>) {
        self.spend_wakeup(run_id);
        if let Some(wakeup) = self.woke_for.remove(&run_id) {
            self.drop_wakeup(&wakeup, cx);
        }
    }

    pub(super) fn drop_wakeup(&mut self, wakeup: &PendingWakeup, cx: &mut Context<Self>) {
        if self.wakeups.contains(wakeup) {
            self.delete_wakeup(wakeup, cx);
        }
    }

    /// Starts again what the run `run_id` brought its agent: the wakeup it woke for, or the
    /// feedback it sent while that is still waited for.
    pub(super) fn resend(
        &mut self,
        run_id: u64,
        session_id: &str,
        cx: &mut Context<Self>,
    ) -> Resend {
        let wakeup = self.woke_for.get(&run_id).cloned();
        let revisions = match wakeup {
            Some(_) => Vec::new(),
            None => outstanding(
                self.resuming_revisions
                    .get(&run_id)
                    .cloned()
                    .unwrap_or_default(),
                cx,
            ),
        };
        if wakeup.is_none() && revisions.is_empty() {
            // Nothing waits any more for the changes the run was to send.
            if self.resuming_revisions.remove(&run_id).is_some() {
                return Resend::Outdated(tr("agent_run.feedback_outdated"));
            }
            if self.get(run_id).is_some_and(AgentRun::wakeup_cancelled) {
                return Resend::Outdated(tr("agent_run.wakeup_outdated"));
            }
            return self.resend_waiting(run_id, cx);
        }
        // The user has the session in a terminal: the agent would start beside them. The run
        // keeps what it carries, and the session its wakeup, for a Retry once the app has the
        // session again.
        if self.handed_off_since(run_id, session_id) {
            let key = match wakeup {
                Some(_) => "agent_run.retry_in_terminal",
                None => "agent_run.feedback_in_terminal",
            };
            return Resend::Refused(tr(key));
        }
        let next = self.next_id;
        if let Some(wakeup) = wakeup {
            self.woke_for.remove(&run_id);
            self.woke_for.insert(next, wakeup.clone());
            let step = tr_with("agent_run.woke_up", &[("reason", wakeup.reason.as_str())]);
            self.resume_session(session_id, wakeup.prompt_text(), step, Vec::new(), cx);
        } else {
            self.resuming_revisions.remove(&run_id);
            self.send_revisions(session_id, revisions, cx);
        }
        match self.get(next) {
            Some(run) => Resend::Started(run.id),
            None => Resend::Nothing,
        }
    }

    /// Sends the message a run kept because its session may have been in a terminal when the app
    /// started (`end_handed_off`), word for word, as a new run.
    fn resend_waiting(&mut self, run_id: u64, cx: &mut Context<Self>) -> Resend {
        let Some(run) = self
            .get(run_id)
            .filter(|run| matches!(run.state, RunState::Failed { .. }))
            .filter(|run| run.pending_prompt.is_some())
            .cloned()
        else {
            return Resend::Nothing;
        };
        if self.handed_off_since(run_id, &run.session_id) {
            return Resend::Refused(tr("agent_run.retry_in_terminal"));
        }
        let next = self.next_id;
        self.next_id += 1;
        self.runs.push(AgentRun {
            id: next,
            state: RunState::Running,
            current_step: tr("agent_run.starting"),
            steps: Vec::new(),
            started_at: Utc::now(),
            ended_at: None,
            expanded: false,
            stop_asked: false,
            ..run
        });
        self.dispatch(next, cx);
        self.ensure_ticking(cx);
        Resend::Started(next)
    }

    /// Continues a session rusty-teams started now, or once its running turn ends.
    pub fn resume_when_idle(
        &mut self,
        session_id: &str,
        revision: HeldRevision,
        cx: &mut Context<Self>,
    ) {
        if !self.app_session_ids().contains(session_id) {
            return;
        }
        // Sent again at a start of the app, and a run that waited then still has it to send.
        let carried = self.runs.iter().any(|run| {
            run.session_id == session_id
                && run.keeps_prompt()
                && self.resuming_revisions.get(&run.id).is_some_and(|carried| {
                    carried.iter().any(|carried| {
                        carried.proposal_id == revision.proposal_id
                            && carried.prompt == revision.prompt
                    })
                })
        });
        if carried {
            return;
        }
        // Also sent again at that start, and an agent had it that may have acted on it.
        let sent = self.sent_before.iter().position(|sent| {
            sent.proposal_id == revision.proposal_id && sent.prompt == revision.prompt
        });
        if let Some(sent) = sent {
            self.sent_before.swap_remove(sent);
            return;
        }
        let Some(run) = self
            .latest_run_of(session_id)
            .and_then(|run_id| self.get(run_id))
        else {
            return;
        };
        if run.is_running() || run.is_queued() {
            let held = self
                .held_revisions
                .entry(session_id.to_owned())
                .or_default();
            held.retain(|existing| existing.conversation_id != revision.conversation_id);
            held.push(revision);
            return;
        }
        self.resume_with_revisions(session_id, vec![revision], cx);
    }

    pub(super) fn resume_with_revisions(
        &mut self,
        session_id: &str,
        held: Vec<HeldRevision>,
        cx: &mut Context<Self>,
    ) {
        let outstanding = outstanding(held, cx);
        if outstanding.is_empty() {
            return;
        }
        // The user has the session in a terminal: loading it here too would put a second agent on
        // it. The feedback stays with the draft, and the agent reads it as an outcome the next
        // time the app runs the session.
        if self.is_in_terminal(session_id) {
            raise_notice(tr("agent_run.feedback_in_terminal"), cx);
            return;
        }
        self.send_revisions(session_id, outstanding, cx);
    }

    /// Continues the session with the feedback its drafts still wait for.
    fn send_revisions(
        &mut self,
        session_id: &str,
        outstanding: Vec<HeldRevision>,
        cx: &mut Context<Self>,
    ) {
        let Some(last) = outstanding.last() else {
            return;
        };
        let step = last.step.clone();
        let prompt = outstanding
            .iter()
            .map(|revision| revision.prompt.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        self.resume_session(session_id, prompt, step, outstanding, cx);
    }

    pub(super) fn resume_session(
        &mut self,
        session_id: &str,
        prompt: String,
        step: String,
        revisions: Vec<HeldRevision>,
        cx: &mut Context<Self>,
    ) {
        let Some(origin) = self
            .latest_run_of(session_id)
            .and_then(|run_id| self.get(run_id).cloned())
        else {
            return;
        };
        let run_id = self.next_id;
        self.next_id += 1;
        let mut run = AgentRun {
            id: run_id,
            state: RunState::Running,
            current_step: String::new(),
            steps: Vec::new(),
            final_text: String::new(),
            started_at: Utc::now(),
            ended_at: None,
            expanded: false,
            dismissed: false,
            process_id: None,
            process_identity: None,
            pending_prompt: Some(prompt),
            sent_to: Some(SessionTarget {
                session_id: origin.session_id.clone(),
                working_dir: origin.working_dir.clone(),
                inbox: None,
            }),
            launch_session_id: None,
            api_destination: None,
            launched: false,
            launched_as: None,
            native_session_id: self.native_session_of(session_id),
            unconfirmed_stop: false,
            stop_left: None,
            failed_by_stop: false,
            ended_with: None,
            renamed_from: Vec::new(),
            ended_wakeup: None,
            while_unread: Default::default(),
            stop_asked: false,
            unaccepted_prompt: None,
            pending_revisions: revisions.clone(),
            ..origin
        };
        run.push_step(step);
        self.runs.push(run);
        if !revisions.is_empty() {
            self.resuming_revisions.insert(run_id, revisions);
        }
        self.dispatch(run_id, cx);
        // One that could not be saved with its wakeup was not started (`spawn`).
        let _ = self.persist_carried(run_id, cx);
        self.ensure_ticking(cx);
        cx.notify();
    }

    fn uses_mcp(&self, session_id: &str) -> bool {
        self.latest_run_of(session_id)
            .and_then(|run_id| self.get(run_id))
            .and_then(|run| self.profile_of(run))
            .is_some_and(|agent| agent.uses_teams_mcp())
    }

    fn profile_of(&self, run: &AgentRun) -> Option<&AgentProfile> {
        self.settings
            .agents
            .iter()
            .find(|agent| agent.id == run.agent_id)
    }

    fn latest_run_of(&self, session_id: &str) -> Option<u64> {
        self.runs
            .iter()
            .filter(|run| run.session_id == session_id)
            .map(|run| run.id)
            .max()
    }

    pub(super) fn save_wakeups(&self, cx: &App) -> bool {
        // Saved with the runs that know its session (`store_renames`).
        if self.rename_unsaved {
            return false;
        }
        let saved = self.save_list(&self.wakeups, cx);
        if let Err(error) = &saved {
            log::warn!("agents: could not save the wake-ups: {error}");
        }
        saved.is_ok()
    }

    /// In one step: no restart may find a wakeup gone and its run still about to send it.
    pub(super) fn save_wakeups_with_runs(&self, cx: &App) -> bool {
        // Saved with the runs that know its session (`store_renames`).
        if self.rename_unsaved {
            return false;
        }
        let saved = self.save_as(&self.runs, &self.wakeups, cx);
        if let Err(error) = &saved {
            log::warn!("agents: could not save the wake-ups: {error}");
        }
        saved.is_ok()
    }

    fn save_list(&self, wakeups: &[PendingWakeup], cx: &App) -> Result<(), String> {
        let (ahead, held) = self.records_of(wakeups)?;
        let records = [
            (WAKEUPS_KEY, ahead.as_str()),
            (HELD_WAKEUPS_KEY, held.as_str()),
        ];
        let store = &self.app.read(cx).store;
        store.set_metas(&records).map_err(|error| error.to_string())
    }

    /// As [`wakeup_records`], but nothing replaces those that could not be read.
    fn records_of(&self, wakeups: &[PendingWakeup]) -> Result<(String, String), String> {
        if self.wakeups_unread.is_some() {
            return Err(WAKEUPS_UNREAD.to_owned());
        }
        wakeup_records(wakeups, |wakeup| self.is_saved_apart(wakeup))
    }

    fn save_as(
        &self,
        runs: &[AgentRun],
        wakeups: &[PendingWakeup],
        cx: &App,
    ) -> Result<(), String> {
        let (ahead, held) = self.records_of(wakeups)?;
        let records = [
            (WAKEUPS_KEY, ahead.as_str()),
            (HELD_WAKEUPS_KEY, held.as_str()),
        ];
        let store = &self.app.read(cx).store;
        self.save_runs_and(runs, &records, store)
    }

    /// Saves `runs`, what they bring their agents, and `records`: all of it, or nothing.
    pub(super) fn save_runs_and(
        &self,
        runs: &[AgentRun],
        records: &[(&str, &str)],
        store: &store::Store,
    ) -> Result<(), String> {
        let changed;
        let runs = match &self.wakeups_unread {
            Some(at_start) => {
                changed = marked_ours(runs, at_start);
                &changed
            }
            None => runs,
        };
        let carried = carried_record(runs, &self.woke_for)?;
        let mut records = records.to_vec();
        records.push((WOKE_FOR_KEY, carried.as_str()));
        let kept_apart = self.wakeup_carriers();
        // What an earlier version did is still to be told for the unread ones (`still_held`).
        let known = !self.held_outdated && self.wakeups_unread.is_none();
        run_store::save_runs_with(store, runs, &kept_apart, known, &records)
    }

    /// Saves the runs, and in the same step the wakeup `run_id` brings its agent, if it brings one:
    /// apart from those still ahead. When that fails, the agent must not start, as the next start
    /// of the app would wake it again: the outcome to end the run with is given then. So it is for
    /// an ACP agent with the Teams tools: saved as still waiting, its run would start again, and
    /// could write to Teams a second time (`may_have_acted`).
    pub(super) fn persist_carried(
        &mut self,
        run_id: u64,
        cx: &mut Context<Self>,
    ) -> Result<(), RunOutcome> {
        // Not one its agent had before the app started again: the saved run tells that.
        let ended = self.get(run_id).and_then(|run| run.ended_wakeup.as_ref());
        let carries = self.woke_for.get(&run_id).is_some_and(|wakeup| {
            self.wakeups_unread.is_none() || ended.is_none_or(|ended| ended.due_at != wakeup.due_at)
        });
        self.held_outdated |= carries;
        self.persist(cx);
        let may_write = self.get(run_id).is_some_and(AgentRun::writes_over_acp);
        if !(carries && self.held_outdated || may_write && self.progress_unsaved) {
            return Ok(());
        }
        self.ensure_ticking(cx);
        Err(failed_outcome(tr("agent_run.run_not_saved")))
    }

    /// The session is still in a terminal, and has a run left to continue it.
    fn stays_in_terminal(&self, session_id: &str) -> bool {
        self.latest_run_of(session_id).is_some() && self.is_in_terminal(session_id)
    }

    /// Under `HELD_WAKEUPS_KEY`.
    fn is_saved_apart(&self, wakeup: &PendingWakeup) -> bool {
        wakeup.waits_for_session
            || self.stays_in_terminal(&wakeup.session_id)
            || self.woke_for.values().any(|carried| carried == wakeup)
    }

    /// Only the sessions that stay in a terminal. With the wakeups, which are saved by whether
    /// their session does, unless they could not be read: they stay as they are then.
    fn save_in_terminal(&self, cx: &App) -> Result<(), String> {
        if self.rename_unsaved {
            return Err(RUNS_NOT_SAVED.to_owned());
        }
        let current: HashMap<&String, &u64> = self
            .in_terminal
            .iter()
            .filter(|(session_id, _)| self.stays_in_terminal(session_id))
            .collect();
        let opening: HashMap<&String, &Option<u64>> = self
            .opening
            .iter()
            .filter(|(session_id, _)| current.contains_key(session_id))
            .collect();
        let json = serde_json::to_string(&current).map_err(|error| error.to_string())?;
        let opening = serde_json::to_string(&opening).map_err(|error| error.to_string())?;
        let mut records = vec![
            (IN_TERMINAL_KEY, json.as_str()),
            (OPENING_KEY, opening.as_str()),
        ];
        let lists = self
            .wakeups_unread
            .is_none()
            .then(|| self.records_of(&self.wakeups));
        let lists = lists.transpose()?;
        if let Some((ahead, held)) = &lists {
            records.push((WAKEUPS_KEY, ahead.as_str()));
            records.push((HELD_WAKEUPS_KEY, held.as_str()));
        }
        let store = &self.app.read(cx).store;
        store.set_metas(&records).map_err(|error| error.to_string())
    }
}

/// The feedback of `held` whose draft still waits for it.
fn outstanding(mut held: Vec<HeldRevision>, cx: &App) -> Vec<HeldRevision> {
    held.retain(|revision| still_waits(revision, cx));
    held
}

/// The draft was not answered or replaced since, and no agent had the changes: another run of the
/// session, or a call of its agent, can have brought them meanwhile.
pub(super) fn still_waits(revision: &HeldRevision, cx: &App) -> bool {
    crate::agent_api::revision(&revision.conversation_id, cx)
        .is_some_and(|waiting| waiting.proposal_id == revision.proposal_id && !waiting.delivered)
}

/// Changes no draft waits for any more are not offered again, so nothing has to tell that an agent
/// had them. A run that Retry still sends them for keeps them, to say so.
pub(super) fn forget_answered(runs: &mut [AgentRun], cx: &App) {
    for run in runs {
        if run.marks_sent() && !run.carries_feedback() {
            run.pending_revisions
                .retain(|revision| still_waits(revision, cx));
        }
    }
}

fn is_app_session(run: &AgentRun) -> bool {
    run.launched
        && run.launched_as.as_ref().is_none_or(|launched| {
            !launched.acp || (launched.teams_mcp && run.native_session_id.is_some())
        })
}

/// The agent family of a run, from the user's own profile, for the name on its draft cards.
fn launched_agent(run: &AgentRun) -> Option<String> {
    let profile = format!("{} {}", run.agent_id, run.agent_name).to_ascii_lowercase();
    ["claude", "codex", "copilot"]
        .into_iter()
        .find(|family| profile.contains(family))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::launched_agent;
    use crate::agents::fixtures::finished_run;

    #[test]
    fn a_launched_run_names_its_agent_family() {
        let mut run = finished_run(1);
        (run.agent_id, run.agent_name) = ("copilot-host".into(), "Copilot CLI".into());
        assert_eq!(launched_agent(&run).as_deref(), Some("copilot"));
        (run.agent_id, run.agent_name) = ("local-llm".into(), "My model".into());
        assert_eq!(launched_agent(&run), None);
    }
}
