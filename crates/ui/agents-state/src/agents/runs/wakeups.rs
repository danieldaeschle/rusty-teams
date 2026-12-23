use chrono::Local;

use super::*;

const WAKEUPS_KEY: &str = "agents.wakeups";
const IN_TERMINAL_KEY: &str = "agents.in_terminal";
/// The agent that asked for the wakeup reads these.
const WAKEUP_AFTER_RUN: &str = "this run has ended or is being stopped; nothing is scheduled";
const WAKEUP_NOT_RESUMABLE: &str = "rusty-teams cannot resume this session; nothing is scheduled";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingWakeup {
    pub session_id: String,
    pub due_at: DateTime<Utc>,
    pub prompt: String,
    pub reason: String,
}

/// Feedback on a draft that waits for the session's running turn to end.
#[derive(Clone, Debug, PartialEq, Eq)]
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
    /// The run carried nothing, or its feedback no longer waits: Retry asks the question again.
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

    fn prompt_text(&self) -> String {
        agents::build_wakeup_prompt(&self.reason, &self.prompt)
    }
}

pub(super) fn load(store: &store::Store) -> Vec<PendingWakeup> {
    store
        .meta(WAKEUPS_KEY)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

fn save(store: &store::Store, wakeups: &[PendingWakeup]) -> Result<(), String> {
    let json = serde_json::to_string(wakeups).map_err(|error| error.to_string())?;
    store
        .set_meta(WAKEUPS_KEY, &json)
        .map_err(|error| error.to_string())
}

/// The sessions opened in a terminal. Saved: the terminal outlives a restart of the app, and
/// feedback kept for one of them is offered to it again then.
pub(super) fn load_in_terminal(store: &store::Store) -> HashMap<String, u64> {
    store
        .meta(IN_TERMINAL_KEY)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

/// Cancels, as the handoff does (`open_and_cancel_now`), each send saved as waiting in a session
/// that went to a terminal after it was sent: the app ended after it saved the handoff and
/// before it saved the send cancelled, or could not save that. It would start beside the
/// terminal. A send from after the handoff has a later id, and may take the session back. A
/// wakeup the send woke for is not spent: no run carries it now, so it is armed and held
/// (`fire`).
pub(super) fn cancel_handed_off(runs: &mut [AgentRun], in_terminal: &HashMap<String, u64>) {
    for run in runs.iter_mut() {
        let handed_off = in_terminal
            .get(&run.session_id)
            .is_some_and(|&last| run.id <= last);
        if !handed_off || !run.is_running() || !run.is_queued() {
            continue;
        }
        run.pending_prompt = None;
        let stopped = RunOutcome {
            status: RunStatus::Stopped,
            exit_code: None,
            stop_unconfirmed: false,
        };
        run.end_with(Some(stopped), Utc::now(), None, false, false);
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
    /// the user stopped it, which cancelled the one it had.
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
        Ok(run.id)
    }

    /// When it cannot be saved, the session keeps the wakeup it had.
    pub(super) fn schedule_wakeup(
        &mut self,
        run_id: u64,
        wakeup: mcp::Wakeup,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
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
        };
        let mut wakeups = self.wakeups.clone();
        wakeups.retain(|existing| existing.session_id != session_id);
        wakeups.push(pending.clone());
        save(&self.app.read(cx).store, &wakeups)
            .map_err(|error| format!("could not save the wake-up: {error}"))?;
        self.wakeups = wakeups;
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

    pub fn wakeup_of(&self, session_id: &str) -> Option<&PendingWakeup> {
        self.wakeups
            .iter()
            .find(|wakeup| wakeup.session_id == session_id)
    }

    pub(super) fn wakeup_step(&self, session_id: &str) -> Option<String> {
        // One a run woke for is no longer ahead.
        let wakeup = self
            .wakeup_of(session_id)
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

    /// The sessions the Teams MCP server treats as started by the app: they may schedule wakeups,
    /// a draft written in them is attributed to them, and feedback on it resumes them. An ACP run
    /// is one of them when it was given Teams tools and its adapter can load the session again.
    pub(super) fn app_sessions(&self) -> HashMap<String, Option<String>> {
        self.runs
            .iter()
            .filter(|run| is_app_session(run))
            .map(|run| (run.session_id.clone(), launched_agent(run)))
            .collect()
    }

    pub(super) fn arm_wakeups(&mut self, cx: &mut Context<Self>) {
        for wakeup in self.wakeups.clone() {
            // A run that waited with its prompt when the app ended still brings it to the agent.
            let prompt = wakeup.prompt_text();
            if let Some(run_id) = self
                .runs
                .iter()
                .find(|run| {
                    run.session_id == wakeup.session_id
                        && run.is_running()
                        && run.pending_prompt.as_deref() == Some(prompt.as_str())
                })
                .map(|run| run.id)
            {
                self.woke_for.insert(run_id, wakeup);
                continue;
            }
            self.arm(wakeup, cx);
        }
    }

    /// The session is the user's from now on: a wakeup would start the agent beside them, also
    /// one that comes in later. It is held, not cancelled: a terminal that started need not have
    /// loaded the session, and the next run the app starts in it lets the wakeup run
    /// (`release_held_wakeup`).
    ///
    /// Saved before the terminal starts: an app that ends while it starts must not continue the
    /// session beside it at its next start. Gives what the session had before, for
    /// `take_back_from_terminal`. When it cannot be saved, nothing is marked and the store's
    /// error is given: the terminal must not start then.
    pub(super) fn mark_in_terminal(
        &mut self,
        session_id: &str,
        cx: &App,
    ) -> Result<Option<u64>, String> {
        let before = self.in_terminal.get(session_id).copied();
        if let Some(run_id) = self.latest_run_of(session_id) {
            self.in_terminal.insert(session_id.to_owned(), run_id);
        }
        if let Err(error) = self.save_in_terminal(cx) {
            self.put_back_in_terminal(session_id, before);
            return Err(error);
        }
        Ok(before)
    }

    /// The terminal did not start: the session has what it had before `mark_in_terminal`.
    pub(super) fn take_back_from_terminal(
        &mut self,
        session_id: &str,
        before: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        self.put_back_in_terminal(session_id, before);
        self.save_left_terminal(cx);
        // No run need be in progress to have the save tried again.
        self.ensure_ticking(cx);
    }

    /// Saves that a session is no longer in a terminal. Until that is saved, a start of the app
    /// finds the session in a terminal: nothing runs beside one, but the messages waiting in the
    /// session are cancelled and its wakeup is held. A save that failed is tried again with the
    /// runs (`persist`).
    pub(super) fn save_left_terminal(&mut self, cx: &App) {
        let saved = self.save_in_terminal(cx);
        if let Err(error) = &saved
            && !self.in_terminal_unsaved
        {
            log::warn!("agents: could not save that a session is no longer in a terminal: {error}");
        }
        self.in_terminal_unsaved = saved.is_err();
    }

    fn put_back_in_terminal(&mut self, session_id: &str, before: Option<u64>) {
        match before {
            Some(run_id) => {
                self.in_terminal.insert(session_id.to_owned(), run_id);
            }
            None => {
                self.in_terminal.remove(session_id);
            }
        }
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
        if let Some(wakeup) = self.wakeup_of(session_id).cloned() {
            self.arm(wakeup, cx);
        }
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
            self.save_left_terminal(cx);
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
    pub(super) fn wakeup_carriers(&self) -> HashSet<u64> {
        self.woke_for
            .iter()
            .filter(|(_, wakeup)| self.wakeups.contains(wakeup))
            .map(|(run_id, _)| *run_id)
            .collect()
    }

    /// The run `run_id` is gone from the list, and what it carried for Retry with it. A wakeup it
    /// carried is no longer saved: the history keeps a run that carries a saved one
    /// (`prune_finished`).
    pub(super) fn forget_carried(&mut self, run_id: u64) {
        self.resuming_revisions.remove(&run_id);
        self.woke_for.remove(&run_id);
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
        let before = self.wakeups.len();
        self.wakeups
            .retain(|wakeup| wakeup.session_id != session_id);
        if self.wakeups.len() != before {
            self.save_wakeups(cx);
        }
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

    fn fire(&mut self, wakeup: &PendingWakeup, cx: &mut Context<Self>) {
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
        // run that fails before keeps it for Retry and the next start of the app.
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
        if let Some(wakeup) = self.woke_for.get(&run_id).cloned() {
            self.drop_wakeup(&wakeup, cx);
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

    /// Deletes this wakeup only: one its session asked for since stays.
    pub(super) fn drop_wakeup(&mut self, wakeup: &PendingWakeup, cx: &mut Context<Self>) {
        let before = self.wakeups.len();
        self.wakeups.retain(|kept| kept != wakeup);
        if self.wakeups.len() != before {
            self.save_wakeups(cx);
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
            self.resuming_revisions.remove(&run_id);
            return Resend::Nothing;
        }
        // The user has the session in a terminal: the agent would start beside them. The run
        // keeps what it carries, and the session its wakeup, for a Retry once the app has the
        // session again.
        if self.is_in_terminal(session_id) {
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
            ..origin
        };
        run.push_step(step);
        self.runs.push(run);
        if !revisions.is_empty() {
            self.resuming_revisions.insert(run_id, revisions);
        }
        self.dispatch(run_id, cx);
        self.persist(cx);
        self.ensure_ticking(cx);
        cx.notify();
    }

    fn uses_mcp(&self, session_id: &str) -> bool {
        self.latest_run_of(session_id)
            .and_then(|run_id| self.get(run_id))
            .and_then(|run| {
                self.settings
                    .agents
                    .iter()
                    .find(|agent| agent.id == run.agent_id)
            })
            .is_some_and(|agent| agent.uses_teams_mcp())
    }

    fn latest_run_of(&self, session_id: &str) -> Option<u64> {
        self.runs
            .iter()
            .filter(|run| run.session_id == session_id)
            .map(|run| run.id)
            .max()
    }

    pub(super) fn save_wakeups(&self, cx: &App) {
        if let Err(error) = save(&self.app.read(cx).store, &self.wakeups) {
            log::warn!("agents: could not save the wake-ups: {error}");
        }
    }

    /// Only the sessions still in a terminal, and with a run left to continue them.
    fn save_in_terminal(&self, cx: &App) -> Result<(), String> {
        let current: HashMap<&String, &u64> = self
            .in_terminal
            .iter()
            .filter(|(session_id, _)| {
                self.latest_run_of(session_id).is_some() && self.is_in_terminal(session_id)
            })
            .collect();
        let json = serde_json::to_string(&current).map_err(|error| error.to_string())?;
        self.app
            .read(cx)
            .store
            .set_meta(IN_TERMINAL_KEY, &json)
            .map_err(|error| error.to_string())
    }
}

/// The feedback of `held` whose draft still waits for it: not answered or replaced since.
fn outstanding(held: Vec<HeldRevision>, cx: &App) -> Vec<HeldRevision> {
    held.into_iter()
        .filter(|revision| {
            crate::agent_api::revision(&revision.conversation_id, cx)
                .is_some_and(|waiting| waiting.proposal_id == revision.proposal_id)
        })
        .collect()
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
