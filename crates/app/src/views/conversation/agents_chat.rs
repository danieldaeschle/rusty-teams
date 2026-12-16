use std::rc::Rc;
use std::sync::Arc;

use chrono::Utc;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Selectable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use state::agents::store::{
    SavedPanelSession, SavedPanelTurn, delete_panel_session, find_panel_session,
    upsert_panel_session,
};
use state::notice::errors::localize_agent_message;

use super::ConversationView;
use crate::agents::message_context;
use crate::agents::settings_controls::{Choice, MenuEntry, dropdown};
use crate::i18n::{tr, tr_with};
use crate::render::{layout_card_blocks, render_blocks};
use crate::runtime;
use crate::theme;
use crate::views::scroll_edge::with_top_edge;
use crate::views::widgets::icon;

pub const AGENTS_PANE_TAG: &str = "shell/islands/agents-chat";
pub const AGENTS_CHAT_BUTTON_TAG: &str = "chat-header-agents";
const AGENTS_SCROLL_DIVIDER: &str = "shell/islands/agents-chat/divider-scroll";
const GREETING: &str = "conversation.agents.greeting";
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
const ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

struct ActiveTurnStop {
    token: u64,
    kind: AgentsStop,
}

enum AgentsStop {
    Panel(agents::PanelInterruptHandle),
    Api(tokio::task::AbortHandle),
}

struct LivePanelSession {
    chat_id: String,
    agent_id: String,
    session: Arc<tokio::sync::Mutex<agents::PanelSession>>,
    interrupt: agents::PanelInterruptHandle,
    stateful: bool,
}

#[derive(Default)]
pub(super) struct AgentsChatPane {
    open: bool,
    loaded_key: Option<(String, String)>,
    session_id: Option<String>,
    live_session: Option<LivePanelSession>,
    sent_initial_context: bool,
    last_thread_snapshot: Vec<agents::ThreadMessage>,
    turns: Vec<AgentsChatTurn>,
    input: Option<Entity<InputState>>,
    scroll: ScrollHandle,
    generation: u64,
    next_turn_token: u64,
    stop: Option<ActiveTurnStop>,
    _input_events: Option<Subscription>,
}

struct AgentsChatTurn {
    prompt: String,
    answer: AgentsAnswer,
}

enum AgentsAnswer {
    Streaming { text: String, step: Option<String> },
    Ready(String),
    Stopped { partial: String },
    Failed(String),
}

impl AgentsAnswer {
    fn is_running(&self) -> bool {
        matches!(self, Self::Streaming { .. })
    }
}

fn input_placeholder(cx: &App) -> String {
    match crate::agents::chat_agent_profile(cx) {
        Some(profile) => tr_with("conversation.agents.message_to", &[("name", &profile.name)]),
        None => tr("conversation.agents.choose_agent"),
    }
}

/// Returns only messages in `current` that arrived after the tail of `previous`.
fn newly_arrived_messages<'a>(
    previous: &[agents::ThreadMessage],
    current: &'a [agents::ThreadMessage],
) -> &'a [agents::ThreadMessage] {
    if previous.is_empty() || current.is_empty() {
        return &[];
    }
    let max_overlap = previous.len().min(current.len());
    for overlap in (1..=max_overlap).rev() {
        if previous[previous.len() - overlap..] == current[..overlap] {
            return &current[overlap..];
        }
    }
    current
}

fn build_stateful_prompt(
    chat: &str,
    conversation_id: &str,
    thread: &[agents::ThreadMessage],
    sent_initial_context: bool,
    last_thread_snapshot: &[agents::ThreadMessage],
    question: &str,
) -> String {
    if !sent_initial_context {
        return agents::build_initial_chat_prompt(chat, conversation_id, thread, question);
    }
    // After reopening or restarting the app, `last_thread_snapshot` is empty while the vendor
    // session already exists: send the latest chat slice (without replaying Q&A turns) so the
    // agent sees messages that arrived while the app was closed.
    let delta = if last_thread_snapshot.is_empty() {
        thread
    } else {
        newly_arrived_messages(last_thread_snapshot, thread)
    };
    agents::build_followup_chat_prompt(delta, question)
}

impl ConversationView {
    fn ensure_agents_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                    let prompt = input.read(cx).value().trim().to_owned();
                    if !prompt.is_empty() {
                        input.update(cx, |input, cx| input.set_value("", window, cx));
                        this.ask_agents_chat(prompt, cx);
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

    pub(super) fn toggle_agents_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.agents_chat.open = !self.agents_chat.open;
        if self.agents_chat.open {
            self.restore_agents_chat_if_needed(cx);
            self.ensure_agents_input(window, cx);
            self.channel_details_open = false;
            self.find_panel = None;
            self.find_subscription = None;
            if let Some(input) = &self.agents_chat.input {
                input.update(cx, |input, cx| input.focus(window, cx));
            }
        } else {
            self.interrupt_agents_chat();
        }
        cx.notify();
    }

    pub(super) fn close_agents_chat(&mut self) {
        self.agents_chat.open = false;
        self.interrupt_agents_chat();
    }

    fn interrupt_agents_chat(&mut self) {
        let Some(active) = self.agents_chat.stop.take() else {
            return;
        };
        match active.kind {
            AgentsStop::Panel(handle) => handle.interrupt(),
            AgentsStop::Api(handle) => handle.abort(),
        }
    }

    fn shutdown_live_session(&mut self) {
        if let Some(live) = self.agents_chat.live_session.take() {
            live.interrupt.shutdown();
        }
    }

    pub(super) fn reset_agents_chat(&mut self) {
        self.interrupt_agents_chat();
        self.shutdown_live_session();
        let input = self.agents_chat.input.take();
        let events = self.agents_chat._input_events.take();
        self.agents_chat = AgentsChatPane {
            input,
            generation: self.agents_chat.generation + 1,
            next_turn_token: self.agents_chat.next_turn_token + 1,
            _input_events: events,
            ..AgentsChatPane::default()
        };
    }

    fn new_agents_chat(&mut self, cx: &mut Context<Self>) {
        self.interrupt_agents_chat();
        self.shutdown_live_session();
        if let (Some(chat_id), Some(profile)) = (
            self.copilot_chat_id(),
            crate::agents::chat_agent_profile(cx),
        ) {
            let store = self.app.read(cx).store.clone();
            delete_panel_session(&store, &chat_id, &profile.id);
        }
        self.agents_chat.session_id = None;
        self.agents_chat.sent_initial_context = false;
        self.agents_chat.last_thread_snapshot.clear();
        self.agents_chat.turns.clear();
        self.agents_chat.generation += 1;
        cx.notify();
    }

    fn restore_agents_chat_if_needed(&mut self, cx: &mut Context<Self>) {
        let (Some(chat_id), Some(profile)) = (
            self.copilot_chat_id(),
            crate::agents::chat_agent_profile(cx),
        ) else {
            return;
        };
        let key = (chat_id.clone(), profile.id.clone());
        if self.agents_chat.loaded_key.as_ref() == Some(&key) {
            return;
        }
        self.agents_chat.loaded_key = Some(key);
        let store = self.app.read(cx).store.clone();
        if let Some(saved) = find_panel_session(&store, &chat_id, &profile.id) {
            self.agents_chat.session_id = saved.session_id;
            self.agents_chat.sent_initial_context = self.agents_chat.session_id.is_some();
            self.agents_chat.last_thread_snapshot.clear();
            self.agents_chat.turns = saved
                .turns
                .into_iter()
                .map(|turn| AgentsChatTurn {
                    prompt: turn.prompt,
                    answer: AgentsAnswer::Ready(turn.answer),
                })
                .collect();
            self.agents_chat.scroll.scroll_to_bottom();
        } else {
            self.agents_chat.session_id = None;
            self.agents_chat.sent_initial_context = false;
            self.agents_chat.last_thread_snapshot.clear();
            self.agents_chat.turns.clear();
        }
    }

    fn persist_agents_chat(&self, chat_id: &str, agent_id: &str, cx: &App) {
        let turns: Vec<SavedPanelTurn> = self
            .agents_chat
            .turns
            .iter()
            .filter_map(|turn| match &turn.answer {
                AgentsAnswer::Ready(answer) => Some(SavedPanelTurn {
                    prompt: turn.prompt.clone(),
                    answer: answer.clone(),
                }),
                AgentsAnswer::Stopped { partial } if !partial.trim().is_empty() => {
                    Some(SavedPanelTurn {
                        prompt: turn.prompt.clone(),
                        answer: partial.clone(),
                    })
                }
                _ => None,
            })
            .collect();
        if turns.is_empty() && self.agents_chat.session_id.is_none() {
            return;
        }
        let store = self.app.read(cx).store.clone();
        upsert_panel_session(
            &store,
            SavedPanelSession {
                conversation_id: chat_id.to_owned(),
                agent_id: agent_id.to_owned(),
                session_id: self.agents_chat.session_id.clone(),
                turns,
                updated_at: Utc::now(),
            },
        );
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
        self.interrupt_agents_chat();
        self.shutdown_live_session();
        self.agents_chat.loaded_key = None;
        self.agents_chat.generation += 1;
        self.restore_agents_chat_if_needed(cx);
        if let Some(input) = &self.agents_chat.input {
            let placeholder = input_placeholder(cx);
            input.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx)
            });
        }
        cx.notify();
    }

    fn ask_agents_chat(&mut self, prompt: String, cx: &mut Context<Self>) {
        let Some(chat_id) = self.copilot_chat_id() else {
            return;
        };
        self.restore_agents_chat_if_needed(cx);
        let history = chat_history(&self.agents_chat.turns);
        self.interrupt_agents_chat();
        let index = self.agents_chat.turns.len();
        let generation = self.agents_chat.generation;
        self.agents_chat.next_turn_token += 1;
        let turn_token = self.agents_chat.next_turn_token;
        self.agents_chat.turns.push(AgentsChatTurn {
            prompt: prompt.clone(),
            answer: AgentsAnswer::Streaming {
                text: String::new(),
                step: None,
            },
        });
        self.agents_chat.scroll.scroll_to_bottom();
        cx.notify();

        let Some(profile) = crate::agents::chat_agent_profile(cx) else {
            self.settle_agents_chat_failed(
                generation,
                turn_token,
                index,
                tr("conversation.agents.no_agents"),
                cx,
            );
            return;
        };
        let agent_id = profile.id.clone();
        let failed = failed_answer(&profile.name);
        let (chat, thread) = {
            let state = self.app.read(cx);
            (
                message_context::chat_title(state, &chat_id),
                message_context::recent_thread(state, &chat_id),
            )
        };
        let endpoint = crate::agents::mcp_bridge::read_only_endpoint(cx);

        if profile.is_chat() {
            self.ask_api_agent(
                profile,
                chat_id,
                agent_id,
                failed,
                agents::build_chat_prompt(&chat, &thread, &history, &prompt),
                endpoint,
                generation,
                turn_token,
                index,
                cx,
            );
            return;
        }

        let needs_new_live = self
            .agents_chat
            .live_session
            .as_ref()
            .is_none_or(|live| live.chat_id != chat_id || live.agent_id != agent_id);
        if needs_new_live {
            self.shutdown_live_session();
            let config = agents::PanelSessionConfig {
                profile: profile.clone(),
                working_dir: agents::ANSWER_WORKING_DIR.to_owned(),
                system_prompt: agents::CHAT_ASK_SYSTEM.to_owned(),
                resume_session_id: self.agents_chat.session_id.clone(),
                mcp: endpoint,
                mcp_config_directory: crate::agents::mcp_config_directory(),
            };
            let _guard = app_base::runtime::handle().enter();
            let session = agents::PanelSession::start(config);
            let interrupt = session.interrupt_handle();
            let stateful = session.is_stateful();
            self.agents_chat.live_session = Some(LivePanelSession {
                chat_id: chat_id.clone(),
                agent_id: agent_id.clone(),
                session: Arc::new(tokio::sync::Mutex::new(session)),
                interrupt,
                stateful,
            });
        }

        let live = self
            .agents_chat
            .live_session
            .as_ref()
            .expect("live session created above");
        let turn_prompt = if live.stateful {
            build_stateful_prompt(
                &chat,
                &chat_id,
                &thread,
                self.agents_chat.sent_initial_context,
                &self.agents_chat.last_thread_snapshot,
                &prompt,
            )
        } else {
            agents::build_chat_prompt(&chat, &thread, &history, &prompt)
        };

        let session_arc = Arc::clone(&live.session);
        let interrupt_handle = live.interrupt.clone();
        self.agents_chat.stop = Some(ActiveTurnStop {
            token: turn_token,
            kind: AgentsStop::Panel(interrupt_handle.clone()),
        });

        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
        let outcome_rx = runtime::spawn(async move {
            let mut session = session_arc.lock().await;
            let ask = session.ask(turn_prompt, event_tx);
            tokio::pin!(ask);
            let timeout = tokio::time::sleep(ANSWER_TIMEOUT);
            tokio::pin!(timeout);
            let mut timed_out = false;
            let outcome = loop {
                tokio::select! {
                    outcome = &mut ask => break outcome,
                    _ = &mut timeout, if !timed_out => {
                        timed_out = true;
                        interrupt_handle.interrupt();
                    }
                }
            };
            (outcome, timed_out)
        });

        cx.spawn(async move |this, cx| {
            // Stream live steps and text chunks into the panel as they arrive.
            let mut outcome_rx = outcome_rx;
            let mut events_open = true;
            let mut outcome_result: Option<(agents::PanelTurnOutcome, bool)> = None;

            loop {
                tokio::select! {
                    maybe_event = event_rx.recv(), if events_open => {
                        match maybe_event {
                            Some(event) => {
                                let keep_going = this.update(cx, |this, cx| {
                                    this.apply_panel_event(generation, index, &chat_id, &agent_id, event, cx);
                                });
                                if keep_going.is_err() {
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
                            Ok(pair) => {
                                outcome_result = Some(pair);
                                if !events_open {
                                    break;
                                }
                            }
                            Err(error) => {
                                let _ = this.update(cx, |this, cx| {
                                    this.settle_agents_chat_failed(
                                        generation,
                                        turn_token,
                                        index,
                                        format!("{failed} {error}"),
                                        cx,
                                    );
                                });
                                return;
                            }
                        }
                    }
                }
            }

            if let Some((outcome, timed_out)) = outcome_result {
                let _ = this.update(cx, |this, cx| {
                    this.finish_panel_turn(
                        generation,
                        turn_token,
                        index,
                        &chat_id,
                        &agent_id,
                        &failed,
                        thread,
                        outcome,
                        timed_out,
                        cx,
                    );
                });
            }
        })
        .detach();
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
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let (step_tx, mut step_rx) = tokio::sync::mpsc::unbounded_channel();
        let (receiver, abort) = runtime::spawn_abortable(async move {
            match tokio::time::timeout(
                ANSWER_TIMEOUT,
                state::agents::ask_chat(profile, user_prompt, endpoint, Some(step_tx)),
            )
            .await
            {
                Ok(answer) => answer,
                Err(_) => Err(tr("conversation.agents.timed_out")),
            }
        });
        self.agents_chat.stop = Some(ActiveTurnStop {
            token: turn_token,
            kind: AgentsStop::Api(abort),
        });
        cx.spawn(async move |this, cx| {
            let mut receiver = receiver;
            let mut steps_open = true;
            let mut final_answer: Option<Result<String, String>> = None;

            loop {
                tokio::select! {
                    step = step_rx.recv(), if steps_open => {
                        match step {
                            Some(name) => {
                                let _ = this.update(cx, |this, cx| {
                                    this.apply_panel_event(
                                        generation,
                                        index,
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
                                if final_answer.is_some() {
                                    break;
                                }
                            }
                        }
                    }
                    result = &mut receiver, if final_answer.is_none() => {
                        final_answer = Some(match result {
                            Ok(Ok(text)) => Ok(text),
                            Ok(Err(error)) => Err(localize_agent_message(&error)),
                            Err(_) => Err(tr("conversation.agents.stopped")),
                        });
                        if !steps_open {
                            break;
                        }
                    }
                }
            }

            if let Some(answer) = final_answer {
                let _ = this.update(cx, |this, cx| {
                    this.clear_stop_if_matching(turn_token);
                    match answer {
                        Ok(text) => {
                            if generation == this.agents_chat.generation
                                && let Some(turn) = this.agents_chat.turns.get_mut(index)
                            {
                                turn.answer = AgentsAnswer::Ready(text);
                                this.persist_agents_chat(&chat_id, &agent_id, cx);
                                this.agents_chat.scroll.scroll_to_bottom();
                                cx.notify();
                            }
                        }
                        Err(error) => {
                            if error == tr("conversation.agents.stopped") {
                                if generation == this.agents_chat.generation
                                    && let Some(turn) = this.agents_chat.turns.get_mut(index)
                                {
                                    turn.answer = AgentsAnswer::Stopped {
                                        partial: String::new(),
                                    };
                                    cx.notify();
                                }
                            } else {
                                this.settle_agents_chat_failed(
                                    generation,
                                    turn_token,
                                    index,
                                    format!("{failed} {error}"),
                                    cx,
                                );
                            }
                        }
                    }
                });
            }
        })
        .detach();
    }

    fn apply_panel_event(
        &mut self,
        generation: u64,
        index: usize,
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
                self.agents_chat.session_id = Some(session_id);
                self.persist_agents_chat(chat_id, agent_id, cx);
                cx.notify();
            }
            agents::PanelSessionEvent::Step(step) => {
                if let Some(turn) = self.agents_chat.turns.get_mut(index)
                    && let AgentsAnswer::Streaming {
                        step: current_step, ..
                    } = &mut turn.answer
                {
                    *current_step = Some(step);
                    cx.notify();
                }
            }
            agents::PanelSessionEvent::TextDelta(delta) => {
                if let Some(turn) = self.agents_chat.turns.get_mut(index)
                    && let AgentsAnswer::Streaming { text, step } = &mut turn.answer
                {
                    text.push_str(&delta);
                    *step = None;
                    self.agents_chat.scroll.scroll_to_bottom();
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
        index: usize,
        chat_id: &str,
        agent_id: &str,
        failed_prefix: &str,
        thread: Vec<agents::ThreadMessage>,
        outcome: agents::PanelTurnOutcome,
        timed_out: bool,
        cx: &mut Context<Self>,
    ) {
        self.clear_stop_if_matching(turn_token);
        if generation != self.agents_chat.generation {
            return;
        }
        if let Some(session_id) = outcome.session_id() {
            self.agents_chat.session_id = Some(session_id.to_owned());
        }
        let Some(turn) = self.agents_chat.turns.get_mut(index) else {
            return;
        };
        if timed_out {
            turn.answer = AgentsAnswer::Failed(format!(
                "{failed_prefix} {}",
                tr("conversation.agents.timed_out")
            ));
            self.agents_chat.scroll.scroll_to_bottom();
            cx.notify();
            return;
        }
        match outcome {
            agents::PanelTurnOutcome::Completed { final_text, .. } => {
                turn.answer = AgentsAnswer::Ready(final_text);
                self.agents_chat.sent_initial_context = true;
                self.agents_chat.last_thread_snapshot = thread;
                self.persist_agents_chat(chat_id, agent_id, cx);
            }
            agents::PanelTurnOutcome::Interrupted { partial_text, .. } => {
                turn.answer = AgentsAnswer::Stopped {
                    partial: partial_text,
                };
                self.agents_chat.sent_initial_context = true;
                self.agents_chat.last_thread_snapshot = thread;
                self.persist_agents_chat(chat_id, agent_id, cx);
            }
            agents::PanelTurnOutcome::Failed { message, .. } => {
                turn.answer = AgentsAnswer::Failed(format!(
                    "{failed_prefix} {}",
                    localize_agent_message(&message)
                ));
            }
        }
        self.agents_chat.scroll.scroll_to_bottom();
        cx.notify();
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
        index: usize,
        error: String,
        cx: &mut Context<Self>,
    ) {
        self.clear_stop_if_matching(turn_token);
        if generation != self.agents_chat.generation {
            return;
        }
        let Some(turn) = self.agents_chat.turns.get_mut(index) else {
            return;
        };
        turn.answer = AgentsAnswer::Failed(error);
        self.agents_chat.scroll.scroll_to_bottom();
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
        let busy = self
            .agents_chat
            .turns
            .last()
            .is_some_and(|turn| turn.answer.is_running());
        let can_open_terminal = selected_id.as_deref().is_some_and(|agent_id| {
            crate::agents::can_open_panel_session(
                agent_id,
                self.agents_chat.session_id.as_deref(),
                cx,
            )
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
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.ask_agents_chat(tr(prompt), cx)),
                        )
                }));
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
                .when(selected.is_none(), |column| {
                    column.child(
                        div()
                            .px(px(4.))
                            .text_size(px(13.))
                            .text_color(theme::text_muted())
                            .child(tr("conversation.agents.no_agents")),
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
                        .when(busy, |footer| {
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
            let entries: Vec<MenuEntry> = agents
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
            let label = selected
                .as_ref()
                .map(|profile| profile.name.clone())
                .unwrap_or_else(|| tr("conversation.agents.choose_agent"));
            Some(
                div()
                    .w_full()
                    .px(px(PANE_PADDING))
                    .pb(px(8.))
                    .flex_none()
                    .child(dropdown("agents-chat-agent", label, entries)),
            )
        };
        let open_session_button = can_open_terminal.then(|| {
            let agent_id = selected_id.clone().unwrap_or_default();
            let session_id = self.agents_chat.session_id.clone().unwrap_or_default();
            Button::new("agents-chat-open-session")
                .icon(IconName::ExternalLink)
                .ghost()
                .size(px(BUTTON_SIZE))
                .rounded(px(8.))
                .tooltip(tr("conversation.agents.open_session"))
                .on_click(cx.listener(move |_, _, _, cx| {
                    crate::agents::open_panel_session(&agent_id, &session_id, cx);
                }))
        });
        let new_chat_button = (!self.agents_chat.turns.is_empty()).then(|| {
            Button::new("agents-chat-new")
                .icon(IconName::RotateCcw)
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
                        .child(content),
                )
                .into_any_element(),
        )
    }
}

fn chat_history(turns: &[AgentsChatTurn]) -> Vec<agents::ChatTurn> {
    turns
        .iter()
        .filter_map(|turn| match &turn.answer {
            AgentsAnswer::Ready(answer) => Some(agents::ChatTurn {
                question: turn.prompt.clone(),
                answer: answer.clone(),
            }),
            AgentsAnswer::Stopped { partial } if !partial.trim().is_empty() => {
                Some(agents::ChatTurn {
                    question: turn.prompt.clone(),
                    answer: partial.clone(),
                })
            }
            _ => None,
        })
        .collect()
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

fn render_markdown_answer(index: usize, text: &str, cx: &App) -> Div {
    let spans = teams_core::html_to_spans(&teams_core::markdown_to_html(text));
    div().w_full().text_size(px(13.)).child(render_blocks(
        &layout_card_blocks(&spans),
        &format!("agents-chat-answer-{index}"),
        false,
        cx,
    ))
}

fn answer_view(index: usize, answer: &AgentsAnswer, working: &str, cx: &App) -> AnyElement {
    match answer {
        AgentsAnswer::Streaming { text, step } => {
            let status = step.as_deref().unwrap_or(working);
            v_flex()
                .w_full()
                .gap(px(6.))
                .when(!text.is_empty(), |column| {
                    column.child(render_markdown_answer(index, text, cx))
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
        AgentsAnswer::Stopped { partial } => v_flex()
            .w_full()
            .gap(px(4.))
            .when(!partial.is_empty(), |column| {
                column.child(render_markdown_answer(index, partial, cx))
            })
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(theme::text_muted())
                    .child(tr("conversation.agents.stopped")),
            )
            .into_any_element(),
        AgentsAnswer::Failed(error) => div()
            .text_size(px(13.))
            .text_color(theme::red())
            .child(error.clone())
            .into_any_element(),
        AgentsAnswer::Ready(text) => render_markdown_answer(index, text, cx).into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};
    use store::Store;

    use super::{
        AgentsAnswer, AgentsChatTurn, build_stateful_prompt, chat_history, input_placeholder,
        newly_arrived_messages,
    };
    use crate::app_state::{AppState, Mode};
    use crate::views::conversation::ConversationView;

    fn turn(question: &str, answer: AgentsAnswer) -> AgentsChatTurn {
        AgentsChatTurn {
            prompt: question.to_owned(),
            answer,
        }
    }

    fn msg(sender: &str, time: &str, text: &str) -> agents::ThreadMessage {
        agents::ThreadMessage {
            sender: sender.to_owned(),
            time: time.to_owned(),
            text: text.to_owned(),
        }
    }

    #[test]
    fn history_keeps_completed_and_partial_stopped_turns_in_order() {
        let turns = vec![
            turn("first", AgentsAnswer::Ready("one".to_owned())),
            turn("failed", AgentsAnswer::Failed("boom".to_owned())),
            turn(
                "streaming",
                AgentsAnswer::Streaming {
                    text: "half".to_owned(),
                    step: Some("Reading Teams".to_owned()),
                },
            ),
            turn(
                "stopped-with-text",
                AgentsAnswer::Stopped {
                    partial: "partial".to_owned(),
                },
            ),
            turn(
                "stopped-empty",
                AgentsAnswer::Stopped {
                    partial: String::new(),
                },
            ),
            turn("second", AgentsAnswer::Ready("two".to_owned())),
        ];
        let history = chat_history(&turns);
        assert_eq!(history.len(), 3);
        assert_eq!(history[0].question, "first");
        assert_eq!(history[1].question, "stopped-with-text");
        assert_eq!(history[1].answer, "partial");
        assert_eq!(history[2].question, "second");
    }

    #[test]
    fn newly_arrived_messages_returns_only_unseen_tail() {
        let old = vec![msg("Ada", "10:00", "a"), msg("Ben", "10:01", "b")];
        let same = old.clone();
        assert!(newly_arrived_messages(&old, &same).is_empty());

        let with_new = vec![
            msg("Ben", "10:01", "b"),
            msg("Ada", "10:02", "c"),
            msg("Ben", "10:03", "d"),
        ];
        assert_eq!(
            newly_arrived_messages(&old, &with_new),
            &[msg("Ada", "10:02", "c"), msg("Ben", "10:03", "d")]
        );
    }

    #[test]
    fn stateful_prompt_sends_context_once_and_only_delta_on_followups() {
        let initial_thread = vec![msg("Ada", "10:00", "Deploy today?")];
        let first = build_stateful_prompt(
            "Ops",
            "19:ops@thread.v2",
            &initial_thread,
            false,
            &[],
            "Summarize",
        );
        assert!(first.contains("Conversation ID: 19:ops@thread.v2"));
        assert!(first.contains("Deploy today?"));
        assert!(first.ends_with("Question: Summarize"));

        let same_followup = build_stateful_prompt(
            "Ops",
            "19:ops@thread.v2",
            &initial_thread,
            true,
            &initial_thread,
            "Who asked?",
        );
        assert_eq!(same_followup, "Who asked?");

        let updated_thread = vec![
            msg("Ada", "10:00", "Deploy today?"),
            msg("Ben", "10:05", "Yes at 3pm"),
        ];
        let delta_followup = build_stateful_prompt(
            "Ops",
            "19:ops@thread.v2",
            &updated_thread,
            true,
            &initial_thread,
            "When?",
        );
        assert!(!delta_followup.contains("Deploy today?"));
        assert!(delta_followup.contains("Yes at 3pm"));
        assert!(delta_followup.ends_with("Question: When?"));
    }

    fn agent_mode_view(
        cx: &mut TestAppContext,
    ) -> (
        gpui_kit::AnyWindowHandle,
        gpui_kit::Entity<ConversationView>,
        gpui_kit::Entity<crate::agents::AgentRuns>,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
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
        (handle, view, runs)
    }

    #[gpui_kit::test]
    fn the_header_swaps_to_agents_and_persists_sessions_per_agent(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (handle, view, runs) = agent_mode_view(cx);
        cx.run_until_parked();
        assert_eq!(
            cx.update(|cx| view.read(cx).copilot_label(cx)),
            "Open Agents"
        );
        assert_eq!(
            cx.update(|cx| input_placeholder(cx)),
            "Ask Mine about this chat"
        );

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |this, cx| this.toggle_agents_chat(window, cx));
        })
        .unwrap();
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(view.agents_chat.open);
            assert!(view.agents_chat.input.is_some());
            assert_eq!(view.copilot_label(cx), "Close Agents");
        });

        // Persist a turn for "mine", switch to "other" (clean slate), then switch back to "mine"
        // and verify the saved turn and session_id are restored.
        let chat_id = cx.update(|cx| view.read(cx).copilot_chat_id().unwrap());
        cx.update(|cx| {
            view.update(cx, |this, cx| {
                this.agents_chat.session_id = Some("sid-mine".to_owned());
                this.agents_chat
                    .turns
                    .push(turn("earlier", AgentsAnswer::Ready("answer".to_owned())));
                this.persist_agents_chat(&chat_id, "mine", cx);
            })
        });
        let generation_before = cx.update(|cx| view.read(cx).agents_chat.generation);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |this, cx| {
                this.select_agents_chat_agent("other".to_owned(), window, cx)
            });
        })
        .unwrap();
        cx.update(|cx| {
            assert!(view.read(cx).agents_chat.turns.is_empty());
            assert_eq!(view.read(cx).agents_chat.generation, generation_before + 1);
            assert_eq!(runs.read(cx).settings().chat_agent_id, "other");
            assert_eq!(input_placeholder(cx), "Ask Other about this chat");
        });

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
            assert_eq!(pane.turns[0].prompt, "earlier");
        });

        // Clicking New chat clears both memory and saved store entry.
        cx.update(|cx| {
            view.update(cx, |this, cx| this.new_agents_chat(cx));
        });
        cx.update(|cx| {
            let pane = &view.read(cx).agents_chat;
            assert!(pane.turns.is_empty());
            assert!(pane.session_id.is_none());
        });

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
}
