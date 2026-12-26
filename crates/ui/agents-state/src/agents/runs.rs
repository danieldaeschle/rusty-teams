use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use agents::{
    AgentAction, AgentProfile, AgentSettings, McpEndpoint, RunEvent, RunOutcome, RunStatus,
    RunUpdate, RunningSession,
};
use app_base::ui_locale::{tr, tr_with};
use chrono::{DateTime, Utc};
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use super::errors::{describe_invocation, localize_agent_message};
use super::lanes::{Admit, Kill, Lanes, RestoreInfo};
use super::{
    MCP_POLL_INTERVAL, MCP_WAIT_LIMIT, demo, kills, mcp_bridge, mcp_config_directory,
    message_context, open_run_session, raise_notice, store as run_store,
};
use crate::app_state::AppState;
use crate::notice::truncated;
use crate::runtime;

mod wakeups;

use wakeups::Resend;
pub use wakeups::{EndedWakeup, HeldRevision, PendingWakeup, WhileUnread};

const STEP_LIMIT: usize = 50;
const VISIBLE_STEPS: usize = 6;
const VISIBLE_LOG_LINES: usize = 20;
const TEXT_STEP_CHARS: usize = 80;
const DONE_STEP_CHARS: usize = 60;
const TICK: Duration = Duration::from_secs(1);
const PROGRESS_PERSIST_INTERVAL: Duration = Duration::from_secs(5);
const RESUME_PARALLEL_LIMIT: usize = 3;

/// Stored as is: the step is saved with the run, so it must not depend on the UI language.
const QUEUED_STEP: &str = "Queued";

fn opened_notice() -> String {
    tr("agent_run.opened_in_terminal")
}

fn delivered_text() -> String {
    tr("agent_run.delivered_text")
}

fn resuming_step() -> String {
    tr("agent_run.resuming")
}

fn resumed_step() -> String {
    tr("agent_run.resumed")
}

const RESUME_PROMPT: &str = "The app was restarted. Continue where you stopped.";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunState {
    Running,
    Done,
    Failed { message: String, log: Vec<String> },
    Stopped,
}

/// How a run's process was started. Saved with the run: its agent may be edited or deleted before
/// the process is stopped, and the stop must match the launch, not the agent of that moment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchedAs {
    pub environment: agents::Environment,
    pub acp: bool,
    /// The run was handed Teams tools of its own, bound to its session.
    pub teams_mcp: bool,
    /// [`AgentProfile::destination`] of the agent that was started.
    #[serde(default)]
    pub destination: Option<String>,
    /// Per-launch WSL environment marker (`RUSTY_TEAMS_RUN`), distinct from `session_id` so
    /// stopping a continuation never sweeps processes left by an earlier successful run.
    #[serde(default)]
    pub launch_marker: Option<String>,
    /// When it was started, which the run itself can have been long before. `None` in a record of
    /// an earlier version.
    #[serde(default)]
    pub at: Option<DateTime<Utc>>,
}

/// What [`AgentRuns::spawn`] starts.
struct Launch {
    plan: agents::RunPlan,
    format: agents::OutputFormat,
    launched_as: LaunchedAs,
    /// The session's token the plan was made with: a command agent has it from the plan.
    session_token: Option<String>,
}

impl Launch {
    fn new(plan: agents::RunPlan, profile: &AgentProfile, endpoint: Option<McpEndpoint>) -> Self {
        let launch_marker = plan.launch_marker.clone();
        let plan_environment = plan.environment();
        Launch {
            plan,
            format: profile.output,
            session_token: endpoint.map(|endpoint| endpoint.token),
            launched_as: LaunchedAs {
                // By name, and the one the launch itself names: the default distro may be another
                // one when the run has to be stopped.
                environment: plan_environment,
                acp: profile.output == agents::OutputFormat::Acp,
                teams_mcp: profile.uses_teams_mcp(),
                destination: profile.destination(),
                launch_marker,
                at: None,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRun {
    pub id: u64,
    pub action_id: String,
    pub action_label: String,
    pub agent_id: String,
    pub agent_name: String,
    pub conversation_id: String,
    pub message_id: String,
    pub chat_title: String,
    pub sender_name: String,
    pub session_id: String,
    pub working_dir: String,
    pub extra: String,
    pub state: RunState,
    pub current_step: String,
    pub steps: Vec<(Duration, String)>,
    pub final_text: String,
    pub started_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
    #[serde(skip)]
    pub expanded: bool,
    pub dismissed: bool,
    #[serde(default)]
    pub process_id: Option<u32>,
    /// When the process started, as the system tells it: its id alone may go to another one.
    #[serde(default)]
    pub process_identity: Option<String>,
    #[serde(default)]
    pub pending_prompt: Option<String>,
    /// The requested changes `pending_prompt` sends. In memory they are
    /// `AgentRuns::resuming_revisions`, which a restart loses: the Teams MCP server sends them
    /// again then, and the run would send them too. An ACP run with the Teams tools keeps them
    /// until it ends done or Retry sends them: its agent may have acted on them, so the app does
    /// not send them again by itself (`AgentRuns::sent_before`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_revisions: Vec<HeldRevision>,
    #[serde(default)]
    pub sent_to: Option<SessionTarget>,
    #[serde(default)]
    pub launch_session_id: Option<String>,
    #[serde(default = "launched_by_default")]
    pub launched: bool,
    /// `None` until the process starts, and for CLI runs saved before this was recorded.
    #[serde(default)]
    pub launched_as: Option<LaunchedAs>,
    /// The id an ACP adapter gave the session, when it can load it again. `session_id` stays the
    /// app's own: two adapters may pick the same id. For a command only when it named its session
    /// by an id that is another session's here (`AgentRuns::rename_session`).
    #[serde(default)]
    pub native_session_id: Option<String>,
    /// The process may still run: its stop could not be confirmed. Nothing else is started on
    /// the session until it is.
    #[serde(default)]
    pub unconfirmed_stop: bool,
    /// What the last stop left, saved for the next one, which may come after a restart of the
    /// app. `None` with `unconfirmed_stop` is a stop that failed and did not say: nothing it left
    /// can be found (`kills::left_by_last_stop`).
    #[serde(default)]
    pub stop_left: Option<agents::LeftRunning>,
    /// The run was stopped and shows as failed only because that stop is not confirmed. Once
    /// it is, the run is a stopped one again.
    #[serde(default)]
    pub failed_by_stop: bool,
    /// [`AgentProfile::destination`] of the API agent that got this run. What continues the run
    /// goes there again or nowhere. `None` for a command's run, and for runs saved before.
    #[serde(default)]
    pub api_destination: Option<String>,
    /// What its agent ended with, while the run still waits for the writes its session began
    /// (`AgentRuns::agent_ended`). Saved, so an app that ends meanwhile ends the run with it at
    /// its next start instead of resuming a turn that is over.
    #[serde(default)]
    pub ended_with: Option<EndedWith>,
    /// The ids its session had before its CLI named it, until everything of the session is
    /// stored under the new one: the drafts it left are stored apart from the runs, and an app
    /// that ends in between, or a store that refuses, is made up for (`store_renames`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub renamed_from: Vec<String>,
    /// What became of the wakeup the run was to bring its agent. The wakeup itself is stored
    /// apart from the runs: an app that ends before it deleted it, or a store that refuses, must
    /// not wake the agent again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_wakeup: Option<EndedWakeup>,
    /// What the app did while it could not read the saved wakeups (`AgentRuns::wakeups_unread`).
    #[serde(default, skip_serializing_if = "WhileUnread::is_nothing")]
    pub while_unread: WhileUnread,
    /// The prompt its agent was started with, until the agent has it (`accept`): a command when
    /// it starts, an ACP agent once it takes the prompt up. An app that ends before sends it
    /// again at its next start (`send_again`), with the changes in `pending_revisions`, unless the
    /// agent may have acted on it (`may_have_acted`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unaccepted_prompt: Option<String>,
    /// The user stopped it. Saved: an app that ends before its agent did must not resume it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stop_asked: bool,
}

fn launched_by_default() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndedWith {
    /// `None` when the agent's task ended without an outcome.
    pub outcome: Option<RunOutcome>,
    pub at: DateTime<Utc>,
    /// The run resumed one the app was closed during.
    #[serde(default)]
    pub resuming: bool,
    /// The drafts whose requested changes the run sent, as conversation and proposal id. In
    /// memory they are `AgentRuns::resuming_revisions`, which a restart loses.
    #[serde(default)]
    pub carried: Vec<(String, String)>,
    /// A call that may write from its session was still being handled when its agent ended, so
    /// the run waited for something an app that ended meanwhile may not have made.
    #[serde(default)]
    pub writes_pending: bool,
}

impl AgentRun {
    pub fn is_running(&self) -> bool {
        self.state == RunState::Running
    }

    /// The current step as shown: the stored queued marker is translated here.
    pub fn shown_step(&self) -> String {
        if self.current_step == QUEUED_STEP {
            tr("agent_run.queued")
        } else {
            self.current_step.clone()
        }
    }

    /// A run that ended before it was sent can keep its prompt, for Retry (`resend_waiting`).
    pub fn is_queued(&self) -> bool {
        self.is_running() && self.pending_prompt.is_some()
    }

    /// It was not sent yet, and still can be: it waits, or failed and Retry sends it.
    fn keeps_prompt(&self) -> bool {
        let failed = matches!(self.state, RunState::Failed { .. }) && !self.dismissed;
        self.pending_prompt.is_some() && (self.is_running() || failed)
    }

    /// It is over, and only history: not one whose stop is not confirmed, whose session is not
    /// all stored under its new id (`renamed_from`), that keeps what it was to send for Retry, or
    /// that tells which requested changes an agent had before (`marks_sent`).
    pub(super) fn is_settled(&self) -> bool {
        self.is_finished()
            && !self.unconfirmed_stop
            && self.renamed_from.is_empty()
            && !self.keeps_prompt()
            && !self.marks_sent()
    }

    /// Its agent ended its turn, and the app ended before the run did (`end_waiting_runs`). Changes
    /// that are still not delivered then wait for a draft the end of the app cut off.
    fn was_answered(&self) -> bool {
        let outcome = self
            .ended_with
            .as_ref()
            .and_then(|ended| ended.outcome.as_ref());
        outcome.is_some_and(|outcome| matches!(outcome.status, RunStatus::Completed { .. }))
    }

    /// Its agent may have acted on the changes in `pending_revisions`: no start of the app sends
    /// them again by itself (`AgentRuns::sent_before`).
    fn marks_sent(&self) -> bool {
        !self.pending_revisions.is_empty() && self.writes_over_acp() && !self.keeps_prompt()
    }

    /// The inbox of a session found in a session folder of the settings: opening or resuming
    /// that session would use the default Claude folder, where it does not exist.
    pub fn session_folder_inbox(&self) -> Option<&InboxTarget> {
        self.sent_to
            .as_ref()
            .and_then(|target| target.inbox.as_ref())
            .filter(|inbox| inbox.in_session_folder)
    }

    pub fn is_finished(&self) -> bool {
        !self.is_running()
    }

    pub fn is_acp(&self) -> bool {
        self.launched_as
            .as_ref()
            .is_some_and(|launched| launched.acp)
    }

    /// The id the agent itself knows the session by, for a terminal. `None` when nothing can
    /// open it again.
    pub fn agent_session_id(&self) -> Option<&str> {
        if self.is_acp() {
            self.native_session_id.as_deref()
        } else {
            let native = self.native_session_id.as_deref();
            Some(native.unwrap_or(&self.session_id)).filter(|session_id| !session_id.is_empty())
        }
    }

    pub fn elapsed(&self) -> Duration {
        let end = self.ended_at.unwrap_or_else(Utc::now);
        (end - self.started_at).to_std().unwrap_or_default()
    }

    pub fn elapsed_text(&self) -> String {
        format_elapsed(self.elapsed())
    }

    pub fn visible_steps(&self) -> &[(Duration, String)] {
        let skipped = self.steps.len().saturating_sub(VISIBLE_STEPS);
        &self.steps[skipped..]
    }

    pub fn log_lines(&self) -> &[String] {
        match &self.state {
            RunState::Failed { log, .. } => {
                let skipped = log.len().saturating_sub(VISIBLE_LOG_LINES);
                &log[skipped..]
            }
            _ => &[],
        }
    }

    pub fn layout_key(&self) -> (usize, bool) {
        let rows = match (&self.state, self.expanded) {
            (_, false) => 0,
            (RunState::Failed { .. }, true) => self.log_lines().len().max(1),
            (_, true) => self.visible_steps().len().max(1),
        };
        (rows, self.is_running())
    }

    /// False when there was none.
    fn forget_unaccepted(&mut self) -> bool {
        let known = self.unaccepted_prompt.take().is_some();
        if known && !self.writes_over_acp() {
            self.pending_revisions.clear();
        }
        known
    }

    /// Its agent was started over ACP with the Teams tools. It has them before it says that it has
    /// its prompt.
    fn writes_over_acp(&self) -> bool {
        let launched_as = self.launched_as.as_ref();
        launched_as.is_some_and(|launched_as| launched_as.acp && launched_as.teams_mcp)
    }

    /// The run brings its agent the requested changes in `pending_revisions`, or Retry of it does.
    fn carries_feedback(&self) -> bool {
        let failed = matches!(self.state, RunState::Failed { .. }) && !self.dismissed;
        let sent = self.writes_over_acp() && (self.is_running() || failed);
        !self.pending_revisions.is_empty() && (self.keeps_prompt() || sent)
    }

    /// The app ended before the agent had its prompt: the run waits in its session to be sent
    /// again, and starts once the agent of before is gone.
    fn send_again(&mut self) {
        self.pending_prompt = self.unaccepted_prompt.take();
        self.push_step(resumed_step());
    }

    fn mark_interrupted(&mut self) {
        self.forget_unaccepted();
        self.ended_at = Some(Utc::now());
        if self.stop_asked {
            self.current_step = tr("agents.run.stopped");
            self.state = RunState::Stopped;
            return;
        }
        let message = tr("agent_run.interrupted");
        self.current_step = message.clone();
        self.state = RunState::Failed {
            message,
            log: Vec::new(),
        };
    }

    /// The process of an earlier start of the app may still run, and its stop is still to come.
    fn mark_stop_pending(&mut self) {
        self.unconfirmed_stop = true;
        self.stop_left.get_or_insert_default();
    }

    /// A stopped run whose stop is not confirmed: shown as a failure until it is.
    fn mark_stop_unconfirmed(&mut self) {
        self.failed_by_stop = true;
        let message = tr("agent_run.stop_unconfirmed");
        self.current_step = message.clone();
        self.state = RunState::Failed {
            message,
            log: Vec::new(),
        };
    }

    fn push_step(&mut self, text: String) {
        let elapsed = (Utc::now() - self.started_at).to_std().unwrap_or_default();
        self.steps.push((elapsed, text.clone()));
        if self.steps.len() > STEP_LIMIT {
            self.steps.remove(0);
        }
        self.current_step = text;
    }

    /// As it is saved: one whose agent has ended, and that waits for the writes of its session
    /// (`ended_with`), in the state it will have. An earlier version of the app does not know
    /// what it waits for, and would go on with a turn that is over.
    pub(super) fn to_save(&self) -> Cow<'_, Self> {
        let Some(ended) = self.ended_with.as_ref().filter(|_| self.is_running()) else {
            return Cow::Borrowed(self);
        };
        let mut over = self.clone();
        over.end_with(ended.outcome.clone(), ended.at, None, ended.resuming, false);
        Cow::Owned(AgentRun {
            state: over.state,
            ended_at: over.ended_at,
            current_step: over.current_step,
            final_text: over.final_text,
            ..self.clone()
        })
    }

    /// The other way round: such a run still has to end (`AgentRuns::end_waiting_runs`).
    pub(super) fn loaded(self) -> Self {
        if self.ended_with.is_none() {
            return self;
        }
        AgentRun {
            state: RunState::Running,
            ended_at: None,
            ..self
        }
    }

    /// Takes the state that `outcome`, what its agent ended with, gives the run, ended `at`.
    fn end_with(
        &mut self,
        outcome: Option<RunOutcome>,
        at: DateTime<Utc>,
        wakeup_step: Option<String>,
        was_resuming: bool,
        kill_pending: bool,
    ) {
        self.ended_with = None;
        self.forget_unaccepted();
        self.ended_at = Some(at);
        let stop_unconfirmed = outcome
            .as_ref()
            .is_some_and(|outcome| outcome.stop_unconfirmed);
        self.unconfirmed_stop |= stop_unconfirmed;
        // A stop that still has to succeed needs it.
        if !self.unconfirmed_stop && !kill_pending {
            self.process_id = None;
            self.process_identity = None;
        }
        match outcome.map(|outcome| outcome.status) {
            Some(RunStatus::Completed { final_text }) => {
                let line = truncated(first_line(&final_text), DONE_STEP_CHARS);
                self.current_step = match wakeup_step {
                    Some(step) => step,
                    None if line.is_empty() => tr("agent_run.done"),
                    None => tr_with("agent_run.done_line", &[("line", line.as_str())]),
                };
                self.final_text = final_text;
                self.pending_revisions.clear();
                self.state = RunState::Done;
            }
            Some(RunStatus::Failed {
                message,
                stderr_tail,
            }) => {
                let message = if was_resuming && message.starts_with("cannot start") {
                    tr_with(
                        "agent_run.could_not_resume",
                        &[("reason", &localize_agent_message(&message))],
                    )
                } else {
                    localize_agent_message(&message)
                };
                self.current_step = message.clone();
                self.state = RunState::Failed {
                    message,
                    log: stderr_tail,
                };
            }
            // Only a stop that was tried: one that is still to come is not a failure yet.
            Some(RunStatus::Stopped) if stop_unconfirmed => self.mark_stop_unconfirmed(),
            Some(RunStatus::Stopped) => {
                self.current_step = tr("agents.run.stopped");
                self.state = RunState::Stopped;
            }
            None => {
                let message = tr("agent_run.cancelled");
                self.current_step = message.clone();
                self.state = RunState::Failed {
                    message,
                    log: Vec::new(),
                };
            }
        }
    }
}

/// The user stopped these runs while they waited, and the app ended before they were saved as
/// stopped. One whose agent of before is still to be stopped is ended with that.
fn end_stopped_waiting(runs: &mut [AgentRun], woke_for: &mut HashMap<u64, PendingWakeup>) {
    for run in runs
        .iter_mut()
        .filter(|run| run.is_queued() && run.stop_asked)
    {
        run.pending_prompt = None;
        woke_for.remove(&run.id);
        if !run.launched {
            run.mark_interrupted();
        }
    }
}

fn can_resume(settings: &AgentSettings, run: &AgentRun) -> bool {
    settings.resume_interrupted_runs
        && !run.stop_asked
        && run.launched
        && !run.session_id.is_empty()
        && settings
            .agents
            .iter()
            .find(|agent| agent.id == run.agent_id)
            .is_some_and(|agent| agents::supports_resume(agent) && launched_like(run, agent))
}

/// The first prompt of an ACP session, which its agent did not take up. It is sent again in a new
/// session, so also when the adapter had not named the one before yet, or cannot load one.
fn can_start_again(settings: &AgentSettings, run: &AgentRun) -> bool {
    let mut agents = settings.agents.iter();
    settings.resume_interrupted_runs
        && !run.stop_asked
        && run.launched
        && run.is_acp()
        && run.sent_to.is_none()
        && agents.any(|agent| agent.id == run.agent_id && launched_by(run, agent))
}

/// Whether the agent of an ACP run may have written to Teams although it never said that it has its
/// prompt: it had the Teams tools before that. Sending the prompt again could write it twice, so
/// only the user does (Retry).
fn may_have_acted(run: &AgentRun) -> bool {
    run.unaccepted_prompt.is_some() && run.writes_over_acp()
}

/// The run's session can only be continued by the protocol, and on the system, that started it.
/// For ACP it must be the same agent too, unedited: the id is the adapter's own, and another one
/// may know another session by it.
fn launched_like(run: &AgentRun, profile: &AgentProfile) -> bool {
    launched_by(run, profile) && (!run.is_acp() || run.native_session_id.is_some())
}

/// As [`launched_like`], whether or not the run left a session to continue.
fn launched_by(run: &AgentRun, profile: &AgentProfile) -> bool {
    let acp = profile.output == agents::OutputFormat::Acp;
    match &run.launched_as {
        Some(launched) => {
            launched.acp == acp
                && launched.environment == profile.environment.resolved()
                && (!acp
                    || (run.agent_id == profile.id
                        && launched.destination == profile.destination()))
        }
        None => !acp,
    }
}

fn failed_outcome(message: String) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Failed {
            message,
            stderr_tail: Vec::new(),
        },
        exit_code: None,
        stop_unconfirmed: false,
    }
}

pub fn format_elapsed(duration: Duration) -> String {
    let seconds = duration.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn api_retry_text(message: &str, retry_in: Option<Duration>) -> String {
    let Some(retry_in) = retry_in else {
        return tr_with("agent_run.api_retry_message", &[("message", message)]);
    };
    let seconds = retry_in.as_secs();
    if seconds >= 60 {
        tr_with(
            "agent_run.api_retry_minutes",
            &[("count", &seconds.div_ceil(60).to_string())],
        )
    } else {
        tr_with(
            "agent_run.api_retry_seconds",
            &[("count", &seconds.to_string())],
        )
    }
}

fn first_line(text: &str) -> &str {
    text.lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTarget {
    pub session_id: String,
    pub working_dir: String,
    #[serde(default)]
    pub inbox: Option<InboxTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxTarget {
    pub session: RunningSession,
    pub sessions_dir: PathBuf,
    /// Found in a session folder of the settings: a resume from here would use the default
    /// Claude folder, where this session does not exist.
    #[serde(default)]
    pub in_session_folder: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartOptions {
    pub working_dir: Option<String>,
    pub remember_working_dir: bool,
    pub session: Option<SessionTarget>,
}

fn plan_for(
    profile: &AgentProfile,
    action: &AgentAction,
    prompt: &str,
    run: &AgentRun,
    endpoint: Option<&McpEndpoint>,
) -> Result<agents::RunPlan, agents::InvocationError> {
    let directory = mcp_config_directory();
    match &run.sent_to {
        None => agents::build_invocation(
            profile,
            action,
            prompt,
            &run.session_id,
            endpoint,
            directory.as_deref(),
        ),
        Some(_) => agents::resume_invocation(
            profile,
            action,
            prompt,
            &run.session_id,
            run.native_session_id.as_deref(),
            endpoint,
            directory.as_deref(),
        ),
    }
}

pub struct AgentRunsHandle(pub Entity<AgentRuns>);

impl Global for AgentRunsHandle {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartRequest {
    pub action_id: String,
    pub conversation_id: String,
    pub message_id: String,
}

pub fn needs_dialog(action: &AgentAction, chat_allowed: bool) -> bool {
    action.ask_extra_instructions || !chat_allowed
}

pub enum AgentRunsEvent {
    Finished(u64),
    StartRequested(StartRequest),
    OpenSettings,
}

pub struct AgentRuns {
    app: Entity<AppState>,
    settings: AgentSettings,
    runs: Vec<AgentRun>,
    stops: HashMap<u64, oneshot::Sender<()>>,
    resume_queue: VecDeque<u64>,
    lanes: Lanes,
    startup_kills: Vec<(u64, agents::ProcessStop)>,
    /// By run, until each has ended: the stops counted in `lanes` when the app started.
    startup_stops: HashMap<u64, Kill>,
    resuming: HashSet<u64>,
    stopping: HashSet<u64>,
    open_after_stop: HashSet<u64>,
    open_deferred: HashSet<u64>,
    next_id: u64,
    ticking: bool,
    progress_saved_at: Option<Instant>,
    progress_unsaved: bool,
    wakeups: Vec<PendingWakeup>,
    /// Each session opened in a terminal, with its last run then. It is the user's until the app
    /// starts another run in it whose agent loaded it (`is_in_terminal`), not one that only
    /// waits or only started. Saved, since the terminal outlives the app.
    in_terminal: HashMap<String, u64>,
    /// The sessions of `in_terminal` whose terminal is not known to have started, each with its
    /// last run at the handoff before, if it was in a terminal already (`mark_opening`). Left
    /// only by an app that ended before it saved what became of the terminal.
    opening: HashMap<String, Option<u64>>,
    /// A session has an id the saved runs do not know yet (`rename_session`).
    rename_unsaved: bool,
    /// They know it, but not all of the session is stored under it (`store_renames`).
    rename_unstored: bool,
    /// The store has not been told what became of a terminal (`save_terminals`).
    in_terminal_unsaved: bool,
    /// Sessions whose wakeup came due while they were in a terminal. It is kept, its timer is
    /// spent, and it runs once a run the app starts in the session has the session again.
    held_wakeups: HashSet<String>,
    /// The store still has wakeups that no longer count: those a start of the app found
    /// (`wakeups::drop_outdated`), or one that was cancelled or that its agent has
    /// (`delete_wakeup`).
    held_outdated: bool,
    /// The store did not give all saved wakeups at the start of the app. Saving any would replace
    /// them, so none is until the next start: no wakeup is scheduled and no agent is woken. What
    /// the app does meanwhile is told by the runs (`WhileUnread`). These are the runs as they
    /// were at the start.
    wakeups_unread: Option<run_store::SavedRuns>,
    held_revisions: HashMap<String, Vec<HeldRevision>>,
    /// The Teams tools token the agent of each run in progress was given, taken back when the
    /// agent ends, or before when the agent is deleted: an ACP run's own, or the session's token
    /// of a command or an API agent. Known until the run ends: it tells which run asked for a
    /// wakeup, also when its agent has ended since (`wakeup_requested`).
    run_tokens: HashMap<u64, String>,
    /// The feedback each continuation sends. Kept after it failed, for Retry.
    /// Requested changes the app does not send again when the Teams MCP server does so at the
    /// start of the app: an ACP agent with the Teams tools was sent them before, and may have
    /// acted on them. The user sends them again (Retry). Each is left out once: asked for anew
    /// later, they go to the agent.
    sent_before: Vec<HeldRevision>,
    resuming_revisions: HashMap<u64, Vec<HeldRevision>>,
    /// The wakeup each continuation woke for. The saved wakeup goes only once the run's agent has
    /// the prompt (`accept`), and a run that failed keeps it for Retry. Saved with the runs: a
    /// wakeup a run brings, or may have brought, starts no other one by itself after a restart.
    woke_for: HashMap<u64, PendingWakeup>,
}

impl EventEmitter<AgentRunsEvent> for AgentRuns {}

impl AgentRuns {
    pub fn new(app: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let store = app.read(cx).store.clone();
        let settings = run_store::load_settings(&store);
        let mut runs = run_store::load_runs(&store);
        let (mut wakeups, mut outdated, unread) = wakeups::load(&store, &runs);
        let wakeups_unread = unread.then(|| run_store::SavedRuns::of(&runs));
        let held_outdated = !unread && !wakeups::drop_outdated(&store, &runs);
        // The wakeups are read now, and those that no longer count are gone. When they could not
        // be deleted, the runs go on telling until they are (`persist`).
        let told = !unread && !held_outdated && wakeups::forget_unread(&mut runs);
        // The app ended before all of a renamed session was stored under its new id.
        let renamed: Vec<(String, String)> = runs
            .iter()
            .flat_map(|run| {
                let from = run.renamed_from.iter();
                from.map(|from| (from.clone(), run.session_id.clone()))
            })
            .collect();
        for (from, to) in &renamed {
            for wakeup in wakeups.iter_mut().chain(&mut outdated) {
                if wakeup.session_id == *from {
                    wakeup.session_id.clone_from(to);
                }
            }
            mcp_bridge::rename_session(from, to, true, cx);
        }
        let ((in_terminal, opening), in_terminal_unsaved) = wakeups::load_terminals(&store, &runs);
        let interrupted = runs.iter().any(AgentRun::is_running);
        let (mut woke_for, carriers_unknown) = wakeups::load_carried(&store, &runs, &wakeups);
        let ended = wakeups::end_outdated(&mut runs, &mut woke_for, &outdated);
        end_stopped_waiting(&mut runs, &mut woke_for);
        // Before the lanes: a send the handoff to a terminal did not get to cancel must not
        // start beside the terminal. Saved below with the interrupted runs.
        wakeups::end_handed_off(&mut runs, &in_terminal, &opening);
        // One the handoff cancelled brings it no more: the session waits for it (`arm_wakeups`).
        woke_for.retain(|run_id, _| {
            let run = runs.iter().find(|run| run.id == *run_id);
            run.is_some_and(|run| run.state != RunState::Stopped)
        });
        // The app started it with a wakeup, and ended before it knew whether the agent had that.
        // It is sent again by Retry only.
        let may_have_woken =
            |run: &AgentRun| run.unaccepted_prompt.is_some() && woke_for.contains_key(&run.id);
        let retried_only = |run: &AgentRun| may_have_woken(run) || may_have_acted(run);
        let resumes = |run: &AgentRun| !retried_only(run) && can_resume(&settings, run);
        for run in runs.iter_mut() {
            let unaccepted = run.unaccepted_prompt.is_some() && run.ended_with.is_none();
            let sends = resumes(run) || !retried_only(run) && can_start_again(&settings, run);
            if unaccepted && run.is_running() && sends {
                run.send_again();
            }
        }
        // A run whose agent had ended waited only for the writes of its session: it is neither
        // resumed nor interrupted, and ends below with what its agent ended with.
        let infos: Vec<RestoreInfo> = runs
            .iter()
            .filter(|run| run.is_running() && run.ended_with.is_none())
            .map(|run| RestoreInfo {
                id: run.id,
                session_id: run.session_id.clone(),
                queued: run.is_queued(),
                // A run that waits has no process, unless its agent did not get to its prompt.
                kill: kills::launch_stop(&settings, run)
                    .filter(|_| !run.is_queued() || run.launched),
            })
            .collect();
        let restored = Lanes::restore(&infos, |run_id| {
            runs.iter()
                .find(|run| run.id == run_id)
                .is_some_and(resumes)
        });
        let kill_ids: HashSet<u64> = restored.kills.iter().map(|(id, _)| *id).collect();
        for run in runs.iter_mut() {
            if restored.resume_queue.contains(&run.id) {
                run.push_step(resumed_step());
            } else if restored.interrupted.contains(&run.id) {
                run.mark_interrupted();
                // Persist ownership before scheduling asynchronous cleanup so another exit
                // mid-recovery cannot lose track of an unconfirmed process.
                if kill_ids.contains(&run.id) {
                    run.mark_stop_pending();
                }
            }
        }
        let (lanes, resume_queue, startup_kills, startup_stops) = (
            restored.lanes,
            VecDeque::from(restored.resume_queue),
            restored.kills,
            restored.started,
        );
        // Also what an earlier version saved: from here on its runs are known.
        let unknown = !runs.is_empty()
            && !held_outdated
            && !unread
            && run_store::SavedRuns::load(&store) != Ok(Some(run_store::SavedRuns::of(&runs)));
        let changed = interrupted || ended || unknown || told;
        if runs.is_empty() && app.read(cx).mode.demo {
            runs = demo::runs(app.read(cx));
        }
        let next_id = runs.iter().map(|run| run.id).max().map_or(1, |id| id + 1);
        let resuming_revisions = runs
            .iter()
            .filter(|run| run.carries_feedback())
            .map(|run| (run.id, run.pending_revisions.clone()))
            .collect();
        wakeups::forget_answered(&mut runs, cx);
        let sent_before = runs
            .iter()
            .filter(|run| run.marks_sent() && !run.was_answered())
            .flat_map(|run| run.pending_revisions.clone())
            .collect();
        let mut agent_runs = AgentRuns {
            app,
            settings,
            runs,
            stops: HashMap::new(),
            resume_queue,
            lanes,
            startup_kills,
            startup_stops,
            resuming: HashSet::new(),
            stopping: HashSet::new(),
            open_after_stop: HashSet::new(),
            open_deferred: HashSet::new(),
            next_id,
            ticking: false,
            progress_saved_at: None,
            progress_unsaved: false,
            wakeups,
            in_terminal,
            opening,
            rename_unsaved: false,
            rename_unstored: false,
            in_terminal_unsaved,
            held_wakeups: HashSet::new(),
            held_outdated,
            wakeups_unread,
            held_revisions: HashMap::new(),
            run_tokens: HashMap::new(),
            resuming_revisions,
            sent_before,
            woke_for,
        };
        if carriers_unknown {
            // With the runs: from then on, what they bring can be read again.
            agent_runs.hold_due_wakeups();
            // Without runs, they may only not have been read.
            if !agent_runs.runs.is_empty() {
                agent_runs.held_outdated |= !agent_runs.save_wakeups_with_runs(cx);
            }
        } else if changed {
            agent_runs.save_runs(cx);
        }
        agent_runs.end_waiting_runs(cx);
        if !renamed.is_empty() || (in_terminal_unsaved && !agent_runs.runs.is_empty()) {
            agent_runs.persist(cx);
        }
        mcp_bridge::set_app_sessions(agent_runs.app_sessions(), cx);
        agent_runs.ensure_ticking(cx);
        agent_runs.start_resumes(cx);
        agent_runs.arm_wakeups(cx);
        agent_runs
    }

    /// Ends each run saved while it waited for the writes of its session once its agent had
    /// ended (`agent_ended`), with what its agent ended with, in the state `finish` gives it.
    /// The app that made those writes is gone, so nothing holds its session any more. As for a
    /// run the restart interrupts, no `Finished` is raised.
    ///
    /// The feedback a run sent counts as delivered when it ended Done, as in `finish`, but only
    /// when no write of its session was pending: that write may have been the new draft, which
    /// the end of the app cut off. When one was, and the user had not stopped the run, and for a
    /// run that did not end Done, the feedback stays undelivered and goes to the session again. The Teams MCP server is set up
    /// before the runs (`agent_api::init`) and has already sent again all feedback not delivered
    /// (`restore_revisions`); what is marked delivered here is dropped when it arrives
    /// (`forward_revision`). Feedback that came in while the run went on (`held_revisions`) was
    /// not delivered either and comes again the same way.
    fn end_waiting_runs(&mut self, cx: &mut Context<Self>) {
        let waiting: Vec<(u64, String, EndedWith)> = self
            .runs
            .iter()
            .filter(|run| run.is_running())
            .filter_map(|run| Some((run.id, run.session_id.clone(), run.ended_with.clone()?)))
            .collect();
        if waiting.is_empty() {
            return;
        }
        for (run_id, session_id, ended) in waiting {
            let wakeup_step = self.wakeup_step(&session_id);
            let kill_pending = self.lanes.has_kills_pending(&session_id);
            let Some(run) = self.run_mut(run_id) else {
                continue;
            };
            run.end_with(
                ended.outcome,
                ended.at,
                wakeup_step,
                ended.resuming,
                kill_pending,
            );
            let failed = matches!(run.state, RunState::Failed { .. });
            let keeps_wakeup = failed && !run.failed_by_stop;
            let settled = !ended.writes_pending || run.stop_asked;
            if run.state == RunState::Done && settled {
                for (conversation_id, proposal_id) in &ended.carried {
                    crate::agent_api::mark_revision_delivered(conversation_id, proposal_id, cx);
                }
            }
            if !failed {
                self.resuming_revisions.remove(&run_id);
            }
            if !keeps_wakeup {
                self.end_wakeup_of(run_id, cx);
            }
        }
        self.prune_finished(cx);
        self.persist(cx);
    }

    fn start_resumes(&mut self, cx: &mut Context<Self>) {
        if self.lanes.is_empty() {
            return;
        }
        // Waiting only makes sense while the Teams MCP server is switched on: a disabled server
        // never supplies an endpoint, and such runs start without one.
        let mcp_enabled = crate::agent_api::policy(cx).enabled;
        let needs_mcp = mcp_enabled
            && self.runs.iter().any(|run| {
                run.is_running()
                    && (self.resume_queue.contains(&run.id) || run.is_queued())
                    && self
                        .settings
                        .agents
                        .iter()
                        .find(|agent| agent.id == run.agent_id)
                        .is_some_and(|agent| agent.uses_teams_mcp())
            });
        cx.spawn(async move |this, cx| {
            let mut waited = Duration::ZERO;
            while needs_mcp
                && waited < MCP_WAIT_LIMIT
                && !cx.update(|cx| mcp_bridge::endpoint(cx).is_some())
            {
                cx.background_executor().timer(MCP_POLL_INTERVAL).await;
                waited += MCP_POLL_INTERVAL;
            }
            this.update(cx, |runs, cx| {
                runs.resume_next(cx);
                for (run_id, kill) in std::mem::take(&mut runs.startup_kills) {
                    runs.run_kill(run_id, Some(kill), cx);
                }
                for session_id in runs.lanes.idle_sessions() {
                    runs.release(&session_id, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn resume_next(&mut self, cx: &mut Context<Self>) {
        while self.resuming.len() < RESUME_PARALLEL_LIMIT {
            let Some(run_id) = self.resume_queue.pop_front() else {
                return;
            };
            self.begin_resume(run_id, cx);
        }
    }

    fn resume_plan(&self, run: &AgentRun, cx: &App) -> Result<Launch, String> {
        let action = self
            .settings
            .actions
            .iter()
            .find(|action| action.id == run.action_id)
            .cloned()
            .ok_or_else(|| tr("agent_run.action_gone"))?;
        let profile = self
            .settings
            .agents
            .iter()
            .find(|profile| profile.id == run.agent_id)
            .ok_or_else(|| tr("agent_run.agent_gone"))?;
        if !launched_like(run, profile) {
            return Err(tr("agent_run.agent_changed"));
        }
        let action = AgentAction {
            working_dir: run.working_dir.clone(),
            ..action
        };
        let endpoint = mcp_bridge::session_endpoint(&run.session_id, cx);
        let plan = agents::resume_invocation(
            profile,
            &action,
            RESUME_PROMPT,
            &run.session_id,
            run.native_session_id.as_deref(),
            endpoint.as_ref(),
            mcp_config_directory().as_deref(),
        )
        .map_err(|error| describe_invocation(&error))?;
        Ok(Launch::new(plan, profile, endpoint))
    }

    fn begin_resume(&mut self, run_id: u64, cx: &mut Context<Self>) {
        let Some(run) = self.get(run_id).cloned() else {
            return;
        };
        let kill = self.startup_stops.remove(&run_id);
        if !run.is_running() {
            self.finish_kill(kill, cx);
            return;
        }
        self.resuming.insert(run_id);
        let stop = kills::launch_stop(&self.settings, &run);
        cx.spawn(async move |this, cx| {
            let stop = kills::execute(stop).await;
            let stopped = stop.is_ok();
            this.update(cx, |runs, cx| {
                runs.note_stop(run_id, stop, cx);
                let still_resuming = runs.resuming.contains(&run_id)
                    && runs.get(run_id).is_some_and(AgentRun::is_running);
                if still_resuming {
                    // Planned only now: the agent may have been edited or deleted meanwhile.
                    let planned = if stopped {
                        runs.resume_plan(&run, cx).map_err(|reason| {
                            tr_with("agent_run.could_not_resume", &[("reason", reason.as_str())])
                        })
                    } else {
                        Err(tr("agent_run.stop_unconfirmed"))
                    };
                    match planned {
                        Ok(launch) => {
                            runs.finish_kill(kill, cx);
                            runs.spawn(run_id, launch, cx);
                            return;
                        }
                        Err(message) => runs.finish(run_id, Some(failed_outcome(message)), cx),
                    }
                }
                runs.finish_kill(kill, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Records whether the process of `run_id` is known to be gone, and what its stop left.
    fn note_stop(
        &mut self,
        run_id: u64,
        stop: Result<(), agents::LeftRunning>,
        cx: &mut Context<Self>,
    ) {
        let Some(run) = self.run_mut(run_id) else {
            return;
        };
        let confirmed = stop.is_ok();
        let left = stop.err();
        let left_changed = run.stop_left != left;
        run.stop_left = left;
        // Nothing to take back, or already known and shown.
        if confirmed != run.unconfirmed_stop && (confirmed || run.state != RunState::Stopped) {
            if left_changed {
                self.persist(cx);
                self.ensure_ticking(cx);
            }
            return;
        }
        run.unconfirmed_stop = !confirmed;
        let mut failed_now = false;
        if confirmed {
            // Gone: another process may get its id.
            run.process_id = None;
            run.process_identity = None;
            // A run that failed only because its stop was not confirmed is a stopped one now.
            // Whatever else it failed with stays.
            if std::mem::take(&mut run.failed_by_stop)
                && matches!(run.state, RunState::Failed { .. })
            {
                run.current_step = tr("agents.run.stopped");
                run.state = RunState::Stopped;
            }
        } else if run.state == RunState::Stopped {
            run.mark_stop_unconfirmed();
            failed_now = true;
        }
        self.persist(cx);
        // What the store refused is tried again, also when nothing runs any more.
        self.ensure_ticking(cx);
        if failed_now {
            // A stopped run was not announced when it ended. Its failure is, like any other.
            cx.emit(AgentRunsEvent::Finished(run_id));
        }
        cx.notify();
    }

    /// Stops again every process of `session_id` whose stop was not confirmed, or is still under
    /// way, then calls `then` with whether all of them are gone. Nothing starts on the session
    /// meanwhile.
    fn confirm_stops(
        &mut self,
        session_id: &str,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, bool, &mut Context<Self>) + 'static,
    ) {
        let stopping = self.lanes.has_kills_pending(session_id);
        let stops: Vec<(u64, Option<agents::ProcessStop>)> = self
            .runs
            .iter()
            .filter(|run| run.session_id == session_id)
            .filter(|run| {
                run.unconfirmed_stop || (stopping && run.is_finished() && run.process_id.is_some())
            })
            .map(|run| (run.id, kills::launch_stop(&self.settings, run)))
            .collect();
        let kill = self.lanes.kill_started(session_id);
        cx.spawn(async move |this, cx| {
            let mut results = Vec::with_capacity(stops.len());
            for (run_id, stop) in stops {
                results.push((run_id, kills::execute(stop).await));
            }
            this.update(cx, |runs, cx| {
                let confirmed = results.iter().all(|(_, stop)| stop.is_ok());
                for (run_id, stop) in results {
                    runs.note_stop(run_id, stop, cx);
                }
                then(runs, confirmed, cx);
                runs.finish_kill(Some(kill), cx);
            })
            .ok();
        })
        .detach();
    }

    fn unconfirmed_of<'a>(&'a self, session_id: &'a str) -> impl Iterator<Item = &'a AgentRun> {
        self.runs
            .iter()
            .filter(move |run| run.unconfirmed_stop && run.session_id == session_id)
    }

    pub fn settings(&self) -> &AgentSettings {
        &self.settings
    }

    pub fn update_settings(
        &mut self,
        change: impl FnOnce(&mut AgentSettings),
        cx: &mut Context<Self>,
    ) {
        let retired = self.settings.retired_agent_ids.clone();
        change(&mut self.settings);
        let store = self.app.read(cx).store.clone();
        run_store::save_settings(&store, &self.settings);
        self.take_back_tokens_of_deleted_agents(cx);
        if self.settings.retired_agent_ids != retired {
            // A deleted agent's panel transcripts and handoffs can never be shown again. The panel
            // drops those in other orgs' stores when it first reads them.
            let settings = self.settings.clone();
            cx.background_executor()
                .spawn(async move {
                    let _ = run_store::forget_deleted_panel_agents(&store, &settings);
                })
                .detach();
        }
        // An edited command can gain or lose its resume.
        mcp_bridge::set_app_sessions(self.app_sessions(), cx);
        cx.notify();
    }

    /// Takes back the Teams tools token of each run in progress whose agent was deleted (its id
    /// is retired and no agent has it), so the server refuses what that agent still sends. The
    /// run is not stopped: it ends with its agent, and then waits as any run for the writes the
    /// server counted before (`writes_settled`). `agent_api::revoke_agent_tokens` takes back the
    /// tokens issued to the agent; the session token of a command or an API run names no agent.
    fn take_back_tokens_of_deleted_agents(&mut self, cx: &App) {
        let settings = &self.settings;
        let runs = &self.runs;
        self.run_tokens.retain(|run_id, token| {
            let deleted = runs
                .iter()
                .find(|run| run.id == *run_id)
                .is_some_and(|run| {
                    settings.retired_agent_ids.contains(&run.agent_id)
                        && !settings.agents.iter().any(|agent| agent.id == run.agent_id)
                });
            if deleted {
                mcp_bridge::revoke_token(token, cx);
            }
            !deleted
        });
    }

    pub fn get(&self, run_id: u64) -> Option<&AgentRun> {
        self.runs.iter().find(|run| run.id == run_id)
    }

    pub fn by_session(&self, session_id: &str) -> Option<&AgentRun> {
        self.runs
            .iter()
            .rev()
            .find(|run| run.session_id == session_id)
    }

    /// What its ACP adapter calls the app session `session_id`, as the last run that started in
    /// it knows. A run that still waits only holds what was known when it was queued.
    fn native_session_of(&self, session_id: &str) -> Option<String> {
        self.runs
            .iter()
            .rev()
            .filter(|run| run.session_id == session_id && run.launched_as.is_some())
            .find_map(|run| run.native_session_id.clone())
    }

    /// The run that says how the agent was started for the session of `run`, and what the agent
    /// calls that session: for one that has not started yet, the last one before it that did. For
    /// an ACP run, the last one of the session too: its adapter may have named another session
    /// when it loaded this one, and the app goes on in that (`native_session_of`). Otherwise the
    /// run itself: a command that names another session gives its run another `session_id`.
    fn started_run_of<'a>(&'a self, run: &'a AgentRun) -> &'a AgentRun {
        let acp = run.is_acp();
        if run.launched_as.is_some() && !acp {
            return run;
        }
        self.runs
            .iter()
            .rev()
            .find(|other| {
                other.session_id == run.session_id
                    && other.launched_as.is_some()
                    && (!acp || (other.is_acp() && other.native_session_id.is_some()))
            })
            .unwrap_or(run)
    }

    /// The runs a continuation of `session_id` goes by: the latest, which it repeats, the last one
    /// that was launched (`validate_continuation`), and the last one that says how the agent was
    /// started and what it calls the session (`started_run_of`, `native_session_of`).
    fn continued_from(&self, session_id: &str) -> impl Iterator<Item = u64> {
        let last = |matches: fn(&AgentRun) -> bool| {
            let mut runs = self.runs.iter().rev();
            runs.find(|run| run.session_id == session_id && matches(run))
                .map(|run| run.id)
        };
        [
            last(|_| true),
            last(|run| run.launched),
            last(|run| run.launched_as.is_some()),
            last(|run| run.launched_as.is_some() && run.native_session_id.is_some()),
        ]
        .into_iter()
        .flatten()
    }

    /// True when "Open session" can do something for this run.
    ///
    /// The terminal starts the agent as its settings are now, so the run must have been started
    /// the same way, as for a continuation: by the same protocol, on the same system. A command
    /// started in another WSL distribution has no session in the one the agent uses now.
    pub fn can_open(&self, run: &AgentRun) -> bool {
        let started = self.started_run_of(run);
        run.session_folder_inbox().is_none()
            && self.settings.can_open_session(&started.agent_id)
            && started.agent_session_id().is_some_and(|session_id| {
                (!started.is_acp() || agents::can_open_session_id(session_id))
                    && self.agent_unchanged(started)
            })
    }

    /// The agent that started the session of `run` is still the one its settings describe.
    fn agent_unchanged(&self, run: &AgentRun) -> bool {
        self.settings
            .agents
            .iter()
            .find(|agent| agent.id == run.agent_id)
            .is_some_and(|agent| launched_like(run, agent))
    }

    /// Refused, with a notice, while an agent works in the session: this is the last look before
    /// the terminal starts, and the request may have waited for a stop. A run that has not started
    /// yet does not count. False too when the terminal could not be started.
    ///
    /// That the terminal is about to have the session is saved before it starts
    /// (`mark_opening`). Refused, with a notice, when that cannot be saved; taken back when the
    /// terminal does not start. Only one that started has it for sure (`mark_in_terminal`).
    fn open_terminal(&mut self, run: &AgentRun, cx: &mut Context<Self>) -> bool {
        let working = self.runs.iter().any(|other| {
            other.session_id == run.session_id && other.is_running() && !other.is_queued()
        });
        if working {
            raise_notice(tr("agent_run.still_working"), cx);
            return false;
        }
        // As the run is now, and as its agent is now: `run` is from when the user asked, and the
        // agent may have been edited while a stop was waited for. The terminal would then start
        // what the settings say now, on a session another agent knows.
        let Some(run) = self.get(run.id) else {
            raise_notice(tr("agent_run.run_gone"), cx);
            return false;
        };
        if !self.can_open(run) {
            raise_notice(tr("agent_run.agent_changed"), cx);
            return false;
        }
        let session_id = run.session_id.clone();
        let started = self.started_run_of(run).clone();
        let before = match self.mark_opening(&session_id, cx) {
            Ok(before) => before,
            Err(error) => {
                raise_notice(
                    tr_with("agent_run.handoff_not_saved", &[("error", error.as_str())]),
                    cx,
                );
                return false;
            }
        };
        let native_id = started.agent_session_id().unwrap_or_default();
        if open_run_session(&started, native_id, &self.settings, cx) {
            self.mark_in_terminal(&session_id, cx);
            return true;
        }
        self.take_back_from_terminal(before, cx);
        false
    }

    pub fn for_conversation<'a>(
        &'a self,
        conversation_id: &'a str,
    ) -> impl Iterator<Item = &'a AgentRun> {
        self.runs
            .iter()
            .filter(move |run| run.conversation_id == conversation_id && !run.dismissed)
    }

    pub fn for_agent(&self, agent_id: &str) -> Vec<&AgentRun> {
        self.runs
            .iter()
            .rev()
            .filter(|run| run.agent_id == agent_id)
            .collect()
    }

    pub fn session_ids(&self) -> HashSet<String> {
        self.runs.iter().map(|run| run.session_id.clone()).collect()
    }

    pub fn running_count(&self) -> usize {
        self.runs.iter().filter(|run| run.is_running()).count()
    }

    pub fn recent(&self, limit: usize) -> Vec<&AgentRun> {
        self.runs
            .iter()
            .rev()
            .filter(|run| !run.dismissed)
            .take(limit)
            .collect()
    }

    fn run_mut(&mut self, run_id: u64) -> Option<&mut AgentRun> {
        self.runs.iter_mut().find(|run| run.id == run_id)
    }

    /// False when the store refused.
    fn save_runs(&self, cx: &App) -> bool {
        let store = &self.app.read(cx).store;
        self.save_runs_and(&self.runs, &[], store).is_ok()
    }

    /// Saves the runs with the ids their sessions have now, before anything else is stored under
    /// those.
    fn save_renamed_runs(&mut self, cx: &App) {
        self.rename_unsaved = !self.save_runs(cx);
        if !self.rename_unsaved {
            mcp_bridge::runs_saved(cx);
        }
    }

    /// Stores what a session that got another id has, its wakeup and its drafts, under that id.
    /// Tried with every save of the runs until it is stored, once they are saved with that id.
    fn store_renames(&mut self, cx: &App) {
        let renamed: HashSet<String> = self
            .runs
            .iter()
            .filter(|run| !run.renamed_from.is_empty())
            .map(|run| run.session_id.clone())
            .collect();
        self.rename_unstored = false;
        for session_id in renamed {
            let wakeups = self.save_wakeups(cx);
            let stored = mcp_bridge::store_session(&session_id, cx);
            if !stored || !wakeups {
                // Unread wakeups wait for the next start of the app.
                self.rename_unstored |= mcp_bridge::can_store_sessions(cx)
                    && !(stored && self.wakeups_unread.is_some());
                continue;
            }
            for run in &mut self.runs {
                if run.session_id == session_id {
                    run.renamed_from.clear();
                }
            }
        }
    }

    /// What the store refuses is tried again with the ticks (`progress_unsaved`).
    fn persist(&mut self, cx: &App) {
        let mut saved = false;
        if self.rename_unsaved {
            self.save_renamed_runs(cx);
        }
        if !self.rename_unsaved {
            self.store_renames(cx);
            if self.held_outdated && self.wakeups_unread.is_none() {
                self.held_outdated = !self.save_wakeups_with_runs(cx);
                if !self.held_outdated {
                    wakeups::forget_unread(&mut self.runs);
                }
            }
            saved = self.save_runs(cx);
        }
        if self.in_terminal_unsaved {
            self.save_terminals(cx);
        }
        mcp_bridge::set_app_sessions(self.app_sessions(), cx);
        self.progress_saved_at = Some(Instant::now());
        self.progress_unsaved = !saved;
    }

    fn persist_progress(&mut self, cx: &App) {
        let due = self
            .progress_saved_at
            .is_none_or(|saved_at| saved_at.elapsed() >= PROGRESS_PERSIST_INTERVAL);
        if !due {
            self.progress_unsaved = true;
            return;
        }
        self.persist(cx);
    }

    pub fn start_with(
        &mut self,
        action_id: &str,
        conversation_id: &str,
        message_id: &str,
        extra: &str,
        options: StartOptions,
        cx: &mut Context<Self>,
    ) -> Result<u64, String> {
        let mut action = self
            .settings
            .actions
            .iter()
            .find(|action| action.id == action_id)
            .cloned()
            .ok_or_else(|| tr("agent_run.action_gone"))?;
        let profile = self
            .settings
            .agents
            .iter()
            .find(|profile| profile.id == action.agent_id)
            .cloned()
            .ok_or_else(|| tr("agent_run.action_agent_gone"))?;
        // Another run left this id and what it wrote is still stored under it: a new run of the
        // id would get that at the next start, and the other one what this run writes.
        if let Some(target) = &options.session
            && self
                .runs
                .iter()
                .any(|run| run.renamed_from.contains(&target.session_id))
        {
            return Err(tr("agent_run.still_working"));
        }
        let context = message_context::build(self.app.read(cx), conversation_id, message_id)
            .ok_or_else(|| tr("agent_run.message_gone"))?;
        let chosen_working_dir = options
            .working_dir
            .clone()
            .filter(|_| options.session.is_none() && options.remember_working_dir);
        if let Some(target) = &options.session {
            action.working_dir = target.working_dir.clone();
        } else if let Some(working_dir) = &options.working_dir {
            action.working_dir = working_dir.clone();
        }
        let (session_id, prompt) = match &options.session {
            Some(target) => {
                let session_id = target.session_id.clone();
                let prompt =
                    agents::build_session_prompt(&context, extra, &session_id, &profile.id);
                (session_id, prompt)
            }
            None => {
                let session_id = agents::new_session_id();
                let prompt = agents::build_prompt(&action, &context, extra, &session_id, &profile);
                (session_id, prompt)
            }
        };
        if options.session.is_none() {
            action.working_dir = action.working_dir_for_session(&session_id);
        }
        let inbox = options
            .session
            .as_ref()
            .and_then(|target| target.inbox.clone());
        let native_session_id = options
            .session
            .as_ref()
            .and_then(|target| self.native_session_of(&target.session_id));
        let run_id = self.next_id;
        self.next_id += 1;
        self.runs.push(AgentRun {
            id: run_id,
            action_id: action.id.clone(),
            action_label: super::display_action_label(&action.label),
            agent_id: profile.id.clone(),
            agent_name: profile.name.clone(),
            conversation_id: conversation_id.to_owned(),
            message_id: message_id.to_owned(),
            chat_title: context.chat.clone(),
            sender_name: context.sender.clone(),
            session_id,
            working_dir: action.working_dir.clone(),
            extra: extra.to_owned(),
            state: RunState::Running,
            current_step: tr("agent_run.starting"),
            steps: Vec::new(),
            final_text: String::new(),
            started_at: Utc::now(),
            ended_at: None,
            expanded: false,
            dismissed: false,
            process_id: None,
            process_identity: None,
            pending_prompt: inbox.is_none().then(|| prompt.clone()),
            sent_to: options.session.clone(),
            launch_session_id: None,
            api_destination: None,
            launched: false,
            launched_as: None,
            native_session_id,
            unconfirmed_stop: false,
            stop_left: None,
            failed_by_stop: false,
            ended_with: None,
            renamed_from: Vec::new(),
            ended_wakeup: None,
            while_unread: Default::default(),
            stop_asked: false,
            unaccepted_prompt: None,
            pending_revisions: Vec::new(),
        });
        if mcp_bridge::endpoint(cx).is_none()
            && let Some(run) = self.run_mut(run_id)
        {
            run.push_step(tr("agent_run.mcp_off"));
        }
        match inbox {
            Some(inbox) => self.deliver(run_id, inbox, profile.environment.clone(), prompt, cx),
            None => self.dispatch(run_id, cx),
        }
        if let Some(working_dir) = chosen_working_dir {
            self.update_settings(
                |settings| settings.remember_working_dir(&profile.id, &working_dir),
                cx,
            );
        }
        self.persist(cx);
        self.ensure_ticking(cx);
        cx.notify();
        Ok(run_id)
    }

    fn deliver(
        &mut self,
        run_id: u64,
        inbox: InboxTarget,
        environment: agents::Environment,
        prompt: String,
        cx: &mut Context<Self>,
    ) {
        let session_name = inbox
            .session
            .name
            .clone()
            .unwrap_or_else(|| inbox.session.session_id.clone());
        let resumable = !inbox.in_session_folder;
        cx.spawn(async move |this, cx| {
            let fallback_prompt = prompt.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    agents::deliver(&environment, &inbox.sessions_dir, &inbox.session, &prompt)
                })
                .await;
            this.update(cx, |runs, cx| {
                runs.finish_delivery(
                    run_id,
                    &session_name,
                    fallback_prompt,
                    resumable,
                    result,
                    cx,
                )
            })
            .ok();
        })
        .detach();
    }

    fn finish_delivery(
        &mut self,
        run_id: u64,
        session_name: &str,
        prompt: String,
        resumable: bool,
        result: Result<(), agents::DeliveryError>,
        cx: &mut Context<Self>,
    ) {
        let status = match result {
            Ok(()) => RunStatus::Completed {
                final_text: delivered_text(),
            },
            Err(agents::DeliveryError::SessionGone) if resumable => {
                if let Some(run) = self.run_mut(run_id).filter(|run| run.is_running()) {
                    run.pending_prompt = Some(prompt);
                    run.push_step(resuming_step());
                    self.dispatch(run_id, cx);
                    self.persist(cx);
                    cx.notify();
                }
                return;
            }
            Err(error) => RunStatus::Failed {
                message: error.to_string(),
                stderr_tail: Vec::new(),
            },
        };
        let delivered = matches!(status, RunStatus::Completed { .. });
        self.finish(
            run_id,
            Some(RunOutcome {
                status,
                exit_code: None,
                stop_unconfirmed: false,
            }),
            cx,
        );
        if delivered && let Some(run) = self.run_mut(run_id) {
            run.current_step = tr_with("agent_run.delivered_to", &[("name", &session_name)]);
            self.persist(cx);
        }
    }

    fn dispatch(&mut self, run_id: u64, cx: &mut Context<Self>) {
        let Some(session_id) = self.get(run_id).map(|run| run.session_id.clone()) else {
            return;
        };
        match self.lanes.admit(&session_id, run_id) {
            Admit::Launch => self.launch(run_id, cx),
            Admit::Queued => {
                if let Some(run) = self.run_mut(run_id) {
                    run.push_step(QUEUED_STEP.to_owned());
                }
            }
        }
    }

    fn release(&mut self, session_id: &str, cx: &mut Context<Self>) {
        let runs = &self.runs;
        let next = self.lanes.next(session_id, |run_id| {
            runs.iter().any(|run| run.id == run_id && run.is_queued())
        });
        if let Some(next) = next {
            self.launch(next, cx);
        }
    }

    fn finish_kill(&mut self, kill: Option<Kill>, cx: &mut Context<Self>) {
        let Some(session_id) = kill.and_then(|kill| self.lanes.kill_done(kill)) else {
            return;
        };
        self.open_deferred_for(&session_id, cx);
        self.release(&session_id, cx);
    }

    fn open_deferred_for(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if self.lanes.has_kills_pending(session_id) {
            return;
        }
        // One terminal for the session, however many of its runs asked for it meanwhile.
        let latest = self.take_deferred_opens(session_id).into_iter().max();
        if let Some(run) = latest.and_then(|run_id| self.get(run_id).cloned()) {
            self.open_and_cancel(&run, cx);
        }
    }

    /// Takes the requests to open `session_id` that wait for its stops.
    fn take_deferred_opens(&mut self, session_id: &str) -> Vec<u64> {
        let ready: Vec<u64> = self
            .open_deferred
            .iter()
            .copied()
            .filter(|run_id| {
                self.get(*run_id)
                    .is_some_and(|run| run.session_id == session_id)
            })
            .collect();
        for run_id in &ready {
            self.open_deferred.remove(run_id);
        }
        ready
    }

    /// The stop of what `run_id` left when the app ended last, counted since the start.
    fn run_kill(&mut self, run_id: u64, stop: Option<agents::ProcessStop>, cx: &mut Context<Self>) {
        let kill = self.startup_stops.remove(&run_id);
        cx.spawn(async move |this, cx| {
            let stop = kills::execute(stop).await;
            this.update(cx, |runs, cx| {
                runs.note_stop(run_id, stop, cx);
                runs.finish_kill(kill, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Opens a session in a terminal, once no process of it can still be running. Refused while
    /// the agent works in it: two processes must not write to one session.
    pub fn open_finished(&mut self, run: &AgentRun, cx: &mut Context<Self>) {
        let working = self
            .runs
            .iter()
            .any(|other| other.session_id == run.session_id && other.is_running());
        if working {
            raise_notice(tr("agent_run.still_working"), cx);
            return;
        }
        if self.lanes.has_kills_pending(&run.session_id) {
            self.open_deferred.insert(run.id);
            return;
        }
        self.open_and_cancel(run, cx);
    }

    /// Opens the session of `run` in a terminal once no process of it can still be running: for
    /// Open session, Stop and open session, and the requests that waited for a stop. What was sent
    /// to the session meanwhile waits in it and would start beside the terminal: the handoff
    /// cancels it (`open_and_cancel_now`).
    fn open_and_cancel(&mut self, run: &AgentRun, cx: &mut Context<Self>) {
        if self.unconfirmed_of(&run.session_id).next().is_none() {
            self.open_and_cancel_now(run, cx);
            return;
        }
        let run = run.clone();
        self.confirm_stops(&run.session_id.clone(), cx, move |runs, confirmed, cx| {
            if !confirmed {
                raise_notice(tr("agent_run.stop_unconfirmed"), cx);
                return;
            }
            // Asked for again while this stop was under way. Those requests wait for it to be
            // counted done and would then open the session in a second terminal: this one answers
            // them.
            runs.take_deferred_opens(&run.session_id);
            runs.open_and_cancel_now(&run, cx);
        });
    }

    fn open_and_cancel_now(&mut self, run: &AgentRun, cx: &mut Context<Self>) {
        if !self.open_terminal(run, cx) {
            return;
        }
        let waiting = self.lanes.drain_waiting(&run.session_id);
        // Before the handoff: the run that said when the agent wakes up then says that it waits.
        self.hold_drained_wakeups(&waiting);
        self.terminal_started(&run.session_id, cx);
        for run_id in &waiting {
            if let Some(waiting_run) = self.run_mut(*run_id) {
                waiting_run.pending_prompt = None;
            }
            self.finish(
                *run_id,
                Some(RunOutcome {
                    status: RunStatus::Stopped,
                    exit_code: None,
                    stop_unconfirmed: false,
                }),
                cx,
            );
            if let Some(waiting_run) = self.run_mut(*run_id) {
                waiting_run.current_step = opened_notice();
            }
        }
        if !waiting.is_empty() {
            self.persist(cx);
            raise_notice(opened_notice(), cx);
        }
        self.release(&run.session_id, cx);
    }

    fn launch(&mut self, run_id: u64, cx: &mut Context<Self>) {
        let Some(run) = self.get(run_id).cloned() else {
            return;
        };
        if self.unconfirmed_of(&run.session_id).next().is_some() {
            self.confirm_stops(&run.session_id, cx, move |runs, confirmed, cx| {
                // Stopped by the user while it waited.
                if !runs.get(run_id).is_some_and(AgentRun::is_queued) {
                    return;
                }
                if confirmed {
                    runs.launch(run_id, cx);
                    return;
                }
                runs.mark_launching(run_id, None);
                runs.finish(
                    run_id,
                    Some(failed_outcome(tr("agent_run.stop_unconfirmed"))),
                    cx,
                );
            });
            return;
        }
        let prompt = if let Some(revisions) = self.resuming_revisions.get_mut(&run_id) {
            revisions.retain(|revision| wakeups::still_waits(revision, cx));
            if revisions.is_empty() {
                self.finish(
                    run_id,
                    Some(RunOutcome {
                        status: RunStatus::Stopped,
                        exit_code: None,
                        stop_unconfirmed: false,
                    }),
                    cx,
                );
                return;
            }
            revisions
                .iter()
                .map(|revision| revision.prompt.as_str())
                .collect::<Vec<_>>()
                .join("\n\n")
        } else {
            run.pending_prompt.clone().unwrap_or_default()
        };
        if let Some(profile) = self
            .settings
            .agents
            .iter()
            .find(|agent| agent.id == run.agent_id)
            .cloned()
            .filter(|profile| profile.is_chat())
        {
            self.mark_launching(run_id, Some(prompt.clone()));
            if let Err(message) = self.validate_continuation(&run, &profile) {
                self.finish(run_id, Some(failed_outcome(message)), cx);
                self.persist(cx);
                return;
            }
            if let Err(outcome) = self.persist_carried(run_id, cx) {
                self.finish(run_id, Some(outcome), cx);
                return;
            }
            let endpoint = mcp_bridge::session_endpoint(&run.session_id, cx);
            self.spawn_chat(run_id, profile, prompt, endpoint, cx);
            // An API agent keeps no session: the request is the prompt.
            self.accept(run_id, cx);
            self.persist(cx);
            return;
        }
        let mut run = run;
        if run.sent_to.is_some() {
            // Looked up now, not when the run was queued: the run before it may have been given
            // another session by its adapter since.
            run.native_session_id = self.native_session_of(&run.session_id);
            if let Some(stored) = self.run_mut(run_id) {
                stored.native_session_id = run.native_session_id.clone();
            }
        }
        let planned = self.launch_plan(&run, &prompt, cx);
        self.mark_launching(run_id, Some(prompt.clone()));
        match planned {
            // What the prompt carries is kept until the agent has it (`accept`).
            Ok(launch) => self.spawn(run_id, launch, cx),
            Err(message) => self.finish(run_id, Some(failed_outcome(message)), cx),
        }
        self.persist(cx);
    }

    /// Rejects a continuation (`sent_to`) whose action now points to a different or incompatible
    /// backend (for example an ACP session reassigned to an API agent or another CLI profile).
    ///
    /// An API agent keeps no session: what continues one of its runs (feedback on its draft, a
    /// wakeup, Retry) is a new request, and it goes only to the agent and the address that got
    /// the run before it. Without such a run in the session, or when a command started it, the
    /// message would reach an agent that was never given it.
    fn validate_continuation(&self, run: &AgentRun, profile: &AgentProfile) -> Result<(), String> {
        if run.sent_to.is_none() {
            return Ok(());
        }
        let compatible = if profile.is_chat() {
            let destination = profile.destination();
            self.runs
                .iter()
                .rev()
                .find(|earlier| {
                    earlier.id != run.id && earlier.session_id == run.session_id && earlier.launched
                })
                .is_some_and(|earlier| {
                    earlier.launched_as.is_none()
                        && earlier.agent_id == profile.id
                        // Saved before the address was: the agent's id has to do.
                        && earlier
                            .api_destination
                            .as_ref()
                            .is_none_or(|sent_to| Some(sent_to) == destination.as_ref())
                })
        } else {
            self.command_continues(run, Some(run.id), profile)
        };
        if compatible {
            Ok(())
        } else {
            Err(tr("agent_run.agent_changed"))
        }
    }

    /// The command `profile` can continue the session of `run`. `continuing` is the run that is
    /// to do it, which says nothing about the session yet.
    fn command_continues(
        &self,
        run: &AgentRun,
        continuing: Option<u64>,
        profile: &AgentProfile,
    ) -> bool {
        // A session an API agent answered in is no session a command knows: it would be
        // handed a follow-up to a conversation it never had. Runs saved before the address
        // was have no mark and pass, like command sessions saved before the launch was.
        // The last run that was started counts, as for an API agent: where a command ran
        // after the API agent, the session is the command's.
        let from_api = self
            .runs
            .iter()
            .rev()
            .find(|earlier| {
                Some(earlier.id) != continuing
                    && earlier.session_id == run.session_id
                    && earlier.launched
            })
            .is_some_and(|earlier| {
                earlier.launched_as.is_none() && earlier.api_destination.is_some()
            });
        let started = self.started_run_of(run);
        let acp = started.is_acp() || profile.output == agents::OutputFormat::Acp;
        // A command's session is on the system that started it: another distribution, say
        // after the default one changed, has no such session and must not get the prompt.
        let same_system = started
            .launched_as
            .as_ref()
            .is_none_or(|launched| launched.environment == profile.environment.resolved());
        !from_api && same_system && (!acp || launched_like(started, profile))
    }

    /// The runs of the agent, newest first, whose session a new message to the agent as it is
    /// now could continue. A session the agent was edited away from is left out: the launch
    /// would refuse it (`validate_continuation`), after the user picked it.
    pub fn continuable_for_agent(&self, agent_id: &str) -> Vec<&AgentRun> {
        let Some(profile) = self
            .settings
            .agents
            .iter()
            .find(|profile| profile.id == agent_id)
        else {
            return Vec::new();
        };
        self.for_agent(agent_id)
            .into_iter()
            .filter(|run| profile.is_chat() || self.command_continues(run, None, profile))
            .collect()
    }

    fn launch_plan(&self, run: &AgentRun, prompt: &str, cx: &App) -> Result<Launch, String> {
        let action = self
            .settings
            .actions
            .iter()
            .find(|action| action.id == run.action_id)
            .cloned()
            .ok_or_else(|| tr("agent_run.action_gone"))?;
        let profile = self
            .settings
            .agents
            .iter()
            .find(|profile| profile.id == run.agent_id)
            .ok_or_else(|| tr("agent_run.agent_gone"))?;
        self.validate_continuation(run, profile)?;
        let action = AgentAction {
            working_dir: run.working_dir.clone(),
            ..action
        };
        let endpoint = mcp_bridge::session_endpoint(&run.session_id, cx);
        plan_for(profile, &action, prompt, run, endpoint.as_ref())
            .map(|plan| Launch::new(plan, profile, endpoint))
            .map_err(|error| describe_invocation(&error))
    }

    /// The run is sent with `prompt`, or not at all.
    fn mark_launching(&mut self, run_id: u64, prompt: Option<String>) {
        if let Some(run) = self.run_mut(run_id) {
            run.pending_prompt = None;
            if prompt.is_none() {
                run.pending_revisions.clear();
            }
            run.unaccepted_prompt = prompt;
            if run.current_step == QUEUED_STEP {
                run.started_at = Utc::now();
                run.push_step(tr("agent_run.starting"));
            }
        }
    }

    /// The resumed prompt already carries the revision feedback. Drop the matching
    /// unseen outcomes only once the agent has the prompt (`accept`), so a launch that
    /// fails before can still deliver them on the next tool call.
    fn forget_resumed_revision_outcomes(&self, run_id: u64, cx: &App) {
        let Some(run) = self.get(run_id) else {
            return;
        };
        let Some(revisions) = self.resuming_revisions.get(&run_id) else {
            return;
        };
        let proposal_ids: Vec<&str> = revisions
            .iter()
            .map(|revision| revision.proposal_id.as_str())
            .collect();
        let writers = vec![format!("session:{}", run.session_id)];
        crate::agent_api::forget_unseen_outcomes(&proposal_ids, &writers, cx);
    }

    fn spawn_chat(
        &mut self,
        run_id: u64,
        profile: AgentProfile,
        prompt: String,
        endpoint: Option<McpEndpoint>,
        cx: &mut Context<Self>,
    ) {
        let (updates_sender, mut updates) = mpsc::unbounded_channel();
        let (stop_sender, stop_receiver) = oneshot::channel();
        self.stops.insert(run_id, stop_sender);
        if let Some(endpoint) = &endpoint {
            self.run_tokens.insert(run_id, endpoint.token.clone());
        }
        let session_id = if let Some(run) = self.run_mut(run_id) {
            run.launch_session_id = Some(run.session_id.clone());
            run.launched = true;
            run.api_destination = profile.destination();
            run.session_id.clone()
        } else {
            agents::new_session_id()
        };
        let outcome = runtime::spawn(super::chat_run::run_chat(
            profile,
            session_id,
            prompt,
            endpoint,
            updates_sender,
            stop_receiver,
        ));
        cx.spawn(async move |this, cx| {
            while let Some(update) = updates.recv().await {
                if this
                    .update(cx, |runs, cx| runs.apply_update(run_id, update, cx))
                    .is_err()
                {
                    return;
                }
            }
            let outcome = outcome.await.ok();
            let ended = this.update(cx, |runs, cx| runs.agent_ended(run_id, outcome.clone(), cx));
            if let Ok(settled) = ended {
                settled.await;
            }
            this.update(cx, |runs, cx| runs.finish(run_id, outcome, cx))
                .ok();
        })
        .detach();
    }

    fn spawn(&mut self, run_id: u64, launch: Launch, cx: &mut Context<Self>) {
        let Launch {
            mut plan,
            format,
            mut launched_as,
            session_token,
        } = launch;
        // An ACP adapter gets the Teams tools over the protocol, with a token of this run alone:
        // it must not see the user's own, and cannot act as another session.
        if let Some(acp) = plan.acp.as_mut() {
            let store = &self.app.read(cx).store;
            acp.mcp = self
                .get(run_id)
                .filter(|_| launched_as.teams_mcp)
                .and_then(|run| {
                    mcp_bridge::run_endpoint(&run.agent_id, &run.session_id, store, cx)
                });
            launched_as.teams_mcp = acp.mcp.is_some();
            if let Some(endpoint) = &acp.mcp {
                self.run_tokens.insert(run_id, endpoint.token.clone());
                self.withhold_carried(run_id, cx);
            }
        } else if let Some(token) = session_token {
            self.run_tokens.insert(run_id, token);
        }
        let (updates_sender, mut updates) = mpsc::unbounded_channel();
        let (stop_sender, stop_receiver) = oneshot::channel();
        self.stops.insert(run_id, stop_sender);
        if let Some(run) = self.run_mut(run_id) {
            run.launch_session_id = Some(run.session_id.clone());
            run.launched_as = Some(LaunchedAs {
                at: Some(Utc::now()),
                ..launched_as
            });
        }
        // Saved before the process exists: an agent in WSL is found by its marker, also after an
        // app that ended right after the start. One on this computer is known once its id is
        // saved, with its first report (ADR 0074 on what that leaves).
        if let Err(outcome) = self.persist_carried(run_id, cx) {
            self.finish(run_id, Some(outcome), cx);
            return;
        }
        let outcome = runtime::spawn(agents::run(plan, format, updates_sender, stop_receiver));
        cx.spawn(async move |this, cx| {
            while let Some(update) = updates.recv().await {
                if this
                    .update(cx, |runs, cx| runs.apply_update(run_id, update, cx))
                    .is_err()
                {
                    return;
                }
            }
            let outcome = outcome.await.ok();
            let ended = this.update(cx, |runs, cx| runs.agent_ended(run_id, outcome.clone(), cx));
            if let Ok(settled) = ended {
                settled.await;
            }
            this.update(cx, |runs, cx| runs.finish(run_id, outcome, cx))
                .ok();
        })
        .detach();
    }

    /// Saves what the agent of `run_id` ended with, then waits for the writes of its session
    /// (`writes_settled`). The run stays running until `finish`, but an app that ends meanwhile
    /// ends it with this outcome at its next start (`end_waiting_runs`): its turn is over, and is
    /// not resumed. Saved with it: the feedback it sent, and whether a write was pending.
    fn agent_ended(
        &mut self,
        run_id: u64,
        outcome: Option<RunOutcome>,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = ()> + use<> {
        let resuming = self.resuming.contains(&run_id);
        let carried = self
            .resuming_revisions
            .get(&run_id)
            .into_iter()
            .flatten()
            .map(|revision| {
                (
                    revision.conversation_id.clone(),
                    revision.proposal_id.clone(),
                )
            })
            .collect();
        let (writes_pending, settled) = self.writes_settled(run_id, cx);
        if let Some(run) = self.run_mut(run_id).filter(|run| run.is_running()) {
            run.ended_with = Some(EndedWith {
                outcome,
                at: Utc::now(),
                resuming,
                carried,
                writes_pending,
            });
            self.persist(cx);
        }
        settled
    }

    /// Takes back the token the run's agent was given, now that it has ended, and resolves once
    /// the Teams MCP server has handled the calls that may write from the run's session and that
    /// it took up before. The run ends, and its session is free for the next run, only then: a
    /// call whose connection failed, or whose agent was stopped or ended in the middle of it, is
    /// still finished by the server, and its draft would replace the one of a newer run. A call
    /// whose request was still on its way is refused when it arrives, and the next run gets a
    /// token of its own. The bool tells whether such a call was still being handled.
    fn writes_settled(
        &mut self,
        run_id: u64,
        cx: &App,
    ) -> (bool, impl Future<Output = ()> + use<>) {
        let credentials = self.run_tokens.get(&run_id).cloned().into_iter().collect();
        let session_ids = self
            .get(run_id)
            .map(|run| {
                let mut ids = vec![run.session_id.clone()];
                // Calls made before the agent named the session another id.
                ids.extend(
                    run.launch_session_id
                        .clone()
                        .filter(|id| *id != run.session_id),
                );
                ids
            })
            .unwrap_or_default();
        mcp_bridge::end_run(credentials, session_ids, cx)
    }

    fn apply_update(&mut self, run_id: u64, update: RunUpdate, cx: &mut Context<Self>) {
        let event = match update {
            RunUpdate::Event(event) => event,
            RunUpdate::Started {
                process_id,
                identity,
            } => {
                if let Some(run) = self.run_mut(run_id) {
                    // A command has its prompt and its session once it runs. An ACP agent has
                    // them only once its adapter loaded the session and took up the prompt
                    // (`PromptSent`): its start alone takes nothing back from a terminal.
                    let sent = !run.launched || run.unaccepted_prompt.is_some();
                    let accepted = sent && !run.is_acp();
                    // A command the app resumes: it had its prompt before, and has its session now.
                    let resumed = (!sent && !run.is_acp()).then(|| run.session_id.clone());
                    run.process_id = Some(process_id);
                    run.process_identity = identity;
                    run.launched = true;
                    if accepted {
                        // Saved with the start: the agent has it from then on.
                        self.prompt_taken(run_id);
                    }
                    self.persist(cx);
                    if accepted {
                        self.accept(run_id, cx);
                    }
                    if let Some(session_id) = resumed {
                        self.release_held_wakeup(&session_id, cx);
                    }
                }
                return;
            }
            RunUpdate::PromptSent => {
                self.accept(run_id, cx);
                // Last: a call of its agent finds what the run brought it marked as had.
                if let Some(token) = self.run_tokens.get(&run_id) {
                    mcp_bridge::prompt_taken(token, cx);
                }
                return;
            }
            RunUpdate::StopFailed(left) => {
                if let Some(run) = self.run_mut(run_id) {
                    run.stop_left = Some(left);
                    self.persist(cx);
                }
                return;
            }
        };
        let Some(run) = self.run_mut(run_id) else {
            return;
        };
        match event {
            RunEvent::Step(text) => {
                run.push_step(text);
                self.persist_progress(cx);
            }
            RunEvent::Text(text) => {
                run.current_step = truncated(first_line(&text), TEXT_STEP_CHARS)
            }
            RunEvent::ApiRetry { message, retry_in } => {
                run.current_step = api_retry_text(&message, retry_in)
            }
            RunEvent::SessionId(session_id) if run.is_acp() => {
                if run.native_session_id.as_deref() == Some(session_id.as_str()) {
                    return;
                }
                run.native_session_id = Some(session_id);
                self.persist(cx);
            }
            RunEvent::SessionId(session_id) if session_id != run.session_id => {
                self.rename_session(run_id, &session_id, cx);
            }
            _ => return,
        }
        cx.notify();
    }

    /// The agent of `run_id` goes on with its session as `to`. The runs are saved first of all,
    /// with what is left to store (`renamed_from`): the next start of the app finishes by that
    /// what this one did not get to. While they cannot be saved, nothing else is stored under
    /// the new id (`rename_unsaved`): a run saved under the old one would never find it.
    ///
    /// The session keeps its id when the new one is another session's: what waits for one would
    /// be the other's, and each could write as the other. The run then only knows it as what its
    /// CLI calls the session, as for ACP.
    fn rename_session(&mut self, run_id: u64, to: &str, cx: &mut Context<Self>) {
        let taken = self.wakeup_of(to).is_some()
            || mcp_bridge::session_in_use(to, cx)
            || self.runs.iter().any(|run| {
                run.id != run_id
                    && (run.session_id == to
                        || run.launch_session_id.as_deref() == Some(to)
                        || run.renamed_from.iter().any(|id| id == to))
            });
        let Some(run) = self.run_mut(run_id) else {
            return;
        };
        if taken {
            log::warn!("agents: a run reported the id of another session; it keeps its own");
            run.native_session_id = Some(to.to_owned());
            self.persist(cx);
            return;
        }
        let from = std::mem::replace(&mut run.session_id, to.to_owned());
        run.native_session_id = None;
        let mut renamed_from = std::mem::take(&mut run.renamed_from);
        for run in self.runs.iter_mut().filter(|run| run.session_id == from) {
            // Also what an earlier run in the session still has to store under its id.
            renamed_from.append(&mut run.renamed_from);
        }
        renamed_from.push(from.clone());
        if let Some(run) = self.run_mut(run_id) {
            run.renamed_from = renamed_from;
        }
        self.move_lane(&from, to, cx);
        self.save_renamed_runs(cx);
        mcp_bridge::rename_session(&from, to, !self.rename_unsaved, cx);
        self.persist(cx);
        self.ensure_ticking(cx);
    }

    fn move_lane(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        // Also those that wait for Retry (`wakeups::end_handed_off`), or keep a wakeup for it.
        let waits = |run: &AgentRun| run.keeps_prompt() || self.woke_for.contains_key(&run.id);
        let kept: Vec<u64> = self
            .runs
            .iter()
            .filter(|run| run.session_id == from && run.is_finished() && waits(run))
            .map(|run| run.id)
            .collect();
        for run_id in self.lanes.rename(from, to).into_iter().chain(kept) {
            if let Some(run) = self.run_mut(run_id) {
                run.session_id = to.to_owned();
                run.native_session_id = None;
                if let Some(target) = run.sent_to.as_mut() {
                    target.session_id = to.to_owned();
                }
            }
        }
        if let Some(held) = self.held_revisions.remove(from) {
            self.held_revisions
                .entry(to.to_owned())
                .or_default()
                .extend(held);
        }
        self.rename_wakeups(from, to, cx);
    }

    fn finish(&mut self, run_id: u64, outcome: Option<RunOutcome>, cx: &mut Context<Self>) {
        self.stops.remove(&run_id);
        // Also asked once the agent had ended, while the run waited for a write (`agent_ended`).
        // The run then ends as its agent did, but nothing goes on by itself.
        let stop_asked = self.stopping.remove(&run_id);
        let was_resuming = self.resuming.remove(&run_id);
        if let Some(token) = self.run_tokens.remove(&run_id) {
            mcp_bridge::revoke_token(&token, cx);
        }
        // After its token is gone, so no late call of its agent gets them.
        crate::agent_api::release_carried(run_id, cx);
        let wakeup_step = self
            .get(run_id)
            .and_then(|run| self.wakeup_step(&run.session_id));
        let kill_pending = self
            .get(run_id)
            .is_some_and(|run| self.lanes.has_kills_pending(&run.session_id));
        let Some(run) = self.run_mut(run_id).filter(|run| run.is_running()) else {
            return;
        };
        let user_stopped = outcome
            .as_ref()
            .is_some_and(|outcome| outcome.status == RunStatus::Stopped);
        run.end_with(outcome, Utc::now(), wakeup_step, was_resuming, kill_pending);
        let failed_or_done = run.state != RunState::Stopped;
        let snapshot = run.clone();
        // A run that failed keeps what it carried for Retry (`resend`): its feedback, and its
        // wakeup, which stays saved too when its agent never had the prompt. Done or stopped by
        // the user, both are spent.
        let failed = matches!(snapshot.state, RunState::Failed { .. }) && !user_stopped;
        if let Some(revisions) = self.resuming_revisions.remove(&run_id) {
            if snapshot.state == RunState::Done {
                for revision in revisions {
                    crate::agent_api::mark_revision_delivered(
                        &revision.conversation_id,
                        &revision.proposal_id,
                        cx,
                    );
                }
            } else if failed {
                self.resuming_revisions.insert(run_id, revisions);
            }
        }
        if !failed {
            self.end_wakeup_of(run_id, cx);
        }
        self.prune_finished(cx);
        self.persist(cx);
        if failed_or_done {
            cx.emit(AgentRunsEvent::Finished(run_id));
        }
        let session_id = snapshot.session_id.clone();
        let was_active = self.lanes.finished(&session_id, run_id);
        if was_active
            && self
                .lanes
                .get(&session_id)
                .is_some_and(|lane| lane.active.is_empty())
        {
            mcp_bridge::revoke_session_token(&session_id, cx);
            if let Some(launch_session_id) = &snapshot.launch_session_id {
                mcp_bridge::revoke_session_token(launch_session_id, cx);
            }
        }
        if self.open_after_stop.remove(&run_id) {
            if self.lanes.has_kills_pending(&session_id) {
                self.open_deferred.insert(run_id);
            } else {
                self.open_and_cancel(&snapshot, cx);
            }
        }
        if was_resuming {
            self.resume_next(cx);
        }
        if was_active {
            self.release(&session_id, cx);
        }
        if let Some(held) = self.held_revisions.remove(&session_id)
            && !user_stopped
            && !stop_asked
        {
            self.resume_with_revisions(&session_id, held, cx);
        }
        cx.notify();
    }

    /// Keeps the last [`run_store::RUNS_HISTORY_LIMIT`] finished runs, as `save_runs` does. A run
    /// with something left to do stays (`AgentRun::is_settled`), and so does one that keeps a
    /// saved wakeup for Retry, and neither takes a place: without its run that wakeup would have
    /// to run again by itself, and fail again while no one asked for it.
    fn prune_finished(&mut self, cx: &App) {
        wakeups::forget_answered(&mut self.runs, cx);
        let carriers = self.wakeup_carriers();
        let counted = |run: &AgentRun| run.is_settled() && !carriers.contains(&run.id);
        let finished = self.runs.iter().filter(|&run| counted(run)).count();
        let mut excess = finished.saturating_sub(run_store::RUNS_HISTORY_LIMIT);
        let mut pruned = Vec::new();
        self.runs.retain(|run| {
            if excess > 0 && counted(run) {
                excess -= 1;
                pruned.push(run.id);
                return false;
            }
            true
        });
        for run_id in pruned {
            self.forget_carried(run_id);
        }
    }

    /// A run is in progress, or something is still to be saved.
    fn needs_ticks(&self) -> bool {
        self.running_count() > 0 || self.saves_unfinished()
    }

    fn saves_unfinished(&self) -> bool {
        self.progress_unsaved
            || self.in_terminal_unsaved
            || self.rename_unsaved
            || self.rename_unstored
            || (self.held_outdated && self.wakeups_unread.is_none())
    }

    fn ensure_ticking(&mut self, cx: &mut Context<Self>) {
        if self.ticking || !self.needs_ticks() {
            return;
        }
        self.ticking = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let keep_going = this
                    .update(cx, |runs, cx| {
                        if runs.saves_unfinished() {
                            runs.persist_progress(cx);
                        }
                        runs.ticking = runs.needs_ticks();
                        if runs.ticking {
                            cx.notify();
                        }
                        runs.ticking
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn stop(&mut self, run_id: u64, cx: &mut Context<Self>) {
        if self.stopping.contains(&run_id) {
            return;
        }
        if let Some(session_id) = self.get(run_id).map(|run| run.session_id.clone()) {
            // Not as a run that waits with the wakeup: this one is stopped below.
            // Nor is the prompt of an agent that is being stopped sent again after a restart, or
            // that of a run that waits (`end_stopped_waiting`): the app may end before that.
            let mut asked = self.prompt_taken(run_id);
            if let Some(run) = self.run_mut(run_id).filter(|run| run.is_running()) {
                asked |= !std::mem::replace(&mut run.stop_asked, true);
            }
            if asked {
                self.persist(cx);
            }
            self.woke_for.remove(&run_id);
            self.cancel_wakeup(&session_id, cx);
        }
        if let Some(stop) = self.stops.remove(&run_id) {
            self.stopping.insert(run_id);
            let _ = stop.send(());
            if let Some(run) = self.run_mut(run_id) {
                run.current_step = tr("agent_run.stopping");
                run.stop_asked = true;
            }
            self.persist(cx);
            cx.notify();
        } else if self.get(run_id).is_some_and(AgentRun::is_queued) {
            let session_id = self.get(run_id).map(|run| run.session_id.clone());
            if let Some(session_id) = session_id {
                self.lanes.remove_waiting(&session_id, run_id);
            }
            self.keep_startup_stop(run_id);
            if let Some(run) = self.run_mut(run_id) {
                run.pending_prompt = None;
            }
            self.finish(
                run_id,
                Some(RunOutcome {
                    status: RunStatus::Stopped,
                    exit_code: None,
                    stop_unconfirmed: false,
                }),
                cx,
            );
        } else if self.resuming.contains(&run_id) || self.resume_queue.contains(&run_id) {
            let was_queued_for_resume = self.resume_queue.contains(&run_id);
            let orphan_stop = self
                .get(run_id)
                .and_then(|run| kills::launch_stop(&self.settings, run));
            self.resume_queue.retain(|queued| *queued != run_id);
            // What ran before the restart is only being stopped now. Saved as not stopped, which
            // keeps the run and what its stop needs, until that is confirmed: the app may end
            // again first, and the session must not be used beside a process that is still there.
            if orphan_stop.is_some()
                && let Some(run) = self.run_mut(run_id)
            {
                run.mark_stop_pending();
            }
            self.finish(
                run_id,
                Some(RunOutcome {
                    status: RunStatus::Stopped,
                    exit_code: None,
                    stop_unconfirmed: false,
                }),
                cx,
            );
            if was_queued_for_resume {
                self.run_kill(run_id, orphan_stop, cx);
            }
        }
    }

    /// The waiting run `run_id` is about to end. When the app ended before its agent had the
    /// prompt, that agent of before is only being stopped now: saved as not stopped until that is
    /// confirmed, as for a run that was to be resumed (`stop`).
    fn keep_startup_stop(&mut self, run_id: u64) {
        let Some(run) = self.get(run_id).filter(|run| self.startup_stop_of(run)) else {
            return;
        };
        let run_id = run.id;
        if let Some(run) = self.run_mut(run_id) {
            run.mark_stop_pending();
        }
    }

    fn startup_stop_of(&self, run: &AgentRun) -> bool {
        run.is_queued()
            && run.launched
            && self.lanes.has_kills_pending(&run.session_id)
            && kills::launch_stop(&self.settings, run).is_some()
    }

    pub fn stop_and_open_session(&mut self, run_id: u64, cx: &mut Context<Self>) {
        let Some(run) = self.get(run_id).cloned() else {
            return;
        };
        if run.is_finished() {
            if self.lanes.has_kills_pending(&run.session_id) {
                self.open_deferred.insert(run_id);
            } else {
                self.open_and_cancel(&run, cx);
            }
            return;
        }
        if !run.is_queued() {
            self.open_after_stop.insert(run_id);
        }
        self.stop(run_id, cx);
    }

    /// Starts the run again once its process is known to be gone. Until then, and when it cannot
    /// be stopped, the old run stays on screen and nothing starts beside it.
    pub fn retry_when_stopped(&mut self, run_id: u64, cx: &mut Context<Self>) {
        let Some(run) = self.get(run_id).cloned() else {
            raise_notice(tr("agent_run.run_gone"), cx);
            return;
        };
        let settled = !self.lanes.has_kills_pending(&run.session_id)
            && self.unconfirmed_of(&run.session_id).next().is_none();
        if settled {
            self.retry_or_say_why(run_id, cx);
            return;
        }
        self.confirm_stops(&run.session_id, cx, move |runs, confirmed, cx| {
            // Dismissed, or retried by another click, while the stop was under way.
            let handled = runs
                .get(run_id)
                .is_none_or(|now| now.dismissed != run.dismissed);
            if handled {
                return;
            }
            if confirmed {
                runs.retry_or_say_why(run_id, cx);
            } else {
                raise_notice(tr("agent_run.stop_unconfirmed"), cx);
            }
        });
    }

    fn retry_or_say_why(&mut self, run_id: u64, cx: &mut Context<Self>) {
        if let Err(notice) = self.retry(run_id, cx) {
            raise_notice(notice, cx);
        }
    }

    /// Starts the run again. The error is the notice that says why nothing started; the old run
    /// then stays as it is, unless nothing is left to retry in it.
    fn retry(&mut self, run_id: u64, cx: &mut Context<Self>) -> Result<u64, String> {
        let could_not_start =
            |error: String| tr_with("agent_run.could_not_start", &[("error", error.as_str())]);
        let run = self
            .get(run_id)
            .cloned()
            .ok_or_else(|| could_not_start(tr("agent_run.run_gone")))?;
        // A wakeup or feedback is sent again, not the question of the message. The old card goes,
        // but not the session's wakeup: the new run carries it.
        match self.resend(run_id, &run.session_id, cx) {
            Resend::Started(started) => {
                if let Some(old) = self.run_mut(run_id) {
                    old.dismissed = true;
                    old.pending_prompt = None;
                    old.pending_revisions.clear();
                }
                self.persist(cx);
                cx.notify();
                return Ok(started);
            }
            Resend::Refused(notice) => return Err(notice),
            // Not the question either: the user asked for changes, and settled the draft since, or
            // cancelled the wakeup.
            Resend::Outdated(notice) => {
                if let Some(old) = self.run_mut(run_id) {
                    old.dismissed = true;
                    old.pending_prompt = None;
                    old.pending_revisions.clear();
                }
                self.persist(cx);
                cx.notify();
                return Err(notice);
            }
            Resend::Nothing => {}
        }
        // Nor the question in a session the user has in a terminal. A message to the inbox of
        // the session goes to the agent there, and starts nothing beside it. One sent to the
        // session after it went there was the user taking it back: Retry tries that again. So
        // does Retry of any run when no terminal is known to have started.
        let starts_in_session = run
            .sent_to
            .as_ref()
            .is_some_and(|target| target.inbox.is_none());
        if starts_in_session && self.handed_off_since(run_id, &run.session_id) {
            return Err(tr("agent_run.retry_in_terminal"));
        }
        let options = StartOptions {
            working_dir: run.sent_to.is_none().then(|| run.working_dir.clone()),
            remember_working_dir: false,
            session: run.sent_to.clone().map(|target| SessionTarget {
                session_id: run.session_id.clone(),
                ..target
            }),
        };
        let started = self
            .start_with(
                &run.action_id,
                &run.conversation_id,
                &run.message_id,
                &run.extra,
                options,
                cx,
            )
            .map_err(could_not_start)?;
        // The new run goes on with the session, or may fail before it does: the wakeup of the
        // session is not this card's to cancel. A question asked anew leaves the old session.
        if run.sent_to.is_none() {
            self.cancel_wakeup(&run.session_id, cx);
        }
        self.dismiss_card(run_id, cx);
        Ok(started)
    }

    /// The user is done with the run: its session does not wake up either.
    pub fn dismiss(&mut self, run_id: u64, cx: &mut Context<Self>) {
        let Some(run) = self.get(run_id).filter(|run| run.is_finished()) else {
            return;
        };
        let session_id = run.session_id.clone();
        self.cancel_wakeup(&session_id, cx);
        self.dismiss_card(run_id, cx);
    }

    fn dismiss_card(&mut self, run_id: u64, cx: &mut Context<Self>) {
        let Some(run) = self.run_mut(run_id).filter(|run| run.is_finished()) else {
            return;
        };
        run.dismissed = true;
        self.woke_for.remove(&run_id);
        self.resuming_revisions.remove(&run_id);
        self.persist(cx);
        cx.notify();
    }

    pub fn toggle_expanded(&mut self, run_id: u64, cx: &mut Context<Self>) {
        if let Some(run) = self.run_mut(run_id) {
            run.expanded = !run.expanded;
            cx.notify();
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use agents::{AgentAction, AgentProfile, AgentSettings};
    use chrono::TimeZone;
    use store::{MessageRecord, Store};

    use gpui_kit::{AppContext as _, Context, Entity, TestAppContext};

    use super::super::fixtures::finished_run;
    use super::{
        AgentRun, AgentRuns, LaunchedAs, PendingWakeup, RunEvent, RunState, RunUpdate,
        SessionTarget, StartOptions, Utc, api_retry_text, format_elapsed, launched_like,
        needs_dialog, run_store, tr,
    };
    use crate::app_state::{AppState, Mode};

    #[test]
    fn the_dialog_shows_for_extra_instructions_or_a_chat_agents_cannot_see() {
        let quiet = AgentAction::answer_this("claude");
        let asking = AgentAction::build_this("claude");
        assert!(!needs_dialog(&quiet, true));
        assert!(needs_dialog(&quiet, false));
        assert!(needs_dialog(&asking, true));
    }

    fn fake_settings(command: &str) -> AgentSettings {
        // A terminal that starts everywhere and ends at once.
        let terminal = if cfg!(windows) {
            "cmd /c rem {session_id}"
        } else {
            "true {session_id}"
        };
        let profile = AgentProfile {
            id: "fake".to_owned(),
            name: "Fake".to_owned(),
            command: command.to_owned(),
            open_session_command: terminal.to_owned(),
            ..AgentProfile::default()
        };
        let action = AgentAction {
            id: "ask".to_owned(),
            label: "Ask".to_owned(),
            agent_id: "fake".to_owned(),
            working_dir: std::env::temp_dir().to_string_lossy().into_owned(),
            prompt_template: "{message}".to_owned(),
            ask_extra_instructions: false,
            extra_args: String::new(),
        };
        AgentSettings {
            agents: vec![profile],
            actions: vec![action],
            resume_interrupted_runs: true,
            ..AgentSettings::default()
        }
    }

    fn acp_run(id: u64, teams_mcp: bool, native: Option<&str>) -> AgentRun {
        AgentRun {
            agent_id: "acp".to_owned(),
            launched_as: Some(LaunchedAs {
                environment: agents::Environment::Host,
                acp: true,
                teams_mcp,
                destination: None,
                launch_marker: None,
                at: None,
            }),
            native_session_id: native.map(str::to_owned),
            ..finished_run(id)
        }
    }

    #[gpui_kit::test]
    fn an_acp_run_is_an_app_session_when_it_has_teams_tools_and_can_be_loaded(
        cx: &mut TestAppContext,
    ) {
        let (_app, runs) = setup(cx, "true");
        cx.update(|cx| {
            runs.update(cx, |runs, _| {
                runs.runs.extend([
                    finished_run(1),
                    acp_run(2, true, Some("session_42")),
                    // Another adapter picked the same id for its session.
                    acp_run(3, true, Some("session_42")),
                    acp_run(4, false, Some("session_43")),
                    acp_run(5, true, None),
                ]);
                let mut sessions: Vec<String> = runs.app_session_ids().into_iter().collect();
                sessions.sort();
                assert_eq!(sessions, ["session-1", "session-2", "session-3"]);
            })
        });
    }

    #[gpui_kit::test]
    fn the_id_an_acp_adapter_reports_never_becomes_the_session_of_the_run(cx: &mut TestAppContext) {
        let (_app, runs) = setup(cx, "true");
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                for id in [1, 2] {
                    let mut run = acp_run(id, true, None);
                    run.state = RunState::Running;
                    runs.runs.push(run);
                    runs.apply_update(
                        id,
                        agents::RunUpdate::Event(agents::RunEvent::SessionId(
                            "session_42".to_owned(),
                        )),
                        cx,
                    );
                }
                for id in [1, 2] {
                    let run = runs.get(id).unwrap();
                    assert_eq!(run.session_id, format!("session-{id}"));
                    assert_eq!(run.agent_session_id(), Some("session_42"));
                }
                // A wakeup of one session is untouched when the other ends.
                let wakeup = mcp::Wakeup {
                    due_at: Utc::now() + chrono::Duration::seconds(3600),
                    prompt: "check CI".to_owned(),
                    reason: "PR 31".to_owned(),
                };
                runs.schedule_wakeup(1, wakeup, cx).unwrap();
                runs.stop(2, cx);
                assert!(runs.wakeup_of("session-1").is_some());
            })
        });
    }

    #[test]
    fn a_session_is_continued_only_by_what_started_it() {
        let acp = AgentProfile {
            id: "acp".to_owned(),
            output: agents::OutputFormat::Acp,
            ..AgentProfile::default()
        };
        let cli = AgentProfile::default();
        assert!(launched_like(&acp_run(1, true, Some("s")), &acp));
        // Its session went to another agent: the action was given to it before Retry, say.
        let other = AgentProfile {
            id: "other".to_owned(),
            ..acp.clone()
        };
        assert!(!launched_like(&acp_run(1, true, Some("s")), &other));
        assert!(!launched_like(&acp_run(1, true, None), &acp));
        assert!(!launched_like(&acp_run(1, true, Some("s")), &cli));
        assert!(launched_like(&finished_run(1), &cli));
        assert!(!launched_like(&finished_run(1), &acp));
        // Settings counts every edit of the command: another adapter may know another session by
        // the same id. A CLI agent is told the app's own id, which nothing else uses.
        let edited = |profile: &AgentProfile| AgentProfile {
            destination_revision: 1,
            ..profile.clone()
        };
        assert!(!launched_like(&acp_run(1, true, Some("s")), &edited(&acp)));
        assert!(launched_like(&finished_run(1), &edited(&cli)));
        let moved = AgentProfile {
            environment: agents::Environment::Wsl { distro: None },
            ..acp
        };
        assert!(!launched_like(&acp_run(1, true, Some("s")), &moved));
    }

    #[test]
    fn the_stop_follows_the_launch_not_the_agent_of_today() {
        let wsl = |distro: &str| agents::Environment::Wsl {
            distro: Some(distro.to_owned()),
        };
        let mut settings = fake_settings("true");
        settings.agents[0].environment = wsl("Today");
        let mut run = AgentRun {
            agent_id: "fake".to_owned(),
            launched_as: Some(LaunchedAs {
                environment: wsl("Then"),
                acp: true,
                teams_mcp: false,
                destination: None,
                launch_marker: None,
                at: None,
            }),
            ..finished_run(1)
        };
        let distro = |stop: Option<agents::ProcessStop>, name: &str| matches!(stop, Some(agents::ProcessStop::Helper(stop)) if stop.args.contains(&name.to_owned()));
        let stop = super::kills::launch_stop(&settings, &run);
        assert!(distro(stop, "Then"));
        // Also once the agent is gone.
        let stop = super::kills::launch_stop(&AgentSettings::default(), &run);
        assert!(stop.is_some());
        run.launched_as = None;
        let stop = super::kills::launch_stop(&settings, &run);
        assert!(distro(stop, "Today"));
    }

    #[gpui_kit::test]
    fn nothing_starts_on_a_session_whose_stop_is_not_confirmed(cx: &mut TestAppContext) {
        let (app, runs) = setup(cx, "sh -c 'true' --session-id {session_id}");
        let blocked = cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(unstoppable_run(1));
                runs.next_id = 2;
                runs.start_with(
                    "ask",
                    "19:chat",
                    "m1",
                    "again",
                    StartOptions {
                        session: Some(SessionTarget {
                            session_id: "session-1".to_owned(),
                            working_dir: std::env::temp_dir().to_string_lossy().into_owned(),
                            inbox: None,
                        }),
                        ..StartOptions::default()
                    },
                    cx,
                )
                .unwrap()
            })
        });
        wait_until_finished(cx, &runs, blocked);
        cx.update(|cx| {
            let runs = runs.read(cx);
            let run = runs.get(blocked).unwrap();
            assert!(!run.launched);
            assert!(matches!(
                run.state,
                RunState::Failed { ref message, .. } if *message == tr("agent_run.stop_unconfirmed")
            ));
            assert!(runs.get(1).unwrap().unconfirmed_stop);
            let stored = run_store::load_runs(&app.read(cx).store);
            assert!(stored.iter().any(|run| run.id == 1 && run.unconfirmed_stop));
        });
    }

    /// A run whose process cannot be stopped: no such distro (and no `wsl.exe` outside Windows).
    fn unstoppable_run(id: u64) -> AgentRun {
        AgentRun {
            agent_id: "fake".to_owned(),
            action_id: "ask".to_owned(),
            message_id: "m1".to_owned(),
            launched_as: Some(LaunchedAs {
                environment: agents::Environment::Wsl {
                    distro: Some("rusty-teams-no-such-distro".to_owned()),
                },
                acp: false,
                teams_mcp: false,
                destination: None,
                launch_marker: None,
                at: None,
            }),
            unconfirmed_stop: true,
            ..finished_run(id)
        }
    }

    #[gpui_kit::test]
    fn stopping_a_run_that_waits_to_be_resumed_is_saved_as_not_stopped_until_that_is_known(
        cx: &mut TestAppContext,
    ) {
        let (app, runs) = setup(cx, "definitely-not-a-program");
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(AgentRun {
                    state: RunState::Running,
                    ended_at: None,
                    unconfirmed_stop: false,
                    process_id: Some(7),
                    ..unstoppable_run(1)
                });
                runs.resume_queue.push_back(1);
                runs.stop(1, cx);
                // Stopped for the user, and saved as it is: the old process is still there.
                let run = runs.get(1).unwrap();
                assert_eq!(run.state, RunState::Stopped);
                assert!(run.unconfirmed_stop);
                // No stop failed yet, so its process alone tells what it started.
                assert_eq!(run.stop_left, Some(agents::LeftRunning::default()));
                assert_eq!(run.process_id, Some(7));
                let stored = run_store::load_runs(&app.read(cx).store);
                assert!(stored.iter().any(|run| run.id == 1 && run.unconfirmed_stop));
            })
        });
        for _ in 0..2000 {
            cx.run_until_parked();
            let failed = cx.update(|cx| {
                matches!(runs.read(cx).get(1).unwrap().state, RunState::Failed { .. })
            });
            if failed {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        cx.update(|cx| {
            let run = runs.read(cx).get(1).unwrap().clone();
            assert!(matches!(
                run.state,
                RunState::Failed { ref message, .. } if *message == tr("agent_run.stop_unconfirmed")
            ));
            assert!(run.unconfirmed_stop);
        });
    }

    fn wait_for_kills(cx: &mut TestAppContext, runs: &Entity<AgentRuns>, session_id: &str) {
        for _ in 0..2000 {
            cx.run_until_parked();
            if !cx.update(|cx| runs.read(cx).lanes.has_kills_pending(session_id)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the stop did not end");
    }

    #[gpui_kit::test]
    fn a_retry_waits_for_the_old_process_to_be_gone(cx: &mut TestAppContext) {
        let (_app, runs) = setup(cx, "definitely-not-a-program");
        let retry = |cx: &mut TestAppContext, id| {
            cx.update(|cx| runs.update(cx, |runs, cx| runs.retry_when_stopped(id, cx)));
            wait_for_kills(cx, &runs, &format!("session-{id}"));
        };
        cx.update(|cx| {
            runs.update(cx, |runs, _| {
                runs.runs.push(unstoppable_run(1));
                // Nothing of this one is left, so its stop is confirmed.
                runs.runs.push(AgentRun {
                    launched_as: None,
                    ..unstoppable_run(2)
                });
                runs.next_id = 3;
            })
        });
        retry(cx, 1);
        cx.update(|cx| {
            let runs = runs.read(cx);
            assert_eq!(runs.runs.len(), 2, "nothing starts beside the old process");
            let old = runs.get(1).unwrap();
            assert!(old.unconfirmed_stop && !old.dismissed);
        });
        retry(cx, 2);
        cx.update(|cx| {
            let runs = runs.read(cx);
            assert!(runs.get(2).unwrap().dismissed);
            assert!(runs.get(3).is_some());
        });
        wait_until_finished(cx, &runs, 3);
    }

    #[gpui_kit::test]
    fn a_session_asked_for_again_while_its_stop_is_under_way_opens_in_one_terminal(
        cx: &mut TestAppContext,
    ) {
        let (app, runs) = setup(cx, "true");
        // A terminal that cannot be started says so each time it is tried: that counts the tries.
        cx.update(|cx| cx.set_global(crate::app_state::AppHandle(app.clone())));
        let tries = |cx: &mut TestAppContext| cx.update(|cx| app.read(cx).notice_count);
        let before = tries(cx);
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.settings.agents[0].open_session_command =
                    "rusty-teams-no-such-terminal {session_id}".to_owned();
                // Its stop was not confirmed. Nothing of it is left, so the next one is.
                let stopped = AgentRun {
                    launched_as: None,
                    ..unstoppable_run(1)
                };
                runs.runs.push(stopped.clone());
                runs.next_id = 2;
                runs.open_finished(&stopped, cx);
                assert!(runs.lanes.has_kills_pending(&stopped.session_id));
                // Clicked again before that stop is known, on both buttons.
                runs.open_finished(&stopped, cx);
                runs.stop_and_open_session(1, cx);
            })
        });
        wait_for_kills(cx, &runs, "session-1");
        assert_eq!(tries(cx), before + 1);
        // Two runs of the session, both asked for while another stop of it is under way.
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                assert!(runs.open_deferred.is_empty());
                let first = runs.get(1).unwrap().clone();
                let second = AgentRun {
                    agent_id: "fake".to_owned(),
                    session_id: first.session_id.clone(),
                    ..finished_run(2)
                };
                runs.runs.push(second.clone());
                let kill = runs.lanes.kill_started(&first.session_id);
                runs.open_finished(&first, cx);
                runs.open_finished(&second, cx);
                assert_eq!(runs.open_deferred.len(), 2);
                runs.finish_kill(Some(kill), cx);
                assert!(runs.open_deferred.is_empty());
            })
        });
        assert_eq!(tries(cx), before + 2);
    }

    #[gpui_kit::test]
    fn a_message_sent_while_open_session_waits_for_a_stop_does_not_start_beside_the_terminal(
        cx: &mut TestAppContext,
    ) {
        let (app, runs) = setup(cx, "true");
        cx.update(|cx| cx.set_global(crate::app_state::AppHandle(app.clone())));
        // Its stop was not confirmed. Nothing of it is left, so the next one is.
        let stopped = AgentRun {
            launched_as: None,
            ..unstoppable_run(1)
        };
        let session_id = stopped.session_id.clone();
        let sent = cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(stopped.clone());
                runs.next_id = 2;
                runs.open_finished(&stopped, cx);
                assert!(runs.lanes.has_kills_pending(&session_id));
                // Sent to the session before that stop is known: it waits for the stop.
                let target = SessionTarget {
                    session_id: session_id.clone(),
                    working_dir: std::env::temp_dir().to_string_lossy().into_owned(),
                    inbox: None,
                };
                let options = StartOptions {
                    session: Some(target),
                    ..StartOptions::default()
                };
                let sent = runs
                    .start_with("ask", "19:chat", "m1", "again", options, cx)
                    .unwrap();
                assert!(runs.get(sent).unwrap().is_queued());
                sent
            })
        });
        wait_for_kills(cx, &runs, &session_id);
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                // The terminal has the session. The message is cancelled, not started beside it.
                assert!(runs.is_in_terminal(&session_id));
                let cancelled = runs.get(sent).unwrap();
                assert_eq!(cancelled.state, RunState::Stopped);
                assert!(!cancelled.launched);
                assert_eq!(cancelled.current_step, tr("agent_run.opened_in_terminal"));
                assert_eq!(runs.running_count(), 0);
                // It was sent before the handoff: Retry does not take the session back either.
                assert_eq!(runs.retry(sent, cx), Err(tr("agent_run.retry_in_terminal")));
                assert_eq!(runs.running_count(), 0);
            })
        });
        let notice = cx.update(|cx| app.read(cx).notice.as_ref().map(|n| n.text.clone()));
        assert_eq!(notice, Some(tr("agent_run.opened_in_terminal")));
    }

    #[gpui_kit::test]
    fn a_session_is_not_opened_while_its_agent_works_in_it(cx: &mut TestAppContext) {
        let (_app, runs) = setup(cx, "true");
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                let finished = acp_run(1, true, Some("native-1"));
                let mut queued = AgentRun {
                    launched_as: None,
                    native_session_id: None,
                    session_id: finished.session_id.clone(),
                    pending_prompt: Some("next".to_owned()),
                    state: RunState::Running,
                    ..acp_run(2, true, None)
                };
                runs.settings.agents.push(AgentProfile {
                    id: "acp".to_owned(),
                    output: agents::OutputFormat::Acp,
                    open_session_command: "terminal {session_id}".to_owned(),
                    ..AgentProfile::default()
                });
                runs.runs.extend([finished.clone(), queued.clone()]);
                // Known to the agent by the id of the run before it, not by the app's.
                assert!(runs.can_open(&queued));
                let started = runs.started_run_of(&queued);
                assert_eq!(started.agent_session_id(), Some("native-1"));
                runs.lanes.kill_started(&finished.session_id);
                runs.open_finished(&finished, cx);
                assert!(runs.open_deferred.is_empty(), "refused, not only put off");
                queued.state = RunState::Done;
                queued.pending_prompt = None;
                runs.runs[1] = queued;
                runs.open_finished(&finished, cx);
                assert!(runs.open_deferred.contains(&1));
                // Another adapter would not know the session, or know another one by its id.
                runs.settings
                    .agents
                    .last_mut()
                    .unwrap()
                    .destination_revision = 1;
                assert!(!runs.can_open(&finished));
                // Also not by a request made before the edit, which waited for the stop.
                assert!(!runs.open_terminal(&finished, cx));
            })
        });
    }

    #[gpui_kit::test]
    fn an_older_acp_run_opens_the_session_its_continuation_went_on_in(cx: &mut TestAppContext) {
        let (_app, runs) = setup(cx, "true");
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.settings.agents.push(AgentProfile {
                    id: "acp".to_owned(),
                    output: agents::OutputFormat::Acp,
                    open_session_command: "terminal {session_id}".to_owned(),
                    ..AgentProfile::default()
                });
                let older = acp_run(1, true, Some("native-1"));
                let continuation = AgentRun {
                    session_id: older.session_id.clone(),
                    state: RunState::Running,
                    ..acp_run(2, true, Some("native-1"))
                };
                // Another app session of the same adapter says nothing about this one.
                let unrelated = acp_run(3, true, Some("native-9"));
                runs.runs.extend([older.clone(), continuation, unrelated]);
                let opened = |runs: &AgentRuns| {
                    let started = runs.started_run_of(&older);
                    started.agent_session_id().map(str::to_owned)
                };
                assert_eq!(opened(runs).as_deref(), Some("native-1"));
                let mut names = |runs: &mut AgentRuns, id: &str| {
                    let named = agents::RunEvent::SessionId(id.to_owned());
                    runs.apply_update(2, agents::RunUpdate::Event(named), cx);
                };
                names(runs, "native-2");
                assert_eq!(opened(runs).as_deref(), Some("native-2"));
                assert_eq!(opened(runs), runs.native_session_of(&older.session_id));
                assert!(runs.can_open(&older));
                // No terminal takes this id: the old session is not opened in its place.
                names(runs, "session_42");
                assert!(!runs.can_open(&older));
            })
        });
    }

    #[gpui_kit::test]
    fn a_command_session_opens_only_on_the_system_and_by_the_protocol_that_started_it(
        cx: &mut TestAppContext,
    ) {
        let (_app, runs) = setup(cx, "true");
        cx.update(|cx| {
            runs.update(cx, |runs, _| {
                let in_distro = |distro: &str| agents::Environment::Wsl {
                    distro: Some(distro.to_owned()),
                };
                runs.settings.agents[0].environment = in_distro("A");
                let started = AgentRun {
                    agent_id: "fake".to_owned(),
                    launched_as: Some(LaunchedAs {
                        environment: in_distro("A"),
                        acp: false,
                        teams_mcp: false,
                        destination: None,
                        launch_marker: None,
                        at: None,
                    }),
                    ..finished_run(1)
                };
                // Saved before the launch was: nothing says where it ran.
                let legacy = AgentRun {
                    agent_id: "fake".to_owned(),
                    ..finished_run(2)
                };
                runs.runs.extend([started.clone(), legacy.clone()]);
                assert!(runs.can_open(&started));
                assert!(runs.can_open(&legacy));
                // The agent now runs in another distribution, which has no such session. The
                // session picker leaves it out for the same reason.
                runs.settings.agents[0].environment = in_distro("B");
                assert!(!runs.can_open(&started));
                assert!(
                    runs.continuable_for_agent("fake")
                        .iter()
                        .all(|run| run.id != started.id)
                );
                assert!(runs.can_open(&legacy));
                // Back in its distribution, but the agent now speaks ACP.
                runs.settings.agents[0].environment = in_distro("A");
                runs.settings.agents[0].output = agents::OutputFormat::Acp;
                assert!(!runs.can_open(&started));
            })
        });
    }

    #[gpui_kit::test]
    fn a_waiting_run_continues_the_session_its_adapter_names_when_it_starts(
        cx: &mut TestAppContext,
    ) {
        let (_app, runs) = setup(cx, "true");
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                let working = AgentRun {
                    state: RunState::Running,
                    ..acp_run(1, true, Some("native-1"))
                };
                let session_id = working.session_id.clone();
                // Queued while the first run worked, with the session known then.
                let waiting = AgentRun {
                    launched: false,
                    launched_as: None,
                    session_id: session_id.clone(),
                    sent_to: Some(SessionTarget {
                        session_id: session_id.clone(),
                        working_dir: String::new(),
                        inbox: None,
                    }),
                    pending_prompt: Some("next".to_owned()),
                    state: RunState::Running,
                    ..acp_run(2, true, Some("native-1"))
                };
                runs.runs.extend([working, waiting]);
                // The adapter could not load the session and gave the first run another one.
                runs.runs[0].native_session_id = Some("native-2".to_owned());
                runs.runs[0].state = RunState::Done;
                // The waiting run's copy is not what is known last.
                let known = runs.native_session_of(&session_id);
                assert_eq!(known.as_deref(), Some("native-2"));
                runs.launch(2, cx);
                let started = runs.get(2).unwrap();
                assert_eq!(started.native_session_id.as_deref(), Some("native-2"));
            })
        });
    }

    #[gpui_kit::test]
    fn a_stopped_run_does_not_open_the_session_another_run_works_in(cx: &mut TestAppContext) {
        let (_app, runs) = setup(cx, "true");
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                let stopped = AgentRun {
                    agent_id: "fake".to_owned(),
                    state: RunState::Stopped,
                    ..finished_run(1)
                };
                let session_id = stopped.session_id.clone();
                let on_session = |id: u64| AgentRun {
                    session_id: session_id.clone(),
                    state: RunState::Running,
                    ..finished_run(id)
                };
                let waiting = AgentRun {
                    pending_prompt: Some("next".to_owned()),
                    ..on_session(3)
                };
                runs.runs.extend([stopped, on_session(2), waiting]);
                runs.lanes.admit(&session_id, 2);
                runs.lanes.admit(&session_id, 3);
                runs.stop_and_open_session(1, cx);
                // Nothing was opened, so what waits for the working run still does.
                assert!(runs.get(3).unwrap().is_queued());
                assert!(runs.get(2).unwrap().is_running());
                runs.runs[1].state = RunState::Done;
                // A terminal that cannot be started takes nothing over: what waits still does.
                let terminal = std::mem::replace(
                    &mut runs.settings.agents[0].open_session_command,
                    "rusty-teams-no-such-terminal {session_id}".to_owned(),
                );
                runs.stop_and_open_session(1, cx);
                assert!(runs.get(3).unwrap().is_queued());
                runs.settings.agents[0].open_session_command = terminal;
                runs.stop_and_open_session(1, cx);
                assert!(!runs.get(3).unwrap().is_queued());
            })
        });
    }

    #[gpui_kit::test]
    fn a_wakeup_is_saved_for_the_run_that_asks_or_its_agent_reads_why_not(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        let store = Arc::new(Store::open(&path).unwrap());
        run_store::save_settings(&store, &fake_settings("true"));
        let sql = |sql: &str| {
            rusqlite::Connection::open(&path)
                .unwrap()
                .execute_batch(sql)
                .unwrap()
        };
        let saved = || -> Vec<(String, String)> {
            super::wakeups::load(&store, &run_store::load_runs(&store))
                .0
                .into_iter()
                .map(|wakeup| (wakeup.session_id, wakeup.prompt))
                .collect()
        };
        let ask = |runs: &mut AgentRuns,
                   token: &str,
                   prompt: &str,
                   cx: &mut super::Context<AgentRuns>| {
            let wakeup = mcp::Wakeup {
                due_at: Utc::now() + chrono::Duration::seconds(3600),
                prompt: prompt.to_owned(),
                reason: "PR 31".to_owned(),
            };
            let (request, mut answered) = mcp::WakeupRequest::new(wakeup, token.to_owned());
            runs.wakeup_requested(request, cx);
            answered.try_recv().unwrap()
        };
        let one = |prompt: &str| vec![("session-1".to_owned(), prompt.to_owned())];
        cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
            let runs = cx.new(|cx| AgentRuns::new(app, cx));
            runs.update(cx, |runs, cx| {
                let working = |id, native| AgentRun {
                    state: RunState::Running,
                    ..acp_run(id, true, native)
                };
                // A newer run waits in the session of the first.
                let waiting = AgentRun {
                    session_id: "session-1".to_owned(),
                    pending_prompt: Some("next".to_owned()),
                    launched: false,
                    ..working(2, Some("native"))
                };
                runs.runs
                    .extend([working(1, Some("native")), waiting, working(3, None)]);
                runs.next_id = 4;
                runs.run_tokens
                    .extend([(1, "one".to_owned()), (3, "three".to_owned())]);

                assert_eq!(ask(runs, "one", "first", cx), Ok(()));
                assert_eq!(saved(), one("first"));
                let step = |runs: &AgentRuns, id| runs.get(id).unwrap().current_step.clone();
                assert!(step(runs, 1).starts_with("Wakes up at "));
                assert!(!step(runs, 2).starts_with("Wakes up at "));

                // Not saved: the agent hears it, and the wakeup it had stays.
                sql(
                    "CREATE TRIGGER refuse BEFORE INSERT ON meta WHEN NEW.key = 'agents.wakeups'
                     BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
                );
                let refused = ask(runs, "one", "second", cx).unwrap_err();
                assert!(refused.contains("disk full"), "{refused}");
                assert_eq!(runs.wakeup_of("session-1").unwrap().prompt, "first");
                assert_eq!(saved(), one("first"));
                sql("DROP TRIGGER refuse;");

                // Its adapter cannot load the session again.
                assert!(ask(runs, "three", "check", cx).is_err());

                // The user stops the run, which cancels its wakeup: it gets no other one, nor
                // does the run that follows it.
                runs.stops.insert(1, super::oneshot::channel().0);
                runs.stop(1, cx);
                assert!(ask(runs, "one", "late", cx).is_err());
                runs.finish(1, None, cx);
                assert!(ask(runs, "one", "late", cx).is_err());
                assert!(runs.wakeups.is_empty() && saved().is_empty());
            })
        });
    }

    #[gpui_kit::test]
    fn a_run_whose_agent_has_not_started_leaves_the_session_to_its_terminal(
        cx: &mut TestAppContext,
    ) {
        let (_app, runs) = setup(cx, "true");
        let session_id = cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                let finished = AgentRun {
                    agent_id: "fake".to_owned(),
                    ..finished_run(1)
                };
                let session_id = finished.session_id.clone();
                runs.runs.push(finished);
                runs.next_id = 3;
                runs.mark_in_terminal(&session_id, cx);
                // Queued in the session since, and not started yet.
                runs.runs.push(AgentRun {
                    agent_id: "fake".to_owned(),
                    session_id: session_id.clone(),
                    state: RunState::Running,
                    pending_prompt: Some("change it".to_owned()),
                    launched: false,
                    ..finished_run(2)
                });
                let wakeup = mcp::Wakeup {
                    due_at: Utc::now(),
                    prompt: "check CI".to_owned(),
                    reason: "PR 31".to_owned(),
                };
                // Kept, and when it is due it does not start the agent: it is held for the
                // terminal.
                runs.schedule_wakeup(1, wakeup, cx).unwrap();
                assert!(runs.wakeup_of(&session_id).is_some());
                session_id
            })
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let runs = runs.read(cx);
            assert!(runs.get(3).is_none());
            assert!(runs.wakeup_of(&session_id).is_some());
            assert!(runs.held_wakeups.contains(&session_id));
        });
    }

    #[gpui_kit::test]
    fn an_acp_run_takes_its_session_back_from_a_terminal_only_once_it_loaded_it(
        cx: &mut TestAppContext,
    ) {
        let (app, runs) = setup(cx, "true");
        let origin = acp_run(1, true, Some("native-1"));
        let session_id = origin.session_id.clone();
        // A message the user sent the session from a message action, once its adapter spawned.
        let sent_back = |id: u64| AgentRun {
            session_id: session_id.clone(),
            state: RunState::Running,
            launched: false,
            sent_to: Some(SessionTarget {
                session_id: session_id.clone(),
                working_dir: std::env::temp_dir().to_string_lossy().into_owned(),
                inbox: None,
            }),
            ..acp_run(id, true, Some("native-1"))
        };
        // No such process: nothing here stops it.
        let started = || agents::RunUpdate::Started {
            process_id: 999_999_999,
            identity: None,
        };
        let wakeup = PendingWakeup {
            due_at: Utc::now() + chrono::Duration::seconds(3600),
            ..wakeup_of(&session_id)
        };
        let ask = |runs: &mut AgentRuns, id: u64, cx: &mut super::Context<AgentRuns>| {
            let token = format!("token-{id}");
            runs.run_tokens.insert(id, token.clone());
            let later = mcp::Wakeup {
                due_at: Utc::now() + chrono::Duration::seconds(3600),
                prompt: "later".to_owned(),
                reason: "PR 32".to_owned(),
            };
            let (request, mut answered) = mcp::WakeupRequest::new(later, token);
            runs.wakeup_requested(request, cx);
            answered.try_recv().unwrap()
        };
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(origin);
                runs.next_id = 2;
                runs.mark_in_terminal(&session_id, cx);
                // Its wakeup came due while the terminal had the session.
                runs.wakeups.push(wakeup.clone());
                runs.save_wakeups(cx);
                runs.held_wakeups.insert(session_id.clone());
                // The adapter of the message starts, and then fails `session/load`.
                runs.runs.push(sent_back(2));
                runs.next_id = 3;
                runs.apply_update(2, started(), cx);
                assert!(runs.is_in_terminal(&session_id));
                assert!(runs.held_wakeups.contains(&session_id));
                // It asks for a wakeup before that: the session keeps the one it has. Also when
                // the terminal has given the session back.
                assert!(ask(runs, 2, cx).is_err());
                let terminal = std::mem::take(&mut runs.in_terminal);
                runs.run_mut(2).unwrap().unaccepted_prompt = Some("change it".to_owned());
                assert!(!runs.is_in_terminal(&session_id));
                assert!(ask(runs, 2, cx).unwrap_err().contains("its prompt yet"));
                runs.in_terminal = terminal;
                assert_eq!(runs.wakeup_of(&session_id), Some(&wakeup));
                let failed = runs.run_mut(2).unwrap();
                failed.state = RunState::Failed {
                    message: "session/load failed".to_owned(),
                    log: Vec::new(),
                };
                failed.process_id = None;
                runs.persist(cx);
                assert!(runs.is_in_terminal(&session_id));
                assert_eq!(runs.wakeup_of(&session_id), Some(&wakeup));
            })
        });
        // Also after a restart.
        let reloaded = cx.update(|cx| cx.new(|cx| AgentRuns::new(app.clone(), cx)));
        cx.update(|cx| assert!(reloaded.read(cx).is_in_terminal(&session_id)));
        // Another message, whose adapter loads the session and takes up the prompt: the app has
        // the session again, also in the store, and the held wakeup runs.
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(sent_back(3));
                runs.next_id = 4;
                runs.apply_update(3, started(), cx);
                assert!(runs.is_in_terminal(&session_id));
                runs.apply_update(3, agents::RunUpdate::PromptSent, cx);
                assert!(!runs.is_in_terminal(&session_id));
                assert!(!runs.held_wakeups.contains(&session_id));
                assert_eq!(ask(runs, 3, cx), Ok(()));
                assert_eq!(runs.wakeup_of(&session_id).unwrap().prompt, "later");
                let done = runs.run_mut(3).unwrap();
                done.state = RunState::Done;
                done.process_id = None;
                runs.persist(cx);
            })
        });
        cx.update(|cx| {
            let store = app.read(cx).store.clone();
            assert!(super::wakeups::load_terminals(&store, &[]).0.0.is_empty());
        });
    }

    #[gpui_kit::test]
    fn a_prompt_its_acp_agent_did_not_take_up_is_sent_again_after_a_restart(
        cx: &mut TestAppContext,
    ) {
        let (app, runs) = setup(cx, "definitely-not-a-program");
        let origin = acp_run(1, true, Some("native-1"));
        let session_id = origin.session_id.clone();
        let wakeup = wakeup_of(&session_id);
        for case in ["taken", "message", "unnamed", "tools", "wakeup"] {
            let taken = case == "taken";
            // Also before its adapter named the session.
            let sent_again = matches!(case, "message" | "unnamed");
            // Its agent had the Teams tools, and may have used them before it said a word.
            let tools = case == "tools";
            let message = sent_again || tools;
            let native = (case != "unnamed").then_some("native-1");
            let prompt = match message {
                true => "What is new?".to_owned(),
                false => wakeup.prompt_text(),
            };
            cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    let output = |settings: &mut AgentSettings| {
                        settings.agents[0].output = agents::OutputFormat::Acp;
                    };
                    runs.update_settings(output, cx);
                    let profile = runs.settings.agents[0].clone();
                    let ours = |run: AgentRun| AgentRun {
                        session_id: session_id.clone(),
                        launched_as: run.launched_as.clone().map(|launched| LaunchedAs {
                            environment: profile.environment.resolved(),
                            destination: profile.destination(),
                            ..launched
                        }),
                        agent_id: profile.id.clone(),
                        action_id: "ask".to_owned(),
                        ..run
                    };
                    // Its adapter runs, and the app ends.
                    let woken = AgentRun {
                        state: RunState::Running,
                        started_at: Utc::now(),
                        unaccepted_prompt: Some(prompt.clone()),
                        process_id: Some(999_999_999),
                        process_identity: Some("gone".to_owned()),
                        ..ours(acp_run(2, !sent_again, native))
                    };
                    runs.runs = vec![ours(origin.clone()), woken];
                    runs.next_id = 3;
                    runs.woke_for.clear();
                    if !message {
                        runs.wakeups = vec![wakeup.clone()];
                        runs.woke_for = [(2, wakeup.clone())].into();
                    }
                    runs.save_wakeups(cx);
                    if taken {
                        runs.apply_update(2, agents::RunUpdate::PromptSent, cx);
                    }
                    assert_eq!(runs.get(2).unwrap().unaccepted_prompt.is_none(), taken);
                    runs.persist(cx);
                })
            });
            cx.update(|cx| {
                let restarted = cx.new(|cx| AgentRuns::new(app.clone(), cx));
                restarted.update(cx, |runs, cx| {
                    let run = runs.get(2).unwrap();
                    assert_eq!(runs.resume_queue.contains(&2), taken);
                    // A message is sent again. A wakeup, which its agent may have had, and what it
                    // may have acted on wait for Retry: nothing starts a second run with them.
                    assert_eq!(run.is_queued(), sent_again);
                    assert_eq!(run.pending_prompt, sent_again.then(|| prompt.clone()));
                    let failed = matches!(run.state, RunState::Failed { .. });
                    assert_eq!(failed, tools || case == "wakeup");
                    // Also one its agent took up: Retry sends it if the resumed run fails.
                    assert_eq!(runs.woke_for.contains_key(&2), !message);
                    assert_eq!(runs.wakeups.len(), usize::from(case == "wakeup"));
                    assert!(taken || runs.lanes.has_kills_pending(&session_id));
                    if sent_again {
                        // Stopped before the agent of before is known to be gone: that is saved.
                        runs.stop(2, cx);
                        let run = runs.get(2).unwrap();
                        assert_eq!(run.state, RunState::Stopped);
                        assert!(run.unconfirmed_stop && run.process_id.is_some());
                    }
                });
            });
        }
    }

    #[gpui_kit::test]
    fn a_prompt_that_is_cancelled_while_its_agent_starts_is_not_sent_again(
        cx: &mut TestAppContext,
    ) {
        let (app, runs) = setup(cx, "true");
        let store = cx.update(|cx| app.read(cx).store.clone());
        let session_id = "session-1";
        let wakeup = wakeup_of(session_id);
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                let later = mcp::Wakeup {
                    due_at: Utc::now() + chrono::Duration::hours(1),
                    prompt: "later".to_owned(),
                    reason: "later".to_owned(),
                };
                for case in ["stop", "cancel", "replace"] {
                    let starting = AgentRun {
                        session_id: session_id.to_owned(),
                        state: RunState::Running,
                        unaccepted_prompt: Some(wakeup.prompt_text()),
                        ..acp_run(2, true, Some("native-1"))
                    };
                    runs.runs = vec![finished_run(1), starting];
                    runs.next_id = 3;
                    runs.wakeups = vec![wakeup.clone()];
                    runs.woke_for = [(2, wakeup.clone())].into();
                    runs.persist(cx);
                    match case {
                        "stop" => {
                            let (stop, _stopped) = tokio::sync::oneshot::channel();
                            runs.stops.insert(2, stop);
                            runs.stop(2, cx);
                            runs.stopping.clear();
                        }
                        "cancel" => runs.cancel_wakeup(session_id, cx),
                        _ => runs.schedule_wakeup(2, later.clone(), cx).unwrap(),
                    }
                    let saved = run_store::load_runs(&store);
                    let saved = saved.iter().find(|run| run.id == 2).unwrap();
                    // The agent runs on until it has ended.
                    assert!(saved.is_running() && !saved.is_queued(), "{case}");
                    assert_eq!(saved.unaccepted_prompt, None, "{case}");
                }
            })
        });
    }

    #[gpui_kit::test]
    fn a_waiting_run_is_stopped_also_when_the_app_ends_before_it_is_saved_as_that(
        cx: &mut TestAppContext,
    ) {
        for launched in [false, true] {
            let folder = tempfile::tempdir().unwrap();
            let path = folder.path().join("cache.db");
            let store = Arc::new(Store::open(&path).unwrap());
            run_store::save_settings(&store, &fake_settings("true"));
            let wakeup = wakeup_of("session-1");
            let waiting = AgentRun {
                state: RunState::Running,
                pending_prompt: Some(wakeup.prompt_text()),
                launched,
                ..failed_continuation(2, "session-1")
            };
            cx.update(|cx| {
                let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
                let runs = cx.new(|cx| AgentRuns::new(app.clone(), cx));
                runs.update(cx, |runs, cx| {
                    runs.runs = vec![finished_run(1), waiting];
                    runs.next_id = 3;
                    runs.wakeups = vec![wakeup.clone()];
                    runs.woke_for = [(2, wakeup.clone())].into();
                    runs.persist(cx);
                    // The app ends before it can save that the run is over.
                    let sql = "CREATE TRIGGER refuse BEFORE INSERT ON meta
                         WHEN NEW.key = 'agents.runs' AND instr(NEW.value, '\"Stopped\"')
                         BEGIN SELECT RAISE(ABORT, 'disk full'); END;";
                    let connection = rusqlite::Connection::open(&path).unwrap();
                    connection.execute_batch(sql).unwrap();
                    runs.stop(2, cx);
                    assert_eq!(runs.get(2).unwrap().state, RunState::Stopped);
                    let saved = run_store::load_runs(&store);
                    let saved = saved.iter().find(|run| run.id == 2).unwrap();
                    assert!(saved.is_running() && saved.stop_asked);
                    connection.execute_batch("DROP TRIGGER refuse;").unwrap();
                });
                let restarted = cx.new(|cx| AgentRuns::new(app, cx));
                let runs = restarted.read(cx);
                let run = runs.get(2).unwrap();
                assert_eq!(run.state, RunState::Stopped, "{launched}");
                assert_eq!(run.pending_prompt, None);
                assert!(runs.wakeups.is_empty() && runs.woke_for.is_empty());
                assert!(
                    runs.lanes
                        .get("session-1")
                        .is_none_or(|lane| lane.waiting.is_empty())
                );
                assert!(
                    run_store::load_runs(&store)
                        .iter()
                        .all(|run| !run.is_running())
                );
            });
        }
    }

    #[gpui_kit::test]
    fn retry_of_a_message_sent_to_a_session_in_a_terminal_tries_again_to_take_it_back(
        cx: &mut TestAppContext,
    ) {
        let (_app, runs) = setup(cx, "definitely-not-a-program --session-id {session_id}");
        let origin = AgentRun {
            agent_id: "fake".to_owned(),
            action_id: "ask".to_owned(),
            message_id: "m1".to_owned(),
            ..finished_run(1)
        };
        let session_id = origin.session_id.clone();
        let retried = cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(origin);
                runs.next_id = 2;
                runs.mark_in_terminal(&session_id, cx);
                // Sent to the session since, and failed before its agent had the session: the
                // terminal still has it, but Retry is the user's message again.
                runs.runs.push(failed_continuation(2, &session_id));
                runs.next_id = 3;
                assert!(runs.is_in_terminal(&session_id));
                runs.retry(2, cx).unwrap()
            })
        });
        cx.update(|cx| assert!(runs.read(cx).get(2).unwrap().dismissed));
        wait_until_finished(cx, &runs, retried);
    }

    #[gpui_kit::test]
    fn requested_changes_do_not_continue_a_session_in_a_terminal_also_after_a_restart(
        cx: &mut TestAppContext,
    ) {
        let (app, runs) = setup(cx, "true");
        let finished = AgentRun {
            agent_id: "fake".to_owned(),
            ..finished_run(1)
        };
        let session_id = finished.session_id.clone();
        // A draft of the session that the user asked to change, as the Teams tools keep it.
        let revision = mcp::Revision {
            proposal_id: "p1".to_owned(),
            conversation_id: "19:chat".to_owned(),
            original_text: "Draft".to_owned(),
            mentions: Vec::new(),
            files: Vec::new(),
            feedback: "Shorter".to_owned(),
            agent: Some("claude".to_owned()),
            session_id: Some(session_id.clone()),
            writer: Some(format!("session:{session_id}")),
            reply_to_message_id: None,
            subject: None,
            asked_at: Utc::now(),
            delivered: false,
        };
        let held = crate::agents::HeldRevision {
            conversation_id: revision.conversation_id.clone(),
            proposal_id: revision.proposal_id.clone(),
            prompt: "change p1".to_owned(),
            step: "Changes requested".to_owned(),
        };
        cx.update(|cx| {
            let store = app.read(cx).store.clone();
            let saved = std::collections::HashMap::from([("19:chat".to_owned(), revision)]);
            store
                .set_meta("mcp.revisions", &serde_json::to_string(&saved).unwrap())
                .unwrap();
            crate::agent_api::init(store, false, cx);
            cx.set_global(crate::app_state::AppHandle(app.clone()));
        });
        let notice = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                app.read(cx)
                    .notice
                    .as_ref()
                    .map(|notice| notice.text.clone())
            })
        };
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(finished.clone());
                runs.next_id = 2;
                runs.persist(cx);
                runs.open_finished(&finished, cx);
                // Still an app session: only the terminal tells the feedback where not to go.
                assert!(runs.app_session_ids().contains(&session_id));
                runs.resume_when_idle(&session_id, held.clone(), cx);
                assert!(runs.get(2).is_none());
                assert!(runs.held_revisions.is_empty());
            })
        });
        assert_eq!(notice(cx), Some(tr("agent_run.feedback_in_terminal")));
        // Kept with the draft, for the agent to read when the app runs the session again.
        cx.update(|cx| {
            let kept = crate::agent_api::revision("19:chat", cx).unwrap();
            assert!(!kept.delivered);
        });
        // The terminal outlives the app: a restart does not give the session back to it.
        let reloaded = cx.update(|cx| cx.new(|cx| AgentRuns::new(app.clone(), cx)));
        cx.update(|cx| {
            reloaded.update(cx, |runs, cx| {
                assert!(runs.app_session_ids().contains(&session_id));
                runs.resume_when_idle(&session_id, held, cx);
                assert!(runs.get(2).is_none());
            })
        });
    }

    #[gpui_kit::test]
    fn a_session_goes_to_a_terminal_only_once_the_app_saved_that(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        // A store that refuses to save which sessions are in a terminal, as a full disk would.
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        drop(Store::open(&path).unwrap());
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER refuse_in_terminal BEFORE INSERT ON meta
                 WHEN NEW.key = 'agents.in_terminal' BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
            )
            .unwrap();
        let store = Arc::new(Store::open(&path).unwrap());
        run_store::save_settings(&store, &fake_settings("true"));
        let (app, runs) = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
            cx.set_global(crate::app_state::AppHandle(app.clone()));
            let runs = cx.new(|cx| AgentRuns::new(app.clone(), cx));
            (app, runs)
        });
        let finished = AgentRun {
            agent_id: "fake".to_owned(),
            ..finished_run(1)
        };
        let session_id = finished.session_id.clone();
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(finished.clone());
                runs.next_id = 2;
                // Not opened: after a restart, the app would not know that a terminal has it.
                runs.open_finished(&finished, cx);
                assert!(!runs.is_in_terminal(&session_id));
            })
        });
        let notice = cx.update(|cx| app.read(cx).notice.as_ref().map(|n| n.text.clone()));
        let refused = super::tr_with("agent_run.handoff_not_saved", &[("error", "")]);
        let notice = notice.unwrap();
        assert!(notice.starts_with(&refused), "{notice}");
        assert!(notice.contains("disk full"), "{notice}");
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("DROP TRIGGER refuse_in_terminal;")
            .unwrap();
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                let terminal = runs.settings.agents[0].open_session_command.clone();
                let no_terminal = "rusty-teams-no-such-terminal {session_id}".to_owned();
                // Saved, and then taken back, also in the store: the terminal did not start.
                runs.settings.agents[0].open_session_command = no_terminal.clone();
                runs.open_finished(&finished, cx);
                assert!(!runs.is_in_terminal(&session_id));
                assert!(super::wakeups::load_terminals(&store, &[]).0.0.is_empty());
                runs.settings.agents[0].open_session_command = terminal;
                runs.open_finished(&finished, cx);
                assert!(runs.is_in_terminal(&session_id));
                // A second terminal that does not start leaves the session to the first one.
                runs.settings.agents[0].open_session_command = no_terminal;
                runs.open_finished(&finished, cx);
                assert!(runs.is_in_terminal(&session_id));
                let saved = super::wakeups::load_terminals(&store, &[]).0.0;
                assert_eq!(saved.get(&session_id), Some(&1));
                assert!(super::wakeups::load_terminals(&store, &[]).0.1.is_empty());
            })
        });
    }

    /// The feedback on the draft p1 of the session, saved as the Teams tools keep it, and as a
    /// run sends it.
    fn save_revision_of(store: &Store, session_id: &str) -> crate::agents::HeldRevision {
        let revision = serde_json::json!({ "19:chat": {
            "proposal_id": "p1",
            "conversation_id": "19:chat",
            "original_text": "Draft",
            "mentions": [],
            "feedback": "Shorter",
            "agent": "claude",
            "session_id": session_id,
            "writer": format!("session:{session_id}"),
            "asked_at": Utc::now(),
            "delivered": false,
        }});
        store
            .set_meta("mcp.revisions", &revision.to_string())
            .unwrap();
        crate::agents::HeldRevision {
            conversation_id: "19:chat".to_owned(),
            proposal_id: "p1".to_owned(),
            prompt: "change p1".to_owned(),
            step: "Changes requested".to_owned(),
        }
    }

    #[gpui_kit::test]
    fn a_wakeup_asked_for_again_does_not_wait_for_the_retry_of_an_earlier_one(
        cx: &mut TestAppContext,
    ) {
        let (app, runs) = setup(cx, "true");
        let wakeup = wakeup_of("session-1");
        let not_sent = failed_continuation(1, "session-1");
        let again = PendingWakeup {
            due_at: Utc::now() + chrono::Duration::hours(1),
            ..wakeup.clone()
        };
        for (saved, waits) in [(wakeup.clone(), true), (again, false)] {
            cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.runs = vec![not_sent.clone()];
                    runs.woke_for = [(1, wakeup.clone())].into();
                    runs.wakeups = vec![saved.clone()];
                    runs.save_wakeups(cx);
                    runs.persist(cx);
                });
                let restarted = cx.new(|cx| AgentRuns::new(app.clone(), cx));
                let runs = restarted.read(cx);
                assert_eq!(runs.woke_for.get(&1), Some(&wakeup));
                assert_eq!(runs.woke_for.values().any(|kept| *kept == saved), waits);
            });
        }
    }

    #[gpui_kit::test]
    fn requested_changes_are_not_sent_after_a_stop_that_came_once_the_agent_had_ended(
        cx: &mut TestAppContext,
    ) {
        for stopped in [false, true] {
            let store = Arc::new(Store::open_in_memory().unwrap());
            run_store::save_settings(&store, &fake_settings("true"));
            let running = AgentRun {
                agent_id: "fake".to_owned(),
                action_id: "ask".to_owned(),
                state: RunState::Running,
                ended_at: None,
                ..finished_run(1)
            };
            let session_id = running.session_id.clone();
            let held = save_revision_of(&store, &session_id);
            cx.update(|cx| {
                crate::agent_api::init(store.clone(), false, cx);
                let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
                let runs = cx.new(|cx| AgentRuns::new(app, cx));
                runs.update(cx, |runs, cx| {
                    runs.lanes.admit(&session_id, 1);
                    runs.runs = vec![running];
                    runs.next_id = 2;
                    let (stop, _receiver) = super::oneshot::channel();
                    runs.stops.insert(1, stop);
                    runs.resume_when_idle(&session_id, held, cx);
                    let done = agents::RunOutcome {
                        status: agents::RunStatus::Completed {
                            final_text: "ok".to_owned(),
                        },
                        exit_code: Some(0),
                        stop_unconfirmed: false,
                    };
                    // It waits for a write of its session now.
                    drop(runs.agent_ended(1, Some(done.clone()), cx));
                    if stopped {
                        runs.stop(1, cx);
                    }
                    runs.finish(1, Some(done), cx);
                    assert_eq!(runs.get(1).unwrap().state, RunState::Done);
                    assert_eq!(runs.get(2).is_none(), stopped);
                    assert!(runs.held_revisions.is_empty() && runs.stopping.is_empty());
                });
            });
        }
    }

    #[gpui_kit::test]
    fn requested_changes_that_waited_when_the_app_ended_are_sent_once(cx: &mut TestAppContext) {
        // The agents it starts run on other threads.
        cx.executor().allow_parking();
        // Waiting in its session, or in one whose terminal may have started; and that again, but
        // the draft waits for no changes any more, or an agent had them since.
        for (may_be_in_terminal, answered) in [
            (false, None),
            (true, None),
            (true, Some("replaced")),
            (true, Some("delivered")),
        ] {
            let store = Arc::new(Store::open_in_memory().unwrap());
            run_store::save_settings(&store, &fake_settings("true"));
            let origin = AgentRun {
                agent_id: "fake".to_owned(),
                action_id: "ask".to_owned(),
                ..finished_run(1)
            };
            let session_id = origin.session_id.clone();
            let held = save_revision_of(&store, &session_id);
            let waiting = AgentRun {
                state: RunState::Running,
                ended_at: None,
                launched: false,
                pending_prompt: Some(held.prompt.clone()),
                pending_revisions: vec![held.clone()],
                ..failed_continuation(2, &session_id)
            };
            run_store::save_runs(
                &store,
                &[origin, waiting],
                &std::collections::HashSet::new(),
            );
            if may_be_in_terminal {
                let last = serde_json::json!({ &session_id: 2 }).to_string();
                let before = serde_json::json!({ &session_id: null }).to_string();
                store.set_meta("agents.in_terminal", &last).unwrap();
                store
                    .set_meta("agents.opening_in_terminal", &before)
                    .unwrap();
            }
            if answered == Some("replaced") {
                store.set_meta("mcp.revisions", "{}").unwrap();
            }
            let runs = cx.update(|cx| {
                crate::agent_api::init(store.clone(), false, cx);
                let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
                let runs = cx.new(|cx| AgentRuns::new(app, cx));
                runs.update(cx, |runs, cx| {
                    // The Teams MCP server sends them again at the start.
                    runs.resume_when_idle(&session_id, held.clone(), cx);
                    assert!(runs.held_revisions.is_empty());
                    assert!(runs.get(3).is_none());
                    assert_eq!(runs.resuming_revisions[&2], [held.clone()]);
                    if !may_be_in_terminal {
                        return;
                    }
                    assert!(runs.get(2).unwrap().is_finished());
                    if answered == Some("delivered") {
                        // A later run of the session had them from a call.
                        crate::agent_api::mark_revision_delivered("19:chat", "p1", cx);
                    }
                    let started = runs.retry(2, cx);
                    let sent = runs.resuming_revisions.get(&3);
                    if answered.is_some() {
                        assert_eq!(started, Err(super::tr("agent_run.feedback_outdated")));
                        assert!(runs.get(3).is_none());
                        assert_eq!(sent, None);
                        // Nor is the text sent as a message by the next click.
                        assert_eq!(runs.get(2).unwrap().pending_prompt, None);
                    } else {
                        assert_eq!(started, Ok(3));
                        assert_eq!(sent, Some(&vec![held]));
                    }
                });
                runs
            });
            wait_for_agents(cx, &runs);
        }
    }

    /// The Teams MCP server sends changes that were not delivered again at the start. An ACP agent
    /// with the Teams tools may have acted on them before the app ended, or before it failed.
    #[gpui_kit::test]
    fn requested_changes_an_acp_agent_may_have_acted_on_wait_for_retry(cx: &mut TestAppContext) {
        // The agents it starts run on other threads.
        cx.executor().allow_parking();
        for case in [
            "starting", "failed", "stopped", "working", "no tools", "answered",
        ] {
            let store = Arc::new(Store::open_in_memory().unwrap());
            let mut settings = fake_settings("definitely-not-a-program");
            settings.agents[0].output = agents::OutputFormat::Acp;
            run_store::save_settings(&store, &settings);
            let profile = settings.agents[0].clone();
            let ours = |id| {
                let run = acp_run(id, case != "no tools", Some("native-1"));
                AgentRun {
                    session_id: "session-1".to_owned(),
                    agent_id: profile.id.clone(),
                    action_id: "ask".to_owned(),
                    launched_as: run.launched_as.clone().map(|launched| LaunchedAs {
                        environment: profile.environment.resolved(),
                        destination: profile.destination(),
                        ..launched
                    }),
                    ..run
                }
            };
            let held = save_revision_of(&store, "session-1");
            let start = |cx: &mut TestAppContext| {
                cx.update(|cx| {
                    crate::agent_api::init(store.clone(), false, cx);
                    let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
                    cx.new(|cx| AgentRuns::new(app, cx))
                })
            };
            let before = start(cx);
            cx.update(|cx| {
                before.update(cx, |runs, cx| {
                    let sending = AgentRun {
                        state: RunState::Running,
                        ended_at: None,
                        unaccepted_prompt: Some(held.prompt.clone()),
                        pending_revisions: vec![held.clone()],
                        ..ours(2)
                    };
                    runs.runs = vec![ours(1), sending];
                    runs.next_id = 3;
                    runs.resuming_revisions.insert(2, vec![held.clone()]);
                    let ends = |status| agents::RunOutcome {
                        status,
                        exit_code: None,
                        stop_unconfirmed: false,
                    };
                    match case {
                        "failed" => {
                            let failed = super::failed_outcome("session/load failed".to_owned());
                            runs.finish(2, Some(failed), cx);
                        }
                        "stopped" => runs.finish(2, Some(ends(agents::RunStatus::Stopped)), cx),
                        "working" => runs.apply_update(2, agents::RunUpdate::PromptSent, cx),
                        // Its turn is over, but the draft it wrote was not taken in yet.
                        "answered" => {
                            let final_text = "Shorter now.".to_owned();
                            runs.run_mut(2).unwrap().ended_with = Some(super::EndedWith {
                                outcome: Some(ends(agents::RunStatus::Completed { final_text })),
                                at: Utc::now(),
                                resuming: false,
                                carried: vec![("19:chat".to_owned(), "p1".to_owned())],
                                writes_pending: true,
                            });
                        }
                        _ => {}
                    }
                    runs.persist(cx);
                })
            });
            // The app starts again.
            let runs = start(cx);
            cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    let carried = runs.resuming_revisions.get(&2).cloned();
                    runs.resume_when_idle("session-1", held.clone(), cx);
                    assert!(runs.held_revisions.is_empty(), "{case}");
                    if case == "answered" {
                        // The end of the app cut that draft off, so the agent is asked again.
                        assert_eq!(runs.get(2).unwrap().state, RunState::Done);
                        assert_eq!(runs.resuming_revisions.get(&3), Some(&vec![held.clone()]));
                        return;
                    }
                    assert!(runs.get(3).is_none(), "{case}: sent again by itself");
                    let run = runs.get(2).unwrap();
                    match case {
                        // It still waits to be sent: nothing could act on it.
                        "no tools" => assert!(run.is_queued()),
                        // It goes on, and has the changes delivered once it is done.
                        "working" => assert!(run.is_running() && !run.is_queued()),
                        "stopped" => assert_eq!(run.state, RunState::Stopped),
                        _ => assert!(matches!(run.state, RunState::Failed { .. })),
                    }
                    let kept = (case != "stopped").then(|| vec![held.clone()]);
                    assert_eq!(carried, kept, "{case}");
                    if case == "stopped" {
                        // The user asks for the same once more.
                        runs.resume_when_idle("session-1", held.clone(), cx);
                        assert_eq!(runs.resuming_revisions.get(&3), Some(&vec![held.clone()]));
                    }
                    if matches!(case, "starting" | "failed") {
                        runs.run_mut(2).unwrap().unconfirmed_stop = false;
                        assert_eq!(runs.retry(2, cx), Ok(3), "{case}");
                        assert_eq!(runs.resuming_revisions.get(&3), Some(&vec![held.clone()]));
                        assert!(runs.get(2).unwrap().pending_revisions.is_empty());
                    }
                })
            });
            wait_for_agents(cx, &runs);
        }
    }

    /// More runs than the history holds do not make the app forget which changes an agent had.
    #[gpui_kit::test]
    fn a_stopped_run_with_requested_changes_stays_until_they_are_answered(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        run_store::save_settings(&store, &fake_settings("true"));
        let held = save_revision_of(&store, "session-1");
        let stopped = AgentRun {
            session_id: "session-1".to_owned(),
            state: RunState::Stopped,
            pending_revisions: vec![held.clone()],
            ..acp_run(1, true, Some("native-1"))
        };
        let later = (2..=run_store::RUNS_HISTORY_LIMIT as u64 + 5).map(finished_run);
        let all: Vec<AgentRun> = std::iter::once(stopped).chain(later).collect();
        run_store::save_runs(&store, &all, &std::collections::HashSet::new());
        for answered in [false, true] {
            if answered {
                store.set_meta("mcp.revisions", "{}").unwrap();
            }
            cx.update(|cx| {
                crate::agent_api::init(store.clone(), false, cx);
                let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
                let runs = cx.new(|cx| AgentRuns::new(app, cx));
                runs.update(cx, |runs, cx| {
                    let known = (!answered).then(|| held.clone());
                    assert_eq!(runs.sent_before, Vec::from_iter(known));
                    runs.prune_finished(cx);
                    assert_eq!(runs.get(1).is_none(), answered);
                    runs.persist(cx);
                    if !answered {
                        // Answered while the app runs, it goes with the next run that ends.
                        crate::agent_api::mark_revision_delivered("19:chat", "p1", cx);
                        runs.prune_finished(cx);
                        assert!(runs.get(1).is_none());
                    }
                })
            });
        }
    }

    #[gpui_kit::test]
    fn a_rename_the_app_ended_in_is_finished_at_its_next_start(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        run_store::save_settings(&store, &fake_settings("true"));
        let earlier = AgentRun {
            session_id: "launched".to_owned(),
            ..finished_run(1)
        };
        let run = AgentRun {
            session_id: "named".to_owned(),
            renamed_from: vec!["launched".to_owned()],
            ..finished_run(2)
        };
        let session_id = run.session_id.clone();
        run_store::save_runs(&store, &[earlier, run], &std::collections::HashSet::new());
        save_revision_of(&store, "launched");
        let wakeup = PendingWakeup {
            session_id: "launched".to_owned(),
            due_at: Utc::now() + chrono::Duration::hours(1),
            prompt: "check".to_owned(),
            reason: "PR".to_owned(),
            waits_for_session: false,
        };
        super::wakeups::save(&store, &[wakeup], |_| false).unwrap();
        let runs = cx.update(|cx| {
            crate::agent_api::init(store.clone(), false, cx);
            let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
            let runs = cx.new(|cx| AgentRuns::new(app, cx));
            cx.set_global(super::AgentRunsHandle(runs.clone()));
            assert!(runs.read(cx).wakeup_of(&session_id).is_some());
            runs
        });
        assert_eq!(
            super::wakeups::load(&store, &run_store::load_runs(&store)).0[0].session_id,
            session_id
        );
        assert!(
            run_store::load_runs(&store)
                .iter()
                .all(|run| run.renamed_from.is_empty())
        );
        // The changes the user asked for before go to the session under its new id.
        cx.run_until_parked();
        cx.update(|cx| {
            let sends = runs.read(cx).get(3).unwrap();
            assert_eq!(sends.session_id, session_id);
        });
    }

    #[gpui_kit::test]
    fn a_rename_does_not_store_over_what_could_not_be_read(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        let store = Arc::new(Store::open(&path).unwrap());
        run_store::save_settings(&store, &fake_settings("true"));
        let run = AgentRun {
            renamed_from: vec!["launched".to_owned()],
            ..finished_run(1)
        };
        run_store::save_runs(&store, &[run], &std::collections::HashSet::new());
        save_revision_of(&store, "launched");
        let revisions = store.meta("mcp.revisions").unwrap();
        // Text is expected there.
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("INSERT INTO meta (key, value) VALUES ('mcp.unseen_outcomes', x'00');")
            .unwrap();
        assert!(store.meta("mcp.unseen_outcomes").is_err());
        cx.update(|cx| {
            crate::agent_api::init(store.clone(), false, cx);
            let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
            let runs = cx.new(|cx| AgentRuns::new(app, cx));
            runs.update(cx, |runs, cx| {
                runs.persist(cx);
                assert!(!runs.rename_unsaved && !runs.rename_unstored);
                // What a new run of the old id leaves there would go to the renamed session.
                let options = StartOptions {
                    session: Some(SessionTarget {
                        session_id: "launched".to_owned(),
                        working_dir: String::new(),
                        inbox: None,
                    }),
                    ..StartOptions::default()
                };
                let action = runs.settings.actions[0].id.clone();
                assert_eq!(
                    runs.start_with(&action, "19:chat", "m1", "", options, cx),
                    Err(super::tr("agent_run.still_working"))
                );
            });
        });
        assert!(store.meta("mcp.unseen_outcomes").is_err());
        assert_eq!(store.meta("mcp.revisions").unwrap(), revisions);
        // The next start tries it again.
        assert_eq!(run_store::load_runs(&store)[0].renamed_from, ["launched"]);
    }

    fn names_its_session(runs: &mut AgentRuns, run_id: u64, id: &str, cx: &mut Context<AgentRuns>) {
        let named = agents::RunEvent::SessionId(id.to_owned());
        runs.apply_update(run_id, agents::RunUpdate::Event(named), cx);
    }

    #[gpui_kit::test]
    fn what_a_stop_told_is_saved_once_the_store_takes_it_again(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        let store = Arc::new(Store::open(&path).unwrap());
        run_store::save_settings(&store, &fake_settings("true"));
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        let runs = cx.update(|cx| cx.new(|cx| AgentRuns::new(app, cx)));
        let sql = |sql: &str| {
            let direct = rusqlite::Connection::open(&path).unwrap();
            direct.execute_batch(sql).unwrap();
        };
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(AgentRun {
                    state: RunState::Stopped,
                    ..finished_run(1)
                });
                runs.persist(cx);
                assert!(!runs.ticking);
            })
        });
        sql(
            "CREATE TRIGGER refuse_runs BEFORE INSERT ON meta WHEN NEW.key = 'agents.runs'
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        );
        let left = agents::LeftRunning::unseen(std::time::SystemTime::now());
        cx.update(|cx| runs.update(cx, |runs, cx| runs.note_stop(1, Err(left.clone()), cx)));
        assert!(run_store::load_runs(&store)[0].stop_left.is_none());
        sql("DROP TRIGGER refuse_runs;");
        cx.update(|cx| runs.update(cx, |runs, _| runs.progress_saved_at = None));
        cx.executor().advance_clock(super::TICK);
        cx.run_until_parked();
        assert_eq!(run_store::load_runs(&store)[0].stop_left, Some(left));
        cx.update(|cx| assert!(!runs.read(cx).ticking));
    }

    #[gpui_kit::test]
    fn nothing_is_stored_under_the_id_a_cli_names_before_its_run_is(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        let store = Arc::new(Store::open(&path).unwrap());
        run_store::save_settings(&store, &fake_settings("true"));
        save_revision_of(&store, "launched");
        let runs = cx.update(|cx| {
            crate::agent_api::init(store.clone(), false, cx);
            let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
            cx.new(|cx| AgentRuns::new(app, cx))
        });
        let sql = |sql: &str| {
            let connection = rusqlite::Connection::open(&path).unwrap();
            connection.execute_batch(sql).unwrap();
        };
        // It saves all but the runs.
        sql(
            "CREATE TRIGGER refuse_runs BEFORE INSERT ON meta WHEN NEW.key = 'agents.runs'
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        );
        let live = |cx: &mut TestAppContext| {
            let run = cx.update(|cx| runs.read(cx).get(1).unwrap().session_id.clone());
            let revision = cx.update(|cx| crate::agent_api::revision("19:chat", cx).unwrap());
            [run, revision.session_id.unwrap()]
        };
        let saved = || {
            let saved = store.meta("mcp.revisions").unwrap().unwrap();
            let saved: serde_json::Value = serde_json::from_str(&saved).unwrap();
            let revision = saved["19:chat"]["session_id"].as_str().unwrap().to_owned();
            [
                revision,
                super::wakeups::load(&store, &run_store::load_runs(&store)).0[0]
                    .session_id
                    .clone(),
            ]
        };
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(AgentRun {
                    session_id: "launched".to_owned(),
                    ..finished_run(1)
                });
                runs.wakeups.push(PendingWakeup {
                    due_at: Utc::now() + chrono::Duration::hours(1),
                    ..wakeup_of("launched")
                });
                runs.save_wakeups(cx);
                names_its_session(runs, 1, "named", cx);
                // Nor is it stored by something else meanwhile.
                assert!(!runs.save_wakeups(cx));
                assert!(runs.mark_opening("named", cx).is_err());
                // No other run gets the id that is left while things are stored under it.
                let options = StartOptions {
                    session: Some(SessionTarget {
                        session_id: "launched".to_owned(),
                        working_dir: String::new(),
                        inbox: None,
                    }),
                    ..StartOptions::default()
                };
                let action = runs.settings.actions[0].id.clone();
                assert_eq!(
                    runs.start_with(&action, "19:chat", "m1", "", options, cx),
                    Err(super::tr("agent_run.still_working"))
                );
            });
            crate::agent_api::mark_revision_delivered("19:chat", "p1", cx);
        });
        assert_eq!(live(cx), ["named"; 2]);
        assert_eq!(saved(), ["launched"; 2]);
        sql("DROP TRIGGER refuse_runs;");
        cx.update(|cx| runs.update(cx, |runs, _| runs.progress_saved_at = None));
        // The wakeups follow later than the runs.
        sql(
            "CREATE TRIGGER refuse_wakeups BEFORE INSERT ON meta WHEN NEW.key = 'agents.wakeups'
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        );
        cx.executor().advance_clock(super::TICK);
        cx.run_until_parked();
        assert_eq!(saved(), ["named", "launched"]);
        sql("DROP TRIGGER refuse_wakeups;");
        cx.update(|cx| runs.update(cx, |runs, _| runs.progress_saved_at = None));
        cx.executor().advance_clock(super::TICK);
        cx.run_until_parked();
        assert_eq!(live(cx), ["named"; 2]);
        assert_eq!(saved(), ["named"; 2]);
        assert_eq!(run_store::load_runs(&store)[0].session_id, "named");
        cx.update(|cx| {
            assert!(!runs.read(cx).rename_unsaved && !runs.read(cx).ticking);
        });
    }

    #[gpui_kit::test]
    fn a_session_does_not_take_the_id_of_another(cx: &mut TestAppContext) {
        let (app, runs) = setup(cx, "true");
        cx.update(|cx| {
            let store = app.read(cx).store.clone();
            // Its run is gone from the history, but it still waits to change a draft.
            save_revision_of(&store, "left");
            crate::agent_api::init(store, false, cx);
            runs.update(cx, |runs, cx| {
                let run = |id: u64, session_id: &str| AgentRun {
                    session_id: session_id.to_owned(),
                    ..finished_run(id)
                };
                runs.runs = vec![
                    run(1, "own"),
                    AgentRun {
                        launch_session_id: Some("launched".to_owned()),
                        ..run(2, "other")
                    },
                ];
                for taken in ["other", "launched", "left"] {
                    names_its_session(runs, 1, taken, cx);
                    assert_eq!(runs.get(1).unwrap().session_id, "own", "{taken}");
                    // Only its CLI is told it.
                    assert_eq!(runs.get(1).unwrap().agent_session_id(), Some(taken));
                }
                names_its_session(runs, 1, "new", cx);
                assert_eq!(runs.get(1).unwrap().session_id, "new");
                assert_eq!(runs.get(1).unwrap().agent_session_id(), Some("new"));
            });
        });
    }

    #[gpui_kit::test]
    fn a_handoff_whose_terminal_did_not_start_is_taken_back_once_the_store_saves_again(
        cx: &mut TestAppContext,
    ) {
        // A store that saves the handoff, but not that it was taken back.
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        drop(Store::open(&path).unwrap());
        let sql = |sql: &str| {
            let connection = rusqlite::Connection::open(&path).unwrap();
            connection.execute_batch(sql).unwrap();
        };
        sql("CREATE TRIGGER refuse_take_back BEFORE INSERT ON meta
             WHEN NEW.key = 'agents.in_terminal' AND NEW.value = '{}'
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;");
        let store = Arc::new(Store::open(&path).unwrap());
        let mut settings = fake_settings("true");
        settings.agents[0].open_session_command =
            "rusty-teams-no-such-terminal {session_id}".to_owned();
        run_store::save_settings(&store, &settings);
        let finished = AgentRun {
            agent_id: "fake".to_owned(),
            ..finished_run(1)
        };
        let session_id = finished.session_id.clone();
        let runs = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
            cx.set_global(crate::app_state::AppHandle(app.clone()));
            let runs = cx.new(|cx| AgentRuns::new(app, cx));
            runs.update(cx, |runs, cx| {
                runs.runs.push(finished.clone());
                runs.open_finished(&finished, cx);
                assert!(!runs.is_in_terminal(&session_id));
            });
            runs
        });
        // A restart now would hold back what waits in the session.
        let saved = super::wakeups::load_terminals(&store, &[]).0.0;
        assert_eq!(saved.get(&session_id), Some(&1));
        let opening = super::wakeups::load_terminals(&store, &[]).0.1;
        assert_eq!(opening.get(&session_id), Some(&None));
        sql("DROP TRIGGER refuse_take_back;");
        // No run is in progress, and nothing else is saved.
        cx.update(|cx| runs.update(cx, |runs, _| runs.progress_saved_at = None));
        cx.executor().advance_clock(super::TICK);
        cx.run_until_parked();
        assert!(super::wakeups::load_terminals(&store, &[]).0.0.is_empty());
        cx.update(|cx| assert!(!runs.read(cx).ticking));
    }

    #[gpui_kit::test]
    fn a_send_that_waited_when_its_session_went_to_a_terminal_does_not_start_after_a_restart(
        cx: &mut TestAppContext,
    ) {
        let (app, runs) = setup(cx, "true");
        let wakeup = wakeup_of("session-1");
        let earlier = |id: u64| AgentRun {
            agent_id: "fake".to_owned(),
            action_id: "ask".to_owned(),
            message_id: "m1".to_owned(),
            ..finished_run(id)
        };
        let waiting = |id: u64, session_id: &str, prompt: String| AgentRun {
            state: RunState::Running,
            ended_at: None,
            current_step: super::QUEUED_STEP.to_owned(),
            pending_prompt: Some(prompt),
            ..failed_continuation(id, session_id)
        };
        // As the store holds it when the app ended after it saved the handoff, and before it
        // saved the send that waited in the session as cancelled.
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                let woken = agents::build_wakeup_prompt(&wakeup.reason, &wakeup.prompt);
                runs.runs
                    .extend([earlier(1), waiting(2, "session-1", woken)]);
                runs.mark_in_terminal("session-1", cx);
                // Another session, and a message the user sent it after its handoff.
                runs.runs.push(earlier(5));
                runs.mark_in_terminal("session-5", cx);
                runs.runs.push(waiting(6, "session-5", "again".to_owned()));
                runs.next_id = 7;
                runs.wakeups.push(wakeup.clone());
                runs.woke_for.insert(2, wakeup.clone());
                runs.save_wakeups(cx);
                runs.persist(cx);
            })
        });
        let reloaded = cx.update(|cx| cx.new(|cx| AgentRuns::new(app.clone(), cx)));
        // The message from after the handoff starts: it may take the session back.
        wait_until_finished(cx, &reloaded, 6);
        cx.run_until_parked();
        cx.update(|cx| {
            let runs = reloaded.read(cx);
            let sent_since = runs.get(6).unwrap();
            assert_ne!(sent_since.current_step, tr("agent_run.opened_in_terminal"));
            let starting = tr("agent_run.starting");
            assert!(sent_since.steps.iter().any(|(_, step)| *step == starting));
            // The one from before is cancelled, as the handoff does, not started beside the
            // terminal.
            let cancelled = runs.get(2).unwrap();
            assert_eq!(cancelled.state, RunState::Stopped);
            assert!(!cancelled.launched);
            assert!(cancelled.pending_prompt.is_none());
            assert_eq!(cancelled.current_step, tr("agent_run.opened_in_terminal"));
            assert!(runs.is_in_terminal("session-1"));
            // Its wakeup is not spent: it waits for the session.
            assert!(runs.woke_for.is_empty());
            assert_eq!(runs.wakeup_of("session-1"), Some(&wakeup));
            assert!(runs.held_wakeups.contains("session-1"));
            assert!(runs.get(7).is_none());
            let stored = run_store::load_runs(&app.read(cx).store);
            let stored = stored.iter().find(|run| run.id == 2).unwrap();
            assert_eq!(stored.state, RunState::Stopped);
            assert!(stored.pending_prompt.is_none());
        });
    }

    /// An earlier version of the app reads `agents.wakeups` only, and knows of no terminals.
    #[gpui_kit::test]
    fn a_wakeup_of_a_session_in_a_terminal_is_not_saved_where_an_earlier_version_fires_it(
        cx: &mut TestAppContext,
    ) {
        let (app, runs) = setup(cx, "true");
        let store = cx.update(|cx| app.read(cx).store.clone());
        let sessions_in = |key: &str| {
            let json = store.meta(key).unwrap().unwrap();
            let wakeups: Vec<PendingWakeup> = serde_json::from_str(&json).unwrap();
            let sessions = wakeups.into_iter().map(|wakeup| wakeup.session_id);
            sessions.collect::<Vec<_>>()
        };
        let ahead = || sessions_in("agents.wakeups");
        let held = || sessions_in("agents.wakeups_in_terminal");
        let later = |session_id: &str| PendingWakeup {
            due_at: Utc::now() + chrono::Duration::hours(1),
            ..wakeup_of(session_id)
        };
        let before = cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                for id in [1, 2] {
                    runs.runs.push(AgentRun {
                        agent_id: "fake".to_owned(),
                        ..finished_run(id)
                    });
                }
                runs.wakeups = vec![later("session-1"), later("session-2")];
                assert!(runs.save_wakeups(cx));
                assert_eq!(ahead(), ["session-1", "session-2"]);
                // Before the terminal starts: the app may end while it does.
                let before = runs.mark_opening("session-1", cx).unwrap();
                assert_eq!(ahead(), ["session-2"]);
                assert_eq!(held(), ["session-1"]);
                runs.persist(cx);
                before
            })
        });
        // A restart knows it, and still holds it.
        cx.update(|cx| {
            let reloaded = cx.new(|cx| AgentRuns::new(app.clone(), cx));
            let runs = reloaded.read(cx);
            assert!(runs.wakeup_of("session-1").is_some());
            assert!(runs.wakeup_of("session-2").is_some());
            assert!(runs.is_in_terminal("session-1"));
        });
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                // The terminal was refused.
                runs.take_back_from_terminal(before, cx);
                assert_eq!(ahead(), ["session-1", "session-2"]);
                assert!(held().is_empty());
                // It starts this time, and a wakeup saved later stays apart too.
                runs.mark_in_terminal("session-1", cx);
                assert!(runs.save_wakeups(cx));
                assert_eq!(ahead(), ["session-2"]);
                assert_eq!(held(), ["session-1"]);
            })
        });
        // The session asked an earlier version for another one meanwhile: that one counts.
        let newer = later("session-1");
        store
            .set_meta(
                "agents.wakeups",
                &serde_json::to_string(&[newer.clone()]).unwrap(),
            )
            .unwrap();
        assert_eq!(
            super::wakeups::load(&store, &run_store::load_runs(&store)).0,
            [newer]
        );

        // It was spent there. The held one is out of date then, and does not come back. That
        // version saves the runs without what it does not know.
        store.set_meta("agents.wakeups", "[]").unwrap();
        let saved_there = |runs: &[AgentRun]| {
            let mut runs = runs.to_vec();
            for run in &mut runs {
                run.launched_as = None;
            }
            assert!(run_store::save_runs_only(
                &store,
                &runs,
                &Default::default()
            ));
            let wakeups = super::wakeups::load(&store, &runs).0.into_iter();
            wakeups.map(|wakeup| wakeup.session_id).collect::<Vec<_>>()
        };
        let runs = run_store::load_runs(&store);
        let with = |more: Vec<AgentRun>| [runs.clone(), more].concat();
        let session_run = |id: u64| AgentRun {
            session_id: "session-1".to_owned(),
            ..finished_run(id)
        };
        // It ran nothing, or something else, or a message to the session that did not start.
        assert_eq!(saved_there(&runs), ["session-1"]);
        assert_eq!(saved_there(&with(vec![finished_run(3)])), ["session-1"]);
        let not_started = AgentRun {
            launched: false,
            ..session_run(4)
        };
        let others = with(vec![finished_run(3), not_started.clone()]);
        assert_eq!(saved_there(&others), ["session-1"]);
        // It went on with the session, which got another id with that or not.
        assert!(saved_there(&with(vec![session_run(3)])).is_empty());
        let renamed = AgentRun {
            session_id: "session-named".to_owned(),
            launch_session_id: Some("session-1".to_owned()),
            ..finished_run(3)
        };
        assert!(saved_there(&with(vec![renamed])).is_empty());
        // The user dismissed its card there, or stopped a message before it started.
        let mut dismissed = runs.clone();
        dismissed[0].dismissed = true;
        assert!(saved_there(&dismissed).is_empty());
        let stopped = AgentRun {
            id: 3,
            state: RunState::Stopped,
            ..not_started.clone()
        };
        assert!(saved_there(&with(vec![stopped])).is_empty());
        let dismissed = AgentRun {
            id: 3,
            dismissed: true,
            ..failed_continuation(3, "session-1")
        };
        assert!(saved_there(&with(vec![dismissed])).is_empty());
        // Or it may have: run 3, or one of the session's from before, has left the history.
        assert!(saved_there(&with(vec![not_started.clone()])).is_empty());
        assert!(saved_there(&runs[1..]).is_empty());
        assert_eq!(saved_there(&runs[..1]), ["session-1"]);
        // A message that waited in the session then was started there, or stopped.
        let known = store.meta("agents.saved_runs").unwrap().unwrap();
        let waited = AgentRun {
            launched: false,
            state: RunState::Running,
            ..session_run(3)
        };
        assert!(run_store::save_runs(
            &store,
            &with(vec![waited.clone()]),
            &Default::default()
        ));
        assert_eq!(saved_there(&with(vec![waited.clone()])), ["session-1"]);
        assert!(saved_there(&with(vec![session_run(3)])).is_empty());
        let stopped = AgentRun {
            state: RunState::Stopped,
            ..waited
        };
        assert!(saved_there(&with(vec![stopped])).is_empty());
        // What this version saved cannot be read: nobody knows.
        store.set_meta("agents.saved_runs", "?").unwrap();
        assert!(saved_there(&runs).is_empty());
        store.set_meta("agents.saved_runs", &known).unwrap();
        assert!(saved_there(&with(vec![not_started])).is_empty());

        // The next start deletes it, and knows that version's runs from then on: a wakeup held
        // later is not taken for one from before them.
        cx.update(|cx| {
            let reloaded = cx.new(|cx| AgentRuns::new(app.clone(), cx));
            assert!(held().is_empty());
            assert!(reloaded.read(cx).wakeup_of("session-1").is_none());
            let saved = run_store::load_runs(&store);
            let known = run_store::SavedRuns::load(&store).unwrap();
            assert_eq!(known, Some(run_store::SavedRuns::of(&saved)));
            assert_eq!(known.unwrap().last, 4);
        });
    }

    #[gpui_kit::test]
    fn nothing_starts_by_itself_when_the_saved_terminals_cannot_be_read(cx: &mut TestAppContext) {
        for key in ["agents.in_terminal", "agents.opening_in_terminal"] {
            let (app, runs) = setup(cx, "true");
            let store = cx.update(|cx| app.read(cx).store.clone());
            cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.runs.push(AgentRun {
                        agent_id: "fake".to_owned(),
                        ..finished_run(1)
                    });
                    runs.wakeups = vec![wakeup_of("session-1")];
                    runs.mark_in_terminal("session-1", cx);
                    runs.persist(cx);
                })
            });
            store.set_meta(key, "?").unwrap();
            // The second start reads what the first one saved.
            for _ in 0..2 {
                let reloaded = cx.update(|cx| cx.new(|cx| AgentRuns::new(app.clone(), cx)));
                cx.run_until_parked();
                cx.update(|cx| {
                    let runs = reloaded.read(cx);
                    assert_eq!(runs.runs.len(), 1, "the wakeup is due and does not run");
                    assert!(runs.wakeup_of("session-1").is_some());
                    assert!(runs.is_in_terminal("session-1"));
                });
                assert_ne!(store.meta(key).unwrap().as_deref(), Some("?"));
            }
            // A run that was in progress goes on, and has the session. A message that waited
            // behind it does too, one that waited in another session does not.
            store.set_meta(key, "?").unwrap();
            let running = |id: u64, session_id: &str, launched: bool| AgentRun {
                session_id: session_id.to_owned(),
                state: RunState::Running,
                launched,
                pending_prompt: (!launched).then(|| "more".to_owned()),
                ..finished_run(id)
            };
            let mut saved = vec![
                running(2, "session-2", true),
                running(3, "session-2", false),
                running(4, "session-3", false),
            ];
            let ((in_terminal, opening), unread) = super::wakeups::load_terminals(&store, &saved);
            assert!(unread);
            assert_eq!(in_terminal["session-2"], 1);
            super::wakeups::end_handed_off(&mut saved, &in_terminal, &opening);
            let goes_on = saved.iter().map(AgentRun::is_running).collect::<Vec<_>>();
            assert_eq!(goes_on, [true, true, false]);
            assert!(saved[2].keeps_prompt(), "Retry sends it");
        }
    }

    #[gpui_kit::test]
    fn retry_of_a_message_to_a_session_keeps_the_wakeup_held_for_it(cx: &mut TestAppContext) {
        let (_app, runs) = setup(cx, "definitely-not-a-program --session-id {session_id}");
        let wakeup = wakeup_of("session-1");
        let retried = cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(AgentRun {
                    agent_id: "fake".to_owned(),
                    ..finished_run(1)
                });
                runs.wakeups.push(wakeup.clone());
                runs.mark_in_terminal("session-1", cx);
                // The user sent it after the handoff, and it failed before its command started.
                runs.runs.push(failed_continuation(2, "session-1"));
                runs.next_id = 3;
                runs.retry(2, cx).unwrap()
            })
        });
        wait_until_finished(cx, &runs, retried);
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                // The card is gone. The new run did not start either: the wakeup still waits.
                assert!(runs.get(2).unwrap().dismissed);
                assert!(!runs.get(retried).unwrap().launched);
                assert!(runs.is_in_terminal("session-1"));
                assert_eq!(runs.wakeup_of("session-1"), Some(&wakeup));
                runs.dismiss(retried, cx);
                assert_eq!(runs.wakeup_of("session-1"), None);
            })
        });
    }

    fn wakeup_of(session_id: &str) -> PendingWakeup {
        PendingWakeup {
            session_id: session_id.to_owned(),
            due_at: Utc::now() - chrono::Duration::seconds(60),
            prompt: "check CI".to_owned(),
            reason: "PR 31".to_owned(),
            waits_for_session: false,
        }
    }

    /// A run of the fake agent that continued `session_id` and failed before its agent started.
    fn failed_continuation(id: u64, session_id: &str) -> AgentRun {
        AgentRun {
            agent_id: "fake".to_owned(),
            action_id: "ask".to_owned(),
            message_id: "m1".to_owned(),
            session_id: session_id.to_owned(),
            sent_to: Some(SessionTarget {
                session_id: session_id.to_owned(),
                working_dir: std::env::temp_dir().to_string_lossy().into_owned(),
                inbox: None,
            }),
            launched: false,
            state: RunState::Failed {
                message: "failed".to_owned(),
                log: Vec::new(),
            },
            ..finished_run(id)
        }
    }

    #[gpui_kit::test]
    fn retry_does_not_continue_a_session_in_a_terminal_and_keeps_what_the_run_carries(
        cx: &mut TestAppContext,
    ) {
        let (app, runs) = setup(cx, "definitely-not-a-program --session-id {session_id}");
        let origin = AgentRun {
            agent_id: "fake".to_owned(),
            action_id: "ask".to_owned(),
            message_id: "m1".to_owned(),
            ..finished_run(1)
        };
        let session_id = origin.session_id.clone();
        let revision = mcp::Revision {
            proposal_id: "p1".to_owned(),
            conversation_id: "19:chat".to_owned(),
            original_text: "Draft".to_owned(),
            mentions: Vec::new(),
            files: Vec::new(),
            feedback: "Shorter".to_owned(),
            agent: Some("claude".to_owned()),
            session_id: Some(session_id.clone()),
            writer: Some(format!("session:{session_id}")),
            reply_to_message_id: None,
            subject: None,
            asked_at: Utc::now(),
            delivered: false,
        };
        cx.update(|cx| {
            let store = app.read(cx).store.clone();
            let saved = std::collections::HashMap::from([("19:chat".to_owned(), revision)]);
            store
                .set_meta("mcp.revisions", &serde_json::to_string(&saved).unwrap())
                .unwrap();
            crate::agent_api::init(store, false, cx);
            cx.set_global(crate::app_state::AppHandle(app.clone()));
        });
        let wakeup = wakeup_of(&session_id);
        // A message to the inbox of another session the user has in a terminal.
        let temp = std::env::temp_dir();
        let mut delivery = failed_continuation(5, "session-inbox");
        delivery.sent_to.as_mut().unwrap().inbox = Some(super::InboxTarget {
            session: agents::RunningSession {
                session_id: "session-inbox".to_owned(),
                name: None,
                working_dir: temp.to_string_lossy().into_owned(),
                socket_path: Some(
                    temp.join("rusty-teams-no-such.sock")
                        .to_string_lossy()
                        .into(),
                ),
                process_id: 42,
            },
            // No key to read: the delivery fails at once.
            sessions_dir: temp.join("rusty-teams-no-such-sessions"),
            in_session_folder: false,
        });
        let delivered = cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                // Failed before their agents had what they carried: a wakeup, feedback, a
                // message sent to the session, and one sent to the inbox of the other.
                runs.runs.extend([
                    origin,
                    failed_continuation(2, &session_id),
                    failed_continuation(3, &session_id),
                    failed_continuation(4, &session_id),
                    delivery,
                ]);
                runs.next_id = 6;
                runs.wakeups.push(wakeup.clone());
                runs.save_wakeups(cx);
                runs.woke_for.insert(2, wakeup.clone());
                runs.resuming_revisions.insert(
                    3,
                    vec![crate::agents::HeldRevision {
                        conversation_id: "19:chat".to_owned(),
                        proposal_id: "p1".to_owned(),
                        prompt: "change p1".to_owned(),
                        step: "Changes requested".to_owned(),
                    }],
                );
                runs.mark_in_terminal(&session_id, cx);
                runs.mark_in_terminal("session-inbox", cx);
                let in_terminal = Err(tr("agent_run.retry_in_terminal"));
                assert_eq!(runs.retry(2, cx), in_terminal);
                assert_eq!(runs.retry(3, cx), Err(tr("agent_run.feedback_in_terminal")));
                assert_eq!(runs.retry(4, cx), in_terminal);
                // Nothing started beside the terminal, and every run still offers its Retry.
                assert_eq!(runs.runs.len(), 5);
                assert!(runs.runs.iter().all(|run| !run.dismissed));
                assert_eq!(runs.woke_for.get(&2), Some(&wakeup));
                assert!(runs.resuming_revisions.contains_key(&3));
                assert_eq!(runs.wakeup_of(&session_id), Some(&wakeup));
                // The button says so as it is.
                runs.retry_when_stopped(2, cx);
                let notice = app.read(cx).notice.as_ref().map(|n| n.text.clone());
                assert_eq!(notice, Some(tr("agent_run.retry_in_terminal")));
                // The inbox takes the message to the agent in the terminal.
                let delivered = runs.retry(5, cx).unwrap();
                let target = runs.get(delivered).unwrap().sent_to.clone().unwrap();
                assert!(target.inbox.is_some());
                delivered
            })
        });
        wait_until_finished(cx, &runs, delivered);
        cx.update(|cx| {
            let store = app.read(cx).store.clone();
            assert_eq!(
                super::wakeups::load(&store, &run_store::load_runs(&store)).0,
                [wakeup.clone()]
            );
        });
        // The app ran the session since: Retry wakes the agent again.
        let retried = cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                let taken_back = runs.next_id;
                runs.runs.push(AgentRun {
                    agent_id: "fake".to_owned(),
                    action_id: "ask".to_owned(),
                    session_id: session_id.clone(),
                    ..finished_run(taken_back)
                });
                runs.next_id = taken_back + 1;
                runs.retry(2, cx).unwrap()
            })
        });
        cx.update(|cx| {
            let runs = runs.read(cx);
            assert_eq!(runs.get(retried).unwrap().steps[0].1, "Woke up - PR 31");
            assert!(runs.get(2).unwrap().dismissed);
        });
        wait_until_finished(cx, &runs, retried);

        // Another draft has replaced the one the changes were for: Retry starts nothing, neither
        // the changes nor the question of the message, and its card goes.
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.resuming_revisions.get_mut(&3).unwrap()[0].proposal_id = "p0".to_owned();
                let count = runs.runs.len();
                assert_eq!(runs.retry(3, cx), Err(tr("agent_run.feedback_outdated")));
                assert_eq!(runs.runs.len(), count);
                assert!(runs.get(3).unwrap().dismissed);
                assert!(!runs.resuming_revisions.contains_key(&3));
            })
        });
    }

    #[gpui_kit::test]
    fn retry_does_not_send_a_wakeup_that_was_cancelled_or_replaced(cx: &mut TestAppContext) {
        let (_app, runs) = setup(cx, "true");
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                let session_id = "session-1";
                let carry = |runs: &mut AgentRuns, id: u64| {
                    runs.runs.push(failed_continuation(id, session_id));
                    runs.next_id = id + 1;
                    let wakeup = wakeup_of(session_id);
                    runs.wakeups = vec![wakeup.clone()];
                    runs.woke_for.insert(id, wakeup);
                };
                runs.runs.push(AgentRun {
                    agent_id: "fake".to_owned(),
                    ..finished_run(1)
                });
                let outdated = Err(tr("agent_run.wakeup_outdated"));
                // Dismissing another card of the session cancels it.
                carry(runs, 2);
                runs.dismiss(1, cx);
                assert_eq!(runs.retry(2, cx), outdated);
                assert!(runs.get(2).unwrap().dismissed);
                // The session asked for another one: that one stays.
                carry(runs, 3);
                let later = mcp::Wakeup {
                    due_at: Utc::now() + chrono::Duration::hours(1),
                    prompt: "later".to_owned(),
                    reason: "later".to_owned(),
                };
                runs.schedule_wakeup(1, later, cx).unwrap();
                assert_eq!(runs.retry(3, cx), outdated);
                assert_eq!(runs.runs.len(), 3, "nothing started");
                assert_eq!(runs.wakeup_of(session_id).unwrap().prompt, "later");
                // One its agent had already is not cancelled with a later one.
                carry(runs, 4);
                runs.wakeups[0].prompt = "later".to_owned();
                runs.cancel_wakeup(session_id, cx);
                assert!(runs.woke_for.contains_key(&4));
            })
        });
    }

    #[gpui_kit::test]
    fn a_wakeup_that_waits_in_the_session_is_stopped_when_it_is_cancelled(cx: &mut TestAppContext) {
        let (app, runs) = setup(cx, "true");
        let store = cx.update(|cx| app.read(cx).store.clone());
        let session_id = "session-1";
        // Run `id` works in the session, and its wakeup is due: the next run waits with it.
        let wake = |runs: &mut AgentRuns, id: u64, cx: &mut Context<AgentRuns>| {
            runs.runs.push(AgentRun {
                agent_id: "fake".to_owned(),
                session_id: session_id.to_owned(),
                state: RunState::Running,
                ..finished_run(id)
            });
            runs.next_id = id + 1;
            runs.lanes.admit(session_id, id);
            let wakeup = wakeup_of(session_id);
            runs.wakeups = vec![wakeup.clone()];
            runs.fire(&wakeup, cx);
            assert!(runs.get(id + 1).unwrap().is_queued());
            // An earlier version starts the run that waits, and must not wake the agent as well.
            assert_eq!(store.meta("agents.wakeups").unwrap().unwrap(), "[]");
            let saved = super::wakeups::load(&store, &run_store::load_runs(&store)).0;
            assert_eq!(saved, [wakeup]);
        };
        let stopped = |runs: &AgentRuns, id: u64| {
            let run = runs.get(id).unwrap();
            assert_eq!(run.state, RunState::Stopped);
            assert_eq!(run.pending_prompt, None);
            assert_eq!(run.current_step, tr("agent_run.wakeup_outdated"));
            assert!(runs.lanes.get(session_id).unwrap().waiting.is_empty());
            let saved = run_store::load_runs(&store);
            let saved = saved.iter().find(|run| run.id == id).unwrap();
            assert_eq!(saved.state, RunState::Stopped);
        };
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                wake(runs, 1, cx);
                runs.stop(1, cx);
                stopped(runs, 2);
                assert_eq!(runs.retry(2, cx), Err(tr("agent_run.wakeup_outdated")));
                assert!(runs.lanes.finished(session_id, 1));
            })
        });
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                // The session asks for another one while it still works.
                wake(runs, 3, cx);
                let later = mcp::Wakeup {
                    due_at: Utc::now() + chrono::Duration::hours(1),
                    prompt: "later".to_owned(),
                    reason: "later".to_owned(),
                };
                // Saved in one step: an app that ends right after it does not send the old one.
                let next = PendingWakeup {
                    prompt: "later".to_owned(),
                    ..wakeup_of(session_id)
                };
                let old = runs.wakeup_of(session_id).cloned();
                runs.save_replacing(std::slice::from_ref(&next), old.as_ref(), cx)
                    .unwrap();
                let saved = run_store::load_runs(&store);
                let carrier = saved.iter().find(|run| run.id == 4).unwrap();
                assert_eq!(carrier.state, RunState::Stopped);
                assert!(carrier.pending_prompt.is_none() && carrier.wakeup_cancelled());
                assert_eq!(super::wakeups::load(&store, &saved).0, [next]);
                runs.schedule_wakeup(3, later, cx).unwrap();
                stopped(runs, 4);
                assert_eq!(runs.wakeup_of(session_id).unwrap().prompt, "later");
                assert!(runs.lanes.finished(session_id, 3));
                // Stopping the waiting run itself is an ordinary stop.
                wake(runs, 5, cx);
                runs.stop(6, cx);
                assert_eq!(runs.get(6).unwrap().state, RunState::Stopped);
                assert!(runs.wakeups.is_empty());
                assert!(!runs.get(6).unwrap().wakeup_cancelled());
            })
        });
    }

    #[gpui_kit::test]
    fn a_wakeup_cancelled_before_a_restart_is_not_sent_by_retry_after_it(cx: &mut TestAppContext) {
        let (app, runs) = setup(cx, "true");
        let store = cx.update(|cx| app.read(cx).store.clone());
        let wakeup = wakeup_of("session-1");
        let not_sent = AgentRun {
            started_at: Utc::now(),
            pending_prompt: Some(agents::build_wakeup_prompt(&wakeup.reason, &wakeup.prompt)),
            ..failed_continuation(2, "session-1")
        };
        let first = AgentRun {
            agent_id: "fake".to_owned(),
            ..finished_run(1)
        };
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs = vec![first.clone(), not_sent.clone()];
                runs.next_id = 3;
                runs.wakeups = vec![wakeup.clone()];
                runs.woke_for.insert(2, wakeup.clone());
                runs.mark_in_terminal("session-1", cx);
                runs.persist(cx);
            })
        });
        let saved_prompt = || {
            let runs = run_store::load_runs(&store);
            runs.into_iter()
                .find(|run| run.id == 2)
                .unwrap()
                .pending_prompt
        };
        assert!(saved_prompt().is_some());
        // An earlier version, where the user dismissed the first run.
        let dismissed = AgentRun {
            dismissed: true,
            ..first
        };
        assert!(run_store::save_runs_only(
            &store,
            &[dismissed, not_sent],
            &Default::default()
        ));
        cx.update(|cx| {
            let reloaded = cx.new(|cx| AgentRuns::new(app.clone(), cx));
            assert!(reloaded.read(cx).wakeup_of("session-1").is_none());
            assert_eq!(saved_prompt(), None);
            // The same in this version.
            runs.update(cx, |runs, cx| {
                runs.persist(cx);
                assert!(saved_prompt().is_some());
                runs.dismiss(1, cx);
                assert_eq!(saved_prompt(), None);
            });
        });
    }

    #[gpui_kit::test]
    fn a_wakeup_its_agent_had_does_not_run_again_after_a_restart(cx: &mut TestAppContext) {
        let (app, runs) = setup(cx, "true");
        let store = cx.update(|cx| app.read(cx).store.clone());
        let wakeup = wakeup_of("session-1");
        for (apart, renamed) in [(false, false), (true, false), (false, true)] {
            cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    let origin = AgentRun {
                        agent_id: "fake".to_owned(),
                        ..finished_run(1)
                    };
                    let woken = AgentRun {
                        state: RunState::Running,
                        ..failed_continuation(2, "session-1")
                    };
                    runs.runs = vec![origin, woken];
                    runs.next_id = 3;
                    runs.wakeups = vec![wakeup.clone()];
                    runs.woke_for.insert(2, wakeup.clone());
                    let started = agents::RunUpdate::Started {
                        process_id: 4_000_000,
                        identity: None,
                    };
                    runs.apply_update(2, started, cx);
                    assert!(runs.wakeups.is_empty());
                    // It ended, and the next start of the app has no process to look for.
                    runs.run_mut(2).unwrap().state = RunState::Done;
                    if renamed {
                        // Another run was given the id, and not all is stored under it.
                        runs.run_mut(1).unwrap().renamed_from = vec!["launched".to_owned()];
                    }
                    assert!(runs.save_runs(cx));
                })
            });
            // The app ended before it deleted the wakeup.
            let mut stored = wakeup.clone();
            if renamed {
                stored.session_id = "launched".to_owned();
            }
            super::wakeups::save(&store, &[stored], |_| apart).unwrap();
            let restarted = cx.update(|cx| cx.new(|cx| AgentRuns::new(app.clone(), cx)));
            cx.run_until_parked();
            cx.update(|cx| {
                let restarted = restarted.read(cx);
                assert!(restarted.wakeups.is_empty());
                assert_eq!(restarted.runs.len(), 2, "the agent is not woken again");
                for key in ["agents.wakeups", "agents.wakeups_in_terminal"] {
                    assert_eq!(store.meta(key).unwrap().as_deref(), Some("[]"));
                }
            });
        }
    }

    #[gpui_kit::test]
    fn a_wakeup_its_agent_may_have_had_waits_for_retry_after_every_restart(
        cx: &mut TestAppContext,
    ) {
        let (app, runs) = setup(cx, "definitely-not-a-program --session-id {session_id}");
        let store = cx.update(|cx| app.read(cx).store.clone());
        let wakeup = wakeup_of("session-1");
        // Still saved, or its agent had it before and this run is the Retry of that one.
        for saved in [true, false] {
            cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    let origin = AgentRun {
                        agent_id: "fake".to_owned(),
                        ..finished_run(1)
                    };
                    let starting = AgentRun {
                        state: RunState::Running,
                        launched: true,
                        unaccepted_prompt: Some(wakeup.prompt_text()),
                        ..failed_continuation(2, "session-1")
                    };
                    runs.runs = vec![origin, starting];
                    runs.next_id = 3;
                    runs.wakeups = Vec::from_iter(saved.then(|| wakeup.clone()));
                    runs.woke_for = [(2, wakeup.clone())].into();
                    assert!(runs.save_wakeups_with_runs(cx));
                })
            });
            let restart = |cx: &mut TestAppContext, runs: usize| {
                let restarted = cx.update(|cx| cx.new(|cx| AgentRuns::new(app.clone(), cx)));
                cx.run_until_parked();
                cx.update(|cx| {
                    let restarted = restarted.read(cx);
                    assert_eq!(restarted.runs.len(), runs, "nothing starts by itself");
                    assert!(restarted.runs.iter().all(AgentRun::is_finished));
                    // Nor does an earlier version start anything.
                    let ahead = store.meta("agents.wakeups").unwrap();
                    assert_eq!(ahead.as_deref(), Some("[]"));
                    assert_eq!(restarted.wakeups.len(), usize::from(saved));
                });
                restarted
            };
            let restarted = restart(cx, 2);
            let retried = cx.update(|cx| {
                restarted.update(cx, |runs, cx| {
                    let retried = runs.retry(2, cx).unwrap();
                    assert_eq!(runs.woke_for.get(&retried), Some(&wakeup));
                    retried
                })
            });
            wait_until_finished(cx, &restarted, retried);
            // That one failed to start, and still only Retry sends the wakeup.
            let restarted = restart(cx, 3);
            cx.update(|cx| {
                let runs = restarted.read(cx);
                assert!(matches!(
                    runs.get(retried).unwrap().state,
                    RunState::Failed { .. }
                ));
                assert_eq!(runs.woke_for, [(retried, wakeup.clone())].into());
            });
        }
    }

    #[gpui_kit::test]
    fn a_wakeup_kept_for_retry_goes_with_its_session_to_the_id_its_cli_gives_it(
        cx: &mut TestAppContext,
    ) {
        let (app, runs) = setup(cx, "true");
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                let working = AgentRun {
                    agent_id: "fake".to_owned(),
                    session_id: "session-1".to_owned(),
                    state: RunState::Running,
                    ..finished_run(2)
                };
                runs.runs = vec![failed_continuation(1, "session-1"), working];
                runs.next_id = 3;
                runs.lanes.admit("session-1", 2);
                let wakeup = wakeup_of("session-1");
                runs.wakeups = vec![wakeup.clone()];
                runs.woke_for = [(1, wakeup.clone())].into();
                let named = agents::RunEvent::SessionId("named".to_owned());
                runs.apply_update(2, agents::RunUpdate::Event(named), cx);
                let carrier = runs.get(1).unwrap();
                assert_eq!(carrier.session_id, "named");
                assert_eq!(carrier.sent_to.as_ref().unwrap().session_id, "named");
                let renamed = PendingWakeup {
                    session_id: "named".to_owned(),
                    ..wakeup
                };
                assert_eq!(runs.woke_for.get(&1), Some(&renamed));
                // The user is done with it: nothing wakes the agent any more.
                runs.dismiss(1, cx);
                assert!(runs.wakeups.is_empty() && runs.woke_for.is_empty());
            });
            let store = &app.read(cx).store;
            let saved = super::wakeups::load(store, &run_store::load_runs(store)).0;
            assert!(saved.is_empty());
        });
    }

    #[gpui_kit::test]
    fn no_due_wakeup_starts_by_itself_when_it_is_not_known_which_run_brings_it(
        cx: &mut TestAppContext,
    ) {
        let (app, runs) = setup(cx, "definitely-not-a-program --session-id {session_id}");
        let store = cx.update(|cx| app.read(cx).store.clone());
        let wakeups = ["session-1", "session-2"].map(wakeup_of);
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                // Its agent may have had it, and one that failed.
                let starting = AgentRun {
                    state: RunState::Running,
                    launched: true,
                    unaccepted_prompt: Some(wakeups[0].prompt_text()),
                    ..failed_continuation(1, "session-1")
                };
                runs.runs = vec![starting, failed_continuation(2, "session-2")];
                runs.next_id = 3;
                runs.wakeups = wakeups.to_vec();
                runs.woke_for = (1..).zip(wakeups.clone()).collect();
                assert!(runs.save_wakeups_with_runs(cx));
            })
        });
        store.set_meta("agents.woke_for", "not readable").unwrap();
        // Also at the start after that one, which can read what the first one saved.
        for _ in 0..2 {
            let restarted = cx.update(|cx| cx.new(|cx| AgentRuns::new(app.clone(), cx)));
            cx.run_until_parked();
            cx.update(|cx| {
                let runs = restarted.read(cx);
                assert!(runs.get(3).is_none(), "nothing starts by itself");
                // One for Retry, and one for the next run of its session.
                assert_eq!(runs.woke_for, [(1, wakeups[0].clone())].into());
                assert!(runs.wakeup_of("session-2").is_some());
                assert!(runs.held_wakeups.contains("session-2"));
                // Nor does an earlier version start one.
                let ahead = store.meta("agents.wakeups").unwrap();
                assert_eq!(ahead.as_deref(), Some("[]"));
            });
        }
        let restarted = cx.update(|cx| cx.new(|cx| AgentRuns::new(app.clone(), cx)));
        // A command the app resumes has the session again.
        cx.update(|cx| {
            restarted.update(cx, |runs, cx| {
                let run = runs.run_mut(2).unwrap();
                run.state = RunState::Running;
                run.launched = true;
                let started = agents::RunUpdate::Started {
                    process_id: 4_000_000,
                    identity: None,
                };
                runs.apply_update(2, started, cx);
                assert!(!runs.wakeup_of("session-2").unwrap().waits_for_session);
                runs.run_mut(2).unwrap().state = RunState::Done;
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let woken = restarted.read(cx).get(3).unwrap();
            assert_eq!(woken.steps[0].1, "Woke up - PR 31");
        });
    }

    #[gpui_kit::test]
    fn an_agent_is_not_woken_while_that_cannot_be_saved(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        let store = Arc::new(Store::open(&path).unwrap());
        let settings = fake_settings("definitely-not-a-program --session-id {session_id}");
        run_store::save_settings(&store, &settings);
        let sql = |sql: &str| {
            let connection = rusqlite::Connection::open(&path).unwrap();
            connection.execute_batch(sql).unwrap();
        };
        let wakeup = wakeup_of("session-1");
        let runs = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
            cx.set_global(crate::app_state::AppHandle(app.clone()));
            cx.new(|cx| AgentRuns::new(app, cx))
        });
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs = vec![AgentRun {
                    agent_id: "fake".to_owned(),
                    action_id: "ask".to_owned(),
                    ..finished_run(1)
                }];
                runs.next_id = 2;
                runs.wakeups = vec![wakeup.clone()];
                assert!(runs.save_wakeups_with_runs(cx));
                sql(
                    "CREATE TRIGGER refuse BEFORE INSERT ON meta WHEN NEW.key = 'agents.woke_for'
                     BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
                );
                runs.fire(&wakeup, cx);
                let not_saved = tr("agent_run.run_not_saved");
                assert_eq!(runs.get(2).unwrap().current_step, not_saved);
                // Kept for Retry, and saved for a start of the app that knows nothing of the run.
                assert_eq!(runs.woke_for.get(&2), Some(&wakeup));
                assert_eq!(runs.wakeups, [wakeup.clone()]);
                sql("DROP TRIGGER refuse;");
                assert_eq!(runs.retry(2, cx), Ok(3));
            })
        });
        wait_until_finished(cx, &runs, 3);
        cx.update(|cx| {
            // Started this time, as far as there is a program to start.
            let step = &runs.read(cx).get(3).unwrap().current_step;
            assert!(step.contains("definitely-not-a-program"), "{step}");
        });
    }

    /// A session the user goes on with over ACP, with the Teams tools: saved as still waiting, the
    /// run would start once more after a restart and could write a second time.
    #[gpui_kit::test]
    fn an_acp_agent_with_teams_tools_does_not_start_while_its_run_cannot_be_saved(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        let store = Arc::new(Store::open(&path).unwrap());
        let sql = |sql: &str| {
            let connection = rusqlite::Connection::open(&path).unwrap();
            connection.execute_batch(sql).unwrap();
        };
        cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
            let runs = cx.new(|cx| AgentRuns::new(app, cx));
            runs.update(cx, |runs, cx| {
                let starting = |id, teams_mcp| AgentRun {
                    state: RunState::Running,
                    unaccepted_prompt: Some("What is new?".to_owned()),
                    ..acp_run(id, teams_mcp, Some("native-1"))
                };
                runs.runs = vec![starting(1, true), starting(2, false)];
                sql(
                    "CREATE TRIGGER refuse BEFORE INSERT ON meta WHEN NEW.key = 'agents.runs'
                     BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
                );
                let refused = runs.persist_carried(1, cx).unwrap_err();
                let not_saved = super::failed_outcome(tr("agent_run.run_not_saved"));
                assert_eq!(refused, not_saved);
                // Nothing it does can be repeated in Teams.
                assert_eq!(runs.persist_carried(2, cx), Ok(()));
                sql("DROP TRIGGER refuse;");
                assert_eq!(runs.persist_carried(1, cx), Ok(()));
            })
        });
    }

    /// The app may end while the last write of the agent is still being handled. The turn is over
    /// by then, and that has to be known also when the store refused it at first.
    #[gpui_kit::test]
    fn the_outcome_of_an_agent_is_saved_once_the_store_takes_it(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        let store = Arc::new(Store::open(&path).unwrap());
        let sql = |sql: &str| {
            let connection = rusqlite::Connection::open(&path).unwrap();
            connection.execute_batch(sql).unwrap();
        };
        let runs = cx.update(|cx| {
            crate::agent_api::init(store.clone(), false, cx);
            let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
            cx.new(|cx| AgentRuns::new(app, cx))
        });
        let saved = || run_store::load_runs(&store)[0].ended_with.is_some();
        let write = cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs = vec![AgentRun {
                    state: RunState::Running,
                    ..finished_run(1)
                }];
                runs.persist(cx);
                runs.ensure_ticking(cx);
                let write = crate::agent_api::begin_write("session-1", cx);
                sql(
                    "CREATE TRIGGER refuse BEFORE INSERT ON meta WHEN NEW.key = 'agents.runs'
                     BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
                );
                let answered = agents::RunOutcome {
                    status: agents::RunStatus::Completed {
                        final_text: "Done.".to_owned(),
                    },
                    exit_code: Some(0),
                    stop_unconfirmed: false,
                };
                drop(runs.agent_ended(1, Some(answered), cx));
                write
            })
        });
        for refused in [true, false] {
            if !refused {
                sql("DROP TRIGGER refuse;");
            }
            cx.update(|cx| runs.update(cx, |runs, _| runs.progress_saved_at = None));
            cx.executor().advance_clock(super::TICK);
            cx.run_until_parked();
            assert_eq!(saved(), !refused);
            cx.update(|cx| assert_eq!(runs.read(cx).progress_unsaved, refused));
        }
        drop(write);
    }

    #[gpui_kit::test]
    fn wakeups_the_store_did_not_give_at_the_start_are_not_replaced(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cache.sqlite3");
        let store = Arc::new(Store::open(&path).unwrap());
        let sql = |sql: String| {
            let connection = rusqlite::Connection::open(&path).unwrap();
            connection.execute_batch(&sql).unwrap();
        };
        let app = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
            cx.set_global(crate::app_state::AppHandle(app.clone()));
            app
        });
        let start =
            |cx: &mut TestAppContext| cx.update(|cx| cx.new(|cx| AgentRuns::new(app.clone(), cx)));
        // One in a terminal, one ahead and due.
        let mut wakeups = ["session-1", "session-2"].map(wakeup_of);
        wakeups[0].due_at += chrono::Duration::days(1);
        let runs = start(cx);
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs = vec![finished_run(1), finished_run(2)];
                runs.next_id = 3;
                runs.wakeups = wakeups.to_vec();
                runs.mark_in_terminal("session-1", cx);
                assert!(runs.save_wakeups_with_runs(cx));
            })
        });
        for key in [
            "agents.wakeups_in_terminal",
            "agents.wakeups",
            // Without it nothing tells whether the held one still counts.
            "agents.saved_runs",
        ] {
            let saved = store.meta(key).unwrap().unwrap();
            // Not text: reading it fails.
            sql(format!(
                "UPDATE meta SET value = CAST(value AS BLOB) WHERE key = '{key}'"
            ));
            let runs = start(cx);
            cx.run_until_parked();
            cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    assert_eq!(runs.wakeups.len(), 1);
                    assert!(runs.get(3).is_none(), "the due one waits too");
                    assert!(!runs.save_wakeups(cx) && !runs.save_wakeups_with_runs(cx));
                    // An earlier version of the app would wake the agent beside a terminal.
                    assert!(runs.mark_opening("session-2", cx).is_err());
                    runs.persist(cx);
                    assert!(!runs.saves_unfinished(), "nothing is tried again and again");
                })
            });
            assert!(store.meta(key).is_err(), "it is still there");
            sql(format!(
                "UPDATE meta SET value = CAST(value AS TEXT) WHERE key = '{key}'"
            ));
            assert_eq!(store.meta(key).unwrap().unwrap(), saved);
        }
        let known = super::wakeups::load(&store, &run_store::load_runs(&store)).0;
        assert_eq!(known, [wakeups[1].clone(), wakeups[0].clone()]);
        // Whichever list is unread meanwhile, the app goes on with the sessions: that takes no
        // wakeup away, and one the user cancels stays cancelled.
        let limit = run_store::RUNS_HISTORY_LIMIT as u64;
        for key in ["agents.wakeups_in_terminal", "agents.wakeups"] {
            cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.wakeups_unread = None;
                    runs.runs = vec![finished_run(1), finished_run(2)];
                    runs.next_id = 3;
                    runs.wakeups = wakeups.to_vec();
                    assert!(runs.save_wakeups_with_runs(cx));
                })
            });
            sql(format!(
                "UPDATE meta SET value = CAST(value AS BLOB) WHERE key = '{key}'"
            ));
            let unread = start(cx);
            cx.update(|cx| {
                unread.update(cx, |runs, cx| {
                    // Continued in the app, and the run and many others have ended.
                    runs.runs.push(AgentRun {
                        session_id: "session-1".to_owned(),
                        ..finished_run(3)
                    });
                    runs.runs.extend((4..=limit + 5).map(finished_run));
                    runs.next_id = limit + 6;
                    runs.prune_finished(cx);
                    runs.persist(cx);
                    // A run that failed keeps it for Retry.
                    let failed = limit + 6;
                    runs.runs.push(failed_continuation(failed, "session-2"));
                    runs.next_id = failed + 1;
                    runs.woke_for.insert(failed, wakeups[1].clone());
                    runs.cancel_wakeup("session-2", cx);
                    assert!(runs.woke_for.is_empty(), "{key}");
                    let outdated = Err(tr("agent_run.wakeup_outdated"));
                    assert_eq!(runs.retry(failed, cx), outdated);
                    // An agent that had its wakeup before the start is resumed.
                    let run = runs.run_mut(2).unwrap();
                    run.state = RunState::Running;
                    runs.woke_for.insert(2, wakeups[1].clone());
                    assert!(runs.persist_carried(2, cx).is_err());
                    runs.spend_wakeup(2);
                    assert!(runs.persist_carried(2, cx).is_ok());
                    runs.woke_for.clear();
                    let run = runs.run_mut(2).unwrap();
                    (run.state, run.ended_wakeup) = (RunState::Done, None);
                    runs.persist(cx);
                })
            });
            sql(format!(
                "UPDATE meta SET value = CAST(value AS TEXT) WHERE key = '{key}'"
            ));
            for _ in 0..2 {
                let runs = start(cx);
                cx.run_until_parked();
                cx.update(|cx| {
                    let runs = runs.read(cx);
                    assert_eq!(runs.wakeups, [wakeups[0].clone()], "{key}");
                    assert!(runs.runs.iter().all(|run| run.while_unread.is_nothing()));
                });
            }
        }
        // A damaged list never can be read: a copy stays, and wakeups are saved again.
        store.set_meta("agents.wakeups_in_terminal", "[{").unwrap();
        let runs = start(cx);
        assert!(cx.update(|cx| runs.read(cx).save_wakeups(cx)));
        let copy = store.meta("agents.wakeups_in_terminal.damaged").unwrap();
        assert_eq!(copy.as_deref(), Some("[{"));
    }

    #[gpui_kit::test]
    fn retry_after_a_restart_still_says_that_the_wakeup_was_cancelled(cx: &mut TestAppContext) {
        let (app, runs) = setup(cx, "true");
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs = vec![
                    AgentRun {
                        agent_id: "fake".to_owned(),
                        ..finished_run(1)
                    },
                    failed_continuation(2, "session-1"),
                ];
                runs.next_id = 3;
                runs.wakeups = vec![wakeup_of("session-1")];
                runs.woke_for.insert(2, runs.wakeups[0].clone());
                runs.dismiss(1, cx);
            });
            let restarted = cx.new(|cx| AgentRuns::new(app.clone(), cx));
            restarted.update(cx, |runs, cx| {
                assert_eq!(runs.retry(2, cx), Err(tr("agent_run.wakeup_outdated")));
                assert_eq!(runs.runs.len(), 2, "nothing started");
            });
        });
    }

    #[gpui_kit::test]
    fn a_cancelled_wakeup_that_could_not_be_deleted_is_deleted_with_the_next_save(
        cx: &mut TestAppContext,
    ) {
        let (_app, runs) = setup(cx, "true");
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(finished_run(1));
                runs.wakeups = vec![wakeup_of("session-1")];
                runs.rename_unsaved = true;
                runs.cancel_wakeup("session-1", cx);
                assert!(runs.held_outdated);
                runs.persist(cx);
                assert!(!runs.held_outdated);
                // Nor one its agent has.
                let wakeup = wakeup_of("session-1");
                runs.wakeups = vec![wakeup.clone()];
                runs.rename_unsaved = true;
                runs.drop_wakeup(&wakeup, cx);
                assert!(runs.held_outdated);
                runs.persist(cx);
                assert!(!runs.held_outdated);
            })
        });
    }

    #[gpui_kit::test]
    fn a_run_that_keeps_a_wakeup_for_retry_stays_in_the_history(cx: &mut TestAppContext) {
        let (app, runs) = setup(cx, "definitely-not-a-program --session-id {session_id}");
        let session_id = "session-woken".to_owned();
        let limit = run_store::RUNS_HISTORY_LIMIT as u64;
        let wakeup = wakeup_of(&session_id);
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(failed_continuation(1, &session_id));
                // Failed too, but after its agent had the wakeup: that one is no longer saved.
                runs.runs.push(failed_continuation(2, "session-spent"));
                runs.runs.extend((3..=limit + 1).map(finished_run));
                runs.runs.push(AgentRun {
                    state: RunState::Running,
                    ..finished_run(limit + 2)
                });
                runs.next_id = limit + 3;
                runs.wakeups.push(wakeup.clone());
                runs.woke_for.insert(1, wakeup.clone());
                runs.woke_for.insert(2, wakeup_of("session-spent"));
                // One more finished run than the history holds.
                let done = agents::RunOutcome {
                    status: agents::RunStatus::Completed {
                        final_text: "ok".to_owned(),
                    },
                    exit_code: None,
                    stop_unconfirmed: false,
                };
                runs.finish(limit + 2, Some(done), cx);
                // The oldest run keeps its place and its Retry. The next one goes, and what it
                // carried with it.
                assert_eq!(runs.woke_for.get(&1), Some(&wakeup));
                assert!(runs.get(2).is_none());
                assert!(!runs.woke_for.contains_key(&2));
                assert_eq!(runs.runs.len() as u64, limit + 1);
            })
        });
        cx.update(|cx| {
            let stored = run_store::load_runs(&app.read(cx).store);
            assert!(stored.iter().any(|run| run.id == 1));
            assert!(stored.iter().all(|run| run.id != 2));
        });
        // Nothing wakes the agent of the session by itself.
        cx.run_until_parked();
        cx.update(|cx| {
            let runs = runs.read(cx);
            assert!(runs.get(limit + 3).is_none());
            assert_eq!(runs.wakeup_of(&session_id), Some(&wakeup));
        });
    }

    #[gpui_kit::test]
    fn what_is_still_to_be_sent_keeps_the_runs_it_continues_in_the_history(
        cx: &mut TestAppContext,
    ) {
        let (app, runs) = setup(cx, "true");
        let limit = run_store::RUNS_HISTORY_LIMIT as u64;
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                let acp = acp_run(1, true, Some("native-1"));
                let session_id = acp.session_id.clone();
                let unnamed = AgentRun {
                    id: 2,
                    native_session_id: None,
                    ..acp.clone()
                };
                // Then an API agent answered in it, and the last two did not start.
                let api = AgentRun {
                    session_id: session_id.clone(),
                    ..finished_run(3)
                };
                let failed = |id| AgentRun {
                    launched: false,
                    sent_to: Some(SessionTarget {
                        session_id: session_id.clone(),
                        working_dir: String::new(),
                        inbox: None,
                    }),
                    ..failed_continuation(id, &session_id)
                };
                let all: Vec<AgentRun> = [acp, unnamed, api, failed(4), failed(5)]
                    .into_iter()
                    .chain((6..=limit + 6).map(finished_run))
                    .collect();
                // A wakeup, feedback on a draft, and a message, each with the session's last run.
                for keeps in 0..4 {
                    runs.runs = all.clone();
                    runs.wakeups.clear();
                    runs.resuming_revisions.clear();
                    match keeps {
                        0 => runs.wakeups.push(wakeup_of(&session_id)),
                        1 => drop(runs.resuming_revisions.insert(5, Vec::new())),
                        2 => runs.run_mut(5).unwrap().pending_prompt = Some("go on".to_owned()),
                        _ => {}
                    }
                    runs.prune_finished(cx);
                    assert!(runs.save_wakeups_with_runs(cx));
                    let saved = run_store::load_runs(&app.read(cx).store);
                    for kept in [&runs.runs, &saved] {
                        let ids: Vec<u64> = kept.iter().map(|run| run.id).take(5).collect();
                        let expected = match keeps {
                            3 => [7, 8, 9, 10, 11],
                            _ => [1, 2, 3, 5, 7],
                        };
                        assert_eq!(ids, expected, "{keeps}");
                    }
                }
            })
        });
    }

    #[gpui_kit::test]
    fn runs_whose_stop_is_not_confirmed_take_no_place_in_the_history(cx: &mut TestAppContext) {
        let (app, runs) = setup(cx, "definitely-not-a-program --session-id {session_id}");
        let session_id = "session-woken".to_owned();
        let limit = run_store::RUNS_HISTORY_LIMIT as u64;
        let wakeup = wakeup_of(&session_id);
        let (origin, woken) = (limit + 2, limit + 3);
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                // More of them than the history holds: one in the session, the others elsewhere.
                runs.runs.push(AgentRun {
                    unconfirmed_stop: true,
                    session_id: session_id.clone(),
                    ..finished_run(1)
                });
                runs.runs.extend((2..=limit + 1).map(|id| AgentRun {
                    unconfirmed_stop: true,
                    ..finished_run(id)
                }));
                // Nor does one whose session is not all stored under its new id.
                runs.runs[1].unconfirmed_stop = false;
                runs.runs[1].renamed_from = vec!["launched".to_owned()];
                // The run that asked for the wakeup, and the one it woke, which fails because
                // that stop is still not confirmed.
                runs.runs.push(AgentRun {
                    agent_id: "fake".to_owned(),
                    action_id: "ask".to_owned(),
                    session_id: session_id.clone(),
                    ..finished_run(origin)
                });
                runs.runs.push(AgentRun {
                    state: RunState::Running,
                    ..failed_continuation(woken, &session_id)
                });
                runs.next_id = woken + 1;
                runs.wakeups.push(wakeup.clone());
                runs.woke_for.insert(woken, wakeup.clone());
                let failed = super::failed_outcome(tr("agent_run.stop_unconfirmed"));
                runs.finish(woken, Some(failed), cx);
                // Both stay, and the failed one keeps the wakeup for Retry.
                assert!(runs.get(origin).is_some());
                let failed = runs.get(woken).unwrap();
                assert!(matches!(failed.state, RunState::Failed { .. }));
                assert_eq!(runs.woke_for.get(&woken), Some(&wakeup));
            })
        });
        cx.update(|cx| {
            let stored = run_store::load_runs(&app.read(cx).store);
            assert_eq!(stored.len() as u64, woken);
        });
        // Nothing wakes the agent again by itself, to fail the same way.
        cx.run_until_parked();
        cx.update(|cx| {
            let runs = runs.read(cx);
            assert!(runs.get(woken + 1).is_none());
            assert_eq!(runs.wakeup_of(&session_id), Some(&wakeup));
        });
    }

    #[gpui_kit::test]
    fn a_wakeup_whose_run_waits_when_its_session_goes_to_a_terminal_is_held(
        cx: &mut TestAppContext,
    ) {
        let (app, runs) = setup(cx, "true");
        let finished = AgentRun {
            agent_id: "fake".to_owned(),
            ..finished_run(1)
        };
        let session_id = finished.session_id.clone();
        let wakeup = wakeup_of(&session_id);
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                // Woken while a stop in the session was under way, and waiting for it.
                let woken = AgentRun {
                    state: RunState::Running,
                    pending_prompt: Some("check CI".to_owned()),
                    ..failed_continuation(2, &session_id)
                };
                runs.runs.extend([finished, woken]);
                runs.next_id = 3;
                runs.wakeups.push(wakeup.clone());
                runs.save_wakeups(cx);
                runs.woke_for.insert(2, wakeup.clone());
                let kill = runs.lanes.kill_started(&session_id);
                runs.lanes.admit(&session_id, 2);
                runs.stop_and_open_session(1, cx);
                assert!(runs.open_deferred.contains(&1));
                runs.finish_kill(Some(kill), cx);
                // The run that waited is cancelled. Its wakeup is not spent, the user did not
                // stop it: it waits for the session, and the run before says so.
                assert_eq!(runs.get(2).unwrap().state, RunState::Stopped);
                assert!(runs.woke_for.is_empty());
                assert_eq!(runs.wakeup_of(&session_id), Some(&wakeup));
                assert!(runs.held_wakeups.contains(&session_id));
                let step = runs.get(1).unwrap().current_step.clone();
                assert!(step.starts_with("Wake-up at "), "{step}");
            })
        });
        cx.update(|cx| {
            let store = app.read(cx).store.clone();
            assert_eq!(
                super::wakeups::load(&store, &run_store::load_runs(&store)).0,
                [wakeup.clone()]
            );
        });
        // A run the app starts in the session takes it back, and the wakeup runs.
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(AgentRun {
                    agent_id: "fake".to_owned(),
                    action_id: "ask".to_owned(),
                    session_id: session_id.clone(),
                    ..finished_run(3)
                });
                runs.next_id = 4;
                runs.release_held_wakeup(&session_id, cx);
            })
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let run = runs.read(cx).get(4).unwrap();
            assert_eq!(run.steps[0].1, "Woke up - PR 31");
        });
        wait_until_finished(cx, &runs, 4);
    }

    #[gpui_kit::test]
    fn a_wakeup_armed_before_its_session_takes_another_id_still_runs(cx: &mut TestAppContext) {
        let (_app, runs) = setup(cx, "true");
        let working = AgentRun {
            agent_id: "fake".to_owned(),
            action_id: "ask".to_owned(),
            state: RunState::Running,
            ..finished_run(1)
        };
        let session_id = working.session_id.clone();
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(working);
                runs.next_id = 2;
                runs.lanes.admit(&session_id, 1);
                // Its timer is armed with the id the session has now.
                let wakeup = wakeup_of(&session_id);
                let wakeup = mcp::Wakeup {
                    due_at: wakeup.due_at,
                    prompt: wakeup.prompt,
                    reason: wakeup.reason,
                };
                runs.schedule_wakeup(1, wakeup, cx).unwrap();
                // The agent names the session another id before the timer fires, and ends.
                runs.apply_update(
                    1,
                    agents::RunUpdate::Event(agents::RunEvent::SessionId("renamed".to_owned())),
                    cx,
                );
                let done = agents::RunOutcome {
                    status: agents::RunStatus::Completed {
                        final_text: "ok".to_owned(),
                    },
                    exit_code: None,
                    stop_unconfirmed: false,
                };
                runs.finish(1, Some(done), cx);
                assert!(runs.wakeup_of(&session_id).is_none());
                assert!(runs.wakeup_of("renamed").is_some());
            })
        });
        // The wakeup still wakes the agent, in the session under its new id.
        cx.run_until_parked();
        cx.update(|cx| {
            let run = runs.read(cx).get(2).unwrap();
            assert_eq!(run.session_id, "renamed");
            assert_eq!(run.steps[0].1, "Woke up - PR 31");
        });
        wait_until_finished(cx, &runs, 2);
    }

    #[gpui_kit::test]
    fn a_continued_session_does_not_take_over_a_failure_by_stop(cx: &mut TestAppContext) {
        let (_app, runs) = setup(cx, "true");
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                let mut origin = AgentRun {
                    agent_id: "fake".to_owned(),
                    action_id: "ask".to_owned(),
                    ..finished_run(1)
                };
                origin.mark_stop_unconfirmed();
                let session_id = origin.session_id.clone();
                runs.runs.push(origin);
                runs.next_id = 2;
                runs.resume_session(
                    &session_id,
                    "go on".to_owned(),
                    String::new(),
                    Vec::new(),
                    cx,
                );
                let resumed = runs.run_mut(2).unwrap();
                assert!(!resumed.failed_by_stop);
                // Interrupted by the next exit, and its stop confirmed at the start after it.
                resumed.mark_interrupted();
                resumed.unconfirmed_stop = true;
                runs.note_stop(2, Ok(()), cx);
                assert!(matches!(
                    runs.get(2).unwrap().state,
                    RunState::Failed { ref message, .. } if *message == tr("agent_run.interrupted")
                ));
            })
        });
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn a_session_is_not_continued_by_an_agent_changed_meanwhile(cx: &mut TestAppContext) {
        let (_app, runs) = setup(cx, "true");
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                let mut acp = AgentProfile {
                    id: "acp".to_owned(),
                    command: "adapter".to_owned(),
                    output: agents::OutputFormat::Acp,
                    ..AgentProfile::default()
                };
                let origin = AgentRun {
                    action_id: "ask".to_owned(),
                    ..acp_run(1, true, Some("native-1"))
                };
                let next = AgentRun {
                    launched_as: None,
                    sent_to: Some(SessionTarget {
                        session_id: origin.session_id.clone(),
                        working_dir: String::new(),
                        inbox: None,
                    }),
                    session_id: origin.session_id.clone(),
                    ..AgentRun {
                        id: 2,
                        ..origin.clone()
                    }
                };
                runs.settings.agents.push(acp.clone());
                runs.runs.extend([origin.clone(), next.clone()]);
                assert!(runs.launch_plan(&next, "go on", cx).is_ok());
                assert!(runs.resume_plan(&origin, cx).is_ok());
                acp.destination_revision = 1;
                *runs.settings.agents.last_mut().unwrap() = acp;
                let changed = Some(tr("agent_run.agent_changed"));
                assert_eq!(runs.launch_plan(&next, "go on", cx).err(), changed);
                assert_eq!(runs.resume_plan(&origin, cx).err(), changed);
                runs.settings.agents.pop();
                let gone = Some(tr("agent_run.agent_gone"));
                assert_eq!(runs.resume_plan(&origin, cx).err(), gone);
            })
        });
    }

    #[gpui_kit::test]
    fn a_teams_call_does_not_show_that_an_acp_agent_took_up_its_prompt(cx: &mut TestAppContext) {
        let (app, runs) = setup(cx, "true");
        let origin = acp_run(1, true, Some("native-1"));
        let session_id = origin.session_id.clone();
        let writer = format!("session:{session_id}");
        let revision = mcp::Revision {
            proposal_id: "p1".to_owned(),
            conversation_id: "19:chat".to_owned(),
            original_text: "Draft".to_owned(),
            mentions: Vec::new(),
            files: Vec::new(),
            feedback: "Shorter".to_owned(),
            agent: Some("copilot".to_owned()),
            session_id: Some(session_id.clone()),
            writer: Some(writer.clone()),
            reply_to_message_id: None,
            subject: None,
            asked_at: Utc::now(),
            delivered: false,
        };
        // What the agent reads at its next tool call while the feedback has not reached it.
        let unseen = serde_json::json!([{
            "seq": 1,
            "proposal_id": "p1",
            "conversation_id": "19:chat",
            "kind": { "kind": "message" },
            "outcome": "revision_requested",
            "feedback": "Shorter",
            "writer": writer,
        }]);
        cx.update(|cx| {
            let store = app.read(cx).store.clone();
            let saved = std::collections::HashMap::from([("19:chat".to_owned(), revision)]);
            store
                .set_meta("mcp.revisions", &serde_json::to_string(&saved).unwrap())
                .unwrap();
            store
                .set_meta("mcp.unseen_outcomes", &unseen.to_string())
                .unwrap();
            crate::agent_api::init(store, false, cx);
        });
        let unseen_proposals = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                let json = app
                    .read(cx)
                    .store
                    .meta("mcp.unseen_outcomes")
                    .unwrap()
                    .unwrap_or_default();
                serde_json::from_str::<Vec<mcp::UnseenOutcome>>(&json)
                    .unwrap()
                    .into_iter()
                    .map(|outcome| outcome.proposal_id)
                    .collect::<Vec<_>>()
            })
        };
        let saved_wakeups = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                super::wakeups::load(
                    &app.read(cx).store,
                    &run_store::load_runs(&app.read(cx).store),
                )
                .0
            })
        };
        // A continuation of the session over ACP, with the Teams tools.
        let continuation = |id: u64| AgentRun {
            session_id: session_id.clone(),
            state: RunState::Running,
            ..acp_run(id, true, Some("native-1"))
        };
        let feedback = || {
            vec![crate::agents::HeldRevision {
                conversation_id: "19:chat".to_owned(),
                proposal_id: "p1".to_owned(),
                prompt: "change p1".to_owned(),
                step: "Changes requested".to_owned(),
            }]
        };

        // It sends the feedback on p1 and was woken by a wakeup, in a session the user had opened
        // in a terminal. Its adapter calls a Teams tool, as it may while it loads the session, and
        // then fails without a word on the prompt. The call does not bring the feedback the
        // prompt carries, and spends nothing: the feedback and the wakeup stay for Retry, and
        // the terminal keeps the session.
        let woke = wakeup_of(&session_id);
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(origin);
                runs.next_id = 2;
                runs.mark_in_terminal(&session_id, cx);
                runs.runs.push(continuation(2));
                runs.next_id = 3;
                runs.resuming_revisions.insert(2, feedback());
                runs.wakeups.push(woke.clone());
                runs.save_wakeups(cx);
                runs.woke_for.insert(2, woke.clone());
                runs.withhold_carried(2, cx);
                assert!(crate::agent_api::call_brings(&session_id, cx).is_empty());
            })
        });
        cx.run_until_parked();
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                assert_eq!(runs.wakeup_of(&session_id), Some(&woke));
                assert!(runs.is_in_terminal(&session_id));
                let failed = super::failed_outcome("session/load failed".to_owned());
                runs.finish(2, Some(failed), cx);
                assert!(runs.is_in_terminal(&session_id));
                assert_eq!(runs.woke_for.get(&2), Some(&woke));
                assert_eq!(runs.resuming_revisions.get(&2), Some(&feedback()));
            })
        });
        assert_eq!(saved_wakeups(cx), [woke.clone()]);
        assert_eq!(unseen_proposals(cx), ["p1"]);

        // The next one calls as well, and then its adapter says it took up the prompt: that
        // spends both, and gives the app the session back.
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(continuation(3));
                runs.next_id = 4;
                let revisions = runs.resuming_revisions.remove(&2).unwrap();
                runs.resuming_revisions.insert(3, revisions);
                let wakeup = runs.woke_for.remove(&2).unwrap();
                runs.woke_for.insert(3, wakeup);
                runs.withhold_carried(3, cx);
                assert!(crate::agent_api::call_brings(&session_id, cx).is_empty());
                runs.apply_update(3, agents::RunUpdate::PromptSent, cx);
                assert!(runs.wakeup_of(&session_id).is_none());
                assert!(!runs.is_in_terminal(&session_id));
                runs.finish(3, Some(super::failed_outcome("gone".to_owned())), cx);
                assert!(crate::agent_api::call_brings(&session_id, cx).is_empty());
            })
        });
        assert!(saved_wakeups(cx).is_empty());
        assert!(unseen_proposals(cx).is_empty());
    }

    #[gpui_kit::test]
    fn feedback_whose_agent_never_started_stays_unseen_and_retry_sends_it_again(
        cx: &mut TestAppContext,
    ) {
        let (app, runs) = setup(cx, "definitely-not-a-program --session-id {session_id}");
        let origin = AgentRun {
            agent_id: "fake".to_owned(),
            action_id: "ask".to_owned(),
            ..finished_run(1)
        };
        let session_id = origin.session_id.clone();
        let writer = format!("session:{session_id}");
        let revision = mcp::Revision {
            proposal_id: "p1".to_owned(),
            conversation_id: "19:chat".to_owned(),
            original_text: "Draft".to_owned(),
            mentions: Vec::new(),
            files: Vec::new(),
            feedback: "Shorter".to_owned(),
            agent: Some("claude".to_owned()),
            session_id: Some(session_id.clone()),
            writer: Some(writer.clone()),
            reply_to_message_id: None,
            subject: None,
            asked_at: Utc::now(),
            delivered: false,
        };
        // What the agent reads at its next tool call while the feedback has not reached it.
        let unseen = serde_json::json!([{
            "seq": 1,
            "proposal_id": "p1",
            "conversation_id": "19:chat",
            "kind": { "kind": "message" },
            "outcome": "revision_requested",
            "feedback": "Shorter",
            "writer": writer,
        }]);
        cx.update(|cx| {
            let store = app.read(cx).store.clone();
            let saved = std::collections::HashMap::from([("19:chat".to_owned(), revision)]);
            store
                .set_meta("mcp.revisions", &serde_json::to_string(&saved).unwrap())
                .unwrap();
            store
                .set_meta("mcp.unseen_outcomes", &unseen.to_string())
                .unwrap();
            crate::agent_api::init(store, false, cx);
            cx.set_global(crate::app_state::AppHandle(app.clone()));
        });
        let unseen_proposals = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                let json = app
                    .read(cx)
                    .store
                    .meta("mcp.unseen_outcomes")
                    .unwrap()
                    .unwrap_or_default();
                serde_json::from_str::<Vec<mcp::UnseenOutcome>>(&json)
                    .unwrap()
                    .into_iter()
                    .map(|outcome| outcome.proposal_id)
                    .collect::<Vec<_>>()
            })
        };
        let held = crate::agents::HeldRevision {
            conversation_id: "19:chat".to_owned(),
            proposal_id: "p1".to_owned(),
            prompt: "change p1".to_owned(),
            step: "Changes requested".to_owned(),
        };
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(origin);
                runs.next_id = 2;
                runs.resume_when_idle(&session_id, held, cx);
            })
        });
        wait_until_finished(cx, &runs, 2);
        // The agent never started: the feedback is neither delivered nor taken from its outcomes.
        assert!(matches!(state_of(cx, &runs, 2), RunState::Failed { .. }));
        assert_eq!(unseen_proposals(cx), ["p1"]);
        cx.update(|cx| assert!(!crate::agent_api::revision("19:chat", cx).unwrap().delivered));
        // Retry sends the feedback again, not the question of the message.
        let retried = cx
            .update(|cx| runs.update(cx, |runs, cx| runs.retry(2, cx)))
            .unwrap();
        cx.update(|cx| {
            let runs = runs.read(cx);
            assert_eq!(runs.get(retried).unwrap().steps[0].1, "Changes requested");
            assert!(runs.get(2).unwrap().dismissed);
        });
        wait_until_finished(cx, &runs, retried);
        assert_eq!(unseen_proposals(cx), ["p1"]);
    }

    /// A continuation that sent the feedback on p1 ends done with an answer only, no new draft,
    /// and the app ends while the run waits for the writes of its session (`agent_ended`), with
    /// a write of the session under way or none. The app then starts again as `main` starts it:
    /// first the Teams MCP server, which sends the feedback that is not delivered again, then the
    /// runs.
    fn restart_after_feedback_was_answered(
        cx: &mut TestAppContext,
        write_under_way: bool,
        stopped: bool,
    ) -> (Entity<AppState>, Entity<AgentRuns>) {
        let (app, runs) = setup(cx, "definitely-not-a-program --session-id {session_id}");
        let origin = AgentRun {
            agent_id: "fake".to_owned(),
            action_id: "ask".to_owned(),
            ..finished_run(1)
        };
        let session_id = origin.session_id.clone();
        let continuation = AgentRun {
            state: RunState::Running,
            ended_at: None,
            launched: true,
            ..failed_continuation(2, &session_id)
        };
        let revision = mcp::Revision {
            proposal_id: "p1".to_owned(),
            conversation_id: "19:chat".to_owned(),
            original_text: "Draft".to_owned(),
            mentions: Vec::new(),
            files: Vec::new(),
            feedback: "Shorter".to_owned(),
            agent: Some("claude".to_owned()),
            session_id: Some(session_id.clone()),
            writer: Some(format!("session:{session_id}")),
            reply_to_message_id: None,
            subject: None,
            asked_at: Utc::now(),
            delivered: false,
        };
        cx.update(|cx| {
            let store = app.read(cx).store.clone();
            let saved = std::collections::HashMap::from([("19:chat".to_owned(), revision)]);
            store
                .set_meta("mcp.revisions", &serde_json::to_string(&saved).unwrap())
                .unwrap();
            crate::agent_api::init(store, false, cx);
            cx.set_global(crate::app_state::AppHandle(app.clone()));
        });
        // What the server sends at this first start reaches no runs: none listen.
        cx.run_until_parked();
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.extend([origin, continuation]);
                runs.next_id = 3;
                runs.resuming_revisions.insert(
                    2,
                    vec![crate::agents::HeldRevision {
                        conversation_id: "19:chat".to_owned(),
                        proposal_id: "p1".to_owned(),
                        prompt: "change p1".to_owned(),
                        step: "Changes requested".to_owned(),
                    }],
                );
                // A write of the session the server still makes, a reaction for example.
                let write = write_under_way.then(|| crate::agent_api::begin_write(&session_id, cx));
                let answered = agents::RunOutcome {
                    status: agents::RunStatus::Completed {
                        final_text: "It cannot be shorter.".to_owned(),
                    },
                    exit_code: Some(0),
                    stop_unconfirmed: false,
                };
                // The app ends during the wait: `finish` never comes, and the write is cut off.
                runs.stops.insert(2, tokio::sync::oneshot::channel().0);
                let waits = runs.agent_ended(2, Some(answered), cx);
                if stopped {
                    runs.stop(2, cx);
                }
                drop((waits, write));
            })
        });
        cx.update(|cx| {
            let stored = run_store::load_runs(&app.read(cx).store);
            let saved = stored.iter().find(|run| run.id == 2).unwrap();
            assert!(saved.is_running());
            let ended = saved.ended_with.as_ref().unwrap();
            assert_eq!(ended.carried, [("19:chat".to_owned(), "p1".to_owned())]);
            assert_eq!(ended.writes_pending, write_under_way);
            // An earlier version of the app, which does not know `ended_with`, finds it done.
            let json = app.read(cx).store.meta("agents.runs").unwrap().unwrap();
            let json: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap();
            let saved = json.iter().find(|run| run["id"] == 2).unwrap();
            assert_eq!(saved["state"], "Done");
            assert_eq!(saved["final_text"], "It cannot be shorter.");
            assert!(saved["ended_at"].is_string());
        });
        let reloaded = cx.update(|cx| {
            let store = app.read(cx).store.clone();
            crate::agent_api::init(store, false, cx);
            let reloaded = cx.new(|cx| AgentRuns::new(app.clone(), cx));
            cx.set_global(crate::agents::runs::AgentRunsHandle(reloaded.clone()));
            reloaded
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let run = reloaded.read(cx).get(2).unwrap();
            assert_eq!(run.state, RunState::Done);
            assert!(run.ended_with.is_none());
        });
        (app, reloaded)
    }

    #[gpui_kit::test]
    fn feedback_a_run_answered_is_not_sent_again_by_a_restart_while_it_waited_for_no_write(
        cx: &mut TestAppContext,
    ) {
        let (app, runs) = restart_after_feedback_was_answered(cx, false, false);
        cx.update(|cx| {
            // Delivered, as `finish` would have marked it, also for the start after this one.
            assert!(crate::agent_api::revision("19:chat", cx).unwrap().delivered);
            let json = app.read(cx).store.meta("mcp.revisions").unwrap().unwrap();
            let saved: std::collections::HashMap<String, mcp::Revision> =
                serde_json::from_str(&json).unwrap();
            assert!(saved["19:chat"].delivered);
            // No run takes it to the agent a second time.
            let runs = runs.read(cx);
            assert!(runs.get(3).is_none());
            assert!(runs.resuming_revisions.is_empty() && runs.held_revisions.is_empty());
        });
    }

    #[gpui_kit::test]
    fn feedback_a_stopped_run_answered_is_not_sent_again_by_a_restart(cx: &mut TestAppContext) {
        let (_app, runs) = restart_after_feedback_was_answered(cx, true, true);
        cx.update(|cx| {
            assert!(crate::agent_api::revision("19:chat", cx).unwrap().delivered);
            assert!(runs.read(cx).get(3).is_none());
        });
    }

    #[gpui_kit::test]
    fn feedback_is_sent_again_by_a_restart_that_cut_off_a_write_of_the_run_that_answered_it(
        cx: &mut TestAppContext,
    ) {
        let (_app, runs) = restart_after_feedback_was_answered(cx, true, false);
        cx.update(|cx| {
            // The write may have been the new draft: the feedback still waits for it.
            assert!(!crate::agent_api::revision("19:chat", cx).unwrap().delivered);
            let runs = runs.read(cx);
            let again = runs.get(3).unwrap();
            let step = super::tr_with("agent_run.revision_requested", &[("feedback", "Shorter")]);
            assert_eq!(again.steps[0].1, step);
            assert_eq!(again.sent_to.as_ref().unwrap().session_id, "session-1");
        });
    }

    #[test]
    fn an_end_saved_before_the_feedback_and_writes_were_saved_with_it_still_loads() {
        let saved = serde_json::json!({ "outcome": null, "at": "2026-10-01T09:00:00Z" });
        let ended: super::EndedWith = serde_json::from_value(saved).unwrap();
        assert!(ended.carried.is_empty() && !ended.writes_pending && !ended.resuming);
    }

    #[gpui_kit::test]
    fn an_agent_deleted_during_the_recovery_is_not_started_again(cx: &mut TestAppContext) {
        let (app, _runs) = setup(cx, "definitely-not-a-program --session-id {session_id}");
        let reloaded = cx.update(|cx| {
            run_store::save_runs(&app.read(cx).store, &[running_run(5)], &Default::default());
            cx.new(|cx| AgentRuns::new(app.clone(), cx))
        });
        cx.update(|cx| {
            reloaded.update(cx, |runs, cx| {
                if !runs.resuming.contains(&5) {
                    runs.resume_next(cx);
                }
                assert!(runs.resuming.contains(&5));
                runs.update_settings(|settings| settings.agents.clear(), cx);
            })
        });
        wait_until_finished(cx, &reloaded, 5);
        cx.update(|cx| {
            let run = reloaded.read(cx).get(5).unwrap();
            let gone = tr("agent_run.agent_gone");
            assert!(matches!(
                &run.state,
                RunState::Failed { message, .. } if message.contains(&gone)
            ));
            assert!(run.launched_as.is_none());
        });
    }

    #[gpui_kit::test]
    fn a_stop_that_is_not_confirmed_is_reported_and_remembered(cx: &mut TestAppContext) {
        let (app, runs) = setup(cx, "true");
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                let mut run = finished_run(1);
                run.state = RunState::Running;
                run.process_id = Some(7);
                runs.runs.push(run);
                let left = |second| {
                    let at = std::time::UNIX_EPOCH + Duration::from_secs(second);
                    agents::LeftRunning::unseen(at)
                };
                // As the next start of the app reads it.
                let saved = |cx: &super::App| {
                    let run = run_store::load_runs(&app.read(cx).store).remove(0);
                    (run.unconfirmed_stop, run.stop_left)
                };
                runs.apply_update(1, agents::RunUpdate::StopFailed(left(1)), cx);
                let outcome = agents::RunOutcome {
                    status: agents::RunStatus::Stopped,
                    exit_code: None,
                    stop_unconfirmed: true,
                };
                runs.finish(1, Some(outcome), cx);
                let run = runs.get(1).unwrap();
                assert!(run.unconfirmed_stop);
                assert_eq!(run.process_id, Some(7));
                assert!(matches!(run.state, RunState::Failed { .. }));
                assert_eq!(saved(cx), (true, Some(left(1))));
                // Tried again: the last stop knows best, until one is confirmed.
                runs.note_stop(1, Err(left(2)), cx);
                assert_eq!(saved(cx), (true, Some(left(2))));
                runs.note_stop(1, Ok(()), cx);
                assert_eq!(saved(cx), (false, None));
            })
        });
    }

    fn setup(cx: &mut TestAppContext, command: &str) -> (Entity<AppState>, Entity<AgentRuns>) {
        cx.executor().allow_parking();
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_messages(&[MessageRecord {
                conversation_id: "19:chat".to_owned(),
                message_id: "m1".to_owned(),
                sender_name: Some("Ada".to_owned()),
                created_at: Utc.with_ymd_and_hms(2026, 10, 1, 9, 0, 0).unwrap(),
                body_html: "<p>Where is the report?</p>".to_owned(),
                attachments_json: "[]".to_owned(),
                reactions_json: "[]".to_owned(),
                mentions_json: "[]".to_owned(),
                links_json: "[]".to_owned(),
                ..MessageRecord::default()
            }])
            .unwrap();
        run_store::save_settings(&store, &fake_settings(command));
        cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store, Mode::default()));
            let runs = cx.new(|cx| AgentRuns::new(app.clone(), cx));
            (app, runs)
        })
    }

    #[gpui_kit::test]
    fn deleting_an_agent_drops_its_panel_transcripts(cx: &mut TestAppContext) {
        let (app, runs) = setup(cx, "true");
        let store = cx.update(|cx| app.read(cx).store.clone());
        let gone = AgentProfile {
            id: "gone".to_owned(),
            ..AgentProfile::default()
        };
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.update_settings(|settings| settings.agents.push(gone), cx)
            })
        });
        for agent_id in ["fake", "gone"] {
            run_store::reset_panel_session(&store, "19:chat", agent_id, 1, None, 0).unwrap();
        }
        // As Settings deletes an agent.
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.update_settings(
                    |settings| {
                        settings.agents.retain(|agent| agent.id != "gone");
                        settings.retired_agent_ids.push("gone".to_owned());
                    },
                    cx,
                )
            })
        });
        cx.run_until_parked();
        assert_eq!(
            run_store::find_panel_session(&store, "19:chat", "gone"),
            None
        );
        assert!(run_store::find_panel_session(&store, "19:chat", "fake").is_some());
    }

    fn wait_until_finished(cx: &mut TestAppContext, runs: &Entity<AgentRuns>, run_id: u64) {
        for _ in 0..500 {
            cx.run_until_parked();
            let finished = cx.update(|cx| {
                runs.read(cx)
                    .get(run_id)
                    .is_some_and(|run| run.is_finished())
            });
            if finished {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the run did not finish");
    }

    /// No agent goes on when the test ends: its task would wake a scheduler that is gone.
    fn wait_for_agents(cx: &mut TestAppContext, runs: &Entity<AgentRuns>) {
        for _ in 0..500 {
            cx.run_until_parked();
            if cx.update(|cx| runs.read(cx).stops.is_empty()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("an agent did not end");
    }

    #[cfg(unix)]
    mod shell_runs {
        use std::time::Duration;

        use gpui_kit::AppContext as _;

        use super::super::InboxTarget;
        use super::{
            AgentAction, AgentProfile, AgentRun, AgentRuns, Entity, RunState, SessionTarget,
            StartOptions, TestAppContext, run_store, setup, wait_until_finished,
        };

        const SESSION_COMMAND: &str = "sh -c 'sleep 1' --session-id {session_id}";

        fn target_of(session_id: String) -> StartOptions {
            StartOptions {
                working_dir: None,
                remember_working_dir: false,
                session: Some(SessionTarget {
                    session_id,
                    working_dir: std::env::temp_dir().to_string_lossy().into_owned(),
                    inbox: None,
                }),
            }
        }

        type LaneView = Option<(Option<u64>, Vec<u64>)>;

        fn lane_of(
            cx: &mut TestAppContext,
            runs: &Entity<AgentRuns>,
            session_id: &str,
        ) -> LaneView {
            cx.update(|cx| {
                runs.read(cx).lanes.get(session_id).map(|lane| {
                    (
                        lane.active.first().copied(),
                        lane.waiting.iter().copied().collect::<Vec<u64>>(),
                    )
                })
            })
        }

        fn send_chain(
            cx: &mut TestAppContext,
            runs: &Entity<AgentRuns>,
        ) -> (u64, u64, u64, String) {
            cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    let first = runs
                        .start_with("ask", "19:chat", "m1", "", StartOptions::default(), cx)
                        .unwrap();
                    let session_id = runs.get(first).unwrap().session_id.clone();
                    let second = runs
                        .start_with(
                            "ask",
                            "19:chat",
                            "m1",
                            "two",
                            target_of(session_id.clone()),
                            cx,
                        )
                        .unwrap();
                    let third = runs
                        .start_with(
                            "ask",
                            "19:chat",
                            "m1",
                            "three",
                            target_of(session_id.clone()),
                            cx,
                        )
                        .unwrap();
                    (first, second, third, session_id)
                })
            })
        }

        fn started_and_ended(
            cx: &mut TestAppContext,
            runs: &Entity<AgentRuns>,
            run_id: u64,
        ) -> (chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>) {
            cx.update(|cx| {
                let run = runs.read(cx).get(run_id).unwrap();
                (run.started_at, run.ended_at.unwrap())
            })
        }

        #[gpui_kit::test]
        fn two_sends_to_one_session_run_strictly_one_after_another(cx: &mut TestAppContext) {
            let (_, runs) = setup(cx, SESSION_COMMAND);
            let (first, second, third, session_id) = send_chain(cx, &runs);
            assert_eq!(
                lane_of(cx, &runs, &session_id),
                Some((Some(first), vec![second, third]))
            );
            cx.update(|cx| {
                let queued = runs.read(cx).get(second).unwrap();
                assert_eq!(queued.current_step, "Queued");
                let prompt = queued.pending_prompt.clone().unwrap();
                assert!(prompt.contains("write_message") && prompt.contains("m1"));
                assert!(prompt.ends_with("\n\ntwo"));
                assert_eq!(queued.extra, "two");
                assert_eq!(queued.session_id, session_id);
            });
            wait_until_finished(cx, &runs, first);
            assert_eq!(
                lane_of(cx, &runs, &session_id),
                Some((Some(second), vec![third]))
            );
            cx.update(|cx| {
                assert!(!runs.read(cx).get(second).unwrap().is_queued());
                assert!(runs.read(cx).get(third).unwrap().is_queued());
            });
            wait_until_finished(cx, &runs, second);
            assert_eq!(lane_of(cx, &runs, &session_id), Some((Some(third), vec![])));
            wait_until_finished(cx, &runs, third);
            assert_eq!(lane_of(cx, &runs, &session_id), None);
            let (_, first_ended) = started_and_ended(cx, &runs, first);
            let (second_started, second_ended) = started_and_ended(cx, &runs, second);
            let (third_started, _) = started_and_ended(cx, &runs, third);
            assert!(second_started >= first_ended);
            assert!(third_started >= second_ended);
        }

        #[gpui_kit::test]
        fn a_session_is_free_only_once_the_mcp_server_has_made_what_its_run_writes(
            cx: &mut TestAppContext,
        ) {
            let (app, runs) = setup(cx, "sh -c 'true' --session-id {session_id}");
            cx.update(|cx| {
                let store = app.read(cx).store.clone();
                crate::agent_api::init(store, false, cx);
            });
            let (first, next, session_id, write) = cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    let first = runs
                        .start_with("ask", "19:chat", "m1", "", StartOptions::default(), cx)
                        .unwrap();
                    let session_id = runs.get(first).unwrap().session_id.clone();
                    // A write of the run that the server still makes after the agent has ended,
                    // as when the agent was stopped or its call failed in its connection.
                    let write = crate::agent_api::begin_write(&session_id, cx);
                    let next = runs
                        .start_with(
                            "ask",
                            "19:chat",
                            "m1",
                            "two",
                            target_of(session_id.clone()),
                            cx,
                        )
                        .unwrap();
                    (first, next, session_id, write)
                })
            });
            // Its agent is gone: only the write holds the run, and its session with it.
            wait_until_agent_ended(cx, &runs, first);
            for _ in 0..20 {
                cx.run_until_parked();
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(cx.update(|cx| runs.read(cx).get(first).unwrap().is_running()));
            assert_eq!(
                lane_of(cx, &runs, &session_id),
                Some((Some(first), vec![next]))
            );
            drop(write);
            wait_until_finished(cx, &runs, first);
            wait_until_finished(cx, &runs, next);
        }

        #[gpui_kit::test]
        fn a_run_ends_only_once_the_wakeup_its_agent_asked_for_is_saved(cx: &mut TestAppContext) {
            let (app, runs) = setup(cx, "sh -c 'true' --session-id {session_id}");
            let store = cx.update(|cx| app.read(cx).store.clone());
            let (first, write) = cx.update(|cx| {
                crate::agent_api::init(store.clone(), false, cx);
                crate::agent_api::pretend_server_runs(cx);
                cx.set_global(super::super::AgentRunsHandle(runs.clone()));
                runs.update(cx, |runs, cx| {
                    runs.settings.agents[0].mcp_config_flag = "--mcp-config".to_owned();
                    let first = runs
                        .start_with("ask", "19:chat", "m1", "", StartOptions::default(), cx)
                        .unwrap();
                    let session_id = runs.get(first).unwrap().session_id.clone();
                    (first, crate::agent_api::begin_write(&session_id, cx))
                })
            });
            wait_until_agent_ended(cx, &runs, first);
            let answered = cx.update(|cx| crate::agent_api::schedule_wakeup(write, cx));
            wait_until_finished(cx, &runs, first);
            assert_eq!(
                super::super::wakeups::load(&store, &run_store::load_runs(&store))
                    .0
                    .len(),
                1
            );
            let steps = cx.update(|cx| runs.read(cx).get(first).unwrap().steps.clone());
            let says_when = |(_, step): &(_, String)| step.starts_with("Wakes up at ");
            assert!(steps.iter().any(says_when), "{steps:?}");
            assert!(answered.blocking_recv().unwrap().is_ok());
        }

        #[gpui_kit::test]
        fn a_runs_token_lets_no_write_in_once_its_agent_ended_also_while_its_writes_are_waited_for(
            cx: &mut TestAppContext,
        ) {
            let (app, runs) = setup(cx, "sh -c 'true' --session-id {session_id}");
            cx.update(|cx| {
                let store = app.read(cx).store.clone();
                crate::agent_api::init(store, false, cx);
                crate::agent_api::pretend_server_runs(cx);
            });
            let (first, token, write) = cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    let first = runs
                        .start_with("ask", "19:chat", "m1", "", StartOptions::default(), cx)
                        .unwrap();
                    let session_id = runs.get(first).unwrap().session_id.clone();
                    // The session's token, as the command was started with it.
                    let token = runs.run_tokens.get(&first).cloned().unwrap();
                    let endpoint = crate::agent_api::session_mcp_endpoint(&session_id, cx);
                    assert_eq!(endpoint.unwrap().token, token);
                    // A write the agent sent with it, which the server still makes.
                    let write = crate::agent_api::begin_write(&session_id, cx);
                    (first, token, write)
                })
            });
            wait_until_agent_ended(cx, &runs, first);
            // The run waits for that write, but a write of its agent that the server takes up
            // only now is refused: it would land after the run, on the next run's draft.
            cx.update(|cx| {
                let runs = runs.read(cx);
                assert!(runs.get(first).unwrap().is_running());
                assert!(!crate::agent_api::lets_writes_in(&token, cx));
            });
            drop(write);
            wait_until_finished(cx, &runs, first);
        }

        #[gpui_kit::test]
        fn deleting_an_agent_takes_back_the_token_of_its_run_in_progress_and_no_other(
            cx: &mut TestAppContext,
        ) {
            let (app, runs) = setup(cx, SESSION_COMMAND);
            cx.update(|cx| {
                let store = app.read(cx).store.clone();
                crate::agent_api::init(store, false, cx);
                crate::agent_api::pretend_server_runs(cx);
                runs.update(cx, |runs, cx| {
                    runs.update_settings(
                        |settings| {
                            let mut other = settings.agents[0].clone();
                            other.id = "other".to_owned();
                            settings.agents.push(other);
                            let mut ask = settings.actions[0].clone();
                            ask.id = "ask-other".to_owned();
                            ask.agent_id = "other".to_owned();
                            settings.actions.push(ask);
                        },
                        cx,
                    )
                })
            });
            let start = |action: &str, cx: &mut TestAppContext| {
                cx.update(|cx| {
                    runs.update(cx, |runs, cx| {
                        let run_id = runs
                            .start_with(action, "19:chat", "m1", "", StartOptions::default(), cx)
                            .unwrap();
                        let session_id = runs.get(run_id).unwrap().session_id.clone();
                        let token = runs.run_tokens.get(&run_id).cloned().unwrap();
                        (run_id, session_id, token)
                    })
                })
            };
            let (first, session_id, token) = start("ask", cx);
            let (other, _, other_token) = start("ask-other", cx);
            // A write the deleted agent began before, which the server still makes.
            let write = cx.update(|cx| crate::agent_api::begin_write(&session_id, cx));
            // As Settings deletes an agent.
            cx.update(|cx| {
                crate::agent_api::revoke_agent_tokens("fake", cx);
                runs.update(cx, |runs, cx| {
                    runs.update_settings(
                        |settings| {
                            settings.agents.retain(|agent| agent.id != "fake");
                            settings.retired_agent_ids.push("fake".to_owned());
                        },
                        cx,
                    )
                })
            });
            // Its agent still runs, but the session token it was given lets no write in. The
            // other agent's run keeps its own.
            cx.update(|cx| {
                let runs = runs.read(cx);
                let run = runs.get(first).unwrap();
                assert!(run.is_running() && run.ended_with.is_none());
                assert!(!runs.run_tokens.contains_key(&first));
                assert!(!crate::agent_api::lets_writes_in(&token, cx));
                assert_eq!(runs.run_tokens.get(&other), Some(&other_token));
                assert!(crate::agent_api::lets_writes_in(&other_token, cx));
            });
            // Once its agent ended, the write counted before still holds the run.
            wait_until_agent_ended(cx, &runs, first);
            for _ in 0..20 {
                cx.run_until_parked();
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(cx.update(|cx| runs.read(cx).get(first).unwrap().is_running()));
            drop(write);
            wait_until_finished(cx, &runs, first);
            wait_until_finished(cx, &runs, other);
            // The deleted agent's run was not stopped: it ended with its agent, as the other did
            // (the command prints no answer, so both end the same failed way).
            cx.update(|cx| {
                let runs = runs.read(cx);
                let (deleted, kept) = (runs.get(first).unwrap(), runs.get(other).unwrap());
                assert!(!deleted.is_running() && !kept.is_running());
                assert_eq!(deleted.state, kept.state);
            });
        }

        /// Waits until the agent of `run_id` has ended and its run waits for the writes of its
        /// session (`agent_ended`).
        fn wait_until_agent_ended(cx: &mut TestAppContext, runs: &Entity<AgentRuns>, run_id: u64) {
            for _ in 0..500 {
                cx.run_until_parked();
                let ended = cx.update(|cx| {
                    let run = runs.read(cx).get(run_id).unwrap();
                    assert!(run.is_running(), "the run ended before its writes");
                    run.ended_with.is_some()
                });
                if ended {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("the agent did not end");
        }

        #[gpui_kit::test]
        fn a_run_whose_agent_ended_while_a_write_was_under_way_is_not_resumed_after_a_restart(
            cx: &mut TestAppContext,
        ) {
            let fixture = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../agents/tests/fixtures/claude-stream.jsonl"
            );
            let command = format!("sh -c 'cat {fixture}' --session-id {{session_id}}");
            let (app, runs) = setup(cx, &command);
            cx.update(|cx| {
                let store = app.read(cx).store.clone();
                crate::agent_api::init(store, false, cx);
            });
            let (first, write) = cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    let first = runs
                        .start_with("ask", "19:chat", "m1", "", StartOptions::default(), cx)
                        .unwrap();
                    let session_id = runs.get(first).unwrap().session_id.clone();
                    (first, crate::agent_api::begin_write(&session_id, cx))
                })
            });
            // The turn is over and saved as such, but the run still waits for the write.
            wait_until_agent_ended(cx, &runs, first);
            cx.update(|cx| {
                let stored = run_store::load_runs(&app.read(cx).store);
                let saved = stored.iter().find(|run| run.id == first).unwrap();
                assert!(saved.is_running());
                let outcome = saved.ended_with.as_ref().unwrap().outcome.as_ref().unwrap();
                assert!(matches!(
                    outcome.status,
                    agents::RunStatus::Completed { .. }
                ));
            });
            // The app ends now, and starts again.
            let reloaded = cx.update(|cx| cx.new(|cx| AgentRuns::new(app.clone(), cx)));
            cx.run_until_parked();
            cx.update(|cx| {
                let reloaded = reloaded.read(cx);
                let run = reloaded.get(first).unwrap();
                assert_eq!(run.state, RunState::Done);
                assert_eq!(
                    run.current_step,
                    "Done - The first word in `/etc/hostname` is `HOST01`."
                );
                assert!(run.ended_with.is_none() && run.ended_at.is_some());
                assert!(
                    !run.steps
                        .iter()
                        .any(|(_, text)| text == "Resumed after restart")
                );
                assert!(reloaded.resuming.is_empty() && reloaded.resume_queue.is_empty());
                let stored = run_store::load_runs(&app.read(cx).store);
                let saved = stored.iter().find(|run| run.id == first).unwrap();
                assert_eq!(saved.state, RunState::Done);
                assert!(saved.ended_with.is_none());
            });
            drop(write);
            wait_until_finished(cx, &runs, first);
            cx.update(|cx| {
                let ended = runs.read(cx).get(first).unwrap();
                assert_eq!(ended.state, RunState::Done);
                assert!(ended.ended_with.is_none());
            });
        }

        #[gpui_kit::test]
        fn a_reported_session_id_moves_the_whole_lane_and_its_waiting_runs(
            cx: &mut TestAppContext,
        ) {
            let (_, runs) = setup(cx, SESSION_COMMAND);
            let (first, second, third, session_id) = send_chain(cx, &runs);
            cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    // One that waits for Retry since the last start of the app.
                    runs.runs.push(AgentRun {
                        pending_prompt: Some("not sent".to_owned()),
                        ..super::failed_continuation(90, &session_id)
                    });
                    runs.apply_update(
                        first,
                        agents::RunUpdate::Event(agents::RunEvent::SessionId("adopted".to_owned())),
                        cx,
                    )
                });
                let runs = runs.read(cx);
                assert_eq!(
                    runs.get(first).unwrap().launch_session_id,
                    Some(session_id.clone())
                );
                assert_eq!(runs.get(first).unwrap().session_id, "adopted");
                // All of it is stored under the new id.
                assert!(runs.get(first).unwrap().renamed_from.is_empty());
                for run_id in [second, third, 90] {
                    let run = runs.get(run_id).unwrap();
                    assert_eq!(run.session_id, "adopted");
                    assert_eq!(run.sent_to.as_ref().unwrap().session_id, "adopted");
                }
            });
            assert_eq!(lane_of(cx, &runs, &session_id), None);
            assert_eq!(
                lane_of(cx, &runs, "adopted"),
                Some((Some(first), vec![second, third]))
            );
            wait_until_finished(cx, &runs, first);
            assert_eq!(
                lane_of(cx, &runs, "adopted"),
                Some((Some(second), vec![third]))
            );
            wait_until_finished(cx, &runs, second);
            wait_until_finished(cx, &runs, third);
        }

        #[gpui_kit::test]
        fn stopping_a_waiting_send_only_removes_it_from_the_lane(cx: &mut TestAppContext) {
            let (_, runs) = setup(cx, SESSION_COMMAND);
            let (first, second, third, session_id) = send_chain(cx, &runs);
            cx.update(|cx| runs.update(cx, |runs, cx| runs.stop(second, cx)));
            cx.update(|cx| {
                let stopped = runs.read(cx).get(second).unwrap();
                assert_eq!(stopped.state, RunState::Stopped);
                assert!(!stopped.is_queued());
            });
            assert_eq!(
                lane_of(cx, &runs, &session_id),
                Some((Some(first), vec![third]))
            );
            wait_until_finished(cx, &runs, first);
            assert_eq!(lane_of(cx, &runs, &session_id), Some((Some(third), vec![])));
            wait_until_finished(cx, &runs, third);
        }

        #[gpui_kit::test]
        fn stop_and_open_cancels_every_waiting_send_of_the_lane(cx: &mut TestAppContext) {
            let (app, runs) = setup(cx, SESSION_COMMAND);
            // As in the app: opening a session while AgentRuns is updating must not read it again.
            cx.update(|cx| cx.set_global(crate::agents::runs::AgentRunsHandle(runs.clone())));
            let (first, second, third, session_id) = send_chain(cx, &runs);
            cx.update(|cx| runs.update(cx, |runs, cx| runs.stop_and_open_session(first, cx)));
            wait_until_finished(cx, &runs, first);
            cx.update(|cx| {
                for run_id in [second, third] {
                    let run = runs.read(cx).get(run_id).unwrap();
                    assert_eq!(run.state, RunState::Stopped);
                    assert_eq!(
                        run.current_step,
                        "Session opened in a terminal - send cancelled"
                    );
                    assert!(!run.is_queued());
                }
                assert!(runs.read(cx).open_after_stop.is_empty());
            });
            assert_eq!(lane_of(cx, &runs, &session_id), None);
            cx.update(|cx| {
                let stored = run_store::load_runs(&app.read(cx).store);
                let notice = stored.iter().find(|run| run.id == second).unwrap();
                assert_eq!(
                    notice.current_step,
                    "Session opened in a terminal - send cancelled"
                );
            });
        }

        #[gpui_kit::test]
        fn a_session_that_does_not_open_keeps_the_waiting_sends(cx: &mut TestAppContext) {
            let (_, runs) = setup(cx, SESSION_COMMAND);
            cx.update(|cx| {
                runs.update(cx, |runs, _| {
                    runs.settings.agents[0].open_session_command = "not-a-terminal".to_owned();
                });
            });
            let (first, second, third, _) = send_chain(cx, &runs);
            cx.update(|cx| runs.update(cx, |runs, cx| runs.stop_and_open_session(first, cx)));
            for run_id in [first, second, third] {
                wait_until_finished(cx, &runs, run_id);
            }
            cx.update(|cx| {
                for run_id in [second, third] {
                    let run = runs.read(cx).get(run_id).unwrap();
                    assert_ne!(run.state, RunState::Stopped, "{}", run.current_step);
                }
            });
        }

        #[gpui_kit::test]
        fn a_requested_open_fires_whatever_the_outcome_of_the_run(cx: &mut TestAppContext) {
            let (_, runs) = setup(cx, "sh -c 'sleep 1; exit 3' --session-id {session_id}");
            let (first, second, _, session_id) = send_chain(cx, &runs);
            cx.update(|cx| runs.update(cx, |runs, _| runs.open_after_stop.insert(first)));
            wait_until_finished(cx, &runs, first);
            cx.update(|cx| {
                assert!(matches!(
                    runs.read(cx).get(first).unwrap().state,
                    RunState::Failed { .. }
                ));
                assert_eq!(runs.read(cx).get(second).unwrap().state, RunState::Stopped);
                assert!(runs.read(cx).open_after_stop.is_empty());
            });
            assert_eq!(lane_of(cx, &runs, &session_id), None);
        }

        #[gpui_kit::test]
        fn a_run_that_never_launched_is_interrupted_not_resumed(cx: &mut TestAppContext) {
            let (app, _) = setup(cx, SESSION_COMMAND);
            let mut never_started = super::running_run(5);
            never_started.launched = false;
            let reloaded = reload(cx, &app, vec![never_started]);
            cx.update(|cx| {
                assert!(reloaded.read(cx).get(5).unwrap().is_finished());
            });
            assert_eq!(lane_of(cx, &reloaded, "session-5"), None);
        }

        #[gpui_kit::test]
        fn stop_and_open_waits_for_the_orphan_kill_before_cancelling_the_lane(
            cx: &mut TestAppContext,
        ) {
            let (app, _) = setup(cx, SESSION_COMMAND);
            let mut orphan = super::running_run(5);
            orphan.session_id = "shared".to_owned();
            orphan.process_id = Some(1);
            let reloaded = reload(cx, &app, vec![orphan, queued_run(7)]);
            cx.update(|cx| {
                reloaded.update(cx, |runs, cx| runs.stop_and_open_session(5, cx));
                let runs = reloaded.read(cx);
                assert!(runs.get(5).unwrap().is_finished());
                assert!(runs.open_deferred.contains(&5));
                assert!(runs.get(7).unwrap().is_queued());
                assert!(runs.lanes.has_kills_pending("shared"));
            });
            for _ in 0..200 {
                cx.run_until_parked();
                if lane_of(cx, &reloaded, "shared").is_none() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            cx.update(|cx| {
                let runs = reloaded.read(cx);
                assert_eq!(runs.get(7).unwrap().state, RunState::Stopped);
                assert!(runs.open_after_stop.is_empty() && runs.open_deferred.is_empty());
            });
        }

        #[gpui_kit::test]
        fn a_send_during_an_in_flight_kill_waits_for_the_resumed_run(cx: &mut TestAppContext) {
            let (app, _) = setup(cx, SESSION_COMMAND);
            let mut orphan = super::running_run(5);
            orphan.session_id = "shared".to_owned();
            orphan.process_id = Some(1);
            let reloaded = reload(cx, &app, vec![orphan]);
            let sent = cx.update(|cx| {
                reloaded.update(cx, |runs, cx| {
                    runs.start_with(
                        "ask",
                        "19:chat",
                        "m1",
                        "hi",
                        target_of("shared".to_owned()),
                        cx,
                    )
                    .unwrap()
                })
            });
            assert_eq!(
                lane_of(cx, &reloaded, "shared"),
                Some((Some(5), vec![sent]))
            );
            wait_until_finished(cx, &reloaded, 5);
            wait_until_finished(cx, &reloaded, sent);
            let (_, resumed_ended) = started_and_ended(cx, &reloaded, 5);
            let (sent_started, _) = started_and_ended(cx, &reloaded, sent);
            assert!(sent_started >= resumed_ended);
        }

        #[test]
        fn old_saved_runs_with_a_chain_id_still_load() {
            let mut value = serde_json::to_value(super::running_run(3)).unwrap();
            let object = value.as_object_mut().unwrap();
            for key in [
                "sent_to",
                "launch_session_id",
                "launched",
                "pending_prompt",
                "ended_with",
            ] {
                object.remove(key);
            }
            object.insert("after_run_id".to_owned(), serde_json::json!(2));
            object.insert("pending_prompt".to_owned(), serde_json::json!("saved"));
            let run: AgentRun = serde_json::from_value(value).unwrap();
            assert!(run.is_queued());
            assert!(run.launched);
            assert_eq!(run.sent_to, None);
            assert_eq!(run.ended_with, None);
        }

        fn inbox_options(
            socket_path: &std::path::Path,
            sessions_dir: &std::path::Path,
        ) -> StartOptions {
            let mut options = target_of("live-session".to_owned());
            options.session.as_mut().unwrap().inbox = Some(InboxTarget {
                session: agents::RunningSession {
                    session_id: "live-session".to_owned(),
                    name: Some("Review".to_owned()),
                    working_dir: "/srv".to_owned(),
                    socket_path: Some(socket_path.to_string_lossy().into_owned()),
                    process_id: 42,
                },
                sessions_dir: sessions_dir.to_path_buf(),
                in_session_folder: false,
            });
            options
        }

        #[gpui_kit::test]
        fn build_this_with_codex_is_sent_without_the_wakeup_hint(cx: &mut TestAppContext) {
            for (command, offers_wakeup) in [
                ("echo {prompt}", false),
                ("echo {prompt} --session-id {session_id}", true),
            ] {
                let (_, runs) = setup(cx, command);
                let run_id = runs.update(cx, |runs, cx| {
                    let codex = AgentProfile {
                        command: command.to_owned(),
                        ..AgentProfile::codex_host()
                    };
                    let build = AgentAction {
                        working_dir: std::env::temp_dir().to_string_lossy().into_owned(),
                        ..AgentAction::build_this(&codex.id)
                    };
                    let id = build.id.clone();
                    (runs.settings.agents, runs.settings.actions) = (vec![codex], vec![build]);
                    runs.start_with(&id, "19:chat", "m1", "", StartOptions::default(), cx)
                        .unwrap()
                });
                wait_until_finished(cx, &runs, run_id);
                runs.read_with(cx, |runs, _| {
                    let sent = &runs.get(run_id).unwrap().final_text;
                    assert!(sent.contains("agent \"codex\"."), "{sent}");
                    assert_eq!(sent.contains("schedule_wakeup"), offers_wakeup, "{sent}");
                });
            }
        }

        #[gpui_kit::test]
        fn a_message_to_a_running_session_is_delivered_without_a_process(cx: &mut TestAppContext) {
            let (_, runs) = setup(cx, SESSION_COMMAND);
            let directory = tempfile::tempdir().unwrap();
            let socket_path = directory.path().join("s.sock");
            let listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
            std::fs::write(directory.path().join("42.ab.key"), r#"{"peerToken":"tok"}"#).unwrap();
            let reader = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut received = String::new();
                std::io::Read::read_to_string(&mut stream, &mut received).unwrap();
                received
            });
            let delivered = cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.start_with(
                        "ask",
                        "19:chat",
                        "m1",
                        "hi",
                        inbox_options(&socket_path, directory.path()),
                        cx,
                    )
                    .unwrap()
                })
            });
            wait_until_finished(cx, &runs, delivered);
            cx.update(|cx| {
                let run = runs.read(cx).get(delivered).unwrap();
                assert_eq!(run.state, RunState::Done);
                assert_eq!(run.current_step, "Delivered to Review");
                assert_eq!(run.session_id, "live-session");
                assert_eq!(run.process_id, None);
                assert!(run.final_text.contains("Teams draft"));
            });
            let received = reader.join().unwrap();
            assert!(received.contains("live-session"));
            assert!(received.contains("write_message"));
            assert!(received.contains("19:chat"));
            assert!(received.starts_with(r#"{"type":"auth","token":"tok"}"#));
        }

        #[gpui_kit::test]
        fn a_session_that_ended_before_delivery_is_resumed_in_place(cx: &mut TestAppContext) {
            let (_, runs) = setup(cx, SESSION_COMMAND);
            let directory = tempfile::tempdir().unwrap();
            std::fs::write(directory.path().join("42.ab.key"), r#"{"peerToken":"tok"}"#).unwrap();
            let resumed = cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.start_with(
                        "ask",
                        "19:chat",
                        "m1",
                        "hi",
                        inbox_options(&directory.path().join("gone.sock"), directory.path()),
                        cx,
                    )
                    .unwrap()
                })
            });
            wait_until_finished(cx, &runs, resumed);
            cx.update(|cx| {
                let run = runs.read(cx).get(resumed).unwrap();
                assert!(run.steps.iter().any(|(_, step)| step.contains("resuming")));
                assert!(run.launched);
                assert_eq!(run.session_id, "live-session");
            });
        }

        #[gpui_kit::test]
        fn an_ended_session_of_a_session_folder_fails_instead_of_resuming(cx: &mut TestAppContext) {
            let (_, runs) = setup(cx, SESSION_COMMAND);
            let directory = tempfile::tempdir().unwrap();
            std::fs::write(directory.path().join("42.ab.key"), r#"{"peerToken":"tok"}"#).unwrap();
            let mut options = inbox_options(&directory.path().join("gone.sock"), directory.path());
            if let Some(inbox) = options
                .session
                .as_mut()
                .and_then(|session| session.inbox.as_mut())
            {
                inbox.in_session_folder = true;
            }
            let failed = cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.start_with("ask", "19:chat", "m1", "hi", options, cx)
                        .unwrap()
                })
            });
            wait_until_finished(cx, &runs, failed);
            cx.update(|cx| {
                let run = runs.read(cx).get(failed).unwrap();
                assert!(matches!(run.state, RunState::Failed { .. }));
                assert!(!run.launched);
                assert!(!runs.read(cx).can_open(run));
            });
        }

        #[gpui_kit::test]
        fn a_delivery_failure_marks_the_run_failed_without_the_token(cx: &mut TestAppContext) {
            let (_, runs) = setup(cx, SESSION_COMMAND);
            let directory = tempfile::tempdir().unwrap();
            let failed = cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.start_with(
                        "ask",
                        "19:chat",
                        "m1",
                        "hi",
                        inbox_options(&directory.path().join("s.sock"), directory.path()),
                        cx,
                    )
                    .unwrap()
                })
            });
            wait_until_finished(cx, &runs, failed);
            cx.update(|cx| {
                assert!(matches!(
                    runs.read(cx).get(failed).unwrap().state,
                    RunState::Failed { .. }
                ));
            });
        }

        #[gpui_kit::test]
        fn retrying_a_plain_run_keeps_its_chosen_working_dir_without_recording_it(
            cx: &mut TestAppContext,
        ) {
            let (_, runs) = setup(cx, SESSION_COMMAND);
            let started = cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.start_with(
                        "ask",
                        "19:chat",
                        "m1",
                        "",
                        StartOptions {
                            working_dir: Some("/srv/chosen".to_owned()),
                            remember_working_dir: false,
                            session: None,
                        },
                        cx,
                    )
                    .unwrap()
                })
            });
            wait_until_finished(cx, &runs, started);
            let retried =
                cx.update(|cx| runs.update(cx, |runs, cx| runs.retry(started, cx)).unwrap());
            cx.update(|cx| {
                assert_eq!(
                    runs.read(cx).get(retried).unwrap().working_dir,
                    "/srv/chosen"
                );
                assert!(
                    runs.read(cx)
                        .settings()
                        .recent_working_dirs_of("fake")
                        .is_empty()
                );
            });
            wait_until_finished(cx, &runs, retried);
        }

        #[gpui_kit::test]
        fn retrying_a_session_send_sends_to_the_same_session_again(cx: &mut TestAppContext) {
            let (_, runs) = setup(cx, SESSION_COMMAND);
            let sent = cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.start_with(
                        "ask",
                        "19:chat",
                        "m1",
                        "again please",
                        target_of("old-session".to_owned()),
                        cx,
                    )
                    .unwrap()
                })
            });
            wait_until_finished(cx, &runs, sent);
            let retried = cx.update(|cx| runs.update(cx, |runs, cx| runs.retry(sent, cx)).unwrap());
            cx.update(|cx| {
                let run = runs.read(cx).get(retried).unwrap();
                assert_eq!(run.session_id, "old-session");
                assert_eq!(run.extra, "again please");
                assert_eq!(run.sent_to.as_ref().unwrap().session_id, "old-session");
            });
            wait_until_finished(cx, &runs, retried);
        }

        fn queued_run(id: u64) -> AgentRun {
            let mut run = super::running_run(id);
            run.session_id = "shared".to_owned();
            run.current_step = "Queued".to_owned();
            run.pending_prompt = Some("saved prompt".to_owned());
            run
        }

        fn reload(
            cx: &mut TestAppContext,
            app: &Entity<crate::app_state::AppState>,
            stored: Vec<AgentRun>,
        ) -> Entity<AgentRuns> {
            cx.update(|cx| {
                run_store::save_runs(&app.read(cx).store, &stored, &Default::default());
                cx.new(|cx| AgentRuns::new(app.clone(), cx))
            })
        }

        #[gpui_kit::test]
        fn a_restart_rebuilds_the_lane_and_never_runs_two_processes_on_one_session(
            cx: &mut TestAppContext,
        ) {
            let (app, _) = setup(cx, SESSION_COMMAND);
            let mut active = super::running_run(5);
            active.session_id = "shared".to_owned();
            let mut duplicate = super::running_run(6);
            duplicate.session_id = "shared".to_owned();
            let reloaded = reload(
                cx,
                &app,
                vec![active, duplicate, queued_run(7), queued_run(8)],
            );
            cx.update(|cx| {
                let runs = reloaded.read(cx);
                assert!(runs.get(6).unwrap().is_finished());
                assert!(runs.get(7).unwrap().is_queued() && runs.get(8).unwrap().is_queued());
            });
            assert_eq!(
                lane_of(cx, &reloaded, "shared"),
                Some((Some(5), vec![7, 8]))
            );
            wait_until_finished(cx, &reloaded, 5);
            assert_eq!(lane_of(cx, &reloaded, "shared"), Some((Some(7), vec![8])));
            wait_until_finished(cx, &reloaded, 7);
            wait_until_finished(cx, &reloaded, 8);
            let (_, ended_5) = started_and_ended(cx, &reloaded, 5);
            let (started_7, ended_7) = started_and_ended(cx, &reloaded, 7);
            let (started_8, _) = started_and_ended(cx, &reloaded, 8);
            assert!(started_7 >= ended_5 && started_8 >= ended_7);
        }

        #[gpui_kit::test]
        fn a_waiting_send_without_a_predecessor_runs_after_a_restart(cx: &mut TestAppContext) {
            let (app, _) = setup(cx, SESSION_COMMAND);
            let reloaded = reload(cx, &app, vec![queued_run(7), queued_run(8)]);
            assert_eq!(lane_of(cx, &reloaded, "shared"), Some((None, vec![7, 8])));
            cx.run_until_parked();
            assert_eq!(lane_of(cx, &reloaded, "shared"), Some((Some(7), vec![8])));
            wait_until_finished(cx, &reloaded, 7);
            wait_until_finished(cx, &reloaded, 8);
            assert_eq!(lane_of(cx, &reloaded, "shared"), None);
        }

        #[gpui_kit::test]
        fn a_message_to_an_idle_session_resumes_it_and_a_chosen_dir_becomes_recent(
            cx: &mut TestAppContext,
        ) {
            let (_, runs) = setup(cx, SESSION_COMMAND);
            let (resumed, other) = cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    let resumed = runs
                        .start_with(
                            "ask",
                            "19:chat",
                            "m1",
                            "hello",
                            target_of("old-session".to_owned()),
                            cx,
                        )
                        .unwrap();
                    let other = runs
                        .start_with(
                            "ask",
                            "19:chat",
                            "m1",
                            "",
                            StartOptions {
                                working_dir: Some("/srv/other".to_owned()),
                                remember_working_dir: true,
                                session: None,
                            },
                            cx,
                        )
                        .unwrap();
                    (resumed, other)
                })
            });
            cx.update(|cx| {
                let resumed = runs.read(cx).get(resumed).unwrap().clone();
                assert_eq!(resumed.session_id, "old-session");
                assert_ne!(resumed.current_step, "Queued");
                let other = runs.read(cx).get(other).unwrap().clone();
                assert_eq!(other.working_dir, "/srv/other");
                assert_eq!(
                    runs.read(cx).settings().recent_working_dirs_of("fake"),
                    ["/srv/other"]
                );
            });
            wait_until_finished(cx, &runs, resumed);
        }

        #[gpui_kit::test]
        fn a_stream_json_run_ends_done_and_is_persisted(cx: &mut TestAppContext) {
            let fixture = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../agents/tests/fixtures/claude-stream.jsonl"
            );
            let (app, runs) = setup(cx, &format!("sh -c 'cat {fixture}'"));
            let run_id = cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.start_with("ask", "19:chat", "m1", "", StartOptions::default(), cx)
                })
                .unwrap()
            });
            wait_until_finished(cx, &runs, run_id);
            cx.update(|cx| {
                let run = runs.read(cx).get(run_id).unwrap().clone();
                assert_eq!(run.state, RunState::Done);
                assert_eq!(
                    run.current_step,
                    "Done - The first word in `/etc/hostname` is `HOST01`."
                );
                assert_eq!(run.steps.len(), 2);
                assert_eq!(
                    run.steps[0].1,
                    "MCP server is off - no reply proposal possible"
                );
                assert_eq!(run.steps[1].1, "Reading hostname");
                assert_eq!(run.chat_title, "Chat");
                assert_eq!(run.sender_name, "Ada");
                let stored = run_store::load_runs(&app.read(cx).store);
                assert_eq!(stored.len(), 1);
                assert_eq!(stored[0].state, RunState::Done);
                assert_eq!(stored[0].session_id, run.session_id);
                assert_eq!(runs.read(cx).running_count(), 0);
            });
        }

        #[gpui_kit::test]
        fn a_resumed_run_continues_and_finishes_done(cx: &mut TestAppContext) {
            let fixture = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../agents/tests/fixtures/claude-stream.jsonl"
            );
            let command = format!("sh -c 'cat {fixture}' --session-id {{session_id}}");
            let (app, runs) = setup(cx, &command);
            cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.runs.push(super::running_run(5));
                    runs.persist(cx);
                });
            });
            let reloaded = cx.update(|cx| cx.new(|cx| AgentRuns::new(app.clone(), cx)));
            wait_until_finished(cx, &reloaded, 5);
            cx.update(|cx| {
                let run = reloaded.read(cx).get(5).unwrap().clone();
                assert_eq!(run.state, RunState::Done);
                assert_eq!(run.session_id, "3f6a2c1e-6f53-4c8e-9a51-7c2b5d0e9a11");
                assert!(
                    run.steps
                        .iter()
                        .any(|(_, text)| text == "Resumed after restart")
                );
            });
        }

        fn wakeup_in(seconds: i64) -> mcp::Wakeup {
            mcp::Wakeup {
                due_at: chrono::Utc::now() + chrono::Duration::seconds(seconds),
                prompt: "check CI".to_owned(),
                reason: "PR 31".to_owned(),
            }
        }

        #[gpui_kit::test]
        fn a_due_wakeup_resumes_the_session_and_survives_a_restart(cx: &mut TestAppContext) {
            let (app, runs) = setup(cx, "sh -c 'true' --session-id {session_id}");
            let first = cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.start_with("ask", "19:chat", "m1", "", StartOptions::default(), cx)
                })
                .unwrap()
            });
            wait_until_finished(cx, &runs, first);
            let session_id = cx.update(|cx| runs.read(cx).get(first).unwrap().session_id.clone());
            cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.schedule_wakeup(first, wakeup_in(3600), cx).unwrap()
                });
                let run = runs.read(cx).get(first).unwrap().clone();
                assert!(run.current_step.starts_with("Wakes up at "));
                assert!(runs.read(cx).app_session_ids().contains(&session_id));
            });
            cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.wakeups[0].due_at = chrono::Utc::now();
                    runs.save_wakeups(cx);
                })
            });
            let reloaded = cx.update(|cx| cx.new(|cx| AgentRuns::new(app.clone(), cx)));
            wait_until_finished(cx, &reloaded, first + 1);
            cx.update(|cx| {
                let woken = reloaded.read(cx).get(first + 1).unwrap().clone();
                assert_eq!(woken.session_id, session_id);
                assert_eq!(
                    woken
                        .sent_to
                        .as_ref()
                        .map(|target| target.session_id.as_str()),
                    Some(session_id.as_str())
                );
                assert_eq!(woken.steps[0].1, "Woke up - PR 31");
                assert!(reloaded.read(cx).wakeup_of(&session_id).is_none());
            });
        }

        #[gpui_kit::test]
        fn a_wakeup_whose_continuation_fails_closed_is_kept_and_retry_sends_it(
            cx: &mut TestAppContext,
        ) {
            let (app, runs) = setup(cx, "sh -c 'true' --session-id {session_id}");
            let first = cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.start_with("ask", "19:chat", "m1", "", StartOptions::default(), cx)
                })
                .unwrap()
            });
            wait_until_finished(cx, &runs, first);
            let session_id = cx.update(|cx| runs.read(cx).get(first).unwrap().session_id.clone());
            let saved = |cx: &mut TestAppContext| {
                cx.update(|cx| {
                    super::super::wakeups::load(
                        &app.read(cx).store,
                        &run_store::load_runs(&app.read(cx).store),
                    )
                    .0
                    .len()
                })
            };
            // Only the protocol of the profile changed: the session is no longer one it continues.
            let output = cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.schedule_wakeup(first, wakeup_in(0), cx).unwrap();
                    std::mem::replace(
                        &mut runs.settings.agents[0].output,
                        agents::OutputFormat::Acp,
                    )
                })
            });
            cx.run_until_parked();
            let woken = first + 1;
            cx.update(|cx| {
                let runs = runs.read(cx);
                assert!(matches!(
                    &runs.get(woken).unwrap().state,
                    RunState::Failed { message, .. } if *message == super::tr("agent_run.agent_changed")
                ));
                assert!(runs.wakeup_of(&session_id).is_some());
            });
            // Also for the next start of the app.
            assert_eq!(saved(cx), 1);
            // With the profile as it was, Retry wakes the agent: it does not ask the message again.
            let retried = cx
                .update(|cx| {
                    runs.update(cx, |runs, cx| {
                        runs.settings.agents[0].output = output;
                        runs.retry(woken, cx)
                    })
                })
                .unwrap();
            wait_until_finished(cx, &runs, retried);
            cx.update(|cx| {
                let runs = runs.read(cx);
                assert_eq!(runs.get(retried).unwrap().steps[0].1, "Woke up - PR 31");
                assert!(runs.get(woken).unwrap().dismissed);
                // Its agent had it this time.
                assert!(runs.wakeup_of(&session_id).is_none());
            });
            assert_eq!(saved(cx), 0);
        }

        #[gpui_kit::test]
        fn a_wakeup_waits_while_its_session_is_in_a_terminal_and_runs_once_the_app_has_it_again(
            cx: &mut TestAppContext,
        ) {
            let (app, runs) = setup(cx, "sh -c 'true' --session-id {session_id}");
            let first = cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.start_with("ask", "19:chat", "m1", "", StartOptions::default(), cx)
                })
                .unwrap()
            });
            wait_until_finished(cx, &runs, first);
            let session_id = cx.update(|cx| runs.read(cx).get(first).unwrap().session_id.clone());
            cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.schedule_wakeup(first, wakeup_in(3600), cx).unwrap();
                    // The test terminal starts and ends at once: it never takes the session.
                    let run = runs.get(first).unwrap().clone();
                    runs.open_finished(&run, cx);
                    assert!(runs.wakeup_of(&session_id).is_some());
                    let step = runs.get(first).unwrap().current_step.clone();
                    assert!(step.starts_with("Wake-up at "), "{step}");
                    runs.wakeups[0].due_at = chrono::Utc::now();
                    runs.save_wakeups(cx);
                })
            });
            // Due, also after a restart: the agent does not start beside the terminal, and the
            // wakeup stays.
            let reloaded = cx.update(|cx| cx.new(|cx| AgentRuns::new(app.clone(), cx)));
            cx.run_until_parked();
            cx.update(|cx| {
                let reloaded = reloaded.read(cx);
                assert!(reloaded.get(first + 1).is_none());
                assert!(reloaded.wakeup_of(&session_id).is_some());
            });
            // A message to the session from the app takes it back: the wakeup runs after it.
            let send = cx.update(|cx| {
                reloaded
                    .update(cx, |runs, cx| {
                        runs.start_with(
                            "ask",
                            "19:chat",
                            "m1",
                            "",
                            target_of(session_id.clone()),
                            cx,
                        )
                    })
                    .unwrap()
            });
            wait_until_finished(cx, &reloaded, send + 1);
            cx.update(|cx| {
                let woken = reloaded.read(cx).get(send + 1).unwrap().clone();
                assert_eq!(woken.session_id, session_id);
                assert_eq!(woken.steps[0].1, "Woke up - PR 31");
                assert!(reloaded.read(cx).wakeup_of(&session_id).is_none());
            });
        }

        #[gpui_kit::test]
        fn what_waited_in_a_session_is_kept_for_retry_unless_its_terminal_is_known_to_have_started(
            cx: &mut TestAppContext,
        ) {
            use crate::app_state::{AppState, Mode};

            cx.executor().allow_parking();
            let directory = tempfile::tempdir().unwrap();
            for terminal_starts in [false, true] {
                let path = directory.path().join(format!("{terminal_starts}.sqlite3"));
                let store = std::sync::Arc::new(store::Store::open(&path).unwrap());
                // It saves the handoff, but not that it was taken back.
                rusqlite::Connection::open(&path)
                    .unwrap()
                    .execute_batch(
                        "CREATE TRIGGER refuse_take_back BEFORE INSERT ON meta
                         WHEN NEW.key = 'agents.in_terminal' AND NEW.value = '{}'
                         BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
                    )
                    .unwrap();
                let prompts = directory.path().join(format!("{terminal_starts}.txt"));
                let mut settings = super::fake_settings(&format!(
                    "sh -c 'cat >> {}' --session-id {{session_id}}",
                    prompts.display()
                ));
                if !terminal_starts {
                    settings.agents[0].open_session_command =
                        "rusty-teams-no-such-terminal {session_id}".to_owned();
                }
                run_store::save_settings(&store, &settings);
                let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
                let start = |cx: &mut TestAppContext| {
                    cx.update(|cx| cx.new(|cx| AgentRuns::new(app.clone(), cx)))
                };

                let earlier = AgentRun {
                    agent_id: "fake".to_owned(),
                    action_id: "ask".to_owned(),
                    ..super::finished_run(1)
                };
                let session_id = earlier.session_id.clone();
                let wakeup = super::wakeup_of(&session_id);
                let waiting = |id: u64, prompt: String| AgentRun {
                    state: RunState::Running,
                    ended_at: None,
                    current_step: super::super::QUEUED_STEP.to_owned(),
                    started_at: chrono::Utc::now(),
                    pending_prompt: Some(prompt),
                    working_dir: std::env::temp_dir().to_string_lossy().into_owned(),
                    ..super::failed_continuation(id, &session_id)
                };
                let runs = start(cx);
                cx.update(|cx| {
                    runs.update(cx, |runs, cx| {
                        let woken = agents::build_wakeup_prompt(&wakeup.reason, &wakeup.prompt);
                        runs.runs.extend([
                            earlier.clone(),
                            waiting(2, woken),
                            waiting(3, "and the budget?".to_owned()),
                        ]);
                        runs.next_id = 4;
                        runs.wakeups.push(wakeup.clone());
                        runs.woke_for.insert(2, wakeup.clone());
                        runs.save_wakeups(cx);
                        runs.persist(cx);
                        // The app ends right after this.
                        assert_eq!(runs.open_terminal(&earlier, cx), terminal_starts);
                    })
                });
                drop(runs);

                // Also after a second restart, nothing started by itself.
                drop(start(cx));
                let runs = start(cx);
                cx.run_until_parked();
                cx.update(|cx| {
                    runs.update(cx, |runs, cx| {
                        assert!(runs.get(4).is_none());
                        // With the terminal, or with the run that was to bring it.
                        assert_eq!(runs.held_wakeups.contains(&session_id), terminal_starts);
                        assert!(runs.wakeup_of(&session_id).is_some());
                        let refused = super::tr("agent_run.retry_in_terminal");
                        for id in [2, 3] {
                            let ended = runs.get(id).unwrap().clone();
                            assert!(ended.is_finished() && !ended.is_queued() && !ended.launched);
                            assert_eq!(ended.state == RunState::Stopped, terminal_starts);
                            assert_eq!(ended.pending_prompt.is_none(), terminal_starts);
                            if terminal_starts {
                                assert_eq!(runs.retry(id, cx), Err(refused.clone()));
                            } else {
                                let not_sent = super::tr("agent_run.waiting_not_sent");
                                assert_eq!(ended.current_step, not_sent);
                            }
                        }
                    })
                });
                if terminal_starts {
                    assert!(!prompts.exists());
                    continue;
                }
                // The message first: the wakeup stays with its own run, and does not run beside it.
                for (retried, id) in [(3, 4), (2, 5)] {
                    let started =
                        cx.update(|cx| runs.update(cx, |runs, cx| runs.retry(retried, cx)));
                    assert_eq!(started, Ok(id));
                    wait_until_finished(cx, &runs, id);
                    cx.run_until_parked();
                }
                cx.update(|cx| {
                    let runs = runs.read(cx);
                    assert!(!runs.is_in_terminal(&session_id));
                    assert!(runs.wakeup_of(&session_id).is_none());
                    assert!(runs.get(6).is_none());
                });
                let sent = std::fs::read_to_string(&prompts).unwrap();
                assert_eq!(sent.matches(&wakeup.prompt).count(), 1, "{sent}");
                assert_eq!(sent.matches("and the budget?").count(), 1, "{sent}");
            }
        }

        #[gpui_kit::test]
        fn requested_changes_wait_for_the_running_turn(cx: &mut TestAppContext) {
            let (_app, runs) = setup(cx, "sh -c 'true' --session-id {session_id}");
            let first = cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.start_with("ask", "19:chat", "m1", "", StartOptions::default(), cx)
                })
                .unwrap()
            });
            let held = |conversation_id: &str, proposal_id: &str| crate::agents::HeldRevision {
                conversation_id: conversation_id.to_owned(),
                proposal_id: proposal_id.to_owned(),
                prompt: format!("change {proposal_id}"),
                step: "Changes requested".to_owned(),
            };
            let session_id = cx.update(|cx| runs.read(cx).get(first).unwrap().session_id.clone());
            cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.run_mut(first).unwrap().launched = true;
                    runs.resume_when_idle(&session_id, held("c1", "p1"), cx);
                    runs.resume_when_idle(&session_id, held("c2", "p2"), cx);
                    runs.resume_when_idle(&session_id, held("c1", "p3"), cx);
                    runs.resume_when_idle("not-an-app-session", held("c3", "p4"), cx);
                    let queued: Vec<&str> = runs.held_revisions[&session_id]
                        .iter()
                        .map(|revision| revision.proposal_id.as_str())
                        .collect();
                    assert_eq!(queued, ["p2", "p3"]);
                    assert!(!runs.held_revisions.contains_key("not-an-app-session"));
                    // A session its CLI names itself keeps them.
                    let named = agents::RunEvent::SessionId("named".to_owned());
                    runs.apply_update(first, agents::RunUpdate::Event(named), cx);
                    assert_eq!(runs.held_revisions["named"].len(), 2);
                })
            });
            wait_until_finished(cx, &runs, first);
            cx.update(|cx| {
                let runs = runs.read(cx);
                assert!(runs.held_revisions.is_empty());
                assert!(runs.get(first + 1).is_none());
            });
        }

        #[gpui_kit::test]
        fn dismissing_the_run_cancels_its_wakeup(cx: &mut TestAppContext) {
            let (_app, runs) = setup(cx, "sh -c 'true'");
            let run_id = cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.start_with("ask", "19:chat", "m1", "", StartOptions::default(), cx)
                })
                .unwrap()
            });
            wait_until_finished(cx, &runs, run_id);
            cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    let session_id = runs.get(run_id).unwrap().session_id.clone();
                    runs.schedule_wakeup(run_id, wakeup_in(3600), cx).unwrap();
                    runs.dismiss(run_id, cx);
                    assert!(runs.wakeup_of(&session_id).is_none());
                })
            });
        }

        #[gpui_kit::test]
        fn a_failing_command_ends_failed_with_its_stderr(cx: &mut TestAppContext) {
            let (app, runs) = setup(cx, "sh -c 'echo boom >&2; exit 3'");
            let run_id = cx.update(|cx| {
                runs.update(cx, |runs, cx| {
                    runs.start_with("ask", "19:chat", "m1", "", StartOptions::default(), cx)
                })
                .unwrap()
            });
            wait_until_finished(cx, &runs, run_id);
            cx.update(|cx| {
                let run = runs.read(cx).get(run_id).unwrap().clone();
                assert_eq!(
                    run.state,
                    RunState::Failed {
                        message: "boom".to_owned(),
                        log: vec!["boom".to_owned()],
                    }
                );
                assert_eq!(run.current_step, "boom");
                let stored = run_store::load_runs(&app.read(cx).store);
                assert_eq!(stored[0].state, run.state);
            });
        }
    }

    #[gpui_kit::test]
    fn a_launched_session_can_be_woken_when_its_agent_can_resume(cx: &mut TestAppContext) {
        for (profile, can_be_woken) in [
            (AgentProfile::claude_host(), true),
            (AgentProfile::copilot_host(), true),
            (AgentProfile::ollama(), true),
            (AgentProfile::codex_host(), false),
        ] {
            let (_, runs) = setup(cx, "true");
            let update = |update, cx: &mut TestAppContext| {
                runs.update(cx, |runs, cx| runs.apply_update(5, update, cx))
            };
            let can_be_woken_as = |session_id: &str, cx: &mut TestAppContext| {
                runs.read_with(cx, |runs, _| {
                    let session = runs.app_sessions().get(session_id).cloned();
                    session.map(|session| session.can_be_woken)
                })
            };
            let started_as = runs.update(cx, |runs, _| {
                let mut run = running_run(5);
                (run.agent_id, run.launched) = (profile.id.clone(), false);
                let session_id = run.session_id.clone();
                runs.settings.agents = vec![profile.clone()];
                runs.runs.push(run);
                session_id
            });
            assert_eq!(can_be_woken_as(&started_as, cx), None, "not started yet");
            let started = RunUpdate::Started {
                process_id: 1,
                identity: None,
            };
            update(started, cx);
            assert_eq!(can_be_woken_as(&started_as, cx), Some(can_be_woken));
            let named = RunEvent::SessionId("named-by-cli".to_owned());
            update(RunUpdate::Event(named), cx);
            assert_eq!(can_be_woken_as(&started_as, cx), None);
            assert_eq!(can_be_woken_as("named-by-cli", cx), Some(can_be_woken));
            runs.update(cx, |runs, _| runs.settings.agents.clear());
            assert_eq!(can_be_woken_as("named-by-cli", cx), Some(false));
        }
    }

    #[gpui_kit::test]
    fn an_acp_session_can_be_woken_while_its_agent_is_the_one_that_started_it(
        cx: &mut TestAppContext,
    ) {
        let (_, runs) = setup(cx, "true");
        runs.update(cx, |runs, _| {
            let profile = AgentProfile {
                id: "acp".to_owned(),
                command: "agent acp".to_owned(),
                output: agents::OutputFormat::Acp,
                acp_teams_tools: Some(true),
                ..AgentProfile::default()
            };
            let mut run = acp_run(5, true, Some("native"));
            run.launched = true;
            if let Some(launched) = &mut run.launched_as {
                launched.environment = profile.environment.resolved();
                launched.destination = profile.destination();
            }
            let session_id = run.session_id.clone();
            runs.runs.push(run);
            let mut can_be_woken_with = |profile: AgentProfile| {
                runs.settings.agents = vec![profile];
                runs.app_sessions()[&session_id].can_be_woken
            };
            assert!(can_be_woken_with(profile.clone()));
            assert!(!can_be_woken_with(AgentProfile {
                acp_teams_tools: Some(false),
                ..profile.clone()
            }));
            // As Settings leaves it when the user edits the command.
            assert!(!can_be_woken_with(AgentProfile {
                destination_revision: 1,
                ..profile
            }));
        });
    }

    #[gpui_kit::test]
    fn a_missing_action_is_an_error_and_starts_nothing(cx: &mut TestAppContext) {
        let (_, runs) = setup(cx, "true");
        cx.update(|cx| {
            let error = runs
                .update(cx, |runs, cx| {
                    runs.start_with("ghost", "19:chat", "m1", "", StartOptions::default(), cx)
                })
                .unwrap_err();
            assert_eq!(error, "This action no longer exists");
            let error = runs
                .update(cx, |runs, cx| {
                    runs.start_with("ask", "19:chat", "gone", "", StartOptions::default(), cx)
                })
                .unwrap_err();
            assert_eq!(error, "The message is no longer available");
            assert_eq!(runs.read(cx).running_count(), 0);
        });
    }

    #[gpui_kit::test]
    fn dismissed_runs_hide_and_stay_dismissed_after_reload(cx: &mut TestAppContext) {
        let (app, runs) = setup(cx, "true");
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(finished_run(7));
                runs.dismiss(7, cx);
                assert!(runs.for_conversation("19:chat").next().is_none());
                assert!(runs.recent(10).is_empty());
            });
            let reloaded = cx.new(|cx| AgentRuns::new(app.clone(), cx));
            let reloaded = reloaded.read(cx);
            assert!(reloaded.get(7).is_some_and(|run| run.dismissed));
            assert_eq!(reloaded.next_id, 8);
        });
    }

    const RESUMABLE_COMMAND: &str = "sh -c 'sleep 30' --session-id {session_id}";
    const INTERRUPTED: &str = "Interrupted - the app was closed during the run";

    fn running_run(id: u64) -> AgentRun {
        let mut running = finished_run(id);
        running.action_id = "ask".to_owned();
        running.agent_id = "fake".to_owned();
        running.state = RunState::Running;
        running.ended_at = None;
        running
    }

    fn reload_with(
        cx: &mut TestAppContext,
        command: &str,
        run: AgentRun,
        change_settings: impl FnOnce(&mut AgentSettings),
    ) -> AgentRun {
        let (app, runs) = setup(cx, command);
        cx.update(|cx| {
            let mut settings = fake_settings(command);
            change_settings(&mut settings);
            run_store::save_settings(&app.read(cx).store, &settings);
            let run_id = run.id;
            runs.update(cx, |runs, cx| {
                runs.runs.push(run);
                runs.persist(cx);
            });
            let reloaded = cx.new(|cx| AgentRuns::new(app.clone(), cx));
            reloaded.read(cx).get(run_id).unwrap().clone()
        })
    }

    fn assert_interrupted(run: &AgentRun) {
        assert!(matches!(
            run.state,
            RunState::Failed { ref message, .. } if message == INTERRUPTED
        ));
        assert!(run.ended_at.is_some());
    }

    #[gpui_kit::test]
    fn runs_loaded_as_running_become_interrupted(cx: &mut TestAppContext) {
        let run = reload_with(cx, "true", running_run(5), |_| {});
        assert_interrupted(&run);
        assert_eq!(run.session_id, "session-5");
    }

    #[gpui_kit::test]
    fn a_running_run_with_a_session_is_resumed(cx: &mut TestAppContext) {
        let original = running_run(5);
        let run = reload_with(cx, RESUMABLE_COMMAND, original.clone(), |_| {});
        assert_eq!(run.state, RunState::Running);
        assert_eq!(run.ended_at, None);
        assert_eq!(run.started_at, original.started_at);
        assert_eq!(run.current_step, "Resumed after restart");
        assert_eq!(run.steps.len(), 2);
        assert_eq!(run.steps[0], original.steps[0]);
        assert_eq!(run.steps[1].1, "Resumed after restart");
    }

    #[gpui_kit::test]
    fn a_run_the_user_stopped_is_not_resumed_when_the_app_ends_first(cx: &mut TestAppContext) {
        let (app, runs) = setup(cx, RESUMABLE_COMMAND);
        let run = cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(running_run(5));
                // Its agent has not answered the stop yet.
                let (stop, _agent) = tokio::sync::oneshot::channel();
                runs.stops.insert(5, stop);
                runs.stop(5, cx);
                assert!(runs.get(5).unwrap().is_running());
            });
            let reloaded = cx.new(|cx| AgentRuns::new(app.clone(), cx));
            assert!(reloaded.read(cx).resume_queue.is_empty());
            reloaded.read(cx).get(5).unwrap().clone()
        });
        assert_eq!(run.state, RunState::Stopped);
        assert_eq!(run.current_step, tr("agents.run.stopped"));
    }

    #[gpui_kit::test]
    fn steps_survive_a_restart_while_the_run_is_running(cx: &mut TestAppContext) {
        let (app, runs) = setup(cx, RESUMABLE_COMMAND);
        let reloaded_run = cx.update(|cx| {
            let mut settings = fake_settings(RESUMABLE_COMMAND);
            settings.resume_interrupted_runs = true;
            run_store::save_settings(&app.read(cx).store, &settings);
            let mut run = running_run(5);
            run.steps.clear();
            runs.update(cx, |runs, cx| {
                runs.runs.push(run);
                runs.apply_update(
                    5,
                    agents::RunUpdate::Event(agents::RunEvent::Step("Reading notes".to_owned())),
                    cx,
                );
            });
            let reloaded = cx.new(|cx| AgentRuns::new(app.clone(), cx));
            reloaded.read(cx).get(5).unwrap().clone()
        });
        let step_texts: Vec<&str> = reloaded_run
            .steps
            .iter()
            .map(|(_, text)| text.as_str())
            .collect();
        assert_eq!(step_texts, ["Reading notes", "Resumed after restart"]);
    }

    #[gpui_kit::test]
    fn an_api_retry_shows_as_the_current_step_and_a_text_replaces_it(cx: &mut TestAppContext) {
        let (_, runs) = setup(cx, RESUMABLE_COMMAND);
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.push(running_run(5));
                runs.apply_update(
                    5,
                    agents::RunUpdate::Event(agents::RunEvent::ApiRetry {
                        message: "No response from API".to_owned(),
                        retry_in: Some(Duration::from_secs(599)),
                    }),
                    cx,
                );
            });
            let run = runs.read(cx).get(5).unwrap().clone();
            assert_eq!(run.current_step, "API not responding - retrying in 10 min");
            assert_eq!(run.state, RunState::Running);
            runs.update(cx, |runs, cx| {
                runs.apply_update(
                    5,
                    agents::RunUpdate::Event(agents::RunEvent::Text("Back again".to_owned())),
                    cx,
                );
            });
            assert_eq!(runs.read(cx).get(5).unwrap().current_step, "Back again");
        });
    }

    #[test]
    fn api_retry_text_formats_minutes_and_seconds() {
        assert_eq!(
            api_retry_text("x", Some(Duration::from_secs(45))),
            "API not responding - retrying in 45 s"
        );
        assert_eq!(
            api_retry_text("x", Some(Duration::from_secs(120))),
            "API not responding - retrying in 2 min"
        );
    }

    #[test]
    fn api_retry_text_is_localized_in_french() {
        let _guard = app_base::ui_locale::locale_test_lock();
        app_base::ui_locale::apply_locale("fr");
        assert_eq!(
            api_retry_text("timeout", None),
            "L'API ne répond pas : nouvelle tentative (timeout)"
        );
        assert_eq!(
            api_retry_text("timeout", Some(Duration::from_secs(45))),
            "L'API ne répond pas : nouvelle tentative dans 45 s"
        );
        assert_eq!(
            api_retry_text("timeout", Some(Duration::from_secs(61))),
            "L'API ne répond pas : nouvelle tentative dans 2 min"
        );
    }

    fn reload_many(cx: &mut TestAppContext, run_count: u64) -> (Entity<AgentRuns>, Vec<u64>) {
        let (app, runs) = setup(cx, RESUMABLE_COMMAND);
        let ids: Vec<u64> = (1..=run_count).collect();
        let reloaded = cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.runs.extend(ids.iter().map(|id| running_run(*id)));
                runs.persist(cx);
            });
            cx.new(|cx| AgentRuns::new(app.clone(), cx))
        });
        (reloaded, ids)
    }

    fn state_of(cx: &mut TestAppContext, runs: &Entity<AgentRuns>, run_id: u64) -> RunState {
        cx.update(|cx| runs.read(cx).get(run_id).unwrap().state.clone())
    }

    #[gpui_kit::test]
    fn at_most_three_resumes_run_and_the_fourth_starts_when_one_finishes(cx: &mut TestAppContext) {
        let (runs, _) = reload_many(cx, 4);
        cx.run_until_parked();
        cx.update(|cx| {
            let runs = runs.read(cx);
            assert_eq!(runs.stops.len(), 3);
            assert_eq!(runs.resume_queue, [4]);
        });
        cx.update(|cx| runs.update(cx, |runs, cx| runs.stop(1, cx)));
        wait_until_finished(cx, &runs, 1);
        cx.run_until_parked();
        cx.update(|cx| {
            let runs_ref = runs.read(cx);
            assert!(runs_ref.resume_queue.is_empty());
            assert!(runs_ref.stops.contains_key(&4));
            runs.update(cx, |runs, cx| {
                for run_id in [2, 3, 4] {
                    runs.stop(run_id, cx);
                }
            });
        });
        wait_until_finished(cx, &runs, 4);
    }

    #[gpui_kit::test]
    fn stopping_a_queued_resume_ends_it_without_spawning(cx: &mut TestAppContext) {
        let (runs, _) = reload_many(cx, 4);
        cx.update(|cx| runs.update(cx, |runs, cx| runs.stop(4, cx)));
        cx.run_until_parked();
        assert_eq!(state_of(cx, &runs, 4), RunState::Stopped);
        cx.update(|cx| {
            let runs_ref = runs.read(cx);
            assert!(!runs_ref.stops.contains_key(&4));
            assert_eq!(runs_ref.stops.len(), 3);
            runs.update(cx, |runs, cx| {
                for run_id in [1, 2, 3] {
                    runs.stop(run_id, cx);
                }
            });
        });
        wait_until_finished(cx, &runs, 3);
    }

    #[gpui_kit::test]
    fn stopping_during_the_stop_wait_ends_the_run_without_spawning(cx: &mut TestAppContext) {
        let (runs, _) = reload_many(cx, 1);
        cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                runs.resume_queue.clear();
                runs.begin_resume(1, cx);
                runs.stop(1, cx);
            })
        });
        cx.run_until_parked();
        assert_eq!(state_of(cx, &runs, 1), RunState::Stopped);
        cx.update(|cx| assert!(runs.read(cx).stops.is_empty()));
    }

    #[gpui_kit::test]
    fn a_running_run_without_a_session_is_interrupted(cx: &mut TestAppContext) {
        let mut original = running_run(5);
        original.session_id = String::new();
        let run = reload_with(cx, RESUMABLE_COMMAND, original, |_| {});
        assert_interrupted(&run);
    }

    #[gpui_kit::test]
    fn a_profile_that_cannot_resume_is_interrupted(cx: &mut TestAppContext) {
        let run = reload_with(cx, "sh -c 'sleep 30'", running_run(5), |_| {});
        assert_interrupted(&run);
    }

    #[gpui_kit::test]
    fn switching_resume_off_interrupts_the_run(cx: &mut TestAppContext) {
        let run = reload_with(cx, RESUMABLE_COMMAND, running_run(5), |settings| {
            settings.resume_interrupted_runs = false
        });
        assert_interrupted(&run);
    }

    #[test]
    fn layout_key_counts_visible_detail_rows() {
        let mut run = finished_run(1);
        assert_eq!(run.layout_key(), (0, false));
        run.expanded = true;
        run.steps = (0..9)
            .map(|index| (Duration::from_secs(index), index.to_string()))
            .collect();
        assert_eq!(run.layout_key(), (6, false));
        assert_eq!(run.visible_steps()[0].1, "3");
        run.state = RunState::Running;
        assert_eq!(run.layout_key(), (6, true));
    }

    #[test]
    fn elapsed_reads_as_minutes_and_seconds() {
        assert_eq!(format_elapsed(Duration::from_secs(42)), "0:42");
        assert_eq!(format_elapsed(Duration::from_secs(631)), "10:31");
        assert_eq!(finished_run(1).elapsed_text(), "1:00");
    }

    #[gpui_kit::test]
    fn retrying_an_acp_continuation_reassigned_to_an_api_agent_is_refused(cx: &mut TestAppContext) {
        let (_app, runs) = setup(cx, "true");
        let retried = cx.update(|cx| {
            runs.update(cx, |runs, cx| {
                let mut api = agents::AgentProfile::ollama();
                api.id = "api-agent".to_owned();
                let acp_profile = agents::AgentProfile {
                    id: "acp-a".to_owned(),
                    name: "ACP A".to_owned(),
                    command: "kiro-cli acp".to_owned(),
                    output: agents::OutputFormat::Acp,
                    open_session_command: "term --resume {session_id}".to_owned(),
                    ..agents::AgentProfile::default()
                };
                let acp_b = agents::AgentProfile {
                    id: "acp-b".to_owned(),
                    name: "ACP B".to_owned(),
                    command: "other-cli acp".to_owned(),
                    output: agents::OutputFormat::Acp,
                    open_session_command: String::new(),
                    ..agents::AgentProfile::default()
                };
                runs.settings
                    .agents
                    .extend([acp_profile.clone(), acp_b, api]);
                runs.settings.actions[0].agent_id = "api-agent".to_owned();

                let origin = AgentRun {
                    agent_id: "acp-a".to_owned(),
                    action_id: "ask".to_owned(),
                    message_id: "m1".to_owned(),
                    session_id: "app-sid-1".to_owned(),
                    native_session_id: Some("native-1".to_owned()),
                    launched_as: Some(LaunchedAs {
                        environment: agents::Environment::Host,
                        acp: true,
                        teams_mcp: true,
                        destination: acp_profile.destination(),
                        launch_marker: None,
                        at: None,
                    }),
                    ..finished_run(1)
                };
                let failed_cont = AgentRun {
                    agent_id: "acp-b".to_owned(),
                    action_id: "ask".to_owned(),
                    message_id: "m1".to_owned(),
                    session_id: "app-sid-1".to_owned(),
                    launched: false,
                    launched_as: None,
                    sent_to: Some(SessionTarget {
                        session_id: "app-sid-1".to_owned(),
                        working_dir: origin.working_dir.clone(),
                        inbox: None,
                    }),
                    state: RunState::Failed {
                        message: "failed".to_owned(),
                        log: Vec::new(),
                    },
                    ..finished_run(2)
                };
                runs.runs.extend([origin, failed_cont.clone()]);
                runs.next_id = 3;

                // Opening the rejected continuation uses the originating agent (`acp-a`), not `acp-b`.
                assert!(runs.can_open(&failed_cont));

                // An API agent's own run is continued by a new request to it: feedback on its
                // draft and its wakeups arrive that way. Another agent's session never is.
                let api = runs.settings.agents.last().unwrap().clone();
                assert!(api.is_chat());
                let api_origin = AgentRun {
                    agent_id: api.id.clone(),
                    session_id: "app-sid-2".to_owned(),
                    launched: true,
                    launched_as: None,
                    ..finished_run(5)
                };
                let follow_up = |id, session_id: &str| AgentRun {
                    agent_id: api.id.clone(),
                    session_id: session_id.to_owned(),
                    launched: false,
                    launched_as: None,
                    sent_to: Some(SessionTarget {
                        session_id: session_id.to_owned(),
                        working_dir: String::new(),
                        inbox: None,
                    }),
                    ..finished_run(id)
                };
                runs.runs.push(api_origin);
                let changed = Err(tr("agent_run.agent_changed"));
                let follows = |runs: &AgentRuns, session: &str, agent: &agents::AgentProfile| {
                    runs.validate_continuation(&follow_up(6, session), agent)
                };
                assert_eq!(follows(runs, "app-sid-2", &api), Ok(()));
                assert_eq!(follows(runs, "app-sid-1", &api), changed);
                // Without a run before it there is nobody the message was given to.
                assert_eq!(follows(runs, "app-sid-9", &api), changed);
                // Another API agent, as after the action was given to it and Retry.
                let mut other = api.clone();
                other.id = "api-other".to_owned();
                assert_eq!(follows(runs, "app-sid-2", &other), changed);
                // The address the run went to is saved with it: the same one continues it, and
                // an agent edited to another server does not get what the first one was asked.
                runs.runs.last_mut().unwrap().api_destination = api.destination();
                assert!(api.destination().is_some());
                assert_eq!(follows(runs, "app-sid-2", &api), Ok(()));
                let mut moved = api.clone();
                moved.destination_revision += 1;
                assert_ne!(moved.destination(), api.destination());
                assert_eq!(follows(runs, "app-sid-2", &moved), changed);
                // A command agent, as after the action was given to it and Retry: it never had
                // the conversation the follow-up belongs to.
                let command = agents::AgentProfile {
                    id: "cli".to_owned(),
                    command: "cli --session-id {session_id}".to_owned(),
                    ..agents::AgentProfile::default()
                };
                assert!(!command.is_chat());
                assert_eq!(follows(runs, "app-sid-2", &command), changed);
                // A command's own session, saved before the launch was: it still continues it.
                runs.runs.push(AgentRun {
                    session_id: "app-sid-3".to_owned(),
                    launched: true,
                    launched_as: None,
                    ..finished_run(7)
                });
                assert_eq!(follows(runs, "app-sid-3", &command), Ok(()));
                // A session the API agent answered in first and a command ran in since is the
                // command's: what it was started as is saved with its run.
                let mut api_first = finished_run(8);
                api_first.session_id = "app-sid-4".to_owned();
                api_first.agent_id = api.id.clone();
                api_first.launched = true;
                api_first.launched_as = None;
                api_first.api_destination = api.destination();
                let mut command_since = finished_run(9);
                command_since.session_id = "app-sid-4".to_owned();
                command_since.agent_id = command.id.clone();
                command_since.launched = true;
                command_since.launched_as = Some(LaunchedAs {
                    environment: agents::Environment::Host,
                    acp: false,
                    teams_mcp: false,
                    destination: command.destination(),
                    launch_marker: None,
                    at: None,
                });
                runs.runs.push(api_first);
                assert_eq!(follows(runs, "app-sid-4", &command), changed);
                runs.runs.push(command_since);
                assert_eq!(follows(runs, "app-sid-4", &command), Ok(()));

                // The session picker offers what the launch would take: the ACP agent's own
                // session, and not after the agent was edited to another command.
                let offered = |runs: &AgentRuns| {
                    runs.continuable_for_agent("acp-a")
                        .iter()
                        .map(|run| run.id)
                        .collect::<Vec<_>>()
                };
                assert_eq!(offered(runs), [1]);
                let edit = |runs: &mut AgentRuns, revision: u64| {
                    runs.settings
                        .agents
                        .iter_mut()
                        .find(|profile| profile.id == "acp-a")
                        .unwrap()
                        .destination_revision = revision;
                };
                edit(runs, acp_profile.destination_revision + 1);
                assert!(offered(runs).is_empty());
                edit(runs, acp_profile.destination_revision);

                runs.retry(2, cx).unwrap()
            })
        });
        wait_until_finished(cx, &runs, retried);
        cx.update(|cx| {
            let run = runs.read(cx).get(retried).unwrap();
            assert!(!run.launched);
            assert!(matches!(
                run.state,
                RunState::Failed { ref message, .. } if *message == tr("agent_run.agent_changed")
            ));
        });
    }
}
