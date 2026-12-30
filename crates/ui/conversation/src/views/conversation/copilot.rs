use app_ui_kit::spoken::{SpokenControl as _, read_news, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Selectable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::ConversationView;
use super::chat_header_actions::CHAT_HEADER_COPILOT_TAG;
use crate::active_locale::localized_input;
use crate::agents::message_context;
use crate::agents::provider_keys::with_api_key;
use crate::app_state::Selection;
use crate::i18n::{tr, tr_with};
use crate::render::{layout_card_blocks, render_blocks};
use crate::runtime;
use crate::theme;
use crate::views::scroll_edge::with_top_edge;
use crate::views::widgets::symbol;

pub const COPILOT_PANE_TAG: &str = "shell/islands/copilot";
const COPILOT_SCROLL_DIVIDER: &str = "shell/islands/copilot/divider-scroll";
const COPILOT_NAME: &str = "Copilot";
const GREETING: &str = "conversation.copilot.greeting";
const LOGO_ASSET: &str = "symbols/copilot_color.svg";
const LOCAL_ICON: &str = "smart_toy";
const LOGO_BUTTON: f32 = 18.;
const LOGO_TITLE: f32 = 20.;
const INPUT_MIN_HEIGHT: f32 = 72.;
const INPUT_RADIUS: f32 = 12.;
const CHIP_RADIUS: f32 = 8.;
const SUGGESTIONS: [&str; 3] = [
    "conversation.copilot.suggest_summary",
    "conversation.copilot.suggest_open",
    "conversation.copilot.suggest_decisions",
];
const PANE_WIDTH: f32 = 400.;
const ISLAND_RADIUS: f32 = 10.;
const PANE_PADDING: f32 = 16.;
const HEADER_HEIGHT: f32 = 48.;
const BUTTON_SIZE: f32 = 32.;
const BUBBLE_RADIUS: f32 = 8.;
const ASK_SYSTEM: &str = "You answer questions about a Teams chat. Use only the messages provided. Do not invent messages. Reply in plain text. Answer in the same language as the chat messages.";

#[derive(Default)]
pub(super) struct CopilotPane {
    open: bool,
    turns: Vec<CopilotTurn>,
    input: Option<Entity<InputState>>,
    scroll: ScrollHandle,
    generation: u64,
    _input_events: Option<Subscription>,
}

struct CopilotTurn {
    prompt: String,
    answer: CopilotAnswer,
}

enum CopilotAnswer {
    Waiting,
    Ready(String),
    Failed(String),
}

impl ConversationView {
    fn copilot_chat_id(&self) -> Option<String> {
        match &self.current.as_ref()?.selection {
            Selection::Chat(chat_id) => Some(chat_id.clone()),
            Selection::Channel(_) => None,
        }
    }

    pub(super) fn copilot_label(&self, cx: &App) -> String {
        let name = writer_display_name(cx);
        if self.copilot.open {
            tr_with("conversation.copilot.close", &[("name", name.as_str())])
        } else {
            tr_with("conversation.copilot.open", &[("name", name.as_str())])
        }
    }

    /// An open pane keeps its button, so an answer about the licence never takes a chat away.
    pub(super) fn copilot_offered(&self, cx: &App) -> bool {
        self.copilot_chat_id().is_some()
            && (self.copilot.open || crate::agents::writer_available(self.app.read(cx), cx))
    }

    pub(super) fn copilot_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.copilot_offered(cx) {
            return None;
        }
        let open = self.copilot.open;
        let local = crate::agents::local_writer(cx).is_some();
        let label = self.copilot_label(cx);
        Some(
            Button::new("copilot-toggle")
                .debug_selector(|| CHAT_HEADER_COPILOT_TAG.into())
                .child(identity_mark(local, LOGO_BUTTON, theme::text_muted()))
                .ghost()
                .size(px(BUTTON_SIZE))
                .rounded(px(8.))
                .when(open, |button| button.selected(true))
                .tooltip(label)
                .on_click(cx.listener(|this, _, window, cx| this.toggle_copilot(window, cx)))
                .into_any_element(),
        )
    }

    pub(super) fn toggle_copilot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.copilot.open = !self.copilot.open;
        if self.copilot.open && self.copilot.input.is_none() {
            let name = writer_display_name(cx);
            let placeholder = move || {
                tr_with(
                    "conversation.copilot.message_to",
                    &[("name", name.as_str())],
                )
            };
            let input = localized_input(placeholder, window, cx);
            let subscription = cx.subscribe_in(
                &input,
                window,
                |this, input, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        let prompt = input.read(cx).value().trim().to_owned();
                        if !prompt.is_empty() {
                            input.update(cx, |input, cx| input.set_value("", window, cx));
                            this.ask_copilot(prompt, cx);
                        }
                    }
                },
            );
            self.copilot.input = Some(input);
            self.copilot._input_events = Some(subscription);
        }
        if self.copilot.open {
            self.channel_details_open = false;
            self.close_thread_pane(None, cx);
            self.find_panel = None;
            self.find_subscription = None;
            if let Some(input) = &self.copilot.input {
                input.update(cx, |input, cx| input.focus(window, cx));
            }
        }
        cx.notify();
    }

    pub(super) fn copilot_open(&self) -> bool {
        self.copilot.open
    }

    pub(super) fn close_copilot(&mut self) {
        self.copilot.open = false;
    }

    pub(super) fn reset_copilot(&mut self) {
        let input = self.copilot.input.take();
        let events = self.copilot._input_events.take();
        self.copilot = CopilotPane {
            input,
            generation: self.copilot.generation + 1,
            _input_events: events,
            ..CopilotPane::default()
        };
    }

    fn ask_copilot(&mut self, prompt: String, cx: &mut Context<Self>) {
        let Some(chat_id) = self.copilot_chat_id() else {
            return;
        };
        let index = self.copilot.turns.len();
        let generation = self.copilot.generation;
        self.copilot.turns.push(CopilotTurn {
            prompt: prompt.clone(),
            answer: CopilotAnswer::Waiting,
        });
        self.copilot.scroll.scroll_to_bottom();
        cx.notify();
        let failed = failed_answer(&writer_display_name(cx));
        if let Some(profile) = crate::agents::local_writer(cx) {
            let state = self.app.read(cx);
            if teams_core::copy_blocked(&state.store, &chat_id) {
                let refusal = Err(tr("message_menu.copy_blocked"));
                self.settle_copilot(generation, index, refusal, cx);
                return;
            }
            let chat = message_context::chat_title(state, &chat_id);
            let thread = message_context::recent_thread(state, &chat_id);
            let user = message_context::ask_prompt(&chat, &thread, &prompt);
            let receiver = runtime::spawn(async move {
                let profile = with_api_key(profile).await?;
                agents::complete_text(&profile, ASK_SYSTEM, &user).await
            });
            cx.spawn(async move |this, cx| {
                let answer = match receiver.await {
                    Ok(Ok(text)) => Ok(text),
                    Ok(Err(error)) => Err(error),
                    Err(error) => Err(error.to_string()),
                };
                this.update(cx, |this, cx| {
                    this.settle_copilot(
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
        let Some(engine) = self.app.read(cx).engine.clone() else {
            self.settle_copilot(
                generation,
                index,
                Err(unavailable_message(&writer_display_name(cx))),
                cx,
            );
            return;
        };
        let receiver = runtime::spawn(async move { engine.ask_copilot(&chat_id, &prompt).await });
        cx.spawn(async move |this, cx| {
            let answer = match receiver.await {
                Ok(Ok(text)) => Ok(text),
                Ok(Err(error)) => Err(format!(
                    "{failed} {}",
                    error
                        .to_string()
                        .split(" (https://")
                        .next()
                        .unwrap_or_default()
                )),
                Err(error) => Err(format!("{failed} {error}")),
            };
            this.update(cx, |this, cx| {
                this.settle_copilot(generation, index, answer, cx)
            })
            .ok();
        })
        .detach();
    }

    fn settle_copilot(
        &mut self,
        generation: u64,
        index: usize,
        answer: Result<String, String>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.copilot.generation {
            return;
        }
        let Some(turn) = self.copilot.turns.get_mut(index) else {
            return;
        };
        turn.answer = match answer {
            Ok(text) => CopilotAnswer::Ready(text),
            Err(error) => CopilotAnswer::Failed(error),
        };
        let words = spoken_answer(&turn.answer);
        self.copilot.scroll.scroll_to_bottom();
        if self.copilot.open {
            self.say(words, cx);
        }
        cx.notify();
    }

    pub(super) fn render_copilot(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.copilot.open {
            return None;
        }
        self.copilot_chat_id()?;
        let local = crate::agents::local_writer(cx).is_some();
        let name = writer_display_name(cx);
        let busy = self
            .copilot
            .turns
            .last()
            .is_some_and(|turn| matches!(turn.answer, CopilotAnswer::Waiting));
        let input_box = self.copilot.input.as_ref().map(|input| {
            div()
                .w_full()
                .min_h(px(INPUT_MIN_HEIGHT))
                .px(px(12.))
                .py(px(10.))
                .rounded(px(INPUT_RADIUS))
                .bg(theme::surface_raised())
                .child(Input::new(input).appearance(false).bordered(false))
        });
        let working = working_message(&name);
        let content = if self.copilot.turns.is_empty() {
            let suggestions =
                v_flex()
                    .w_full()
                    .gap(px(8.))
                    .children(SUGGESTIONS.iter().enumerate().map(|(index, prompt)| {
                        div()
                            .id(("copilot-suggestion", index))
                            .w_full()
                            .px(px(12.))
                            .py(px(10.))
                            .rounded(px(CHIP_RADIUS))
                            .bg(theme::surface_raised())
                            .text_size(theme::text_small())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .cursor_pointer()
                            .hover(|chip| chip.bg(theme::row_hover()))
                            .child(tr(prompt))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.ask_copilot(tr(prompt), cx)),
                            )
                    }));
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
                .children(input_box)
                .child(suggestions)
                .into_any_element()
        } else {
            let mut body = v_flex()
                .w_full()
                .px(px(PANE_PADDING))
                .pb(px(PANE_PADDING))
                .gap(px(12.));
            for (index, turn) in self.copilot.turns.iter().enumerate() {
                body = body.child(prompt_bubble(&turn.prompt)).child(answer_view(
                    index,
                    &turn.answer,
                    &working,
                    self.new_messages.read_aloud,
                    cx,
                ));
            }
            v_flex()
                .flex_1()
                .min_h_0()
                .child(with_top_edge(
                    div()
                        .id("copilot-body")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .track_scroll(&self.copilot.scroll)
                        .child(body),
                    &self.copilot.scroll,
                    COPILOT_SCROLL_DIVIDER,
                ))
                .child(
                    div()
                        .flex_none()
                        .px(px(PANE_PADDING))
                        .pb(px(PANE_PADDING))
                        .when(busy, |footer| footer.opacity(0.6))
                        .children(input_box),
                )
                .into_any_element()
        };
        Some(
            h_flex()
                .h_full()
                .flex_none()
                .child(
                    v_flex()
                        .debug_selector(|| COPILOT_PANE_TAG.into())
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
                                        .child(identity_mark(local, LOGO_TITLE, theme::text()))
                                        .child(
                                            div()
                                                .text_size(px(15.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme::text())
                                                .child(name),
                                        ),
                                )
                                .child(
                                    Button::new("copilot-close")
                                        .icon(IconName::X)
                                        .ghost()
                                        .size(px(BUTTON_SIZE))
                                        .rounded(px(8.))
                                        .tooltip(tr_with(
                                            "conversation.copilot.close",
                                            &[("name", writer_display_name(cx).as_str())],
                                        ))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.copilot.open = false;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(content),
                )
                .into_any_element(),
        )
    }
}

fn writer_display_name(cx: &App) -> String {
    crate::agents::local_writer(cx)
        .map(|profile| profile.name)
        .unwrap_or_else(|| COPILOT_NAME.to_owned())
}

fn working_message(name: &str) -> String {
    tr_with("conversation.copilot.reading", &[("name", name)])
}

fn failed_answer(name: &str) -> String {
    tr_with("conversation.copilot.failed", &[("name", name)])
}

fn unavailable_message(name: &str) -> String {
    tr_with("conversation.copilot.unavailable", &[("name", name)])
}

fn identity_mark(local: bool, size: f32, color: Hsla) -> AnyElement {
    if local {
        symbol(LOCAL_ICON, size, color).into_any_element()
    } else {
        img(LOGO_ASSET)
            .size(px(size))
            .flex_none()
            .into_any_element()
    }
}

fn prompt_bubble(prompt: &str) -> Div {
    h_flex().w_full().justify_end().child(
        div()
            .max_w(px(PANE_WIDTH * 0.8))
            .px(px(10.))
            .py(px(6.))
            .rounded(px(BUBBLE_RADIUS))
            .bg(theme::row_hover())
            .text_size(theme::text_label())
            .text_color(theme::text())
            .child(prompt.to_owned()),
    )
}

fn spoken_answer(answer: &CopilotAnswer) -> String {
    match answer {
        CopilotAnswer::Waiting => String::new(),
        CopilotAnswer::Failed(error) => error.clone(),
        CopilotAnswer::Ready(text) => teams_core::Draft::from_markdown(text).plain_text(),
    }
}

fn answer_view(
    index: usize,
    answer: &CopilotAnswer,
    working: &str,
    read_aloud: bool,
    cx: &App,
) -> AnyElement {
    match answer {
        CopilotAnswer::Waiting => read_news(("copilot-working", index), working.to_owned())
            .text_size(theme::text_label())
            .text_color(theme::text_muted())
            .into_any_element(),
        CopilotAnswer::Failed(error) => read_text(("copilot-problem", index), error.clone())
            .text_size(theme::text_label())
            .text_color(theme::red())
            .into_any_element(),
        CopilotAnswer::Ready(text) => {
            let spans = teams_core::html_to_spans(&teams_core::markdown_to_html(text));
            div()
                .id(("copilot-answer", index))
                .when(read_aloud, |view| view.text_reading(spoken_answer(answer)))
                .w_full()
                .text_size(theme::text_label())
                .child(render_blocks(
                    &layout_card_blocks(&spans),
                    &format!("copilot-answer-{index}"),
                    false,
                    cx,
                ))
                .into_any_element()
        }
    }
}
