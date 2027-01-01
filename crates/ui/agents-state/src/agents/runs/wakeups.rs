use chrono::Local;

use super::*;

const WAKEUPS_KEY: &str = "agents.wakeups";
const FOLLOW_UPS_KEY: &str = "agents.follow_ups";
const FETCH_RETRY: Duration = Duration::from_secs(60);
const TURN_POLL_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingWakeup {
    pub session_id: String,
    pub due_at: DateTime<Utc>,
    pub prompt: String,
    pub reason: String,
}

/// A session to resume when nobody else writes in a conversation for a while.
/// Stored as JSON in `agents.follow_ups`: new fields need `#[serde(default)]`,
/// or pending follow-ups would be dropped on upgrade.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingFollowUp {
    pub session_id: String,
    pub conversation_id: String,
    pub after_seconds: u64,
    pub due_at: DateTime<Utc>,
    /// The user's message the silence counts from; replies after it drop this.
    #[serde(default)]
    pub base_at: Option<DateTime<Utc>>,
    pub prompt: String,
}

impl PendingFollowUp {
    pub fn step(&self) -> String {
        let time = app_base::format::clock_label(&self.due_at.with_timezone(&Local));
        tr_with("agent_run.follows_up", &[("time", time.as_str())])
    }

    fn prompt_text(&self) -> String {
        agents::build_follow_up_prompt(&self.conversation_id, &self.prompt)
    }
}

pub(super) fn load_follow_ups(store: &store::Store) -> Vec<PendingFollowUp> {
    store
        .meta(FOLLOW_UPS_KEY)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

fn save_follow_ups(store: &store::Store, follow_ups: &[PendingFollowUp]) {
    if let Ok(json) = serde_json::to_string(follow_ups) {
        let _ = store.set_meta(FOLLOW_UPS_KEY, &json);
    }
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

    pub fn schedule_follow_up(&mut self, follow_up: mcp::FollowUp, cx: &mut Context<Self>) {
        let pending = PendingFollowUp {
            session_id: follow_up.session_id,
            conversation_id: follow_up.conversation_id,
            after_seconds: follow_up.after_seconds,
            due_at: follow_up.due_at,
            base_at: Some(follow_up.base_at),
            prompt: follow_up.prompt,
        };
        self.follow_ups.retain(|existing| {
            existing.session_id != pending.session_id
                || existing.conversation_id != pending.conversation_id
        });
        self.follow_ups.push(pending.clone());
        self.save_follow_ups(cx);
        if let Some(run_id) = self.latest_run_of(&pending.session_id)
            && let Some(run) = self.run_mut(run_id)
        {
            run.push_step(pending.step());
        }
        self.arm_follow_up(pending, cx);
        self.persist(cx);
        cx.notify();
    }

    pub fn follow_ups_of(&self, session_id: &str) -> Vec<PendingFollowUp> {
        self.follow_ups
            .iter()
            .filter(|follow_up| follow_up.session_id == session_id)
            .cloned()
            .collect()
    }

    /// The follow-ups shown on a run: only its session's latest run carries them.
    pub fn follow_ups_for_run(&self, run: &AgentRun) -> Vec<PendingFollowUp> {
        if self.latest_run_of(&run.session_id) != Some(run.id) {
            return Vec::new();
        }
        self.follow_ups_of(&run.session_id)
    }

    /// Every pending follow-up, for the panel rows whose run fell out of the
    /// history window: a pending follow-up must stay shown and cancellable.
    pub fn all_follow_ups(&self) -> Vec<PendingFollowUp> {
        self.follow_ups.clone()
    }

    pub fn cancel_follow_up(
        &mut self,
        session_id: &str,
        conversation_id: &str,
        cx: &mut Context<Self>,
    ) {
        let before = self.follow_ups.len();
        self.follow_ups.retain(|follow_up| {
            follow_up.session_id != session_id || follow_up.conversation_id != conversation_id
        });
        if self.follow_ups.len() != before {
            self.save_follow_ups(cx);
            cx.notify();
        }
    }

    pub(super) fn cancel_follow_ups_of(&mut self, session_id: &str, cx: &mut Context<Self>) {
        let before = self.follow_ups.len();
        self.follow_ups
            .retain(|follow_up| follow_up.session_id != session_id);
        if self.follow_ups.len() != before {
            self.save_follow_ups(cx);
        }
    }

    pub(super) fn arm_follow_ups(&mut self, cx: &mut Context<Self>) {
        for follow_up in self.follow_ups.clone() {
            self.arm_follow_up(follow_up, cx);
        }
    }

    /// A message landed: the user's own restarts the silence count, anybody
    /// else's drops the follow-up. Reactions never reach here.
    pub fn message_arrived(
        &mut self,
        conversation_id: &str,
        sender_is_me: bool,
        created_at: DateTime<Utc>,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        let mut rearmed = Vec::new();
        if sender_is_me {
            for follow_up in self.follow_ups.iter_mut() {
                if follow_up.conversation_id == conversation_id {
                    let due =
                        created_at + chrono::Duration::seconds(follow_up.after_seconds as i64);
                    if due > follow_up.due_at {
                        follow_up.due_at = due;
                        follow_up.base_at = Some(created_at);
                        rearmed.push(follow_up.clone());
                        changed = true;
                    }
                }
            }
        } else {
            let dropped: Vec<PendingFollowUp> = self
                .follow_ups
                .iter()
                .filter(|follow_up| {
                    follow_up.conversation_id == conversation_id
                        && follow_up.base_at.is_none_or(|base| created_at > base)
                })
                .cloned()
                .collect();
            if !dropped.is_empty() {
                self.follow_ups
                    .retain(|follow_up| !dropped.contains(follow_up));
                for follow_up in dropped {
                    self.push_follow_up_step(&follow_up, tr("agent_run.follow_up_replied"));
                }
                changed = true;
            }
        }
        if changed {
            self.save_follow_ups(cx);
            for follow_up in rearmed {
                self.arm_follow_up(follow_up, cx);
            }
            self.persist(cx);
            cx.notify();
        }
    }

    fn arm_follow_up(&self, follow_up: PendingFollowUp, cx: &mut Context<Self>) {
        let delay = (follow_up.due_at - Utc::now()).to_std().unwrap_or_default();
        let needs_mcp = self.uses_mcp(&follow_up.session_id);
        cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let mut waited = Duration::ZERO;
            while needs_mcp
                && waited < MCP_WAIT_LIMIT
                && !cx.update(|cx| mcp_bridge::endpoint(cx).is_some())
            {
                cx.background_executor().timer(MCP_POLL_INTERVAL).await;
                waited += MCP_POLL_INTERVAL;
            }
            // Replies during a running turn, or that the app has not loaded yet, count too.
            // Without a connection it waits.
            loop {
                let id = &follow_up.conversation_id;
                let Ok(busy) = this.update(cx, |runs, _| {
                    runs.follow_ups.contains(&follow_up)
                        && runs.has_running_turn(&follow_up.session_id)
                }) else {
                    return;
                };
                if busy {
                    cx.background_executor().timer(TURN_POLL_INTERVAL).await;
                    continue;
                }
                let fetching = this.update(cx, |runs, cx| {
                    (runs.follow_ups.contains(&follow_up)
                        && mcp_bridge::conversation_readable(id, cx))
                    .then(|| mcp_bridge::fetch_newest(id, cx))
                    .flatten()
                });
                let Ok(Some(fetching)) = fetching else {
                    break;
                };
                if fetching.await {
                    break;
                }
                cx.background_executor().timer(FETCH_RETRY).await;
            }
            this.update(cx, |runs, cx| runs.fire_follow_up(&follow_up, cx))
                .ok();
        })
        .detach();
    }

    fn fire_follow_up(&mut self, follow_up: &PendingFollowUp, cx: &mut Context<Self>) {
        if !self.follow_ups.contains(follow_up) {
            return;
        }
        self.follow_ups.retain(|existing| existing != follow_up);
        self.save_follow_ups(cx);
        if self.latest_run_of(&follow_up.session_id).is_none() {
            // The session is gone: start nothing. There is no run left to
            // carry the note, so it only leaves the Agents view list.
            cx.notify();
            return;
        }
        if self.replied_since(follow_up, cx) {
            self.push_follow_up_step(follow_up, tr("agent_run.follow_up_replied"));
            self.persist(cx);
            cx.notify();
            return;
        }
        if !mcp_bridge::conversation_readable(&follow_up.conversation_id, cx) {
            self.push_follow_up_step(follow_up, tr("agent_run.follow_up_unreadable"));
            self.persist(cx);
            cx.notify();
            return;
        }
        self.resume_session(
            &follow_up.session_id,
            follow_up.prompt_text(),
            tr("agent_run.followed_up"),
            Vec::new(),
            cx,
        );
    }

    /// Whether anybody else wrote after the base message, by the store: this
    /// catches replies that arrived while the app was closed or stored late,
    /// which the live message path never reports.
    fn replied_since(&self, follow_up: &PendingFollowUp, cx: &App) -> bool {
        let (Some(base), Some(me)) = (follow_up.base_at, mcp_bridge::me_id(cx)) else {
            return false;
        };
        let store = &self.app.read(cx).store;
        store
            .messages_after(&follow_up.conversation_id, base, 100)
            .is_ok_and(|messages| {
                messages.iter().any(|message| {
                    !message.deleted && message.sender_id.as_deref() != Some(me.as_str())
                })
            })
    }

    /// The chat title for a follow-up row, so several can be told apart.
    pub fn follow_up_chat_title(&self, follow_up: &PendingFollowUp, cx: &App) -> Option<String> {
        self.app
            .read(cx)
            .store
            .chat(&follow_up.conversation_id)
            .ok()
            .flatten()
            .map(|chat| chat.display_title())
    }

    fn push_follow_up_step(&mut self, follow_up: &PendingFollowUp, step: String) {
        if let Some(run_id) = self.latest_run_of(&follow_up.session_id)
            && let Some(run) = self.run_mut(run_id)
        {
            run.push_step(step);
        }
    }

    pub(super) fn save_follow_ups(&self, cx: &App) {
        save_follow_ups(&self.app.read(cx).store, &self.follow_ups);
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

    pub(super) fn app_sessions(&self) -> HashMap<String, mcp::AppSession> {
        self.runs
            .iter()
            .filter(|run| run.launched)
            .map(|run| {
                let session = mcp::AppSession {
                    agent: launched_agent(run),
                    can_be_woken: self.profile_of(run).is_some_and(agents::can_be_woken),
                };
                (run.session_id.clone(), session)
            })
            .collect()
    }

    pub(super) fn arm_wakeups(&mut self, cx: &mut Context<Self>) {
        for wakeup in self.wakeups.clone() {
            self.arm(wakeup, cx);
        }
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
        let needs_mcp = self.uses_mcp(&wakeup.session_id);
        cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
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
        let store = self.app.read(cx).store.clone();
        let outstanding: Vec<HeldRevision> = held
            .into_iter()
            .filter(|revision| {
                crate::agent_api::revision(&store, &revision.conversation_id, cx)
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
            pending_prompt: Some(prompt),
            sent_to: Some(SessionTarget {
                session_id: origin.session_id.clone(),
                working_dir: origin.working_dir.clone(),
                inbox: None,
            }),
            launch_session_id: None,
            launched: false,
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

    fn has_running_turn(&self, session_id: &str) -> bool {
        self.runs
            .iter()
            .any(|run| run.session_id == session_id && run.is_running())
    }

    fn uses_mcp(&self, session_id: &str) -> bool {
        self.latest_run_of(session_id)
            .and_then(|run_id| self.get(run_id))
            .and_then(|run| self.profile_of(run))
            .is_some_and(agents::uses_mcp)
    }

    fn profile_of(&self, run: &AgentRun) -> Option<&AgentProfile> {
        self.settings
            .agents
            .iter()
            .find(|agent| agent.id == run.agent_id)
    }

    pub(super) fn latest_run_of(&self, session_id: &str) -> Option<u64> {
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
