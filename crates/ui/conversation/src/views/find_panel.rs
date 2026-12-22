use std::time::Duration;

use crate::i18n::tr;
use chrono::{Local, NaiveDate};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::Store;
use teams_core::substrate_search::{QueryRequest, QueryResults, QueryScope, SearchSession};

use super::widgets::icon;
use crate::app_state::{AppState, MessageJump, Selection};
use crate::find_in_chat::{
    DateRange, FindFilters, FindHit, Sender, date_label, empty_hint, find_in_channel, find_in_chat,
    from_label, from_local, from_record, from_server, group_by_month, has_attachment_label,
    load_error, loading, mentions_label, merge, no_results_channel, no_results_chat,
    no_results_with_filters, same_user, step_index,
};
use crate::format;
use crate::runtime;
use crate::theme;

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
const FILTER_SCAN_LIMIT: usize = 500;
const SENDER_SCAN_LIMIT: usize = 200;

#[derive(Clone)]
pub enum FindPanelEvent {
    Close,
    Jump(MessageJump),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Idle,
    Loading,
    Ready,
    Failed,
}

pub struct FindPanel {
    app: Entity<AppState>,
    selection: Selection,
    input: Entity<InputState>,
    query: String,
    filters: FindFilters,
    senders: Vec<Sender>,
    local_hits: Vec<FindHit>,
    hits: Vec<FindHit>,
    status: Status,
    generation: u64,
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = panel_title(&selection);
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(title));
        let subscription = cx.subscribe_in(&input, window, Self::on_input);
        let senders = senders_of(app.read(cx), selection.conversation_id());
        FindPanel {
            app,
            selection,
            input,
            query: String::new(),
            filters: FindFilters::default(),
            senders,
            local_hits: Vec::new(),
            hits: Vec::new(),
            status: Status::Idle,
            generation: 0,
            current_index: None,
            search_session: SearchSession::new(),
            scroll: ScrollHandle::new(),
            _subscription: subscription,
        }
    }

    pub fn selection(&self) -> &Selection {
        &self.selection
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
                self.query = input.read(cx).value().trim().to_owned();
                self.schedule_search(cx);
            }
            InputEvent::PressEnter { shift, .. } => self.step(*shift, cx),
            _ => {}
        }
    }

    fn step(&mut self, backwards: bool, cx: &mut Context<Self>) {
        if let Some(index) = step_index(self.current_index, self.hits.len(), backwards) {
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
        self.current_index = None;
        if self.query.is_empty() && !self.filters.is_active() {
            self.local_hits.clear();
            self.hits.clear();
            self.status = Status::Idle;
            cx.notify();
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
        let local: Vec<FindHit> =
            local_hits(&store, &conversation_id, &self.query, my_id.as_deref())
                .into_iter()
                .filter(|hit| self.filters.admits(hit, today, offset))
                .collect();
        self.local_hits = local;
        self.hits = merge(self.local_hits.clone(), Vec::new());
        let Some(engine) = engine else {
            self.status = Status::Ready;
            cx.notify();
            return;
        };
        self.status = Status::Loading;
        let request = QueryRequest::new(self.query.clone(), QueryScope::Messages)
            .with_filters(self.filters.server_filters(&self.selection));
        let search_session = self.search_session.clone();
        let generation = self.generation;
        let receiver =
            runtime::spawn(async move { engine.server_query(&search_session, &request).await });
        cx.spawn(async move |this, cx| {
            let results = match receiver.await {
                Ok(Ok(results)) => Some(results),
                _ => None,
            };
            this.update(cx, |panel, cx| panel.apply_server(generation, results, cx))
                .ok();
        })
        .detach();
        cx.notify();
    }

    fn apply_server(
        &mut self,
        generation: u64,
        results: Option<QueryResults>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            return;
        }
        let Some(results) = results else {
            self.status = if self.hits.is_empty() {
                Status::Failed
            } else {
                Status::Ready
            };
            cx.notify();
            return;
        };
        let (today, offset) = today_and_offset();
        let conversation_id = self.selection.conversation_id();
        let server: Vec<FindHit> = results
            .messages
            .items
            .iter()
            .filter(|message| message.conversation_id == conversation_id)
            .filter_map(from_server)
            .filter(|hit| self.filters.admits(hit, today, offset))
            .collect();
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
        self.status = Status::Ready;
        cx.notify();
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
                div()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(panel_title(&self.selection)),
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
                    .tooltip(|window, cx| Tooltip::new(tr("common.close")).build(window, cx))
                    .child(icon(IconName::Close, 14., theme::text_muted()))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FindPanelEvent::Close))),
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
        h_flex()
            .px(px(SIDE_INSET))
            .pt(px(8.))
            .flex_none()
            .flex_wrap()
            .gap(px(6.))
            .child(self.from_chip(panel.clone()))
            .child(self.date_chip(panel))
            .child(self.toggle_chip(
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
        let label = selected
            .as_ref()
            .map_or_else(from_label, |sender| sender.name.clone());
        let senders = self.senders.clone();
        chip_button("find-from", label, selected.is_some()).dropdown_menu(move |menu, _, _| {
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
        let label = selected.map_or_else(date_label, DateRange::label);
        chip_button("find-date", label, selected.is_some()).dropdown_menu(move |menu, _, _| {
            DateRange::ALL.into_iter().fold(menu, |menu, range| {
                let checked = selected == Some(range);
                let panel = panel.clone();
                menu.item(PopupMenuItem::new(range.label()).checked(checked).on_click(
                    move |_, _, cx| {
                        let pick = (!checked).then_some(range);
                        panel
                            .update(cx, |panel, cx| {
                                panel.update_filters(|filters| filters.date = pick, cx)
                            })
                            .ok();
                    },
                ))
            })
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
            .child(label)
            .on_click(cx.listener(move |panel, _, _, cx| panel.update_filters(change, cx)))
    }

    fn message_line(&self) -> Option<String> {
        let no_results = || {
            if self.filters.is_active() && !self.query.is_empty() {
                no_results_with_filters(&self.query)
            } else {
                match self.selection {
                    Selection::Chat(_) => no_results_chat(),
                    Selection::Channel(_) => no_results_channel(),
                }
            }
        };
        match self.status {
            Status::Idle => Some(empty_hint()),
            Status::Failed => Some(load_error()),
            Status::Loading if self.hits.is_empty() => Some(loading()),
            Status::Ready if self.hits.is_empty() => Some(no_results()),
            _ => None,
        }
    }

    fn results(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (today, offset) = today_and_offset();
        let mut list = v_flex().w_full().pt(px(8.)).pb(px(SIDE_INSET));
        if let Some(message) = self.message_line() {
            list = list.child(
                div()
                    .px(px(SIDE_INSET))
                    .py(px(8.))
                    .text_size(theme::text_label())
                    .text_color(theme::text_muted())
                    .child(message),
            );
        }
        let mut index = 0;
        for group in group_by_month(&self.hits, today, offset) {
            list = list.child(
                div()
                    .px(px(SIDE_INSET))
                    .pt(px(12.))
                    .pb(px(4.))
                    .text_size(theme::text_small())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_muted())
                    .child(group.label),
            );
            for hit in group.hits {
                list = list.child(self.hit_row(&hit, index, today, offset, cx));
                index += 1;
            }
        }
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
        let marks: Vec<(std::ops::Range<usize>, HighlightStyle)> = hit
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
        v_flex()
            .id(ElementId::NamedInteger("find-hit".into(), index as u64))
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
            .on_click(cx.listener(move |panel, _, _, cx| panel.pick(index, cx)))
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

fn is_valid_highlight_range(text: &str, range: &std::ops::Range<usize>) -> bool {
    range.start <= range.end && text.get(range.clone()).is_some()
}

fn chip_button(id: &'static str, label: String, selected: bool) -> Button {
    Button::new(id)
        .ghost()
        .compact()
        .label(label)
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

fn panel_title(selection: &Selection) -> String {
    match selection {
        Selection::Chat(_) => find_in_chat(),
        Selection::Channel(_) => find_in_channel(),
    }
}

fn today_and_offset() -> (NaiveDate, app_base::format::Zone) {
    (Local::now().date_naive(), app_base::format::Zone::Local)
}

fn local_hits(
    store: &Store,
    conversation_id: &str,
    query: &str,
    my_id: Option<&str>,
) -> Vec<FindHit> {
    if query.is_empty() {
        return store
            .messages(conversation_id, None, FILTER_SCAN_LIMIT)
            .unwrap_or_default()
            .iter()
            .filter(|record| !record.deleted)
            .map(|record| from_record(record, my_id))
            .collect();
    }
    let found = store
        .search_messages(query, Some(conversation_id), LOCAL_LIMIT)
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
        for member in &chat.members {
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
        if let (Some(user_id), Some(name)) = (&record.sender_id, &record.sender_name) {
            push(user_id, name);
        }
    }
    senders.sort_by_cached_key(|sender| store::name_sort_key(&sender.name));
    senders
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};
    use store::Store;
    use teams_core::substrate_search::{QueryResults, SearchMessage};

    use super::{FindPanel, FindPanelEvent};
    use crate::app_state::{AppState, Selection};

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
                cx.new(|cx| FindPanel::new(app, Selection::Channel(channel.into()), window, cx))
            })
            .unwrap()
            .1
        });
        let mut events = cx.events(&panel);
        panel.update(cx, |panel, cx| {
            panel.query = "48217".into();
            panel.run_search(cx);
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
            panel.apply_server(panel.generation, Some(results), cx);
            assert_eq!(panel.hits.len(), 2);
            assert_eq!(panel.hits[0].message_id, "recent");
            assert_eq!(panel.hits[1].message_id, "older");
            let older = &panel.hits[1];
            assert_eq!(&older.text[older.highlights[0].clone()], "48217");
            panel.pick(1, cx);
        });
        let FindPanelEvent::Jump(jump) = events.try_recv().unwrap() else {
            panic!("expected a jump to the older reply");
        };
        assert_eq!(jump.selection, Selection::Channel(channel.into()));
        assert_eq!(jump.message_id, "older");
        assert_eq!(jump.root_message_id.as_deref(), Some("root"));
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
