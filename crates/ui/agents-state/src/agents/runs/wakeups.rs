use chrono::Local;

use super::*;

const WAKEUPS_KEY: &str = "agents.wakeups";
const IN_TERMINAL_KEY: &str = "agents.in_terminal";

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

fn save(store: &store::Store, wakeups: &[PendingWakeup]) {
    if let Ok(json) = serde_json::to_string(wakeups) {
        let _ = store.set_meta(WAKEUPS_KEY, &json);
    }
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

impl AgentRuns {
    pub fn schedule_wakeup(&mut self, wakeup: mcp::Wakeup, cx: &mut Context<Self>) {
        // A wakeup is applied after the request. A run that ended may have asked for it before
        // its session went to a terminal: it is kept, and held like one asked for earlier
        // (`fire`).
        let pending = PendingWakeup {
            session_id: wakeup.session_id,
            due_at: wakeup.due_at,
            prompt: wakeup.prompt,
            reason: wakeup.reason,
        };
        self.wakeups
            .retain(|existing| existing.session_id != pending.session_id);
        self.held_wakeups.remove(&pending.session_id);
        self.wakeups.push(pending.clone());
        self.save_wakeups(cx);
        if let Some(step) = self.wakeup_step(&pending.session_id)
            && let Some(run_id) = self.latest_run_of(&pending.session_id)
            && let Some(run) = self.run_mut(run_id)
        {
            run.push_step(step);
        }
        self.arm(pending, cx);
        self.persist(cx);
        cx.notify();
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
            .filter(|run| run.launched && can_be_resumed_by_mcp(run))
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

    /// The session is the user's now: a wakeup would start the agent beside them, also one that
    /// comes in later. It is held, not cancelled: a terminal that started need not have loaded
    /// the session, and the next run the app starts in it lets the wakeup run
    /// (`release_held_wakeup`).
    pub(super) fn hand_to_terminal(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if let Some(run_id) = self.latest_run_of(session_id) {
            self.in_terminal.insert(session_id.to_owned(), run_id);
            self.save_in_terminal(cx);
        }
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

    /// The session went to a terminal, and the app has started nothing in it since. A run that
    /// only waits in the session, or ended before its agent started, leaves it the user's.
    pub(super) fn is_in_terminal(&self, session_id: &str) -> bool {
        self.in_terminal.get(session_id).is_some_and(|&last| {
            !self
                .runs
                .iter()
                .any(|run| run.session_id == session_id && run.id > last && run.launched)
        })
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

    /// The run `run_id` is gone from the list, and what it carried for Retry with it. Its wakeup
    /// is still saved and was due: it runs now, or is held while the session is in a terminal
    /// (`fire`).
    pub(super) fn forget_carried(&mut self, run_id: u64, cx: &mut Context<Self>) {
        self.resuming_revisions.remove(&run_id);
        if let Some(wakeup) = self.woke_for.remove(&run_id)
            && self.wakeups.contains(&wakeup)
            && !self.held_wakeups.contains(&wakeup.session_id)
        {
            self.arm(wakeup, cx);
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
    /// sends need not reach it again as an unseen outcome.
    pub(super) fn accept(&mut self, run_id: u64, cx: &mut Context<Self>) {
        if let Some(wakeup) = self.woke_for.get(&run_id).cloned() {
            self.drop_wakeup(&wakeup, cx);
        }
        self.forget_resumed_revision_outcomes(run_id, cx);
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
            failed_by_stop: false,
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
        save(&self.app.read(cx).store, &self.wakeups);
    }

    /// Only the sessions still in a terminal, and with a run left to continue them.
    fn save_in_terminal(&self, cx: &App) {
        let current: HashMap<&String, &u64> = self
            .in_terminal
            .iter()
            .filter(|(session_id, _)| {
                self.latest_run_of(session_id).is_some() && self.is_in_terminal(session_id)
            })
            .collect();
        if let Ok(json) = serde_json::to_string(&current) {
            let _ = self.app.read(cx).store.set_meta(IN_TERMINAL_KEY, &json);
        }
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

fn can_be_resumed_by_mcp(run: &AgentRun) -> bool {
    run.launched_as.as_ref().is_none_or(|launched| {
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
