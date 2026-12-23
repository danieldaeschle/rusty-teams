use chrono::Local;

use super::*;

const WAKEUPS_KEY: &str = "agents.wakeups";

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

impl PendingWakeup {
    fn step(&self) -> String {
        let time = app_base::format::clock_label(&self.due_at.with_timezone(&Local));
        tr_with(
            "agent_run.wakes_up",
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

impl AgentRuns {
    pub fn schedule_wakeup(&mut self, wakeup: mcp::Wakeup, cx: &mut Context<Self>) {
        // A wakeup is applied after the request. A run that ended may have asked for it before
        // its session went to a terminal.
        if self.is_in_terminal(&wakeup.session_id) {
            return;
        }
        let pending = PendingWakeup {
            session_id: wakeup.session_id,
            due_at: wakeup.due_at,
            prompt: wakeup.prompt,
            reason: wakeup.reason,
        };
        self.wakeups
            .retain(|existing| existing.session_id != pending.session_id);
        self.wakeups.push(pending.clone());
        self.save_wakeups(cx);
        if let Some(run_id) = self.latest_run_of(&pending.session_id)
            && let Some(run) = self.run_mut(run_id)
        {
            run.push_step(pending.step());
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
        self.wakeup_of(session_id).map(PendingWakeup::step)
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
            self.arm(wakeup, cx);
        }
    }

    /// The session is the user's now: a wakeup would start the agent beside them, also one that
    /// comes in later.
    pub(super) fn hand_to_terminal(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if let Some(run_id) = self.latest_run_of(session_id) {
            self.in_terminal.insert(session_id.to_owned(), run_id);
        }
        self.cancel_wakeup(session_id, cx);
    }

    /// The session went to a terminal, and the app has started nothing in it since.
    fn is_in_terminal(&self, session_id: &str) -> bool {
        self.in_terminal.get(session_id).is_some_and(|&last| {
            self.latest_run_of(session_id)
                .is_none_or(|run_id| run_id <= last)
        })
    }

    pub(super) fn cancel_wakeup(&mut self, session_id: &str, cx: &mut Context<Self>) {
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
        if !self.wakeups.contains(wakeup) {
            return;
        }
        self.cancel_wakeup(&wakeup.session_id, cx);
        let step = tr_with("agent_run.woke_up", &[("reason", wakeup.reason.as_str())]);
        self.resume_session(
            &wakeup.session_id,
            wakeup.prompt_text(),
            step,
            Vec::new(),
            cx,
        );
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
        let outstanding: Vec<HeldRevision> = held
            .into_iter()
            .filter(|revision| {
                crate::agent_api::revision(&revision.conversation_id, cx)
                    .is_some_and(|waiting| waiting.proposal_id == revision.proposal_id)
            })
            .collect();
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
