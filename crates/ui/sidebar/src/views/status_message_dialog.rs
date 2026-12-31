use chrono::Local;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{InputEvent, Textarea, TextareaState},
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::ops::Range;

use teams_core::{MentionCandidate, StatusMention, StatusNote};

use super::widgets::symbol;
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::own_status::{NOTE_DURATIONS, NOTE_LIMIT, NoteDuration, clamp_note};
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
    mentions: Vec<StatusMention>,
    suggestions: Option<Suggestions>,
    lookup: Option<Task<()>>,
    schedule_focus: FocusHandle,
    show_when_messaged: bool,
    expiry: NoteDuration,
    has_message: bool,
    length: usize,
    _subscription: Subscription,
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

/// Mentions paired with their place in `text`, in text order. Mentions may
/// be picked out of text order, so pair before walking the text once;
/// `marked` names carry their `@` in the editor.
fn placed_mentions<'a>(
    text: &str,
    mentions: &'a [StatusMention],
    marked: bool,
) -> Vec<(usize, &'a StatusMention)> {
    let mut placed = Vec::new();
    let mut claimed: Vec<Range<usize>> = Vec::new();
    for mention in mentions {
        let needle = if marked {
            format!("@{}", mention.name)
        } else {
            mention.name.clone()
        };
        let mut from = 0;
        while let Some(offset) = text[from..].find(&needle) {
            let at = from + offset;
            let range = at..at + needle.len();
            if claimed
                .iter()
                .all(|taken| range.end <= taken.start || taken.end <= range.start)
            {
                claimed.push(range);
                placed.push((at, mention));
                break;
            }
            from = at + needle.chars().next().map_or(1, char::len_utf8);
        }
    }
    placed.sort_by_key(|(at, _)| *at);
    placed
}

/// Mentions still present in the edited text, in text order.
fn live_mentions(edited: &str, mentions: &[StatusMention]) -> Vec<StatusMention> {
    placed_mentions(edited, mentions, true)
        .into_iter()
        .map(|(_, mention)| mention.clone())
        .collect()
}

/// The note as the editor shows it: mentioned names carry their `@`.
fn editor_text(text: &str, mentions: &[StatusMention]) -> String {
    let mut edited = String::new();
    let mut rest = text;
    let mut consumed = 0;
    for (at, mention) in placed_mentions(text, mentions, false) {
        let at = at - consumed;
        edited.push_str(&rest[..at]);
        edited.push('@');
        edited.push_str(&mention.name);
        consumed += at + mention.name.len();
        rest = &rest[at + mention.name.len()..];
    }
    edited.push_str(rest);
    edited
}

/// The note as it is saved: the `@` goes, mentions whose `@name` was edited
/// away drop out, and the kept mentions are in text order.
fn note_text(edited: &str, mentions: &[StatusMention]) -> (String, Vec<StatusMention>) {
    let mut text = String::new();
    let mut kept = Vec::new();
    let mut rest = edited;
    let mut consumed = 0;
    for (at, mention) in placed_mentions(edited, mentions, true) {
        let at = at - consumed;
        text.push_str(&rest[..at]);
        text.push_str(&mention.name);
        kept.push(mention.clone());
        consumed += at + mention.name.len() + 1;
        rest = &rest[at + mention.name.len() + 1..];
    }
    text.push_str(rest);
    (text, kept)
}

impl StatusMessageDialog {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let note = app.read(cx).own_status.note.clone();
        let mentions = note
            .as_ref()
            .map(|note| note.mentions.clone())
            .unwrap_or_default();
        let text = note
            .as_ref()
            .map(|note| editor_text(&note.text, &note.mentions))
            .unwrap_or_default();
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(FIELD_MIN_ROWS, FIELD_MAX_ROWS)
                .placeholder(tr("status.placeholder"))
                .default_value(text.clone())
        });
        let subscription = cx.subscribe_in(&input, window, Self::on_input_event);
        input.update(cx, |input, cx| input.focus(window, cx));
        StatusMessageDialog {
            app,
            input,
            mentions,
            suggestions: None,
            lookup: None,
            schedule_focus: cx.focus_handle().tab_stop(true),
            show_when_messaged: note.as_ref().is_some_and(|note| note.show_when_messaged),
            expiry: NoteDuration::DEFAULT,
            has_message: note.is_some(),
            length: text.trim().chars().count(),
            _subscription: subscription,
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
        let value = input.read(cx).value().to_string();
        let clamped = clamp_note(&value);
        if clamped != value {
            input.update(cx, |input, cx| input.set_value(clamped.clone(), window, cx));
        }
        self.length = clamped.trim().chars().count();
        self.update_suggestions(cx);
        cx.notify();
    }

    /// Teams suggests people after `@` in the status note.
    fn update_suggestions(&mut self, cx: &mut Context<Self>) {
        let (value, cursor) = {
            let input = self.input.read(cx);
            (input.value().to_string(), input.cursor())
        };
        let Some((range, query)) = active_query(&value, cursor) else {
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
            .map(|open| open.people)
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
                        user.display_name?,
                        user.mail.or(user.user_principal_name).unwrap_or_default(),
                    ))
                })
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
        // A mention deleted from the text must not claim a later pick of
        // somebody with the same name.
        let edited = self.input.read(cx).value();
        self.mentions = live_mentions(&edited, &self.mentions);
        self.mentions.push(StatusMention {
            user_id,
            name: name.clone(),
        });
        self.input.update(cx, |input, cx| {
            input.apply_edits(&[(open.range, format!("@{name} "))], window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        let edited = clamp_note(self.input.read(cx).value().trim());
        let (text, mentions) = note_text(&edited, &self.mentions);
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

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key.as_str() == "escape" && self.suggestions.is_some() {
            self.suggestions = None;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if let Some(open) = self
            .suggestions
            .as_mut()
            .filter(|open| !open.people.is_empty())
        {
            match event.keystroke.key.as_str() {
                "down" => {
                    open.highlighted = (open.highlighted + 1).min(open.people.len() - 1);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "up" => {
                    open.highlighted = open.highlighted.saturating_sub(1);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "enter" | "tab" => {
                    let index = open.highlighted;
                    self.pick(index, window, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(StatusMessageDialogEvent::Close),
            "enter" if event.keystroke.modifiers.control => self.finish(cx),
            _ => return,
        }
        cx.stop_propagation();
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

    fn field(&self) -> Div {
        v_flex()
            .w_full()
            .gap(px(4.))
            .child(
                div()
                    .w_full()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(theme::popup_hover())
                    .child(Textarea::new(&self.input).appearance(false).bordered(false)),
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
            .rounded(px(6.))
            .bg(theme::popup_hover())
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
                    .when(highlighted, |row| row.bg(theme::surface()))
                    .hover(|row| row.bg(theme::surface()))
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
                    .on_click(cx.listener(move |this, _, window, cx| this.pick(index, window, cx))),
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
            .child(self.field())
            .children(self.suggestion_list(cx))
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
    use super::{active_query, can_finish, editor_text, live_mentions, note_text};
    use teams_core::StatusMention;

    fn mara() -> StatusMention {
        StatusMention {
            user_id: "mara".into(),
            name: "Mara Example".into(),
        }
    }

    #[test]
    fn done_needs_at_least_one_character() {
        assert!(!can_finish(0));
        assert!(can_finish(1));
    }

    #[test]
    fn a_mention_round_trips_through_the_editor() {
        let edited = editor_text("Ask Mara Example please", &[mara()]);
        assert_eq!(edited, "Ask @Mara Example please");
        let (text, kept) = note_text(&edited, &[mara()]);
        assert_eq!(text, "Ask Mara Example please");
        assert_eq!(kept, vec![mara()]);
        // Editing the name away drops the mention.
        let (text, kept) = note_text("Ask Mara please", &[mara()]);
        assert_eq!(text, "Ask Mara please");
        assert!(kept.is_empty());
    }

    #[test]
    fn a_deleted_mention_does_not_claim_a_later_same_name_pick() {
        let first = StatusMention {
            user_id: "a".into(),
            name: "Sam".into(),
        };
        let second = StatusMention {
            user_id: "b".into(),
            name: "Sam".into(),
        };
        // Sam (a) was picked, deleted, then Sam (b) picked: pruning before
        // the second pick leaves only b for the remaining occurrence.
        let mut mentions = live_mentions("ask @S", &[first]);
        mentions.push(second);
        let (text, kept) = note_text("ask @Sam", &mentions);
        assert_eq!(text, "ask Sam");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].user_id, "b");
    }

    #[test]
    fn mentions_picked_out_of_order_keep_their_own_names() {
        let bo = StatusMention {
            user_id: "bo".into(),
            name: "Bo Sample".into(),
        };
        // Picked Bo first, Mara second; the text names Mara first.
        let edited = "Ask @Mara Example or @Bo Sample";
        let (text, kept) = note_text(edited, &[bo.clone(), mara()]);
        assert_eq!(text, "Ask Mara Example or Bo Sample");
        assert_eq!(kept, vec![mara(), bo.clone()]);
        assert_eq!(editor_text(&text, &[bo, mara()]), edited);
    }

    #[test]
    fn the_at_query_needs_a_word_boundary() {
        assert_eq!(active_query("Ask @Mar", 8), Some((4..8, "Mar".into())));
        assert_eq!(active_query("mail@example", 12), None);
        assert_eq!(active_query("Ask @", 5), Some((4..5, String::new())));
    }
}
