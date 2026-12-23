use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Selectable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use app_agents_state::agents::errors::{describe_invocation, localize_agent_message};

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

enum AgentsStop {
    Cli(tokio::sync::oneshot::Sender<()>),
    Api(tokio::task::AbortHandle),
}

fn stop_request(stop: Option<AgentsStop>) {
    match stop {
        Some(AgentsStop::Cli(stop)) => {
            let _ = stop.send(());
        }
        Some(AgentsStop::Api(handle)) => handle.abort(),
        None => {}
    }
}

#[derive(Default)]
struct AgentsStopGuard(Option<AgentsStop>);

impl AgentsStopGuard {
    fn take(&mut self) -> Option<AgentsStop> {
        self.0.take()
    }
}

impl Drop for AgentsStopGuard {
    fn drop(&mut self) {
        stop_request(self.0.take());
    }
}

#[derive(Default)]
pub(super) struct AgentsChatPane {
    open: bool,
    turns: Vec<AgentsChatTurn>,
    input: Option<Entity<InputState>>,
    scroll: ScrollHandle,
    generation: u64,
    stop: AgentsStopGuard,
    active_agent: Option<agents::AgentProfile>,
    _input_events: Option<Subscription>,
}

struct AgentsChatTurn {
    prompt: String,
    answer: AgentsAnswer,
}

enum AgentsAnswer {
    Waiting,
    Ready(String),
    Failed(String),
}

fn input_placeholder(cx: &App) -> String {
    match crate::agents::chat_agent_profile(cx) {
        Some(profile) => tr_with("conversation.agents.message_to", &[("name", &profile.name)]),
        None => tr("conversation.agents.choose_agent"),
    }
}

async fn run_cli_question(
    profile: agents::AgentProfile,
    action: agents::AgentAction,
    prompt: String,
    endpoint: Option<agents::McpEndpoint>,
    config_directory: Option<std::path::PathBuf>,
    mut stop: tokio::sync::oneshot::Receiver<()>,
) -> Result<String, String> {
    let session_id = agents::new_session_id();
    let plan = agents::build_invocation(
        &profile,
        &action,
        &prompt,
        &session_id,
        endpoint.as_ref(),
        config_directory.as_deref(),
    )
    .map_err(|error| describe_invocation(&error))?;
    let (updates_sender, updates) = tokio::sync::mpsc::unbounded_channel();
    // The panel only needs the final text; drop the event queue so a long answer cannot pile up.
    drop(updates);
    let (stop_sender, run_stop) = tokio::sync::oneshot::channel();
    let mut stop_sender = Some(stop_sender);
    let run = agents::run(plan, profile.output, updates_sender, run_stop);
    tokio::pin!(run);
    let timeout = tokio::time::sleep(ANSWER_TIMEOUT);
    tokio::pin!(timeout);
    let mut stopping = false;
    let mut timed_out = false;
    let outcome = loop {
        tokio::select! {
            outcome = &mut run => break outcome,
            _ = &mut stop, if !stopping => {
                if let Some(sender) = stop_sender.take() {
                    let _ = sender.send(());
                }
                stopping = true;
            }
            _ = &mut timeout, if !timed_out => {
                if let Some(sender) = stop_sender.take() {
                    let _ = sender.send(());
                }
                timed_out = true;
            }
        }
    };
    if timed_out {
        return Err(tr("conversation.agents.timed_out"));
    }
    match outcome.status {
        agents::RunStatus::Completed { final_text } => Ok(final_text),
        agents::RunStatus::Failed { message, .. } => Err(localize_agent_message(&message)),
        agents::RunStatus::Stopped => Err(tr("conversation.agents.stopped")),
    }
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
            self.agents_chat.active_agent = crate::agents::chat_agent_profile(cx);
            self.ensure_agents_input(window, cx);
            self.channel_details_open = false;
            self.find_panel = None;
            self.find_subscription = None;
            if let Some(input) = &self.agents_chat.input {
                input.update(cx, |input, cx| input.focus(window, cx));
            }
        } else {
            self.stop_agents_chat();
        }
        cx.notify();
    }

    pub(super) fn close_agents_chat(&mut self) {
        self.agents_chat.open = false;
        self.stop_agents_chat();
    }

    fn stop_agents_chat(&mut self) {
        stop_request(self.agents_chat.stop.take());
    }

    /// Resets the pane when its selected profile changes (id, backend or fallback agent).
    pub(super) fn sync_agents_chat_agent(&mut self, cx: &mut Context<Self>) -> bool {
        let current = crate::agents::chat_agent_profile(cx);
        let changed = self.agents_chat.active_agent.as_ref() != current.as_ref()
            && (self.agents_chat.open
                || !self.agents_chat.turns.is_empty()
                || self.agents_chat.active_agent.is_some());
        if changed {
            self.stop_agents_chat();
            self.agents_chat.turns.clear();
            self.agents_chat.generation += 1;
            self.agents_chat.active_agent = current;
        }
        changed
    }

    pub(super) fn reset_agents_chat(&mut self) {
        self.stop_agents_chat();
        let input = self.agents_chat.input.take();
        let events = self.agents_chat._input_events.take();
        self.agents_chat = AgentsChatPane {
            input,
            generation: self.agents_chat.generation + 1,
            _input_events: events,
            ..AgentsChatPane::default()
        };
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
        self.agents_chat.active_agent = crate::agents::chat_agent_profile(cx);
        self.stop_agents_chat();
        self.agents_chat.turns.clear();
        self.agents_chat.generation += 1;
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
        let history = chat_history(&self.agents_chat.turns);
        self.stop_agents_chat();
        let index = self.agents_chat.turns.len();
        let generation = self.agents_chat.generation;
        self.agents_chat.turns.push(AgentsChatTurn {
            prompt: prompt.clone(),
            answer: AgentsAnswer::Waiting,
        });
        self.agents_chat.scroll.scroll_to_bottom();
        cx.notify();
        let Some(profile) = crate::agents::chat_agent_profile(cx) else {
            self.settle_agents_chat(
                generation,
                index,
                Err(tr("conversation.agents.no_agents")),
                cx,
            );
            return;
        };
        // A CLI that cannot be limited to read tools would reach the Teams write tools, so the
        // panel does not run it.
        if !profile.is_chat() && !agents::panel_can_be_read_only(&profile.command) {
            self.settle_agents_chat(
                generation,
                index,
                Err(tr("conversation.agents.read_only_cli")),
                cx,
            );
            return;
        }
        let failed = failed_answer(&profile.name);
        self.agents_chat.active_agent = Some(profile.clone());
        let (chat, thread, guest) = {
            let state = self.app.read(cx);
            (
                message_context::chat_title(state, &chat_id),
                message_context::recent_thread(state, &chat_id),
                state.is_guest_org,
            )
        };
        let user_prompt = agents::build_chat_prompt(&chat_id, &chat, &thread, &history, &prompt);
        // The MCP server reads the startup organization's store; do not let a guest-org
        // question pull data from another organization through its tools.
        let endpoint = if guest {
            None
        } else {
            crate::agents::mcp_bridge::endpoint(cx)
        };
        if profile.is_chat() {
            let (receiver, abort) = runtime::spawn_abortable(async move {
                match tokio::time::timeout(
                    ANSWER_TIMEOUT,
                    app_agents_state::agents::ask_chat(profile, user_prompt, endpoint),
                )
                .await
                {
                    Ok(answer) => answer,
                    Err(_) => Err(tr("conversation.agents.timed_out")),
                }
            });
            self.agents_chat.stop = AgentsStopGuard(Some(AgentsStop::Api(abort)));
            cx.spawn(async move |this, cx| {
                let answer = match receiver.await {
                    Ok(Ok(text)) => Ok(text),
                    Ok(Err(error)) => Err(localize_agent_message(&error)),
                    Err(error) => Err(error.to_string()),
                };
                this.update(cx, |this, cx| {
                    this.settle_agents_chat(
                        generation,
                        index,
                        answer.map_err(|error| format!("{failed} {error}")),
                        cx,
                    )
                })
                .ok();
            })
            .detach();
            return;
        }
        let config_directory = crate::agents::mcp_config_directory();
        let cli_prompt = format!("{}\n\n{user_prompt}", agents::CHAT_ASK_SYSTEM);
        let action = agents::AgentAction::ask_chat(&profile.id);
        let (stop_sender, stop_receiver) = tokio::sync::oneshot::channel();
        self.agents_chat.stop = AgentsStopGuard(Some(AgentsStop::Cli(stop_sender)));
        let receiver = runtime::spawn(async move {
            run_cli_question(
                profile,
                action,
                cli_prompt,
                endpoint,
                config_directory,
                stop_receiver,
            )
            .await
        });
        cx.spawn(async move |this, cx| {
            let answer = match receiver.await {
                Ok(Ok(text)) => Ok(text),
                Ok(Err(error)) => Err(error),
                Err(error) => Err(error.to_string()),
            };
            this.update(cx, |this, cx| {
                this.settle_agents_chat(
                    generation,
                    index,
                    answer.map_err(|error| format!("{failed} {error}")),
                    cx,
                )
            })
            .ok();
        })
        .detach();
    }

    fn settle_agents_chat(
        &mut self,
        generation: u64,
        index: usize,
        answer: Result<String, String>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.agents_chat.generation {
            return;
        }
        let Some(turn) = self.agents_chat.turns.get_mut(index) else {
            return;
        };
        turn.answer = match answer {
            Ok(text) => AgentsAnswer::Ready(text),
            Err(error) => AgentsAnswer::Failed(error),
        };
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
            .is_some_and(|turn| matches!(turn.answer, AgentsAnswer::Waiting));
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
                    div()
                        .flex_none()
                        .px(px(PANE_PADDING))
                        .pb(px(PANE_PADDING))
                        .when(busy, |footer| footer.opacity(0.6))
                        .children(input_box()),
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
            AgentsAnswer::Waiting | AgentsAnswer::Failed(_) => None,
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

fn answer_view(index: usize, answer: &AgentsAnswer, working: &str, cx: &App) -> AnyElement {
    match answer {
        AgentsAnswer::Waiting => div()
            .text_size(px(13.))
            .text_color(theme::text_muted())
            .child(working.to_owned())
            .into_any_element(),
        AgentsAnswer::Failed(error) => div()
            .text_size(px(13.))
            .text_color(theme::red())
            .child(error.clone())
            .into_any_element(),
        AgentsAnswer::Ready(text) => {
            let spans = teams_core::html_to_spans(&teams_core::markdown_to_html(text));
            div()
                .w_full()
                .text_size(px(13.))
                .child(render_blocks(
                    &layout_card_blocks(&spans),
                    &format!("agents-chat-answer-{index}"),
                    false,
                    cx,
                ))
                .into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};
    use store::Store;

    use super::{AgentsAnswer, AgentsChatTurn, chat_history, input_placeholder, run_cli_question};
    use crate::app_state::{AppState, Mode};
    use crate::views::conversation::ConversationView;

    fn turn(question: &str, answer: AgentsAnswer) -> AgentsChatTurn {
        AgentsChatTurn {
            prompt: question.to_owned(),
            answer,
        }
    }

    #[test]
    fn history_keeps_only_completed_turns_in_order() {
        let turns = vec![
            turn("first", AgentsAnswer::Ready("one".to_owned())),
            turn("failed", AgentsAnswer::Failed("boom".to_owned())),
            turn("waiting", AgentsAnswer::Waiting),
            turn("second", AgentsAnswer::Ready("two".to_owned())),
        ];
        let history = chat_history(&turns);
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].question, "first");
        assert_eq!(history[0].answer, "one");
        assert_eq!(history[1].question, "second");
        assert_eq!(history[1].answer, "two");
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_question_runs_the_existing_invocation_and_returns_its_text() {
        let profile = agents::AgentProfile {
            id: "echo".to_owned(),
            name: "Echo".to_owned(),
            command: "sh -c 'cat'".to_owned(),
            output: agents::OutputFormat::Text,
            ..agents::AgentProfile::default()
        };
        let (_stop_sender, stop_receiver) = tokio::sync::oneshot::channel();
        let answer = app_base::runtime::handle()
            .block_on(run_cli_question(
                profile,
                agents::AgentAction::ask_chat("echo"),
                "hello from the panel".to_owned(),
                None,
                None,
                stop_receiver,
            ))
            .unwrap();
        assert_eq!(answer, "hello from the panel");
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
    fn the_header_swaps_to_agents_and_the_panel_toggles(cx: &mut TestAppContext) {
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

        // Picking another agent resets the chat and persists the choice.
        cx.update(|cx| {
            view.update(cx, |this, _| {
                this.agents_chat
                    .turns
                    .push(turn("earlier", AgentsAnswer::Ready("answer".to_owned())))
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
