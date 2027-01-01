use app_ui_kit::spoken::{SpokenControl as _, joined};
use chrono::Local;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Enter, Escape, IndentInline, InputEvent, MoveDown, MoveUp, Textarea, TextareaState},
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::ops::Range;

use teams_core::{MentionCandidate, StatusMention, StatusNote, note_parts};

use super::widgets::symbol;
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::own_status::{NOTE_DURATIONS, NOTE_LIMIT, NoteDuration};
use crate::theme::{self, ElevatedSurface as _};
use crate::window_corners::WindowCorners as _;

const CARD_WIDTH: f32 = 440.;
const CARD_RADIUS: f32 = 10.;
const CARD_PADDING: f32 = 16.;
const CARD_MARGIN: f32 = 32.;
const SECTION_GAP: f32 = 12.;
const BACKDROP_OPACITY: f32 = 0.55;
const CLOSE_SIZE: f32 = 28.;
const BUTTON_HEIGHT: f32 = 32.;
const DISABLED_OPACITY: f32 = 0.4;
const FIELD_MIN_ROWS: usize = 3;
const FIELD_MAX_ROWS: usize = 6;
const EXPIRY_WIDTH: f32 = 160.;

pub enum StatusMessageDialogEvent {
    Close,
}

struct Suggestions {
    range: Range<usize>,
    query: String,
    people: Vec<(String, String, String)>,
    highlighted: usize,
}

pub struct StatusMessageDialog {
    app: Entity<AppState>,
    input: Entity<TextareaState>,
    /// The text the places of `mentions` belong to.
    edited: String,
    mentions: Vec<StatusMention>,
    suggestions: Option<Suggestions>,
    lookup: Option<Task<()>>,
    schedule_focus: FocusHandle,
    show_when_messaged: bool,
    expiry: NoteDuration,
    has_message: bool,
    length: usize,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<StatusMessageDialogEvent> for StatusMessageDialog {}

pub fn can_finish(length: usize) -> bool {
    length > 0
}

/// The `@query` being typed at the cursor, if any.
fn active_query(text: &str, cursor: usize) -> Option<(Range<usize>, String)> {
    if cursor > text.len() || !text.is_char_boundary(cursor) {
        return None;
    }
    let before = &text[..cursor];
    let at = before.rfind('@')?;
    if before[..at]
        .chars()
        .next_back()
        .is_some_and(|previous| !previous.is_whitespace())
    {
        return None;
    }
    let query = &before[at + 1..];
    let rejected = query.contains('\n')
        || query.starts_with(char::is_whitespace)
        || query.chars().count() > 40;
    (!rejected).then(|| (at..cursor, query.to_owned()))
}

/// The people of the last answer that fit what was typed since, until the next answer comes.
fn still_matching(
    people: Vec<(String, String, String)>,
    query: &str,
) -> Vec<(String, String, String)> {
    let query = query.to_lowercase();
    people
        .into_iter()
        .filter(|(_, name, _)| name.to_lowercase().contains(&query))
        .collect()
}

fn marked(mention: &StatusMention) -> String {
    format!("@{}", mention.name)
}

/// The note as the editor shows it: mentioned names carry their `@`, and `at` is its place.
fn editor_text(text: &str, mentions: &[StatusMention]) -> (String, Vec<StatusMention>) {
    let (parts, rest) = note_parts(text, mentions);
    let mut edited = String::new();
    let mut placed = Vec::new();
    for (before, mention) in parts {
        edited.push_str(before);
        placed.push(StatusMention {
            at: edited.len(),
            ..mention.clone()
        });
        edited.push_str(&marked(mention));
    }
    edited.push_str(rest);
    (edited, placed)
}

/// The note as it is saved: without the `@` of the mentions.
fn note_text(edited: &str, mentions: &[StatusMention]) -> (String, Vec<StatusMention>) {
    let mut text = String::new();
    let mut kept = Vec::new();
    let mut from = 0;
    for mention in mentions {
        text.push_str(&edited[from..mention.at]);
        kept.push(StatusMention {
            at: text.len(),
            ..mention.clone()
        });
        text.push_str(&mention.name);
        from = mention.at + marked(mention).len();
    }
    text.push_str(&edited[from..]);
    (text, kept)
}

/// The mentions after the text changed from `old` to `new` with the cursor at the end of the
/// change. One that was edited is a mention no more.
fn moved_mentions(
    old: &str,
    new: &str,
    cursor: usize,
    mentions: &[StatusMention],
) -> Vec<StatusMention> {
    if old == new {
        return mentions.to_vec();
    }
    let after = new
        .get(cursor..)
        .filter(|after| old.ends_with(after))
        .map_or_else(
            || {
                let same = |(left, right): &(char, char)| left == right;
                let common = old.chars().rev().zip(new.chars().rev());
                common
                    .take_while(same)
                    .map(|(left, _)| left.len_utf8())
                    .sum()
            },
            str::len,
        );
    let changed_end = old.len() - after;
    let changed_start: usize = old[..changed_end]
        .chars()
        .zip(new[..new.len() - after].chars())
        .take_while(|(left, right)| left == right)
        .map(|(left, _)| left.len_utf8())
        .sum();
    mentions
        .iter()
        .filter_map(|mention| {
            let at = if mention.at + marked(mention).len() <= changed_start {
                mention.at
            } else if mention.at >= changed_end {
                mention.at + new.len() - old.len()
            } else {
                return None;
            };
            Some(StatusMention {
                at,
                ..mention.clone()
            })
        })
        .collect()
}

/// Cuts the text to what Teams takes. The `@` of a mention is not saved and does not count.
fn clamp_edited(edited: &str, mentions: &mut Vec<StatusMention>) -> String {
    loop {
        let limit = NOTE_LIMIT + mentions.len();
        let clamped: String = edited.chars().take(limit).collect();
        let before = mentions.len();
        mentions.retain(|mention| mention.at + marked(mention).len() <= clamped.len());
        if mentions.len() == before {
            return clamped;
        }
    }
}

fn saved_length(edited: &str, mentions: &[StatusMention]) -> usize {
    edited.trim().chars().count() - mentions.len()
}

impl StatusMessageDialog {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let note = app.read(cx).own_status.note.clone();
        let (text, mentions) = note
            .as_ref()
            .map(|note| editor_text(&note.text, &note.mentions))
            .unwrap_or_default();
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(FIELD_MIN_ROWS, FIELD_MAX_ROWS)
                .placeholder(format!(
                    "{} {}",
                    tr("status.placeholder"),
                    tr("status.mention_hint")
                ))
                .default_value(text.clone())
        });
        let subscriptions = [
            cx.subscribe_in(&input, window, Self::on_input_event),
            cx.observe(&input, |this, _, cx| this.close_left_suggestions(cx)),
        ];
        input.update(cx, |input, cx| input.focus(window, cx));
        StatusMessageDialog {
            app,
            input,
            suggestions: None,
            lookup: None,
            schedule_focus: cx.focus_handle().tab_stop(true),
            show_when_messaged: note.as_ref().is_some_and(|note| note.show_when_messaged),
            expiry: NoteDuration::DEFAULT,
            has_message: note.is_some(),
            length: saved_length(&text, &mentions),
            edited: text,
            mentions,
            _subscriptions: subscriptions,
        }
    }

    fn on_input_event(
        &mut self,
        input: &Entity<TextareaState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(event, InputEvent::Change) {
            return;
        }
        self.take_in_text(cx);
        if input.read(cx).value() != self.edited.as_str() {
            let clamped = self.edited.clone();
            input.update(cx, |input, cx| input.set_value(clamped, window, cx));
        }
        self.update_suggestions(cx);
        cx.notify();
    }

    fn take_in_text(&mut self, cx: &App) {
        let input = self.input.read(cx);
        let value = input.value();
        let mut mentions = moved_mentions(&self.edited, &value, input.cursor(), &self.mentions);
        self.edited = clamp_edited(&value, &mut mentions);
        self.length = saved_length(&self.edited, &mentions);
        self.mentions = mentions;
    }

    /// Moving the cursor away from the typed name is no change of the text.
    fn close_left_suggestions(&mut self, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        let left = self.suggestions.as_ref().is_some_and(|open| {
            input.cursor() != open.range.end && input.value() == self.edited.as_str()
        });
        if left {
            self.suggestions = None;
            self.lookup = None;
            cx.notify();
        }
    }

    /// Teams suggests people after `@` in the status note.
    fn update_suggestions(&mut self, cx: &mut Context<Self>) {
        let (value, cursor) = {
            let input = self.input.read(cx);
            (input.value().to_string(), input.cursor())
        };
        let is_picked = |start: usize| self.mentions.iter().any(|mention| mention.at == start);
        let typed = active_query(&value, cursor).filter(|(range, _)| !is_picked(range.start));
        let Some((range, query)) = typed else {
            self.suggestions = None;
            self.lookup = None;
            return;
        };
        if self
            .suggestions
            .as_ref()
            .is_some_and(|open| open.range == range && open.query == query)
        {
            return;
        }
        let people = self
            .suggestions
            .take()
            .map(|open| still_matching(open.people, &query))
            .unwrap_or_default();
        self.suggestions = Some(Suggestions {
            range,
            query: query.clone(),
            people,
            highlighted: 0,
        });
        let (demo, engine) = {
            let state = self.app.read(cx);
            (state.mode.demo, state.engine.clone())
        };
        if demo {
            let people = crate::demo::mention_candidates("", &query, None)
                .into_iter()
                .filter_map(|candidate| match candidate {
                    MentionCandidate::Person(person) => Some((
                        person.user_id,
                        person.display_name,
                        person.mail.unwrap_or_default(),
                    )),
                    _ => None,
                })
                .take(6)
                .collect();
            self.apply_suggestions(&query, people, cx);
            return;
        }
        let Some(engine) = engine else {
            return;
        };
        self.lookup = Some(cx.spawn(async move |this, cx| {
            let search = query.clone();
            let found = crate::runtime::spawn(async move {
                engine.search_people(&search).await.unwrap_or_default()
            })
            .await;
            let Ok(users) = found else {
                return;
            };
            let people = users
                .into_iter()
                .filter_map(|user| {
                    Some((
                        user.id,
                        user.display_name?.trim().to_owned(),
                        user.mail.or(user.user_principal_name).unwrap_or_default(),
                    ))
                })
                .filter(|(_, name, _)| !name.is_empty())
                .take(6)
                .collect();
            this.update(cx, |this, cx| this.apply_suggestions(&query, people, cx))
                .ok();
        }));
    }

    fn apply_suggestions(
        &mut self,
        query: &str,
        people: Vec<(String, String, String)>,
        cx: &mut Context<Self>,
    ) {
        if let Some(open) = self.suggestions.as_mut().filter(|open| open.query == query) {
            open.people = people;
            open.highlighted = 0;
            cx.notify();
        }
    }

    fn pick(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.suggestions.take() else {
            return;
        };
        let Some((user_id, name, _)) = open.people.get(index).cloned() else {
            return;
        };
        let written = self.input.read(cx).value().to_string();
        let inserted = format!("@{name} ");
        let mut edited = written.clone();
        edited.replace_range(open.range.clone(), &inserted);
        let cursor = open.range.start + inserted.len();
        self.mentions = moved_mentions(&written, &edited, cursor, &self.mentions);
        self.mentions.push(StatusMention {
            user_id,
            name,
            at: open.range.start,
        });
        self.mentions.sort_by_key(|mention| mention.at);
        self.edited = edited;
        self.input.update(cx, |input, cx| {
            input.apply_edits(&[(open.range, inserted)], window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        // Text an input method still composes has raised no change yet.
        self.take_in_text(cx);
        let leading = self.edited.len() - self.edited.trim_start().len();
        let mut mentions = self.mentions.clone();
        for mention in &mut mentions {
            mention.at -= leading;
        }
        let (text, mentions) = note_text(self.edited.trim(), &mentions);
        if !can_finish(text.chars().count()) {
            return;
        }
        let note = StatusNote {
            text,
            mentions,
            show_when_messaged: self.show_when_messaged,
            expires_at: self.expiry.expires_at(Local::now()),
        };
        self.app
            .update(cx, |state, cx| state.set_own_status_note(Some(note), cx));
        cx.emit(StatusMessageDialogEvent::Close);
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.app
            .update(cx, |state, cx| state.set_own_status_note(None, cx));
        cx.emit(StatusMessageDialogEvent::Close);
    }

    fn move_highlight(&mut self, step: isize, cx: &mut Context<Self>) {
        let Some(open) = self.open_suggestions() else {
            return;
        };
        let last = open.people.len() - 1;
        open.highlighted = open.highlighted.saturating_add_signed(step).min(last);
        cx.stop_propagation();
        cx.notify();
    }

    fn pick_highlighted(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.open_suggestions().map(|open| open.highlighted) else {
            return false;
        };
        self.pick(index, window, cx);
        cx.stop_propagation();
        true
    }

    fn open_suggestions(&mut self) -> Option<&mut Suggestions> {
        self.suggestions
            .as_mut()
            .filter(|open| !open.people.is_empty())
    }

    fn on_escape(&mut self, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.open_suggestions().is_some() {
            self.suggestions = None;
            cx.notify();
        } else {
            cx.emit(StatusMessageDialogEvent::Close);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => self.on_escape(cx),
            "enter" if event.keystroke.modifiers.secondary() => {
                cx.stop_propagation();
                self.finish(cx);
            }
            _ => {}
        }
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        h_flex()
            .w_full()
            .items_center()
            .gap(px(SECTION_GAP))
            .child(
                div()
                    .flex_1()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr("status_menu.set_status_message")),
            )
            .child(
                div()
                    .id("status-message-close")
                    .size(px(CLOSE_SIZE))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::popup_hover()))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(StatusMessageDialogEvent::Close)))
                    .child(symbol("close", 16., theme::text_muted())),
            )
    }

    fn field(&self, cx: &mut Context<Self>) -> Div {
        v_flex()
            .w_full()
            .gap(px(4.))
            .capture_action(cx.listener(|this, _: &Escape, _, cx| this.on_escape(cx)))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| this.move_highlight(-1, cx)))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| this.move_highlight(1, cx)))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                this.pick_highlighted(window, cx);
            }))
            .capture_action(cx.listener(|this, enter: &Enter, window, cx| {
                if enter.secondary {
                    cx.stop_propagation();
                    this.finish(cx);
                } else if !enter.shift {
                    this.pick_highlighted(window, cx);
                }
            }))
            .child(
                div()
                    .relative()
                    .w_full()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(theme::popup_hover())
                    .child(Textarea::new(&self.input).appearance(false).bordered(false))
                    .children(self.suggestion_list(cx).map(|list| {
                        deferred(
                            div()
                                .absolute()
                                .top(relative(1.))
                                .left_0()
                                .right_0()
                                .pt(px(4.))
                                .child(list),
                        )
                    })),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .justify_end()
                    .text_size(theme::text_caption())
                    .text_color(theme::text_muted())
                    .child(format!("{}/{NOTE_LIMIT}", self.length)),
            )
    }

    fn suggestion_list(&self, cx: &mut Context<Self>) -> Option<Div> {
        let open = self
            .suggestions
            .as_ref()
            .filter(|open| !open.people.is_empty())?;
        let mut list = v_flex()
            .w_full()
            .occlude()
            .rounded(px(6.))
            .flyout_surface()
            .p(px(4.))
            .gap(px(2.));
        for (index, (_, name, subtitle)) in open.people.iter().enumerate() {
            let highlighted = index == open.highlighted;
            list = list.child(
                h_flex()
                    .id(ElementId::Name(format!("status-mention-{index}").into()))
                    .debug_selector(move || format!("status-mention-{index}"))
                    .w_full()
                    .px(px(8.))
                    .py(px(6.))
                    .gap(px(8.))
                    .items_center()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .when(highlighted, |row| row.bg(theme::popup_hover()))
                    .hover(|row| row.bg(theme::popup_hover()))
                    .child(div().flex_1().truncate().child(name.clone()))
                    .when(!subtitle.is_empty(), |row| {
                        row.child(
                            div()
                                .text_size(theme::text_caption())
                                .text_color(theme::text_muted())
                                .truncate()
                                .child(subtitle.clone()),
                        )
                    })
                    .button_named(joined([name.clone(), subtitle.clone()]))
                    .on_press(cx.listener(move |this, _, window, cx| this.pick(index, window, cx))),
            );
        }
        Some(list)
    }

    fn expiry_row(&self, cx: &mut Context<Self>) -> Div {
        let dialog = cx.entity();
        let current = self.expiry;
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(SECTION_GAP))
            .child(
                div()
                    .text_size(theme::text_label())
                    .child(tr("status.clear_after")),
            )
            .child(
                Button::new("status-message-expiry")
                    .outline()
                    .w(px(EXPIRY_WIDTH))
                    .accessibility_label(joined([tr("status.clear_after"), current.label()]))
                    .label(current.label())
                    .icon(IconName::ChevronDown)
                    .dropdown_menu(move |menu, _, _| {
                        NOTE_DURATIONS.iter().fold(menu, |menu, duration| {
                            let (dialog, duration) = (dialog.clone(), *duration);
                            menu.item(
                                PopupMenuItem::new(duration.label())
                                    .checked(duration == current)
                                    .on_click(move |_, _, cx| {
                                        dialog.update(cx, |this, cx| {
                                            this.expiry = duration;
                                            cx.notify();
                                        });
                                    }),
                            )
                        })
                    })
                    .listbox(),
            )
    }

    fn done_button(&self, enabled: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let button = h_flex()
            .id("status-message-done")
            .h(px(BUTTON_HEIGHT))
            .px(px(16.))
            .items_center()
            .rounded(px(6.))
            .bg(theme::accent())
            .text_color(theme::on_accent())
            .text_size(theme::text_label())
            .font_weight(FontWeight::SEMIBOLD)
            .child(tr("common.done"));
        if enabled {
            button
                .cursor_pointer()
                .hover(|button| button.bg(theme::accent_text()))
                .on_click(cx.listener(|this, _, _, cx| this.finish(cx)))
        } else {
            button.opacity(DISABLED_OPACITY)
        }
    }
}

impl Render for StatusMessageDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = can_finish(self.length);
        let can_schedule_out_of_office = self.app.read(cx).mode.capabilities().work_presence;
        let top_content = v_flex()
            .w_full()
            .p(px(CARD_PADDING))
            .gap(px(SECTION_GAP))
            .child(self.header(cx))
            .child(self.field(cx))
            .child(
                Checkbox::new("status-message-pinned")
                    .label(tr("status.show_when_messaged"))
                    .checked(self.show_when_messaged)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.show_when_messaged = *checked;
                        cx.notify();
                    })),
            )
            .child(self.expiry_row(cx))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(8.))
                    .when(self.has_message, |row| {
                        row.child(
                            Button::new("status-message-clear")
                                .ghost()
                                .label(tr("status.clear_message"))
                                .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        Button::new("status-message-cancel")
                            .ghost()
                            .label(tr("common.cancel"))
                            .on_click(
                                cx.listener(|_, _, _, cx| cx.emit(StatusMessageDialogEvent::Close)),
                            ),
                    )
                    .child(self.done_button(enabled, cx)),
            );
        div()
            .id("status-message-layer")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("status-message-backdrop")
                    .window_corners(window, cx)
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(black().opacity(BACKDROP_OPACITY))
                    .occlude()
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(StatusMessageDialogEvent::Close))),
            )
            .child(
                v_flex()
                    .id("status-message-card")
                    .w(px(CARD_WIDTH))
                    .max_w(relative(1.))
                    .max_h(relative(1.))
                    .m(px(CARD_MARGIN))
                    .rounded(px(CARD_RADIUS))
                    .dialog_surface()
                    .text_color(theme::text())
                    .occlude()
                    .debug_selector(|| "status-message-card".into())
                    .capture_key_down(cx.listener(Self::on_key_down))
                    .child(top_content)
                    .when(can_schedule_out_of_office, |card| {
                        card.child(div().w_full().h(px(1.)).bg(theme::border()))
                            .child(
                                div().w_full().p(px(CARD_PADDING)).child(
                                    h_flex()
                                        .id("status-message-schedule-oof")
                                        .debug_selector(|| "status-message-schedule-oof".into())
                                        .track_focus(&self.schedule_focus)
                                        .w_full()
                                        .px(px(8.))
                                        .py(px(6.))
                                        .gap(px(8.))
                                        .items_center()
                                        .rounded(px(6.))
                                        .cursor_pointer()
                                        .text_size(theme::text_label())
                                        .text_color(theme::text())
                                        .hover(|row| row.bg(theme::popup_hover()))
                                        .focus(|row| row.bg(theme::popup_hover()))
                                        .child(super::widgets::icon(
                                            IconName::Calendar,
                                            15.,
                                            theme::text_soft(),
                                        ))
                                        .child(
                                            div().flex_1().child(tr("status.schedule_out_of_office")),
                                        )
                                        .child(super::widgets::icon(
                                            IconName::ChevronRight,
                                            14.,
                                            theme::text_muted(),
                                        ))
                                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                                            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                                cx.stop_propagation();
                                                let app = this.app.clone();
                                                cx.emit(StatusMessageDialogEvent::Close);
                                                window.defer(cx, move |window, cx| {
                                                    super::out_of_office_dialog::open_out_of_office_dialog(
                                                        app, window, cx,
                                                    );
                                                });
                                            }
                                        }))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            let app = this.app.clone();
                                            cx.emit(StatusMessageDialogEvent::Close);
                                            window.defer(cx, move |window, cx| {
                                                super::out_of_office_dialog::open_out_of_office_dialog(
                                                    app, window, cx,
                                                );
                                            });
                                        })),
                                ),
                            )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        NOTE_LIMIT, active_query, can_finish, clamp_edited, editor_text, moved_mentions, note_text,
        saved_length, still_matching,
    };
    use teams_core::StatusMention;

    #[test]
    fn done_needs_at_least_one_character() {
        assert!(!can_finish(0));
        assert!(can_finish(1));
    }

    fn person(user_id: &str, name: &str, at: usize) -> StatusMention {
        StatusMention {
            user_id: user_id.into(),
            name: name.into(),
            at,
        }
    }

    #[test]
    fn a_mention_round_trips_through_the_editor() {
        for (text, at, edited) in [
            ("Ask Mara Example please", 4, "Ask @Mara Example please"),
            (
                "Mara Examples: Mara Example",
                15,
                "Mara Examples: @Mara Example",
            ),
        ] {
            let saved = vec![person("mara", "Mara Example", at)];
            let (shown, placed) = editor_text(text, &saved);
            assert_eq!(shown, edited);
            assert_eq!(placed, saved, "the @ stands where the name starts");
            assert_eq!(note_text(&shown, &placed), (text.to_owned(), saved));
        }
    }

    #[test]
    fn only_people_who_fit_the_new_letters_stay_until_the_answer() {
        let people = ["Mara Example", "Marek Sample"]
            .map(|name| (name.to_owned(), name.to_owned(), String::new()));
        let left = still_matching(people.to_vec(), "mara");
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].1, "Mara Example");
        assert!(still_matching(people.to_vec(), "Bo").is_empty());
    }

    #[test]
    fn mentions_move_with_the_text_and_go_when_they_are_edited() {
        let two = [person("a", "Sam", 4), person("b", "Sam", 13)];
        let old = "Ask @Sam and @Sam";
        assert_eq!(
            moved_mentions(old, "Go, Ask @Sam and @Sam", 4, &two),
            [person("a", "Sam", 8), person("b", "Sam", 17)]
        );
        assert_eq!(moved_mentions(old, "Ask @Sam and @Sam now", 21, &two), two);
        assert_eq!(
            moved_mentions(old, "Ask @Sm and @Sam", 6, &two),
            [person("b", "Sam", 12)]
        );
        let side_by_side = [person("a", "Sam", 0), person("b", "Sam", 5)];
        assert_eq!(
            moved_mentions("@Sam @Sam", "@Sam", 0, &side_by_side),
            [person("b", "Sam", 0)],
            "the first one was deleted"
        );
        assert_eq!(moved_mentions(old, "", 0, &two), []);
    }

    #[test]
    fn the_at_of_a_mention_does_not_count_against_the_limit() {
        let text = format!("Sam {}", "é".repeat(NOTE_LIMIT - 4));
        let (edited, mut placed) = editor_text(&text, &[person("a", "Sam", 0)]);
        assert_eq!(clamp_edited(&edited, &mut placed), edited);
        assert_eq!(saved_length(&edited, &placed), NOTE_LIMIT);
        assert_eq!(note_text(&edited, &placed).0, text);

        let full = format!("{}@Sam", "a".repeat(NOTE_LIMIT - 2));
        let mut cut_off = vec![person("a", "Sam", NOTE_LIMIT - 2)];
        let clamped = clamp_edited(&full, &mut cut_off);
        assert_eq!(clamped.len(), NOTE_LIMIT);
        assert!(cut_off.is_empty(), "half a name is no mention");
    }

    #[test]
    fn the_at_query_needs_a_word_boundary() {
        assert_eq!(active_query("Ask @Mar", 8), Some((4..8, "Mar".into())));
        assert_eq!(active_query("mail@example", 12), None);
        assert_eq!(active_query("Ask @", 5), Some((4..5, String::new())));
    }
}
