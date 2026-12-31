use std::cmp::Reverse;
use std::collections::VecDeque;
use std::ops::Range;

use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::component::fluent::{
    MENU_ITEM_GAP, MENU_ITEM_HEIGHT, MENU_ITEM_PADDING_X, MENU_LIST_PADDING,
};
use gpui_kit::component::input::{Input, InputContent, InputEvent, InputState};
use gpui_kit::component::tooltip::PopupTriggerTooltip as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{
    ComposeAction, ComposeAdjustment, Draft, MentionInput, OBJECT_MARK, TABLE_MARK, html_to_spans,
};

use super::{COMPOSER_BUTTON_SIZE, COMPOSER_ICON_SIZE, Composer};
use crate::active_locale::localized_input;
use crate::agents::draft_action;
use crate::i18n::{tr, tr_with};
use crate::runtime;
use crate::theme::{self, ElevatedSurface as _};
use crate::views::widgets::symbol;
use app_ui_kit::spinner::spinner;

pub const REWRITE_BUTTON_TAG: &str = "composer/actions/copilot";
pub const REWRITE_PANEL_TAG: &str = "composer/copilot";
pub const REWRITE_CLOSE_TAG: &str = "composer-copilot-close";
pub const REWRITE_STOP_TAG: &str = "composer-copilot-stop";
pub const REWRITE_UNDO_TAG: &str = "composer-copilot-undo";
pub const REWRITE_REDO_TAG: &str = "composer-copilot-redo";
pub const ADJUST_MENU_TAG: &str = "composer-copilot-adjust-menu";
pub const ADJUST_CHIP_TAG: &str = "composer-copilot-adjust";
const BUTTON_LABEL: &str = "composer.rewrite.button";
const REWRITE_SYSTEM: &str = "You rewrite a Teams chat draft. Reply with only the new message text. Keep the meaning. Do not add a preamble. Write in the same language as the draft.";
const ADJUST_LABEL: &str = "composer.rewrite.adjust";
const ROW_RADIUS: f32 = 8.;
const TOOL_SIZE: f32 = 28.;
const TOOL_ICON: f32 = 16.;
/// Concise and Longer come first in `ComposeAdjustment::ALL`.
const LENGTH_ADJUSTMENTS: usize = 2;
const CUSTOM_PLACEHOLDER: &str = "composer.rewrite.custom_placeholder";
const DISCLAIMER: &str = "composer.rewrite.disclaimer";
pub(super) const COPILOT_NAME: &str = "Copilot";
const BUTTON_ICON: &str = "auto_fix_high";
const PANEL_WIDTH: f32 = 600.;
const ADJUST_MENU_WIDTH: f32 = 200.;
const BUTTON_MIN_COMPOSER_WIDTH: f32 = 320.;
const UNLICENSED_ANSWER: &str = "Unauthorized";
const DEMO_REPLY: &str = "Thanks, I will take a look.";
const DEMO_DELAY: std::time::Duration = std::time::Duration::from_millis(700);

#[derive(Default)]
pub(super) struct RewritePanel {
    pub(super) open: bool,
    pub(super) adjust_menu: bool,
    /// The text Copilot is working on.
    asked: Option<Version>,
    failure: Option<String>,
    /// Who answers the last request.
    writer: String,
    /// The drafts before and after each answer, for undo and redo.
    versions: Vec<Version>,
    shown: usize,
    generation: u64,
    custom_input: Option<Entity<InputState>>,
    custom_events: Option<Subscription>,
}

/// One request: the tools of the panel and the agent actions both build one.
struct RewriteJob {
    /// The chat profile that answers. `None` is Teams Copilot, or the demo answer.
    writer: Option<agents::AgentProfile>,
    system: &'static str,
    instruction: String,
    /// What Teams Copilot does with the draft. `None` asks it `instruction` about the chat, which
    /// also works without a draft.
    rewrite: Option<ComposeAction>,
}

#[derive(Clone)]
struct Version {
    draft: Draft,
    mentions: Vec<MentionInput>,
}

impl RewritePanel {
    pub(super) fn input_focused(&self, window: &Window, cx: &App) -> bool {
        self.custom_input
            .as_ref()
            .is_some_and(|input| input.read(cx).focus_handle(cx).is_focused(window))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Rewrite,
    Proofread,
}

impl Composer {
    pub(super) fn rewrite_available(&self, cx: &App) -> bool {
        let state = self.app.read(cx);
        let can_answer = state.mode.demo || state.engine.is_some() || local_writer(cx).is_some();
        (self.editing.as_ref()).is_none_or(|edit| edit.scheduled.is_none())
            && can_answer
            // An open panel keeps its button while it says why Copilot does not answer.
            && (self.rewrite.open || crate::agents::writer_available(state, cx))
            && self
                .conversation_id
                .as_deref()
                .is_some_and(|conversation_id| {
                    state
                        .sidebar
                        .chats
                        .iter()
                        .any(|chat| chat.id == conversation_id)
                })
    }

    pub(super) fn rewrite_button_fits(&self) -> bool {
        self.composer_bounds
            .get()
            .is_none_or(|bounds| f32::from(bounds.size.width) >= BUTTON_MIN_COMPOSER_WIDTH)
    }

    pub(super) fn render_rewrite_button(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if !self.rewrite_button_fits() || !self.rewrite_available(cx) {
            return None;
        }
        let open = self.rewrite.open;
        let writer = local_writer(cx);
        let tooltip = writer
            .as_ref()
            .map(|profile| tr_with("composer.rewrite.with", &[("name", profile.name.as_str())]))
            .unwrap_or_else(|| tr(BUTTON_LABEL).to_owned());
        Some(
            div()
                .id("composer-copilot")
                .button_named(tooltip.clone())
                .aria_expands_on_click(open)
                .debug_selector(|| REWRITE_BUTTON_TAG.into())
                .size(px(COMPOSER_BUTTON_SIZE))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .cursor_pointer()
                .when(open, |button| button.bg(theme::popup_hover()))
                .hover(|button| button.bg(theme::popup_hover()))
                .popup_trigger_tooltip_text(open, tooltip)
                .child(symbol(
                    BUTTON_ICON,
                    COMPOSER_ICON_SIZE,
                    if open {
                        theme::accent_text()
                    } else {
                        theme::text_muted()
                    },
                ))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|this, _, window, cx| this.open_rewrite(window, cx))),
        )
    }

    pub(super) fn open_rewrite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_rewrite();
        let input = localized_input(|| tr(CUSTOM_PLACEHOLDER), window, cx);
        self.rewrite.custom_events = Some(cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => this.submit_prompt(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            },
        ));
        input.update(cx, |input, cx| input.focus(window, cx));
        self.rewrite.custom_input = Some(input);
        self.rewrite.open = true;
        cx.notify();
    }

    pub(super) fn close_rewrite(&mut self) -> bool {
        let was_open = self.rewrite.open;
        self.rewrite = RewritePanel {
            generation: self.rewrite.generation + 1,
            ..RewritePanel::default()
        };
        was_open
    }

    /// Another draft comes into the box: the versions of the one before must not come back.
    pub(super) fn leave_rewrite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = (self.rewrite.custom_input.as_ref())
            .is_some_and(|input| input.focus_handle(cx).is_focused(window));
        if self.close_rewrite() && focused {
            self.focus(window, cx);
        }
    }

    fn submit_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.rewrite.custom_input.clone() else {
            return;
        };
        let prompt = input.read(cx).value().trim().to_owned();
        if prompt.is_empty() || self.rewrite.asked.is_some() {
            return;
        }
        input.update(cx, |input, cx| input.set_value("", window, cx));
        self.request_rewrite(ComposeAction::Custom(prompt), window, cx);
    }

    fn version(&self, cx: &App) -> Version {
        Version {
            draft: self.current_draft(cx),
            mentions: self.compose(cx).mentions,
        }
    }

    fn request_rewrite(
        &mut self,
        action: ComposeAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let plain = self.current_draft(cx).plain_text();
        let job = RewriteJob {
            writer: local_writer(cx),
            system: REWRITE_SYSTEM,
            instruction: rewrite_instruction(&action, &plain),
            rewrite: Some(action),
        };
        self.start_rewrite(job, window, cx);
    }

    /// Runs an agent action on the newest message of the chat, with the draft as notes. The answer
    /// comes into the message box like any other of the panel.
    pub(super) fn request_agent_action(
        &mut self,
        action_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(chat_id), Some(runs)) =
            (self.conversation_id.clone(), crate::agents::runs_handle(cx))
        else {
            return;
        };
        let settings = runs.read(cx).settings().clone();
        let mut actions = settings.actions.iter();
        let Some(action) = actions.find(|action| action.id == action_id) else {
            return;
        };
        if !self.rewrite.open {
            self.open_rewrite(window, cx);
        }
        let draft = self.current_draft(cx).plain_text();
        let state = self.app.read(cx);
        let job = agent_job(
            &settings,
            action,
            &crate::agents::message_context::chat_title(state, &chat_id),
            &chat_id,
            &draft,
            crate::agents::message_context::answered_thread(
                state,
                &chat_id,
                self.draft_thread.as_deref(),
            ),
        );
        let refusal = match job {
            None => "composer.rewrite.no_message",
            // Teams Copilot reads the chat with its own rights.
            Some(job)
                if job.writer.is_some() && teams_core::copy_blocked(&state.store, &chat_id) =>
            {
                "message_menu.copy_blocked"
            }
            Some(job) => return self.start_rewrite(job, window, cx),
        };
        self.rewrite.generation += 1;
        self.rewrite.asked = None;
        self.rewrite.failure = Some(tr(refusal));
        cx.notify();
    }

    fn start_rewrite(&mut self, job: RewriteJob, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat_id) = self.conversation_id.clone() else {
            return;
        };
        let RewriteJob {
            writer: profile,
            system,
            instruction,
            rewrite,
        } = job;
        self.rewrite.adjust_menu = false;
        self.rewrite.generation += 1;
        self.rewrite.asked = None;
        let generation = self.rewrite.generation;
        let asked = self.version(cx);
        let writer = profile
            .as_ref()
            .map_or_else(|| COPILOT_NAME.to_owned(), |profile| profile.name.clone());
        let failed = failed_rewrite(&writer);
        self.rewrite.writer = writer.clone();
        self.rewrite.failure = if rewrite.is_some() && asked.draft.is_blank() {
            Some(empty_draft_message(&writer))
        } else if asked.draft.text().contains([OBJECT_MARK, TABLE_MARK]) {
            Some(text_only_message(&writer))
        } else {
            None
        };
        cx.notify();
        if self.rewrite.failure.is_some() {
            return;
        }
        let user_html = asked.draft.to_html();
        let plain = asked.draft.plain_text();
        self.rewrite.asked = Some(asked);
        let demo = self.app.read(cx).mode.demo;
        let engine = self.app.read(cx).engine.clone();
        if !demo && let Some(profile) = profile {
            let receiver = runtime::spawn(async move {
                let profile = crate::agents::provider_keys::with_api_key(profile).await?;
                agents::complete_text(&profile, system, &instruction).await
            });
            cx.spawn_in(window, async move |this, cx| {
                let answer = match receiver.await {
                    Ok(Ok(text)) => Ok(Draft::from_markdown(&text)),
                    Ok(Err(error)) => Err(format!("{failed} {error}")),
                    Err(error) => Err(format!("{failed} {error}")),
                };
                this.update_in(cx, |this, window, cx| {
                    this.take_answer(generation, answer, window, cx)
                })
                .ok();
            })
            .detach();
            return;
        }
        let receiver = (!demo).then_some(engine).flatten().map(|engine| {
            runtime::spawn(async move {
                match rewrite {
                    Some(action) => engine
                        .rewrite_draft(&chat_id, &user_html, action)
                        .await
                        .map(|html| Draft::from_spans(&html_to_spans(&html)).trimmed()),
                    None => engine
                        .ask_copilot(&chat_id, &instruction)
                        .await
                        .map(|text| Draft::from_markdown(&text)),
                }
            })
        });
        let demo_answer = match plain.trim() {
            "" => DEMO_REPLY.to_owned(),
            draft => demo_rewrite(draft),
        };
        cx.spawn_in(window, async move |this, cx| {
            let mut refused = false;
            let answer = match receiver {
                None => {
                    cx.background_executor().timer(DEMO_DELAY).await;
                    Ok(Draft::from_markdown(&demo_answer))
                }
                Some(receiver) => match receiver.await {
                    Ok(Ok(draft)) => Ok(draft),
                    Ok(Err(error)) => {
                        // An account without a Copilot license gets this answer every time.
                        refused = error.to_string().ends_with(UNLICENSED_ANSWER);
                        Err(format!(
                            "{failed} {error} {}",
                            tr("composer.rewrite.switch_hint")
                        ))
                    }
                    Err(error) => Err(format!(
                        "{failed} {error} {}",
                        tr("composer.rewrite.switch_hint")
                    )),
                },
            };
            this.update_in(cx, |this, window, cx| {
                if refused {
                    this.app.update(cx, |state, cx| state.refuse_copilot(cx));
                }
                this.take_answer(generation, answer, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Puts the answer into the message box, as Teams does. A text that changed meanwhile stays.
    fn take_answer(
        &mut self,
        generation: u64,
        answer: Result<Draft, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.rewrite.generation != generation {
            return;
        }
        let Some(asked) = self.rewrite.asked.take() else {
            return;
        };
        cx.notify();
        let draft = match answer {
            Ok(draft) => draft,
            Err(reason) => {
                self.rewrite.failure = Some(reason);
                return;
            }
        };
        if draft.is_blank() || self.current_draft(cx).text() != asked.draft.text() {
            return;
        }
        let mentions = mentions_in(&draft, asked.mentions.clone());
        let panel = &mut self.rewrite;
        panel.versions.truncate(panel.shown);
        panel.versions.extend([asked, Version { draft, mentions }]);
        self.show_version(self.rewrite.versions.len() - 1, window, cx);
    }

    fn show_version(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Version { draft, mentions }) = self.rewrite.versions.get(index).cloned() else {
            return;
        };
        self.rewrite.shown = index;
        self.mention_inputs.clear();
        let content = self.with_mention_tokens(
            InputContent::new(draft.text().to_owned()),
            &draft,
            &mentions,
        );
        let panel = std::mem::take(&mut self.rewrite);
        self.load_draft(draft, content, window, cx);
        self.rewrite = panel;
        self.schedule_draft_save(cx);
        cx.notify();
    }

    /// What was typed into the version on the screen stays part of it.
    fn step_version(&mut self, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        let edited = self.version(cx);
        let shown = self.rewrite.shown;
        if let Some(version) = self.rewrite.versions.get_mut(shown) {
            *version = edited;
        }
        self.show_version(to, window, cx);
    }

    /// The row below the draft, with the state of the answer above it.
    pub(super) fn render_rewrite_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.rewrite.open || !self.rewrite_available(cx) {
            return None;
        }
        let input = self.rewrite.custom_input.as_ref()?;
        let busy = self.rewrite.asked.is_some();
        let blank = input.read(cx).value().trim().is_empty();
        let submit = Self::tool(
            "composer-copilot-submit",
            "arrow_upward",
            tr("common.send"),
            busy || blank,
        )
        .when(!busy && !blank, |button| {
            button.on_click(cx.listener(|this, _, window, cx| this.submit_prompt(window, cx)))
        });
        let close = Self::tool(REWRITE_CLOSE_TAG, "close", tr("common.close"), false).on_click(
            cx.listener(|this, _, window, cx| {
                this.close_rewrite();
                this.focus(window, cx);
                cx.notify();
            }),
        );
        let row = h_flex()
            .w_full()
            .min_w_0()
            .pr(px(4.))
            .py(px(2.))
            .gap(px(2.))
            .items_center()
            .rounded(px(ROW_RADIUS))
            .bg(theme::surface())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(input).appearance(false).bordered(false)),
            )
            .child(self.choice_tool(Choice::Rewrite, busy, cx))
            .child(self.choice_tool(Choice::Proofread, busy, cx))
            .child(
                div()
                    .relative()
                    .child(self.adjust_tool(busy, cx))
                    .children(self.render_adjust_menu(cx)),
            )
            .child(submit)
            .child(close);
        Some(
            v_flex()
                .id(REWRITE_PANEL_TAG)
                .debug_selector(|| REWRITE_PANEL_TAG.into())
                .flex_1()
                .min_w_0()
                .gap(px(6.))
                .children(self.render_rewrite_state(cx))
                .child(row)
                .into_any_element(),
        )
    }

    fn tool(id: &'static str, icon: &'static str, label: String, disabled: bool) -> Stateful<Div> {
        Self::menu_tool(id, icon, label, disabled, false)
    }

    fn menu_tool(
        id: &'static str,
        icon: &'static str,
        label: String,
        disabled: bool,
        open: bool,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .debug_selector(move || id.into())
            .button_named(label.clone())
            .aria_disabled(disabled)
            .size(px(TOOL_SIZE))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .popup_trigger_tooltip_text(open, label)
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .child(symbol(icon, TOOL_ICON, theme::text_soft()))
            .when(disabled, |tool| tool.opacity(0.4))
            .when(!disabled, |tool| {
                tool.cursor_pointer()
                    .hover(|tool| tool.bg(theme::popup_hover()))
            })
    }

    fn choice_tool(&self, choice: Choice, busy: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let (id, icon, label, action) = match choice {
            Choice::Rewrite => (
                "composer-copilot-rewrite",
                "edit",
                tr("composer.rewrite.rewrite"),
                ComposeAction::Rewrite,
            ),
            Choice::Proofread => (
                "composer-copilot-proofread",
                "description",
                tr("composer.rewrite.proofread"),
                ComposeAction::Proofread,
            ),
        };
        Self::tool(id, icon, label, busy).when(!busy, |tool| {
            tool.on_click(cx.listener(move |this, _, window, cx| {
                this.request_rewrite(action.clone(), window, cx)
            }))
        })
    }

    fn adjust_tool(&self, busy: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let open = self.rewrite.adjust_menu;
        Self::menu_tool(ADJUST_CHIP_TAG, "tune", tr(ADJUST_LABEL), busy, open)
            .aria_expands_on_click(open)
            .when(!busy, |tool| {
                tool.on_click(cx.listener(|this, _, _, cx| {
                    this.rewrite.adjust_menu =
                        !(this.rewrite.adjust_menu || this.menus_at_press.adjust);
                    cx.notify();
                }))
            })
    }

    fn render_adjust_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.rewrite.adjust_menu {
            return None;
        }
        let item = |id: &'static str, label: String| {
            div()
                .id(id)
                .role(Role::MenuItem)
                .aria_label(label.clone())
                .w_full()
                .h(MENU_ITEM_HEIGHT)
                .px(MENU_ITEM_PADDING_X)
                .flex()
                .items_center()
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|row| row.bg(theme::popup_hover()))
                .text_size(theme::text_label())
                .text_color(theme::text())
                .child(label)
        };
        let heading = |label: &str| {
            div()
                .h(MENU_ITEM_HEIGHT)
                .px(MENU_ITEM_PADDING_X)
                .flex()
                .items_center()
                .text_size(theme::text_small())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_soft())
                .child(tr(label))
        };
        let mut choices = |adjustments: &[ComposeAdjustment]| {
            adjustments
                .iter()
                .map(|&adjustment| {
                    item(adjustment.label(), adjustment_label(adjustment)).on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.request_rewrite(ComposeAction::Adjust(adjustment), window, cx)
                        },
                    ))
                })
                .collect::<Vec<_>>()
        };
        let (length, tone) = ComposeAdjustment::ALL.split_at(LENGTH_ADJUSTMENTS);
        let (length, tone) = (choices(length), choices(tone));
        let menu = v_flex()
            .id(ADJUST_MENU_TAG)
            .debug_selector(|| ADJUST_MENU_TAG.into())
            .w(px(ADJUST_MENU_WIDTH))
            .p(MENU_LIST_PADDING)
            .gap(MENU_ITEM_GAP)
            .rounded(px(10.))
            .flyout_surface()
            .occlude()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.rewrite.adjust_menu = false;
                cx.notify();
            }))
            .child(heading("composer.rewrite.adjust_length"))
            .children(length)
            .child(div().h(px(1.)).w_full().bg(theme::border()))
            .child(heading("composer.rewrite.adjust_tone"))
            .children(tone);
        Some(above_the_chip(menu))
    }

    fn render_rewrite_state(&self, cx: &mut Context<Self>) -> Option<Div> {
        let panel = &self.rewrite;
        let line = h_flex().w_full().min_w_0().gap(px(4.)).items_center();
        let text = |text: String| {
            div()
                .min_w_0()
                .text_size(theme::text_small())
                .text_color(theme::text_soft())
                .child(text)
        };
        if panel.asked.is_some() {
            return Some(
                line.child(spinner(TOOL_ICON))
                    .child(text(working_message(&panel.writer)))
                    .child(
                        Self::tool(REWRITE_STOP_TAG, "stop_circle", tr("common.stop"), false)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.rewrite.generation += 1;
                                this.rewrite.asked = None;
                                cx.notify();
                            })),
                    ),
            );
        }
        if let Some(reason) = &panel.failure {
            return Some(line.child(text(reason.clone())));
        }
        if panel.versions.is_empty() {
            return None;
        }
        let undo = panel.shown.checked_sub(1);
        let redo = Some(panel.shown + 1).filter(|next| *next < panel.versions.len());
        let step = |id, icon, label: &str, to: Option<usize>, cx: &mut Context<Self>| {
            Self::tool(id, icon, tr(label), to.is_none()).when_some(to, |tool, to| {
                tool.on_click(
                    cx.listener(move |this, _, window, cx| this.step_version(to, window, cx)),
                )
            })
        };
        Some(
            line.child(
                text(tr("composer.rewrite.ai_generated"))
                    .id("composer-copilot-generated")
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(4.))
                    .bg(theme::surface())
                    .popup_trigger_tooltip_text(false, tr(DISCLAIMER)),
            )
            .child(step(REWRITE_UNDO_TAG, "undo", "app_menu.undo", undo, cx))
            .child(step(REWRITE_REDO_TAG, "redo", "app_menu.redo", redo, cx)),
        )
    }
}

/// Starts at the left edge of its chip, or further left where the window ends.
fn above_the_chip(menu: Stateful<Div>) -> AnyElement {
    let menu = anchored()
        .anchor(Anchor::BottomLeft)
        .offset(point(px(0.), -px(4.)))
        .snap_to_window_with_margin(px(8.))
        .child(menu);
    div()
        .absolute()
        .top_0()
        .left_0()
        .child(deferred(menu).with_priority(2))
        .into_any_element()
}

/// A mention for each "@Name" of `mentions` in a rewritten text, in the order of that text.
fn mentions_in(rewritten: &Draft, mentions: Vec<MentionInput>) -> Vec<MentionInput> {
    let mut known: VecDeque<_> = mentions
        .into_iter()
        .map(MentionInput::without_occurrence)
        .collect();
    let mut found = Vec::new();
    let mut cursor = 0;
    while let Some((index, range)) = next_mention(rewritten, &known, cursor) {
        cursor = range.end;
        // Two people with the same name take turns.
        if let Some(mention) = known.remove(index) {
            known.push_back(mention.clone());
            found.push(mention);
        }
    }
    found
}

/// Of "@Ann" and "@Ann Lee" at the same place, the longer one is meant.
fn next_mention(
    draft: &Draft,
    mentions: &VecDeque<MentionInput>,
    cursor: usize,
) -> Option<(usize, Range<usize>)> {
    mentions
        .iter()
        .enumerate()
        .filter_map(|(index, mention)| Some((index, mention.draft_range(draft, cursor)?)))
        .min_by_key(|(_, range)| (range.start, Reverse(range.end)))
}

fn local_writer(cx: &App) -> Option<agents::AgentProfile> {
    crate::agents::local_writer(cx)
}

/// `None` when the chat has no message.
fn agent_job(
    settings: &agents::AgentSettings,
    action: &agents::AgentAction,
    chat: &str,
    conversation_id: &str,
    draft: &str,
    thread: Vec<agents::ThreadMessage>,
) -> Option<RewriteJob> {
    let prompt = draft_action::draft_prompt(action, chat, conversation_id, draft, thread)?;
    Some(RewriteJob {
        writer: draft_action::draft_writer(settings, action).cloned(),
        system: draft_action::DRAFT_SYSTEM,
        instruction: prompt,
        rewrite: None,
    })
}

fn working_message(name: &str) -> String {
    tr_with("composer.rewrite.writing", &[("name", name)])
}

fn adjustment_label(adjustment: ComposeAdjustment) -> String {
    tr(match adjustment {
        ComposeAdjustment::Concise => "composer.rewrite.adjust_concise",
        ComposeAdjustment::Longer => "composer.rewrite.adjust_longer",
        ComposeAdjustment::Casual => "composer.rewrite.adjust_casual",
        ComposeAdjustment::Professional => "composer.rewrite.adjust_professional",
        ComposeAdjustment::Confident => "composer.rewrite.adjust_confident",
        ComposeAdjustment::Enthusiastic => "composer.rewrite.adjust_enthusiastic",
    })
}

fn failed_rewrite(name: &str) -> String {
    tr_with("composer.rewrite.failed", &[("name", name)])
}

fn empty_draft_message(name: &str) -> String {
    tr_with("composer.rewrite.empty", &[("name", name)])
}

fn text_only_message(name: &str) -> String {
    tr_with("composer.rewrite.text_only", &[("name", name)])
}

fn rewrite_instruction(action: &ComposeAction, draft: &str) -> String {
    let ask = match action {
        ComposeAction::Rewrite => "Rewrite it so it is clearer.",
        ComposeAction::Proofread => "Proofread it. Fix spelling and grammar.",
        ComposeAction::Adjust(adjustment) => match adjustment {
            ComposeAdjustment::Concise => "Make it shorter.",
            ComposeAdjustment::Longer => "Make it a bit longer.",
            ComposeAdjustment::Casual => "Make it more casual.",
            ComposeAdjustment::Professional => "Make it more professional.",
            ComposeAdjustment::Confident => "Make it more confident.",
            ComposeAdjustment::Enthusiastic => "Make it more enthusiastic.",
        },
        ComposeAction::Custom(prompt) => prompt.as_str(),
    };
    format!("{ask}\n\n{draft}")
}

fn demo_rewrite(text: &str) -> String {
    let trimmed = text.trim().trim_end_matches(['.', '!', '?']);
    let mut characters = trimmed.chars();
    let capitalized: String = characters
        .next()
        .map(|first| first.to_uppercase().chain(characters).collect())
        .unwrap_or_default();
    format!("{capitalized}.")
}

#[cfg(test)]
impl Composer {
    pub(super) fn ask_about_the_draft(&mut self, cx: &mut Context<Self>) {
        self.rewrite.asked = Some(self.version(cx));
    }

    pub(super) fn answer_arrives(
        &mut self,
        answer: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = Ok(Draft::from_markdown(answer));
        self.take_answer(self.rewrite.generation, answer, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use agents::{AgentAction, AgentBackend, AgentProfile, AgentSettings, ThreadMessage};

    use super::{agent_job, demo_rewrite};
    use crate::agents::draft_action::{DRAFT_SYSTEM, REPLY_RULE};

    fn settings() -> AgentSettings {
        AgentSettings {
            agents: vec![AgentProfile {
                id: "helper".to_owned(),
                name: "Helper".to_owned(),
                backend: AgentBackend::Anthropic {
                    model: "model".to_owned(),
                    api_key: String::new(),
                },
                ..AgentProfile::default()
            }],
            ..AgentSettings::default()
        }
    }

    fn action(agent_id: &str) -> AgentAction {
        AgentAction {
            id: "act".to_owned(),
            label: "Polish".to_owned(),
            agent_id: agent_id.to_owned(),
            prompt_template: "In {chat}: {message}".to_owned(),
            ..AgentAction::default()
        }
    }

    fn message() -> ThreadMessage {
        ThreadMessage {
            sender: "Anna".to_owned(),
            text: "Can you send the report?".to_owned(),
            time: "10:05".to_owned(),
            message_id: "m2".to_owned(),
        }
    }

    #[test]
    fn an_agent_action_carries_its_prompt_to_chat_profiles_and_copilot() {
        let job = |agent_id: &str| {
            let thread = vec![message()];
            agent_job(
                &settings(),
                &action(agent_id),
                "Team",
                "19:c",
                "yes",
                thread,
            )
            .unwrap()
        };
        let own = job("helper");
        assert_eq!(own.writer.map(|profile| profile.id), Some("helper".into()));
        assert_eq!(
            own.instruction,
            format!(
                "In Team: Can you send the report?\n\nMy notes for the reply: yes\n\n{REPLY_RULE}"
            )
        );
        assert!(
            own.rewrite.is_none(),
            "Copilot is asked, not told to rewrite"
        );
        assert_eq!(own.system, DRAFT_SYSTEM);
        assert!(job("claude").writer.is_none(), "Copilot answers");
    }

    #[test]
    fn an_agent_action_needs_a_message_in_the_chat() {
        let job = agent_job(
            &settings(),
            &action("helper"),
            "Team",
            "19:c",
            "yes",
            vec![],
        );
        assert!(job.is_none());
    }

    #[test]
    fn the_demo_answer_tidies_the_draft() {
        assert_eq!(demo_rewrite(" hallo zusammen!! "), "Hallo zusammen.");
    }
}
