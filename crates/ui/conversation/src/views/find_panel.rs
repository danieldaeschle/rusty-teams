use std::collections::HashMap;
use std::ops::Range;
use std::time::Duration;

use crate::active_locale::localized_input;
use crate::i18n::{tr, tr_with};
use chrono::{DateTime, Datelike as _, Local, NaiveDate, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::{MessageRecord, Store};
use teams_core::substrate_search::{QueryRequest, QueryResults, QueryScope, SearchSession};

use super::widgets::icon;
use crate::app_state::{AppState, MessageJump, Selection};
use crate::find_in_chat::{
    DateRange, FindFilters, FindHit, Sender, date_label, find_in_channel, find_in_chat, from_label,
    from_local, from_record, from_server, group_by_month, has_attachment_label, load_error,
    loading, mentions_label, merge, no_results_channel, no_results_chat, no_results_with_filters,
    same_user, sender_of, step_index,
};
use crate::format;
use crate::runtime;
use crate::theme;
use app_ui_kit::date_filter::DateFilter;
use app_ui_kit::spoken::{SpokenControl as _, counted, joined, read_heading, read_text};

mod files;

use files::{FileSearch, FindTab};

pub const FIND_PANEL_TAG: &str = "shell/islands/main/find";
pub const FIND_DIVIDER_TAG: &str = "shell/islands/main/find/divider-side";
pub const FIND_INPUT_TAG: &str = "shell/islands/main/find/input";
pub const FIND_RESULTS_TAG: &str = "shell/islands/main/find/results";
pub const FIND_PANEL_WIDTH: f32 = 320.;
const HEADER_HEIGHT: f32 = 48.;
const SIDE_INSET: f32 = 16.;
const INPUT_HEIGHT: f32 = 32.;
const CHIP_HEIGHT: f32 = 24.;
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(200);
const LOCAL_LIMIT: usize = 100;
const POST_SEARCH_LIMIT: usize = 5000;
const FILTER_SCAN_LIMIT: usize = 500;
const SENDER_SCAN_LIMIT: usize = 200;

#[derive(Clone)]
pub enum FindPanelEvent {
    Close,
    Jump(MessageJump),
    /// For a screen reader only.
    Say(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Idle,
    Loading,
    Ready,
    Failed,
}

/// What Teams found for the current search.
enum ServerHits {
    Waiting,
    Found(Vec<FindHit>),
    Failed,
}

/// An open post with its replies, the only place a search in it looks at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindPost {
    pub root_id: String,
    /// The channel has the Threads layout, which calls a post a thread.
    pub is_thread: bool,
}

impl FindPost {
    fn holds(&self, hit: &FindHit) -> bool {
        hit.message_id == self.root_id || hit.root_message_id.as_ref() == Some(&self.root_id)
    }
}

pub struct FindPanel {
    app: Entity<AppState>,
    selection: Selection,
    post: Option<FindPost>,
    input: Entity<InputState>,
    query: String,
    tab: FindTab,
    files: FileSearch,
    filters: FindFilters,
    senders: Vec<Sender>,
    local_hits: Vec<FindHit>,
    /// Pending local search, cleared when the results arrive.
    local_search: Option<Task<()>>,
    server_hits: ServerHits,
    hits: Vec<FindHit>,
    status: Status,
    generation: u64,
    /// The generation that `hits` and `status` belong to.
    searched: u64,
    current_index: Option<usize>,
    search_session: SearchSession,
    scroll: ScrollHandle,
    _subscription: Subscription,
}

impl EventEmitter<FindPanelEvent> for FindPanel {}

impl FindPanel {
    pub fn new(
        app: Entity<AppState>,
        selection: Selection,
        post: Option<FindPost>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let searched = (selection.clone(), post.clone());
        let input = localized_input(
            move || panel_title(&searched.0, searched.1.as_ref()),
            window,
            cx,
        );
        let subscription = cx.subscribe_in(&input, window, Self::on_input);
        let senders = senders_of(app.read(cx), selection.conversation_id());
        FindPanel {
            app,
            selection,
            post,
            input,
            query: String::new(),
            tab: FindTab::default(),
            files: FileSearch::default(),
            filters: FindFilters::default(),
            senders,
            local_hits: Vec::new(),
            local_search: None,
            server_hits: ServerHits::Found(Vec::new()),
            hits: Vec::new(),
            status: Status::Idle,
            generation: 0,
            searched: 0,
            current_index: None,
            search_session: SearchSession::new(),
            scroll: ScrollHandle::new(),
            _subscription: subscription,
        }
    }

    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    pub fn post(&self) -> Option<&FindPost> {
        self.post.as_ref()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    fn on_input(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                let text = input.read(cx).value();
                self.look_for(text.trim(), cx);
            }
            InputEvent::PressEnter { shift, .. } if self.tab == FindTab::Messages => {
                self.step(*shift, cx)
            }
            _ => {}
        }
    }

    /// A space more at the end leaves the hits as they are.
    fn look_for(&mut self, query: &str, cx: &mut Context<Self>) {
        if self.query != query {
            self.query = query.to_owned();
            self.schedule_search(cx);
        }
    }

    fn step(&mut self, backwards: bool, cx: &mut Context<Self>) {
        // The hits are still those of the text before.
        if self.searched != self.generation {
            return;
        }
        if let Some(index) = step_index(self.current_index, self.hits.len(), backwards) {
            self.pick(index, cx);
            cx.emit(FindPanelEvent::Say(self.spoken_step(index)));
        }
    }

    /// Without the message: it says itself when the jump arrives there.
    fn spoken_step(&self, index: usize) -> String {
        let (today, offset) = today_and_offset();
        let time = spoken_time(self.hits[index].sent_at, today, offset);
        joined([self.spoken_position(index), time])
    }

    fn spoken_position(&self, index: usize) -> String {
        let (position, total) = ((index + 1).to_string(), self.hits.len().to_string());
        let place = [("position", position.as_str()), ("total", total.as_str())];
        tr_with("conversation.pin.position", &place)
    }

    fn pick_message(&mut self, message_id: &str, cx: &mut Context<Self>) {
        let mut hits = self.hits.iter();
        if let Some(index) = hits.position(|hit| hit.message_id == message_id) {
            self.pick(index, cx);
        }
    }

    fn pick(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(hit) = self.hits.get(index) else {
            return;
        };
        self.current_index = Some(index);
        self.scroll.scroll_to_item(index);
        cx.emit(FindPanelEvent::Jump(MessageJump {
            selection: self.selection.clone(),
            message_id: hit.message_id.clone(),
            root_message_id: hit.root_message_id.clone(),
        }));
        cx.notify();
    }

    fn update_filters(&mut self, change: impl FnOnce(&mut FindFilters), cx: &mut Context<Self>) {
        change(&mut self.filters);
        self.schedule_search(cx);
        cx.notify();
    }

    fn schedule_search(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        // Hits of the text before would come back while the new search waits.
        self.local_search = None;
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            this.update(cx, |panel, cx| {
                if panel.generation == generation {
                    panel.run_search(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        self.searched = self.generation;
        self.current_index = None;
        self.local_search = None;
        self.hits.clear();
        self.local_hits.clear();
        self.server_hits = ServerHits::Found(Vec::new());
        self.files.clear();
        if self.query.is_empty() && !self.is_filtered() {
            self.status = Status::Idle;
            cx.notify();
            return;
        }
        if self.tab == FindTab::Files {
            self.search_files(cx);
            return;
        }
        let (store, engine, my_id) = {
            let state = self.app.read(cx);
            (
                state.store.clone(),
                state.engine.clone(),
                state.directory.me.as_ref().map(|me| me.user_id.clone()),
            )
        };
        let (today, offset) = today_and_offset();
        let conversation_id = self.selection.conversation_id().to_owned();
        let sent = self.filters.date.map(|range| range.times(today));
        // A single letter can match most of the stored messages, which takes seconds.
        let (query, filters) = (self.query.clone(), self.filters.clone());
        let post = self.post.clone();
        let search = cx.background_spawn(async move {
            let found = match &post {
                Some(post) => post_hits(
                    &store,
                    &conversation_id,
                    post,
                    &query,
                    sent,
                    my_id.as_deref(),
                ),
                None => local_hits(&store, &conversation_id, &query, sent, my_id.as_deref()),
            };
            found
                .into_iter()
                .filter(|hit| filters.admits(hit, today, offset))
                .collect::<Vec<FindHit>>()
        });
        self.local_search = Some(cx.spawn(async move |this, cx| {
            let hits = search.await;
            this.update(cx, |panel, cx| {
                panel.local_search = None;
                panel.local_hits = hits;
                panel.show_hits(cx);
            })
            .ok();
        }));
        self.status = Status::Loading;
        cx.notify();
        let Some(engine) = engine else {
            return;
        };
        self.server_hits = ServerHits::Waiting;
        let request = QueryRequest::new(self.query.clone(), QueryScope::Messages)
            .with_filters(self.filters.server_filters(&self.selection, today));
        let search_session = self.search_session.clone();
        let generation = self.generation;
        let receiver =
            runtime::spawn(async move { engine.server_query(&search_session, &request).await });
        cx.spawn(async move |this, cx| {
            let results = match receiver.await {
                Ok(Ok(results)) => Some(results),
                _ => None,
            };
            this.update(cx, |panel, cx| {
                panel.apply_server(generation, today, results, cx)
            })
            .ok();
        })
        .detach();
    }

    fn apply_server(
        &mut self,
        generation: u64,
        today: NaiveDate,
        results: Option<QueryResults>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            return;
        }
        let Some(results) = results else {
            self.server_hits = ServerHits::Failed;
            self.show_hits(cx);
            return;
        };
        let offset = app_base::format::Zone::Local;
        let conversation_id = self.selection.conversation_id();
        let server: Vec<FindHit> = results
            .messages
            .items
            .iter()
            .filter(|message| message.conversation_id == conversation_id)
            .filter_map(from_server)
            .filter(|hit| self.post.as_ref().is_none_or(|post| post.holds(hit)))
            .filter(|hit| self.filters.admits(hit, today, offset))
            .collect();
        self.server_hits = ServerHits::Found(server);
        self.show_hits(cx);
    }

    /// Local and server results can arrive in either order.
    fn show_hits(&mut self, cx: &mut Context<Self>) {
        let server = match &self.server_hits {
            ServerHits::Found(hits) => hits.clone(),
            ServerHits::Waiting | ServerHits::Failed => Vec::new(),
        };
        let current = self
            .current_index
            .and_then(|index| self.hits.get(index))
            .map(|hit| hit.message_id.clone());
        self.hits = merge(self.local_hits.clone(), server);
        self.current_index = current.and_then(|message_id| {
            self.hits
                .iter()
                .position(|hit| hit.message_id == message_id)
        });
        self.status = match self.server_hits {
            _ if self.local_search.is_some() => Status::Loading,
            ServerHits::Waiting => Status::Loading,
            ServerHits::Failed if self.hits.is_empty() => Status::Failed,
            ServerHits::Failed | ServerHits::Found(_) => Status::Ready,
        };
        self.say_outcome(cx);
        cx.notify();
    }

    /// Whether a filter of the tab is on.
    fn is_filtered(&self) -> bool {
        match self.tab {
            FindTab::Messages => self.filters.is_active(),
            FindTab::Files => {
                self.filters.from.is_some()
                    || self.filters.date.is_some()
                    || self.files.kind.is_some()
            }
        }
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .pl(px(SIDE_INSET))
            .pr(px(12.))
            .items_center()
            .justify_between()
            .child(
                read_heading(
                    "find-title",
                    panel_title(&self.selection, self.post.as_ref()),
                )
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                div()
                    .id("find-close")
                    .size(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::row_hover()))
                    .icon_button_named(tr("common.close"))
                    .child(icon(IconName::Close, 14., theme::text_muted()))
                    .on_press(cx.listener(|_, _, _, cx| cx.emit(FindPanelEvent::Close))),
            )
    }

    fn search_row(&self) -> impl IntoElement {
        h_flex()
            .debug_selector(|| FIND_INPUT_TAG.into())
            .mx(px(SIDE_INSET))
            .h(px(INPUT_HEIGHT))
            .flex_none()
            .px(px(10.))
            .gap(px(8.))
            .items_center()
            .rounded(px(6.))
            .bg(theme::surface_raised())
            .child(icon(IconName::Search, 14., theme::text_muted()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.input).appearance(false).bordered(false)),
            )
    }

    fn chips(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = cx.weak_entity();
        let bar = h_flex()
            .px(px(SIDE_INSET))
            .pt(px(8.))
            .flex_none()
            .flex_wrap()
            .gap(px(6.))
            .child(self.tab_chip(cx))
            .child(self.from_chip(panel.clone()))
            .child(self.date_chip(panel));
        if self.tab == FindTab::Files {
            return bar.child(self.kind_chip(cx));
        }
        bar.child(self.toggle_chip(
            "find-has-attachment",
            has_attachment_label(),
            self.filters.has_attachment,
            |filters| filters.has_attachment = !filters.has_attachment,
            cx,
        ))
        .child(self.toggle_chip(
            "find-mentions",
            mentions_label(),
            self.filters.mentions_me,
            |filters| filters.mentions_me = !filters.mentions_me,
            cx,
        ))
    }

    fn from_chip(&self, panel: WeakEntity<FindPanel>) -> impl IntoElement {
        let selected = self.filters.from.clone();
        let filter = match self.tab {
            FindTab::Messages => from_label(),
            FindTab::Files => tr("search_page.modified_by"),
        };
        let name = selected.as_ref().map(|sender| sender.name.clone());
        let senders = self.senders.clone();
        chip_button("find-from", filter, name).dropdown_menu(move |menu, _, _| {
            senders.iter().fold(menu, |menu, sender| {
                let checked = selected
                    .as_ref()
                    .is_some_and(|chosen| same_user(&chosen.user_id, &sender.user_id));
                let (panel, sender) = (panel.clone(), sender.clone());
                menu.item(
                    PopupMenuItem::new(sender.name.clone())
                        .checked(checked)
                        .on_click(move |_, _, cx| {
                            let pick = (!checked).then(|| sender.clone());
                            panel
                                .update(cx, |panel, cx| {
                                    panel.update_filters(|filters| filters.from = pick, cx)
                                })
                                .ok();
                        }),
                )
            })
        })
    }

    fn date_chip(&self, panel: WeakEntity<FindPanel>) -> impl IntoElement {
        let selected = self.filters.date;
        let chip = chip_button("find-date", date_label(), selected.map(DateRange::label));
        DateFilter::new(chip, selected, move |range, _, cx| {
            panel
                .update(cx, |panel, cx| {
                    panel.update_filters(|filters| filters.date = range, cx)
                })
                .ok();
        })
    }

    fn toggle_chip(
        &self,
        id: &'static str,
        label: String,
        selected: bool,
        change: fn(&mut FindFilters),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .h(px(CHIP_HEIGHT))
            .px(px(12.))
            .flex()
            .flex_none()
            .items_center()
            .rounded_full()
            .cursor_pointer()
            .text_size(theme::text_small())
            .when(selected, |chip| {
                chip.bg(theme::accent()).text_color(theme::on_accent())
            })
            .when(!selected, |chip| {
                chip.bg(theme::surface_raised())
                    .text_color(theme::text_soft())
                    .hover(|chip| chip.bg(theme::border_strong()))
            })
            .button_named(label.clone())
            .aria_toggled(selected.into())
            .child(label)
            .on_press(cx.listener(move |panel, _, _, cx| panel.update_filters(change, cx)))
    }

    fn message_line(&self) -> Option<String> {
        let no_results = || {
            if self.is_filtered() && !self.query.is_empty() {
                no_results_with_filters(&self.query)
            } else {
                match self.selection {
                    Selection::Chat(_) => no_results_chat(),
                    Selection::Channel(_) => match &self.post {
                        Some(post) if post.is_thread => tr("state.find.no_results_thread"),
                        Some(_) => tr("state.find.no_results_post"),
                        None => no_results_channel(),
                    },
                }
            }
        };
        let is_empty = self.hits.is_empty() && self.files.shown.is_empty();
        match self.status {
            Status::Idle => Some(empty_hint(&self.selection, self.post.as_ref())),
            Status::Failed => Some(load_error()),
            Status::Loading if is_empty => Some(loading()),
            Status::Ready if is_empty => Some(no_results()),
            _ => None,
        }
    }

    /// How much the search found, once no answer is missing.
    fn say_outcome(&self, cx: &mut Context<Self>) {
        if !matches!(self.status, Status::Ready | Status::Failed) {
            return;
        }
        let count = self.hits.len() + self.files.shown.len();
        let found = counted(&tr("fun_picker.results"), count);
        cx.emit(FindPanelEvent::Say(self.message_line().unwrap_or(found)));
    }

    fn results(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (today, offset) = today_and_offset();
        let mut list = v_flex().w_full().pt(px(8.)).pb(px(SIDE_INSET));
        if let Some(message) = self.message_line() {
            list = list.child(
                read_text("find-message", message)
                    .px(px(SIDE_INSET))
                    .py(px(8.))
                    .text_size(theme::text_label())
                    .text_color(theme::text_muted()),
            );
        }
        let mut index = 0;
        for group in group_by_month(&self.hits, today, offset) {
            list = list.child(month_heading(group.label));
            for hit in group.hits {
                list = list.child(self.hit_row(&hit, index, today, offset, cx));
                index += 1;
            }
        }
        list = list.children(self.file_rows());
        div()
            .debug_selector(|| FIND_RESULTS_TAG.into())
            .id("find-results")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scrollbar()
            .track_scroll(&self.scroll)
            .child(list)
    }

    fn hit_row(
        &self,
        hit: &FindHit,
        index: usize,
        today: NaiveDate,
        offset: app_base::format::Zone,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let current = self.current_index == Some(index);
        let marks: Vec<(Range<usize>, HighlightStyle)> = hit
            .highlights
            .iter()
            .filter(|range| is_valid_highlight_range(&hit.text, range))
            .map(|range| {
                (
                    range.clone(),
                    HighlightStyle {
                        color: Some(theme::accent_text()),
                        font_weight: Some(FontWeight::SEMIBOLD),
                        ..Default::default()
                    },
                )
            })
            .collect();
        let message_id = hit.message_id.clone();
        v_flex()
            .id(format!("find-hit-{message_id}"))
            .button_named(spoken_hit(hit, today, offset))
            .when(current, |row| {
                row.aria_description(self.spoken_position(index))
            })
            .mx(px(8.))
            .px(px(8.))
            .py(px(8.))
            .gap(px(2.))
            .rounded(px(6.))
            .cursor_pointer()
            .when(current, |row| row.bg(theme::selection()))
            .when(!current, |row| row.hover(|row| row.bg(theme::row_hover())))
            .child(
                h_flex()
                    .gap(px(8.))
                    .text_size(theme::text_small())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(hit.sender_name.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(theme::text_muted())
                            .child(format::list_time_label(hit.sent_at, today, offset)),
                    ),
            )
            .child(
                div()
                    .text_size(theme::text_label())
                    .text_color(theme::text_soft())
                    .line_clamp(2)
                    .text_ellipsis()
                    .child(StyledText::new(hit.text.clone()).with_highlights(marks)),
            )
            .on_press(cx.listener(move |panel, _, _, cx| panel.pick_message(&message_id, cx)))
    }
}

impl Render for FindPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .debug_selector(|| FIND_PANEL_TAG.into())
            .h_full()
            .items_start()
            .bg(theme::surface())
            .capture_action(cx.listener(|_, _: &Escape, _, cx| {
                cx.emit(FindPanelEvent::Close);
                cx.stop_propagation();
            }))
            .child(
                div()
                    .debug_selector(|| FIND_DIVIDER_TAG.into())
                    .w(px(1.))
                    .h_full()
                    .flex_none()
                    .bg(theme::border()),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(self.header(cx))
                    .child(self.search_row())
                    .child(self.chips(cx))
                    .child(self.results(cx)),
            )
    }
}

fn is_valid_highlight_range(text: &str, range: &Range<usize>) -> bool {
    range.start <= range.end && text.get(range.clone()).is_some()
}

fn spoken_hit(hit: &FindHit, today: NaiveDate, offset: app_base::format::Zone) -> String {
    let time = spoken_time(hit.sent_at, today, offset);
    joined([hit.sender_name.clone(), hit.text.clone(), time])
}

/// The month above a row tells the year, but only to those who see it.
fn spoken_time(at: DateTime<Utc>, today: NaiveDate, offset: app_base::format::Zone) -> String {
    let day = offset.at(at).date_naive();
    if day.year() == today.year() {
        format::list_time_label(at, today, offset)
    } else {
        format::date_label(day)
    }
}

/// Shows the name of its filter, or what is chosen there.
fn chip_button(id: &'static str, filter: String, chosen: Option<String>) -> Button {
    let selected = chosen.is_some();
    let spoken = joined([filter.clone(), chosen.clone().unwrap_or_default()]);
    Button::new(id)
        .ghost()
        .compact()
        .accessibility_label(spoken)
        .label(chosen.unwrap_or(filter))
        .dropdown_caret(true)
        .rounded(px(CHIP_HEIGHT / 2.))
        .h(px(CHIP_HEIGHT))
        .text_size(theme::text_small())
        .when(selected, |chip| {
            chip.bg(theme::accent()).text_color(theme::on_accent())
        })
        .when(!selected, |chip| {
            chip.bg(theme::surface_raised())
                .text_color(theme::text_soft())
        })
}

fn month_heading(label: String) -> AnyElement {
    read_heading(format!("find-month-{label}"), label)
        .px(px(SIDE_INSET))
        .pt(px(12.))
        .pb(px(4.))
        .text_size(theme::text_small())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_muted())
        .into_any_element()
}

fn empty_hint(selection: &Selection, post: Option<&FindPost>) -> String {
    tr(match (selection, post) {
        (_, Some(post)) if post.is_thread => "state.find.empty_hint_thread",
        (_, Some(_)) => "state.find.empty_hint_post",
        (Selection::Chat(_), None) => "state.find.empty_hint",
        (Selection::Channel(_), None) => "state.find.empty_hint_channel",
    })
}

pub fn panel_title(selection: &Selection, post: Option<&FindPost>) -> String {
    match (selection, post) {
        (_, Some(post)) if post.is_thread => tr("state.find.find_in_thread"),
        (_, Some(_)) => tr("state.find.find_in_post"),
        (Selection::Chat(_), None) => find_in_chat(),
        (Selection::Channel(_), None) => find_in_channel(),
    }
}

fn today_and_offset() -> (NaiveDate, app_base::format::Zone) {
    (Local::now().date_naive(), app_base::format::Zone::Local)
}

fn local_hits(
    store: &Store,
    conversation_id: &str,
    query: &str,
    sent: Option<Range<DateTime<Utc>>>,
    my_id: Option<&str>,
) -> Vec<FindHit> {
    if query.is_empty() {
        let before = sent.map(|sent| sent.end);
        return store
            .messages(conversation_id, before, FILTER_SCAN_LIMIT)
            .unwrap_or_default()
            .iter()
            .filter(|record| !record.deleted)
            .map(|record| from_record(record, my_id))
            .collect();
    }
    let found = store
        .search_messages_sent(query, Some(conversation_id), sent, LOCAL_LIMIT)
        .unwrap_or_default();
    let message_ids: Vec<String> = found.iter().map(|hit| hit.message_id.clone()).collect();
    let records = store
        .messages_by_id(conversation_id, &message_ids)
        .unwrap_or_default();
    found
        .iter()
        .map(|hit| from_local(hit, records.get(&hit.message_id), my_id))
        .collect()
}

/// The hits in one post: a search of the whole channel may leave some of them behind its limit.
fn post_hits(
    store: &Store,
    conversation_id: &str,
    post: &FindPost,
    query: &str,
    sent: Option<Range<DateTime<Utc>>>,
    my_id: Option<&str>,
) -> Vec<FindHit> {
    if query.is_empty() {
        return store
            .thread_messages(conversation_id, &post.root_id)
            .unwrap_or_default()
            .iter()
            .filter(|record| !record.deleted)
            .map(|record| from_record(record, my_id))
            .collect();
    }
    let found = store
        .search_messages_sent(query, Some(conversation_id), sent, POST_SEARCH_LIMIT)
        .unwrap_or_default();
    let records: HashMap<String, MessageRecord> = store
        .thread_messages(conversation_id, &post.root_id)
        .unwrap_or_default()
        .into_iter()
        .map(|record| (record.message_id.clone(), record))
        .collect();
    found
        .iter()
        .filter_map(|hit| {
            let record = records.get(&hit.message_id)?;
            Some(from_local(hit, Some(record), my_id))
        })
        .collect()
}

fn senders_of(state: &AppState, conversation_id: &str) -> Vec<Sender> {
    let my_id = state.directory.me.as_ref().map(|me| me.user_id.as_str());
    let is_me = |user_id: &str| my_id.is_some_and(|my_id| same_user(my_id, user_id));
    let mut senders: Vec<Sender> = Vec::new();
    let mut push = |user_id: &str, name: &str| {
        if name.is_empty() || is_me(user_id) {
            return;
        }
        if senders
            .iter()
            .any(|sender| same_user(&sender.user_id, user_id))
        {
            return;
        }
        senders.push(Sender {
            user_id: user_id.to_owned(),
            name: name.to_owned(),
        });
    };
    if let Some(chat) = state
        .sidebar
        .chats
        .iter()
        .find(|chat| chat.id == conversation_id)
    {
        for member in chat.members.iter().chain(&chat.bots) {
            if let Some(user_id) = &member.user_id {
                push(user_id, &member.display_name);
            }
        }
    }
    for record in state
        .store
        .messages(conversation_id, None, SENDER_SCAN_LIMIT)
        .unwrap_or_default()
        .iter()
        .rev()
    {
        if let (Some(user_id), Some(name)) = (sender_of(record), &record.sender_name) {
            push(&user_id, name);
        }
    }
    senders.sort_by_cached_key(|sender| store::name_sort_key(&sender.name));
    senders
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{
        AnyWindowHandle, AppContext as _, Bounds, Entity, Focusable as _, Pixels, TestAppContext,
        VisualTestContext, WindowOptions,
    };
    use store::Store;
    use teams_core::substrate_search::{QueryResults, SearchMessage};

    use super::{
        FILTER_SCAN_LIMIT, FIND_PANEL_TAG, FindPanel, FindPanelEvent, FindPost, ServerHits, Status,
    };
    use crate::app_state::{AppState, Selection};
    use app_ui_kit::search_filters::DateRange;

    #[gpui_kit::test]
    fn find_in_channel_shows_cached_and_older_server_posts_for_a_number(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let channel = "19:reviews@thread.tacv2";
        crate::views::attachment_tray::add_channel(&store, channel);
        store
            .upsert_messages(&[store::MessageRecord {
                conversation_id: channel.into(),
                message_id: "recent".into(),
                body_html: "<p>Please review PR #48217</p>".into(),
                created_at: chrono::Utc::now(),
                ..Default::default()
            }])
            .unwrap();
        let panel = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store, Default::default()));
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    FindPanel::new(app, Selection::Channel(channel.into()), None, window, cx)
                })
            })
            .unwrap()
            .1
        });
        let mut events = cx.events(&panel);
        panel.update(cx, |panel, cx| {
            panel.query = "48217".into();
            panel.run_search(cx);
        });
        cx.run_until_parked();
        panel.update(cx, |panel, cx| {
            assert_eq!(panel.hits.len(), 1);
            let post = |thread: &str, id: &str| SearchMessage {
                conversation_id: thread.into(),
                message_id: id.into(),
                sent_at: Some(chrono::Utc::now() - chrono::Duration::days(60)),
                highlighted_summary: Some("Opened PR <c0>48217</c0>".into()),
                ..Default::default()
            };
            let mut results = QueryResults::default();
            results.messages.items = vec![
                post(channel, "recent"),
                SearchMessage {
                    root_message_id: Some("root".into()),
                    ..post(channel, "older")
                },
                post("19:other@thread.tacv2", "unrelated"),
            ];
            panel.apply_server(
                panel.generation,
                chrono::Local::now().date_naive(),
                Some(results),
                cx,
            );
            assert_eq!(panel.hits.len(), 2);
            assert_eq!(panel.hits[0].message_id, "recent");
            assert_eq!(panel.hits[1].message_id, "older");
            let older = &panel.hits[1];
            assert_eq!(&older.text[older.highlights[0].clone()], "48217");
            panel.pick(1, cx);
        });
        let jump = std::iter::from_fn(|| events.try_recv().ok())
            .find_map(|event| match event {
                FindPanelEvent::Jump(jump) => Some(jump),
                _ => None,
            })
            .expect("a jump to the older reply");
        assert_eq!(jump.selection, Selection::Channel(channel.into()));
        assert_eq!(jump.message_id, "older");
        assert_eq!(jump.root_message_id.as_deref(), Some("root"));
    }

    #[gpui_kit::test]
    fn a_date_reaches_posts_behind_many_newer_ones(cx: &mut TestAppContext) {
        let (_, panel) = open_panel(cx);
        let day = days_ago(40).with_timezone(&chrono::Local).date_naive();
        for query in ["", "release"] {
            panel.update(cx, |panel, cx| {
                panel.query = query.into();
                panel.filters.date = Some(DateRange::Between(day, day));
                panel.run_search(cx);
            });
            cx.run_until_parked();
            panel.update(cx, |panel, _| assert_eq!(found(panel), ["old"], "{query}"));
        }
    }

    #[gpui_kit::test]
    fn an_answer_of_teams_after_a_step_says_the_new_number(cx: &mut TestAppContext) {
        let _english = crate::i18n::locale_test_lock();
        let (_, panel) = open_panel(cx);
        let mut events = cx.events(&panel);
        let mut said = || {
            let events = std::iter::from_fn(|| events.try_recv().ok());
            events
                .filter_map(|event| match event {
                    FindPanelEvent::Say(words) => Some(words),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let day = days_ago(40).with_timezone(&chrono::Local).date_naive();
        panel.update(cx, |panel, cx| {
            panel.query = "release".into();
            panel.filters.date = Some(DateRange::Between(day, day));
            panel.run_search(cx);
        });
        cx.run_until_parked();
        assert_eq!(said(), ["Results: 1"]);

        panel.update(cx, |panel, cx| {
            panel.server_hits = ServerHits::Waiting;
            panel.show_hits(cx);
            panel.step(false, cx);
        });
        let step = said();
        assert_eq!(step.len(), 1, "no number before Teams answers: {step:?}");
        assert!(step[0].starts_with("1 of 1, "), "{step:?}");

        let mut results = QueryResults::default();
        results.messages.items = vec![SearchMessage {
            conversation_id: CHANNEL.into(),
            message_id: "older".into(),
            sent_at: Some(days_ago(40)),
            ..Default::default()
        }];
        let today = chrono::Local::now().date_naive();
        panel.update(cx, |panel, cx| {
            panel.apply_server(panel.generation, today, Some(results), cx)
        });
        assert_eq!(said(), ["Results: 2"]);
    }

    #[gpui_kit::test]
    fn enter_waits_for_the_hits_of_the_new_text(cx: &mut TestAppContext) {
        let (_, panel) = open_panel(cx);
        panel.update(cx, |panel, cx| {
            panel.query = "release".into();
            panel.run_search(cx);
        });
        cx.run_until_parked();
        let mut events = cx.events(&panel);
        let mut jumps_after = |query: &str| {
            panel.update(cx, |panel, cx| {
                panel.look_for(query, cx);
                panel.step(false, cx);
            });
            let events = std::iter::from_fn(|| events.try_recv().ok());
            events
                .filter(|event| matches!(event, FindPanelEvent::Jump(_)))
                .count()
        };
        // As after a space more at the end, which is no new text.
        assert_eq!(jumps_after("release"), 1);
        assert_eq!(
            jumps_after("releasex"),
            0,
            "a jump to a hit of the old text"
        );
    }

    #[test]
    fn a_hit_of_another_year_says_its_year() {
        let time = |date: &str| {
            let at = format!("{date}T12:00:00Z").parse().unwrap();
            let today = chrono::NaiveDate::from_ymd_opt(2026, 2, 20).unwrap();
            super::spoken_time(at, today, app_base::format::Zone::Local)
        };
        assert!(!time("2026-01-03").contains("2026"));
        assert!(time("2025-10-03").contains("2025"));
    }

    #[gpui_kit::test]
    fn a_search_in_a_post_finds_only_the_post_and_its_replies(cx: &mut TestAppContext) {
        let (_, panel) = open_panel(cx);
        let reply = |id: &str, root: &str| store::MessageRecord {
            conversation_id: CHANNEL.into(),
            message_id: id.into(),
            reply_to_id: Some(root.into()),
            body_html: "<p>Release</p>".into(),
            created_at: days_ago(1),
            ..Default::default()
        };
        for query in ["", "release"] {
            panel.update(cx, |panel, cx| {
                let store = &panel.app.read(cx).store;
                store
                    .upsert_messages(&[reply("mine", "old"), reply("theirs", "new-1")])
                    .unwrap();
                panel.post = Some(FindPost {
                    root_id: "old".into(),
                    is_thread: false,
                });
                panel.query = query.into();
                panel.filters.date = Some(DateRange::Between(
                    days_ago(50).with_timezone(&chrono::Local).date_naive(),
                    chrono::Local::now().date_naive(),
                ));
                panel.run_search(cx);
            });
            cx.run_until_parked();
            panel.update(cx, |panel, cx| {
                assert_eq!(found(panel), ["mine", "old"], "{query}");
                let from_teams = |id: &str, root: &str| SearchMessage {
                    conversation_id: CHANNEL.into(),
                    message_id: id.into(),
                    root_message_id: Some(root.into()),
                    sent_at: Some(days_ago(2)),
                    ..Default::default()
                };
                let mut results = QueryResults::default();
                results.messages.items = vec![
                    from_teams("not-stored", "old"),
                    from_teams("other", "new-1"),
                ];
                let today = chrono::Local::now().date_naive();
                panel.apply_server(panel.generation, today, Some(results), cx);
                assert_eq!(found(panel), ["mine", "not-stored", "old"], "{query}");
            });
        }
    }

    #[gpui_kit::test]
    fn a_changed_search_drops_the_one_before(cx: &mut TestAppContext) {
        let (_, panel) = open_panel(cx);
        panel.update(cx, |panel, cx| {
            panel.query = "release".into();
            panel.run_search(cx);
            panel.query = "releases of".into();
            panel.schedule_search(cx);
        });
        cx.run_until_parked();
        panel.update(cx, |panel, _| assert!(panel.hits.is_empty()));
    }

    #[gpui_kit::test]
    fn an_answer_of_teams_before_the_stored_hits_joins_them(cx: &mut TestAppContext) {
        let (_, panel) = open_panel(cx);
        let day = days_ago(40).with_timezone(&chrono::Local).date_naive();
        for answered in [true, false] {
            panel.update(cx, |panel, cx| {
                panel.query = "release".into();
                panel.filters.date = Some(DateRange::Between(day, day));
                panel.run_search(cx);
                let mut results = QueryResults::default();
                results.messages.items = vec![SearchMessage {
                    conversation_id: CHANNEL.into(),
                    message_id: "server".into(),
                    sent_at: Some(days_ago(40) + chrono::Duration::milliseconds(1)),
                    ..Default::default()
                }];
                let results = answered.then_some(results);
                panel.apply_server(panel.generation, day, results, cx);
                assert_eq!(panel.status, Status::Loading);
            });
            cx.run_until_parked();
            panel.update(cx, |panel, _| {
                let expected: &[&str] = if answered {
                    &["server", "old"]
                } else {
                    &["old"]
                };
                assert_eq!(found(panel), expected);
                assert_eq!(panel.status, Status::Ready);
            });
        }
    }

    #[gpui_kit::test]
    fn an_answer_after_midnight_keeps_the_day_of_the_search(cx: &mut TestAppContext) {
        let (_, panel) = open_panel(cx);
        let sent_at = days_ago(1);
        let day_of_search = sent_at.with_timezone(&chrono::Local).date_naive();
        let mut results = QueryResults::default();
        results.messages.items = vec![SearchMessage {
            conversation_id: CHANNEL.into(),
            message_id: "late".into(),
            sent_at: Some(sent_at),
            ..Default::default()
        }];
        panel.update(cx, |panel, cx| {
            panel.filters.date = Some(DateRange::Today);
            panel.apply_server(panel.generation, day_of_search, Some(results), cx);
            assert_eq!(found(panel), ["late"]);
        });
    }

    #[gpui_kit::test]
    fn own_dates_come_from_the_date_chip(cx: &mut TestAppContext) {
        let (window, panel) = open_panel(cx);
        let mut cx = VisualTestContext::from_window(window, cx);
        let today = chrono::Local::now().date_naive();
        cx.update(|window, cx| {
            window.activate_window();
            panel.update(cx, |panel, cx| panel.focus(window, cx));
        });
        let choices = [
            (
                vec!["date-filter/from".into(), day_tag(today), APPLY.into()],
                true,
            ),
            (vec!["date-filter/clear".into()], false),
        ];
        for (clicks, applied) in choices {
            click("date-filter/chip", &mut cx);
            for tag in clicks {
                click(&tag, &mut cx);
            }
            cx.update(|window, cx| {
                let panel = panel.read(cx);
                let range = applied.then_some(DateRange::Between(today, today));
                assert_eq!(panel.filters.date, range);
                assert!(panel.input.focus_handle(cx).is_focused(window));
            });
        }
        click("date-filter/chip", &mut cx);
        cx.simulate_keystrokes("escape");
        assert!(bounds_of(APPLY, &mut cx).is_none());
        let still_there = bounds_of(FIND_PANEL_TAG, &mut cx).is_some();
        assert!(still_there, "escape closes the popover only");
    }

    const CHANNEL: &str = "19:reviews@thread.tacv2";
    const APPLY: &str = "date-filter/apply";

    fn day_tag(day: chrono::NaiveDate) -> String {
        format!("date-filter-day-{day}")
    }

    fn found(panel: &FindPanel) -> Vec<&str> {
        let hits = panel.hits.iter();
        hits.map(|hit| hit.message_id.as_str()).collect()
    }

    fn click(tag: &str, cx: &mut VisualTestContext) {
        let bounds = bounds_of(tag, cx).expect(tag);
        cx.simulate_click(bounds.center(), Default::default());
    }

    /// Two frames: a popover shows up one after its chip.
    fn bounds_of(tag: &str, cx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
        for _ in 0..2 {
            cx.run_until_parked();
            cx.update(|window, _| window.refresh());
        }
        cx.run_until_parked();
        cx.debug_bounds(tag.to_owned().leak())
    }

    fn days_ago(days: i64) -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now() - chrono::Duration::days(days)
    }

    /// On a channel with one old post and more new ones than one scan reads.
    fn open_panel(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<FindPanel>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::views::attachment_tray::add_channel(&store, CHANNEL);
        let post = |id: String, days| store::MessageRecord {
            conversation_id: CHANNEL.into(),
            message_id: id,
            body_html: "<p>Release</p>".into(),
            created_at: days_ago(days),
            ..Default::default()
        };
        let mut posts: Vec<_> = (0..=FILTER_SCAN_LIMIT)
            .map(|index| post(format!("new-{index}"), 0))
            .collect();
        posts.push(post("old".into(), 40));
        store.upsert_messages(&posts).unwrap();
        cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store, Default::default()));
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    FindPanel::new(app, Selection::Channel(CHANNEL.into()), None, window, cx)
                })
            })
            .unwrap()
        })
    }

    #[test]
    fn highlight_range_validation_rejects_inverted_and_mid_utf8_ranges() {
        use super::is_valid_highlight_range;

        // "café 😀" bytes: 'c'(0) 'a'(1) 'f'(2) 'é'(3..5) ' '(5) '😀'(6..10)
        let text = "café 😀";
        assert!(is_valid_highlight_range(text, &(0..5)));
        assert!(is_valid_highlight_range(text, &(3..5)));
        assert!(is_valid_highlight_range(text, &(6..10)));
        // Inverted range
        assert!(!is_valid_highlight_range(text, &(5..2)));
        // Mid-UTF-8 start or end
        assert!(!is_valid_highlight_range(text, &(4..5)));
        assert!(!is_valid_highlight_range(text, &(0..4)));
        assert!(!is_valid_highlight_range(text, &(6..8)));
        // Out of bounds
        assert!(!is_valid_highlight_range(text, &(0..11)));
    }
}
