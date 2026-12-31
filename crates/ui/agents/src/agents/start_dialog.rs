use std::rc::Rc;

use agents::{AgentAction, AgentProfile, Environment};
use app_ui_kit::spoken::{SpokenControl as _, joined, open_words, read_heading, read_text};
use chrono::Utc;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, h_flex,
    input::{Enter, InputEvent, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use state::notice::truncated;

use super::runs::{SessionTarget, StartOptions, StartRequest};
use super::session_options::{
    SessionOption, attach_inboxes, default_wsl_distro, load_sessions, merged_options, run_options,
};
use super::start_dialog_pickers::{MenuPart, MenuRow, locked_select, picker_row, select};
use super::{
    mcp_bridge, message_context, raise_notice, runs_handle, start_run, start_run_when_mcp_ready,
};
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme::{self, ElevatedSurface as _};
use crate::views::widgets::{icon, symbol};
use crate::window_corners::WindowCorners as _;

const CARD_WIDTH: f32 = 520.;
const CARD_RADIUS: f32 = 10.;
const CARD_PADDING: f32 = 16.;
const CARD_MARGIN: f32 = 32.;
const SECTION_GAP: f32 = 12.;
const BACKDROP_OPACITY: f32 = 0.55;
const CLOSE_SIZE: f32 = 28.;
const BUTTON_HEIGHT: f32 = 32.;
const QUOTE_LINES: usize = 3;
/// Characters of the message that are read when the dialog opens, about what is drawn.
const QUOTE_READ_AT_ONCE: usize = 200;
const FIELD_MIN_ROWS: usize = 3;
const FIELD_MAX_ROWS: usize = 6;
const PROMPT_SIZE: f32 = 12.;
const DISABLED_OPACITY: f32 = 0.5;

pub enum StartDialogEvent {
    Close,
}

pub struct StartDialog {
    app: Entity<AppState>,
    request: StartRequest,
    action: AgentAction,
    profile: Option<AgentProfile>,
    subtitle: String,
    sender: String,
    quote: String,
    needs_allow: bool,
    input: Entity<TextareaState>,
    show_prompt: bool,
    environment: Environment,
    default_working_dir: String,
    working_dir: String,
    recent_working_dirs: Vec<String>,
    offers_sessions: bool,
    asks_for_directory: bool,
    scans_external: bool,
    run_sessions: Vec<SessionOption>,
    external_sessions: Vec<SessionOption>,
    selected_session: Option<SessionOption>,
    /// Presses can still arrive after it closed, before it is gone.
    closed: bool,
}

impl EventEmitter<StartDialogEvent> for StartDialog {}

impl StartDialog {
    pub fn new(
        app: Entity<AppState>,
        request: StartRequest,
        action: AgentAction,
        agent_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let context =
            message_context::build(app.read(cx), &request.conversation_id, &request.message_id);
        let (sender, quote) = context
            .map(|context| (context.sender, context.message))
            .unwrap_or_default();
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(FIELD_MIN_ROWS, FIELD_MAX_ROWS)
                .placeholder(tr("agents.start.extra_placeholder"))
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        let runs = runs_handle(cx).map(|runs| runs.read(cx));
        let profile = runs.and_then(|runs| {
            runs.settings()
                .agents
                .iter()
                .find(|profile| profile.id == action.agent_id)
                .cloned()
        });
        let recent_working_dirs = runs
            .map(|runs| {
                runs.settings()
                    .recent_working_dirs_of(&action.agent_id)
                    .to_vec()
            })
            .unwrap_or_default();
        let offers_sessions = profile.as_ref().is_some_and(agents::supports_resume);
        let asks_for_directory = profile.as_ref().is_none_or(|profile| profile.is_command());
        let run_sessions = match runs {
            Some(runs) if offers_sessions => {
                run_options(&runs.for_agent(&action.agent_id), app.read(cx), Utc::now())
            }
            _ => Vec::new(),
        };
        let mut dialog = StartDialog {
            app,
            subtitle: agent_name.to_owned(),
            needs_allow: !mcp_bridge::chat_allowed(&request.conversation_id, cx),
            request,
            sender,
            quote,
            input,
            show_prompt: false,
            environment: profile
                .as_ref()
                .map(|profile| profile.environment.clone())
                .unwrap_or_default(),
            default_working_dir: action.working_dir.clone(),
            working_dir: action.working_dir.clone(),
            recent_working_dirs,
            offers_sessions,
            asks_for_directory,
            scans_external: profile
                .as_ref()
                .is_some_and(|profile| profile.output == agents::OutputFormat::ClaudeStreamJson)
                && offers_sessions,
            run_sessions,
            external_sessions: Vec::new(),
            selected_session: None,
            closed: false,
            action,
            profile,
        };
        dialog.load_external(cx);
        dialog
    }

    fn load_external(&mut self, cx: &mut Context<Self>) {
        if !self.scans_external {
            return;
        }
        let environment = self.environment.clone();
        let (known_session_ids, session_folders) = runs_handle(cx)
            .map(|runs| {
                let runs = runs.read(cx);
                (runs.session_ids(), runs.settings().session_folders.clone())
            })
            .unwrap_or_default();
        let demo = crate::agent_api::is_demo(cx);
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move { load_sessions(&environment, demo, &session_folders) })
                .await;
            this.update(cx, |this, cx| {
                this.external_sessions = merged_options(
                    &loaded.desktop,
                    &loaded.registries,
                    &known_session_ids,
                    Utc::now(),
                );
                attach_inboxes(&mut this.run_sessions, &loaded);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn choose_session(
        &mut self,
        session: Option<SessionOption>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let placeholder = if session.is_some() {
            tr("agents.start.message_placeholder")
        } else {
            tr("agents.start.extra_placeholder")
        };
        self.input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx)
        });
        self.selected_session = session;
        cx.notify();
    }

    fn choose_working_dir(&mut self, working_dir: String, cx: &mut Context<Self>) {
        self.working_dir = working_dir;
        cx.notify();
    }

    fn browse(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        let environment = self.environment.clone();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let text = path.to_string_lossy().into_owned();
            let working_dir = match &environment {
                Environment::Host => text,
                Environment::Wsl { distro } => {
                    let chosen = agents::wsl_unc_distro(&text).map(str::to_owned);
                    let wanted = match (&chosen, distro) {
                        (_, Some(distro)) => Some(distro.clone()),
                        (Some(_), None) => {
                            let demo = cx.update(|cx| crate::agent_api::is_demo(cx));
                            cx.background_executor()
                                .spawn(async move { default_wsl_distro(demo) })
                                .await
                        }
                        (None, None) => None,
                    };
                    if chosen.is_some() && wanted.is_some() && chosen != wanted {
                        cx.update(|cx| raise_notice(tr("agents.start.other_distro"), cx));
                        return;
                    }
                    agents::linux_path(&text)
                }
            };
            this.update(cx, |this, cx| this.choose_working_dir(working_dir, cx))
                .ok();
        })
        .detach();
    }

    fn start_options(&self) -> StartOptions {
        match &self.selected_session {
            Some(session) => StartOptions {
                working_dir: None,
                remember_working_dir: false,
                session: Some(SessionTarget {
                    session_id: session.session_id.clone(),
                    working_dir: session.working_dir.clone(),
                    inbox: session.inbox.clone(),
                }),
            },
            None => StartOptions {
                working_dir: (self.working_dir != self.default_working_dir)
                    .then(|| self.working_dir.clone()),
                remember_working_dir: true,
                session: None,
            },
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let extra = self.input.read(cx).value().trim().to_owned();
        if self.selected_session.is_some() && extra.is_empty() {
            return;
        }
        if self.closed {
            return;
        }
        let options = self.start_options();
        if self.needs_allow {
            mcp_bridge::allow_chat(&self.request.conversation_id, cx);
        }
        if self.needs_allow && mcp_bridge::endpoint(cx).is_none() {
            start_run_when_mcp_ready(
                self.request.action_id.clone(),
                self.request.conversation_id.clone(),
                self.request.message_id.clone(),
                extra,
                options,
                cx,
            );
        } else {
            start_run(
                &self.request.action_id,
                &self.request.conversation_id,
                &self.request.message_id,
                &extra,
                options,
                cx,
            );
        }
        self.close(cx);
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.closed = true;
        cx.emit(StartDialogEvent::Close);
    }

    /// The text field turns Ctrl+Enter (Cmd+Enter on a Mac) into a new line before a key listener sees it.
    fn on_enter(&mut self, enter: &Enter, _: &mut Window, cx: &mut Context<Self>) {
        if enter.secondary {
            self.start(cx);
            cx.stop_propagation();
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => self.close(cx),
            // Ctrl+Enter on a Mac: there the text field only takes Cmd+Enter.
            "enter" if event.keystroke.modifiers.control => self.start(cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        h_flex()
            .w_full()
            .items_start()
            .gap(px(SECTION_GAP))
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(0.))
                    .child(
                        read_heading("agent-dialog-title", self.action.label.clone())
                            .text_size(px(15.))
                            .font_weight(FontWeight::BOLD),
                    )
                    .child(
                        read_text("agent-dialog-agent", self.subtitle.clone())
                            .truncate()
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted()),
                    ),
            )
            .child(
                div()
                    .id("agent-dialog-close")
                    .button_named(tr("common.close"))
                    .size(px(CLOSE_SIZE))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::popup_hover()))
                    .on_press(cx.listener(|this, _, _, cx| this.close(cx)))
                    .child(symbol("close", 16., theme::text_muted())),
            )
    }

    /// The writing starts below all of this, so it is read when the dialog opens.
    fn description(&self) -> String {
        let access = self.needs_allow.then(|| tr("agents.start.chat_invisible"));
        joined([
            self.subtitle.clone(),
            truncated(&self.quoted_message(), QUOTE_READ_AT_ONCE),
            access.unwrap_or_default(),
        ])
    }

    fn quoted_message(&self) -> String {
        joined([self.sender.clone(), self.quote.clone()])
    }

    fn quote(&self) -> impl IntoElement {
        let text = format!("{} - {}", self.sender, self.quote);
        let spoken = self.quoted_message();
        let sender_style = HighlightStyle {
            color: Some(theme::text()),
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };
        let sender_range = 0..self.sender.len();
        div()
            .id("agent-dialog-quote")
            .when(!spoken.is_empty(), |quote| quote.text_reading(spoken))
            .w_full()
            .px(px(12.))
            .py(px(8.))
            .rounded(px(8.))
            .bg(theme::reply_surface())
            .text_size(theme::text_small())
            .line_height(relative(1.4))
            .text_color(theme::text_soft())
            .line_clamp(QUOTE_LINES)
            .text_ellipsis()
            .child(StyledText::new(text).with_highlights([(sender_range, sender_style)]))
    }

    fn session_parts(&self, dialog: &Entity<Self>) -> Vec<MenuPart> {
        let row = |session: &SessionOption| {
            let dialog = dialog.clone();
            let chosen = session.clone();
            MenuPart::Row(MenuRow {
                label: session.label.clone(),
                meta: Some(session.meta.clone()),
                running: session.running,
                selected: Some(
                    self.selected_session
                        .as_ref()
                        .is_some_and(|selected| selected.session_id == session.session_id),
                ),
                choose: Rc::new(move |window, cx| {
                    let chosen = chosen.clone();
                    dialog.update(cx, |dialog, cx| {
                        dialog.choose_session(Some(chosen), window, cx)
                    });
                }),
            })
        };
        let new_dialog = dialog.clone();
        let mut parts = vec![MenuPart::Row(MenuRow {
            label: tr("agents.start.new_session"),
            meta: None,
            running: false,
            selected: Some(self.selected_session.is_none()),
            choose: Rc::new(move |window, cx| {
                new_dialog.update(cx, |dialog, cx| dialog.choose_session(None, window, cx));
            }),
        })];
        if !self.run_sessions.is_empty() {
            parts.push(MenuPart::Separator);
            parts.push(MenuPart::Header(tr("agents.start.recent_sessions")));
            parts.extend(self.run_sessions.iter().map(row));
        }
        if !self.external_sessions.is_empty() {
            parts.push(MenuPart::Separator);
            parts.push(MenuPart::Header(tr("agents.start.other_sessions")));
            parts.extend(self.external_sessions.iter().map(row));
        }
        parts
    }

    fn working_dir_parts(&self, dialog: &Entity<Self>) -> Vec<MenuPart> {
        let row = |working_dir: &str, meta: Option<&str>| {
            let dialog = dialog.clone();
            let chosen = working_dir.to_owned();
            MenuPart::Row(MenuRow {
                label: working_dir.to_owned(),
                meta: meta.map(str::to_owned),
                running: false,
                selected: Some(self.working_dir == working_dir),
                choose: Rc::new(move |_, cx| {
                    let chosen = chosen.clone();
                    dialog.update(cx, |dialog, cx| dialog.choose_working_dir(chosen, cx));
                }),
            })
        };
        let browse_dialog = dialog.clone();
        let mut parts = vec![
            MenuPart::Header(tr("agents.start.recent")),
            row(
                &self.default_working_dir,
                Some(&tr("agents.start.action_default")),
            ),
        ];
        parts.extend(
            self.recent_working_dirs
                .iter()
                .filter(|working_dir| **working_dir != self.default_working_dir)
                .map(|working_dir| row(working_dir, None)),
        );
        parts.push(MenuPart::Separator);
        parts.push(MenuPart::Row(MenuRow {
            label: tr("agents.start.browse"),
            meta: None,
            running: false,
            selected: None,
            choose: Rc::new(move |_, cx| {
                browse_dialog.update(cx, |dialog, cx| dialog.browse(cx));
            }),
        }));
        parts
    }

    fn pickers(&self, cx: &mut Context<Self>) -> Div {
        let dialog = cx.entity();
        let session_row = self.offers_sessions.then(|| {
            let (value, meta, running) = match &self.selected_session {
                Some(session) => (
                    session.label.clone(),
                    Some(session.meta.clone()),
                    session.running,
                ),
                None => (tr("agents.start.new_session"), None, false),
            };
            let name = tr("agents.start.session");
            picker_row(
                name.clone(),
                select(
                    "agent-dialog-session",
                    &name,
                    value,
                    meta,
                    running,
                    self.session_parts(&dialog),
                ),
            )
        });
        let working_dir_name = tr("agents.start.working_dir");
        let working_dir_control = match &self.selected_session {
            Some(session) => {
                let origin = tr("agents.start.from_session");
                locked_select(&working_dir_name, session.working_dir.clone(), origin)
                    .into_any_element()
            }
            None => select(
                "agent-dialog-working-dir",
                &working_dir_name,
                self.working_dir.clone(),
                None,
                false,
                self.working_dir_parts(&dialog),
            )
            .into_any_element(),
        };
        v_flex()
            .w_full()
            .gap(px(8.))
            .children(session_row)
            .when(self.asks_for_directory, |rows| {
                rows.child(picker_row(working_dir_name, working_dir_control))
            })
    }

    fn field(&self, window: &Window, cx: &App) -> Div {
        let focused = self.input.focus_handle(cx).contains_focused(window, cx);
        let name = if self.selected_session.is_some() {
            tr("agents.start.message_to_session")
        } else {
            tr("agents.start.extra_instructions")
        };
        v_flex()
            .w_full()
            .gap(px(6.))
            .child(
                div()
                    .text_size(theme::text_caption())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_faint())
                    .child(name.clone()),
            )
            .child(
                div()
                    .w_full()
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(8.))
                    .bg(theme::surface_raised())
                    .border_1()
                    .border_color(if focused {
                        theme::accent()
                    } else {
                        theme::surface_raised()
                    })
                    .child(
                        Textarea::new(&self.input)
                            .aria_label(name)
                            .appearance(false)
                            .bordered(false),
                    ),
            )
    }

    fn prompt_toggle(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let label = tr("agents.start.show_prompt");
        let dialog = cx.entity().downgrade();
        let is_open = move |cx: &App| {
            dialog
                .upgrade()
                .is_some_and(|dialog| dialog.read(cx).show_prompt)
        };
        h_flex()
            .id("agent-dialog-prompt-toggle")
            .button_named(joined([label.clone(), open_words(self.show_prompt)]))
            .gap(px(4.))
            .items_center()
            .cursor_pointer()
            .text_size(theme::text_small())
            .text_color(theme::text_muted())
            .hover(|toggle| toggle.text_color(theme::text_soft()))
            .child(icon(
                if self.show_prompt {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                12.,
                theme::text_muted(),
            ))
            .child(label)
            .on_fold(
                self.show_prompt,
                is_open,
                cx.listener(|this, _, _, cx| {
                    this.show_prompt = !this.show_prompt;
                    cx.notify();
                }),
            )
    }

    fn prompt_box(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let extra = self.input.read(cx).value().trim().to_owned();
        let prompt = match &self.profile {
            Some(profile) if self.selected_session.is_none() => message_context::preview_prompt(
                self.app.read(cx),
                &self.action,
                profile,
                &self.request.conversation_id,
                &self.request.message_id,
                &extra,
            )
            .unwrap_or_default(),
            _ => extra,
        };
        read_text("agent-dialog-prompt", prompt)
            .w_full()
            .max_h(px(160.))
            .px(px(12.))
            .py(px(8.))
            .rounded(px(8.))
            .bg(theme::reply_surface())
            .overflow_hidden()
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(px(PROMPT_SIZE))
            .line_height(relative(1.5))
            .text_color(theme::text_muted())
    }

    fn buttons(&self, cx: &mut Context<Self>) -> Div {
        let blocked =
            self.selected_session.is_some() && self.input.read(cx).value().trim().is_empty();
        let start_label = if self.selected_session.is_some() {
            tr("agents.start.send")
        } else if self.needs_allow {
            tr("agents.start.allow_and_start")
        } else {
            tr("agents.start.start")
        };
        h_flex()
            .w_full()
            .items_center()
            .gap(px(8.))
            .child(self.prompt_toggle(cx))
            .child(div().flex_1())
            .child(
                h_flex()
                    .id("agent-dialog-cancel")
                    .button_named(tr("common.cancel"))
                    .h(px(BUTTON_HEIGHT))
                    .px(px(12.))
                    .items_center()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .bg(theme::surface_raised())
                    .hover(|button| button.bg(theme::popup_hover()))
                    .text_size(theme::text_label())
                    .child(tr("common.cancel"))
                    .on_press(cx.listener(|this, _, _, cx| this.close(cx))),
            )
            .child(
                h_flex()
                    .id("agent-dialog-start")
                    .button_named(start_label.clone())
                    .h(px(BUTTON_HEIGHT))
                    .px(px(12.))
                    .items_center()
                    .rounded(px(8.))
                    .bg(theme::accent())
                    .text_color(theme::on_accent())
                    .text_size(theme::text_label())
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(start_label)
                    .when(blocked, |button| {
                        button.opacity(DISABLED_OPACITY).on_press_nothing()
                    })
                    .when(!blocked, |button| {
                        button
                            .cursor_pointer()
                            .hover(|button| button.bg(theme::accent_text()))
                            .on_press(cx.listener(|this, _, _, cx| this.start(cx)))
                    }),
            )
    }
}

impl Render for StartDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("agent-dialog-layer")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("agent-dialog-backdrop")
                    .window_corners(window, cx)
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(black().opacity(BACKDROP_OPACITY))
                    .occlude()
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            )
            .child(
                v_flex()
                    .id("agent-dialog-card")
                    .role(Role::Dialog)
                    .aria_label(self.action.label.clone())
                    .aria_description(self.description())
                    .debug_selector(|| "agent-dialog-card".into())
                    .w(px(CARD_WIDTH))
                    .max_w(relative(1.))
                    .max_h(relative(1.))
                    .m(px(CARD_MARGIN))
                    .p(px(CARD_PADDING))
                    .gap(px(SECTION_GAP))
                    .rounded(px(CARD_RADIUS))
                    .dialog_surface()
                    .text_color(theme::text())
                    .occlude()
                    .capture_action(cx.listener(Self::on_enter))
                    .capture_key_down(cx.listener(Self::on_key_down))
                    .child(self.header(cx))
                    .child(self.quote())
                    .when(self.needs_allow, |card| {
                        card.child(
                            read_text("agent-dialog-access", tr("agents.start.chat_invisible"))
                                .text_size(theme::text_small())
                                .text_color(theme::text_soft()),
                        )
                    })
                    .child(self.pickers(cx))
                    .child(self.field(window, cx))
                    .when(self.show_prompt, |card| card.child(self.prompt_box(cx)))
                    .child(self.buttons(cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    use agents::{AgentAction, AgentProfile, AgentSettings};
    use gpui_kit::{AppContext as _, Entity, TestAppContext, VisualTestContext};
    use store::{MessageRecord, Store};

    use super::{SessionOption, StartDialog, StartDialogEvent, StartRequest};
    use crate::agents::{install, runs_handle};
    use crate::app_state::{AppState, Mode};

    const AGENT: &str = "claude";
    const CHAT: &str = "19:chat";
    const MESSAGE: &str = "m1";

    /// What a key press left behind.
    #[derive(Debug, PartialEq)]
    struct Outcome {
        requested_runs: Vec<String>,
        times_closed: usize,
        text: String,
    }

    fn started(text: &str) -> Outcome {
        Outcome {
            requested_runs: vec![text.to_owned()],
            times_closed: 1,
            text: text.to_owned(),
        }
    }

    fn still_open(text: &str) -> Outcome {
        Outcome {
            requested_runs: Vec::new(),
            times_closed: 0,
            text: text.to_owned(),
        }
    }

    fn cancelled(text: &str) -> Outcome {
        Outcome {
            times_closed: 1,
            ..still_open(text)
        }
    }

    fn store_with_message() -> Arc<Store> {
        let store = Arc::new(Store::open_in_memory().expect("in-memory store"));
        let message = MessageRecord {
            conversation_id: CHAT.to_owned(),
            message_id: MESSAGE.to_owned(),
            ..MessageRecord::default()
        };
        store.upsert_messages(&[message]).expect("stored message");
        store
    }

    /// Without a command and arguments a requested run is recorded but starts no program.
    fn settings_without_command() -> AgentSettings {
        AgentSettings {
            agents: vec![AgentProfile {
                id: AGENT.to_owned(),
                ..AgentProfile::default()
            }],
            actions: vec![AgentAction {
                extra_args: String::new(),
                ..AgentAction::answer_this(AGENT)
            }],
            ..AgentSettings::default()
        }
    }

    fn open_dialog(cx: &mut TestAppContext) -> (Entity<StartDialog>, &mut VisualTestContext) {
        let app = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
            let app = cx.new(|_| AppState::new(store_with_message(), Mode::default()));
            install(app.clone(), cx);
            let runs = runs_handle(cx).expect("installed runs");
            runs.update(cx, |runs, cx| {
                runs.update_settings(|settings| *settings = settings_without_command(), cx)
            });
            app
        });
        let action = AgentAction::answer_this(AGENT);
        let request = StartRequest {
            action_id: action.id.clone(),
            conversation_id: CHAT.to_owned(),
            message_id: MESSAGE.to_owned(),
        };
        cx.add_window_view(|window, cx| {
            let mut dialog = StartDialog::new(app, request, action, "Claude Code", window, cx);
            // Without this the run waits for the MCP server, which the test does not have.
            dialog.needs_allow = false;
            dialog
        })
    }

    fn type_and_press(
        cx: &mut VisualTestContext,
        dialog: &Entity<StartDialog>,
        text: &str,
        keys: &str,
    ) -> Outcome {
        let times_closed = Rc::new(Cell::new(0));
        let counter = times_closed.clone();
        cx.update(|_, cx| {
            cx.subscribe(dialog, move |_, _: &StartDialogEvent, _| {
                counter.set(counter.get() + 1)
            })
            .detach()
        });
        cx.simulate_input(text);
        cx.simulate_keystrokes(keys);
        cx.update(|_, cx| {
            let runs = runs_handle(cx).expect("installed runs").read(cx);
            Outcome {
                requested_runs: runs
                    .for_agent(AGENT)
                    .iter()
                    .map(|run| run.extra.clone())
                    .collect(),
                times_closed: times_closed.get(),
                text: dialog.read(cx).input.read(cx).value().to_string(),
            }
        })
    }

    #[gpui_kit::test]
    fn only_ctrl_or_cmd_enter_requests_a_run_with_the_typed_text(cx: &mut TestAppContext) {
        for (keys, expected) in [
            ("secondary-enter", started("Hi")),
            ("ctrl-enter", started("Hi")),
            ("enter", still_open("Hi\n")),
            ("shift-enter", still_open("Hi\n")),
            ("escape", cancelled("Hi")),
        ] {
            let (dialog, cx) = open_dialog(cx);
            assert_eq!(type_and_press(cx, &dialog, "Hi", keys), expected, "{keys}");
        }
    }

    #[gpui_kit::test]
    fn an_empty_message_to_a_session_is_not_sent(cx: &mut TestAppContext) {
        for (text, expected) in [("", still_open("")), ("Hi", started("Hi"))] {
            let (dialog, cx) = open_dialog(cx);
            let session = SessionOption {
                session_id: "session-1".to_owned(),
                working_dir: "~".to_owned(),
                label: "Release notes".to_owned(),
                meta: String::new(),
                running: false,
                inbox: None,
            };
            dialog.update_in(cx, |dialog, window, cx| {
                dialog.choose_session(Some(session), window, cx)
            });
            let outcome = type_and_press(cx, &dialog, text, "secondary-enter");
            assert_eq!(outcome, expected, "{text:?}");
        }
    }
}
