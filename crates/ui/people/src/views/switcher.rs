use crate::i18n::{tr, tr_with};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use std::collections::HashMap;
use std::ops::Range;
use std::time::Duration;

use chrono::Local;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::{SearchHit, folded_name};
use teams_core::substrate_search::{
    QueryRequest, QueryScope, SearchMessage, SearchSession, Suggestions,
};
use teams_core::{HIGHLIGHT_END, HIGHLIGHT_START};

use super::avatar::{person_avatar, spec_avatar, team_avatar};
use super::profile_card::previews_profile;
use super::switcher_people::PeopleIndex;
use super::switcher_rows::{Group, Pick, Row, kept_in_place, row_position};
use super::switcher_server::{
    PersonResult, best_match_ids, confirmed_local, in_server_order, merge_messages,
    server_message_results, server_person_results,
};
use super::switcher_start::{StartList, first_highlight, my_user_id};
use super::switcher_start_rows::{find_row, recent_search_row, top_people_row};
use super::widgets::icon;
use crate::app_state::{AppState, MessageJump, Selection, chat_title};
use crate::data::{Directory, is_one_on_one};
use crate::format;
use crate::recent_searches;
use crate::runtime;
use crate::sidebar_model::{AvatarSpec, avatar_for};
use crate::theme::{self, ElevatedSurface as _};
use crate::top_people::{self, TopPerson};

pub(super) const MAX_RESULTS: usize = 9;
const MAX_RESULTS_WITH_MESSAGES: usize = 5;
const MAX_MESSAGE_SUGGESTIONS: usize = 5;
const MIN_MESSAGE_QUERY_CHARS: usize = 2;
const MAX_PEOPLE_RESULTS: usize = 4;
const MIN_SERVER_QUERY_CHARS: usize = 2;
const SERVER_DEBOUNCE: Duration = Duration::from_millis(200);
const MESSAGE_QUERY_DEBOUNCE: Duration = Duration::from_millis(450);
const CARD_WIDTH: f32 = 520.;
const CARD_TOP: f32 = 6.;
const CARD_MAX_HEIGHT: f32 = 640.;
const CARD_TAG: &str = "switcher/card";

#[derive(Clone)]
pub enum SwitcherEvent {
    Pick(Selection),
    PickMessage(MessageJump),
    PickPerson {
        user_id: String,
    },
    /// Opens the find panel of the conversation in the main window.
    FindInConversation,
    Close,
}

#[derive(Clone)]
pub struct MessageResult {
    pub jump: MessageJump,
    pub author: String,
    pub conversation: String,
    pub date: String,
    pub snippet: String,
    pub matches: Vec<Range<usize>>,
}

impl MessageResult {
    pub(super) fn key(&self) -> (&str, &str) {
        (self.jump.selection.conversation_id(), &self.jump.message_id)
    }
}

pub fn parse_snippet(snippet: &str) -> (String, Vec<Range<usize>>) {
    let mut text = String::with_capacity(snippet.len());
    let mut matches = Vec::new();
    let mut start: Option<usize> = None;
    for character in snippet.chars() {
        match character {
            HIGHLIGHT_START => start = Some(text.len()),
            HIGHLIGHT_END => {
                if let Some(begin) = start.take().filter(|begin| *begin < text.len()) {
                    matches.push(begin..text.len());
                }
            }
            '\n' | '\r' => text.push(' '),
            other => text.push(other),
        }
    }
    (text, matches)
}

pub fn message_results(
    hits: Vec<SearchHit>,
    conversations: &HashMap<String, (String, Selection)>,
    today: chrono::NaiveDate,
    offset: app_base::format::Zone,
) -> Vec<MessageResult> {
    hits.into_iter()
        .filter_map(|hit| {
            let (conversation, selection) = conversations.get(&hit.conversation_id)?.clone();
            let (snippet, matches) = parse_snippet(&hit.snippet);
            Some(MessageResult {
                jump: MessageJump {
                    selection,
                    message_id: hit.message_id,
                    root_message_id: None,
                },
                author: hit
                    .sender_name
                    .unwrap_or_else(|| tr("switcher.unknown_sender")),
                conversation,
                date: format::list_time_label(hit.created_at, today, offset),
                snippet,
                matches,
            })
        })
        .collect()
}

#[derive(Clone)]
pub enum CandidateAvatar {
    Chat(AvatarSpec),
    Team { name: String, key: String },
}

#[derive(Clone)]
pub struct Candidate {
    pub title: String,
    pub subtitle: String,
    pub avatar: CandidateAvatar,
    pub selection: Selection,
}

pub struct Switcher {
    app: Entity<AppState>,
    input: Entity<InputState>,
    candidates: Vec<(String, Candidate)>,
    conversations: HashMap<String, (String, Selection)>,
    people_index: PeopleIndex,
    start: StartList,
    /// The typed text without case and accents.
    query: String,
    /// All of them, as Teams' answer can remove some of the first ones.
    local_results: Vec<Candidate>,
    local_limit: usize,
    /// Teams' own answer, once it is there.
    suggestions: Option<Suggestions>,
    found_people: Vec<PersonResult>,
    local_messages: Vec<MessageResult>,
    queried_messages: Vec<MessageResult>,
    message_search: Option<Task<()>>,
    rows: Vec<Row>,
    search_session: SearchSession,
    generation: u64,
    rows_scroll: ScrollHandle,
    highlighted: usize,
    /// The arrow keys or the wheel were used, so the rows must keep their place.
    navigated: bool,
    /// The pointer moved over the rows, so they must keep their place until it leaves.
    pointed: bool,
    /// In a low window the chat for Enter can be below the people and searches.
    reveals_highlight: bool,
    _subscription: Subscription,
}

impl EventEmitter<SwitcherEvent> for Switcher {}

pub fn candidates_from(state: &AppState) -> Vec<(String, Candidate)> {
    let me = state.directory.me.as_ref();
    let chats = state.sidebar.chats.iter().map(|chat| {
        let title = chat_title(chat);
        (
            title.clone(),
            Candidate {
                title,
                subtitle: if is_one_on_one(chat) {
                    tr("common.chat")
                } else {
                    tr_with(
                        "switcher.group_chat_subtitle",
                        &[("count", &chat.members.len().to_string())],
                    )
                },
                avatar: CandidateAvatar::Chat(avatar_for(chat, me)),
                selection: Selection::Chat(chat.id.clone()),
            },
        )
    });
    let channels = state.sidebar.teams.iter().flat_map(|team| {
        team.channels.iter().map(|channel| {
            (
                format!("{} / {}", team.team.name, channel.name),
                Candidate {
                    title: channel.name.clone(),
                    subtitle: team.team.name.clone(),
                    avatar: CandidateAvatar::Team {
                        name: team.team.name.clone(),
                        key: team.team.id.clone(),
                    },
                    selection: Selection::Channel(channel.id.clone()),
                },
            )
        })
    });
    chats.chain(channels).collect()
}

pub fn candidate_avatar(
    directory: &Directory,
    avatar: &CandidateAvatar,
    size: f32,
    ring: Hsla,
) -> AnyElement {
    match avatar {
        CandidateAvatar::Chat(spec) => spec_avatar(directory, spec, size, ring),
        CandidateAvatar::Team { name, key } => {
            let photo = directory.avatar(&teams_core::team_avatar_key(key));
            team_avatar(photo, name, key, size, size / 4.)
        }
    }
}

fn is_channel(candidate: &Candidate) -> bool {
    matches!(candidate.selection, Selection::Channel(_))
}

pub fn clamp_highlight(current: usize, delta: isize, length: usize) -> usize {
    if length == 0 {
        return 0;
    }
    (current as isize + delta).clamp(0, length as isize - 1) as usize
}

impl Switcher {
    pub fn new(
        app: Entity<AppState>,
        candidates: Vec<(String, Candidate)>,
        initial_query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("switcher.placeholder")));
        if !initial_query.is_empty() {
            let query = initial_query.to_owned();
            input.update(cx, |input, cx| input.set_value(query, window, cx));
        }
        let subscription = cx.subscribe_in(&input, window, Self::on_input_event);
        input.update(cx, |input, cx| input.focus(window, cx));
        let conversations = candidates
            .iter()
            .map(|(title, candidate)| {
                (
                    candidate.selection.conversation_id().to_owned(),
                    (title.clone(), candidate.selection.clone()),
                )
            })
            .collect();
        let people_index = PeopleIndex::from_state(app.read(cx));
        let start = StartList::from_state(app.read(cx), &candidates);
        let mut switcher = Switcher {
            app,
            input,
            candidates,
            conversations,
            people_index,
            start,
            query: String::new(),
            local_results: Vec::new(),
            local_limit: MAX_RESULTS,
            suggestions: None,
            found_people: Vec::new(),
            local_messages: Vec::new(),
            queried_messages: Vec::new(),
            message_search: None,
            rows: Vec::new(),
            search_session: SearchSession::new(),
            generation: 0,
            rows_scroll: ScrollHandle::new(),
            highlighted: 0,
            navigated: false,
            pointed: false,
            reveals_highlight: false,
            _subscription: subscription,
        };
        switcher.refresh(initial_query, cx);
        switcher.request_people_photos(cx);
        switcher.request_top_people(cx);
        switcher
    }

    /// Teams ranks the people. The order is kept for the next time, also when search closes first.
    fn request_top_people(&mut self, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        let Some(engine) = state.engine.clone() else {
            return;
        };
        let (store, my_user_id) = (state.store.clone(), my_user_id(state));
        let session = self.search_session.clone();
        cx.spawn(async move |this, cx| {
            let receiver =
                runtime::spawn(async move { engine.server_suggestions(&session, "").await });
            let Ok(Ok(suggestions)) = receiver.await else {
                return;
            };
            let ranked = top_people::ranked_by_teams(&suggestions.people, my_user_id.as_deref());
            if ranked.is_empty() {
                return;
            }
            top_people::save(&store, &ranked);
            this.update(cx, |switcher, cx| switcher.add_top_people(ranked, cx))
                .ok();
        })
        .detach();
    }

    fn add_top_people(&mut self, ranked: Vec<TopPerson>, cx: &mut Context<Self>) {
        self.start.add_people(ranked);
        self.request_people_photos(cx);
        if self.shows_start() {
            self.arrange(cx);
        }
    }

    fn request_people_photos(&self, cx: &mut Context<Self>) {
        let user_ids = self.start.person_ids();
        self.app
            .update(cx, |state, cx| state.request_avatars(user_ids, cx));
    }

    /// Nothing is typed.
    fn shows_start(&self) -> bool {
        self.query.is_empty()
    }

    fn refresh(&mut self, query: &str, cx: &mut Context<Self>) {
        let wants_messages = query.trim().chars().count() >= MIN_MESSAGE_QUERY_CHARS;
        self.local_limit = if wants_messages {
            MAX_RESULTS_WITH_MESSAGES
        } else {
            MAX_RESULTS
        };
        self.query = folded_name(query.trim());
        self.local_results = self
            .people_index
            .search(query, &self.candidates, usize::MAX);
        self.suggestions = None;
        self.found_people.clear();
        self.local_messages.clear();
        self.queried_messages.clear();
        self.message_search = None;
        self.rows.clear();
        self.highlighted = 0;
        self.navigated = false;
        self.pointed = false;
        self.rows_scroll.set_offset(Default::default());
        self.arrange(cx);
        self.generation += 1;
        if wants_messages {
            self.schedule_local_search(query.to_owned(), cx);
        }
        if query.trim().chars().count() >= MIN_SERVER_QUERY_CHARS {
            self.schedule_server_search(query.trim().to_owned(), cx);
        }
    }

    fn schedule_local_search(&mut self, query: String, cx: &mut Context<Self>) {
        let store = self.app.read(cx).store.clone();
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let hits = cx
                .background_spawn(async move {
                    store
                        .best_messages(&query, MAX_MESSAGE_SUGGESTIONS)
                        .unwrap_or_default()
                })
                .await;
            this.update(cx, |switcher, cx| {
                switcher.apply_local(generation, hits, cx)
            })
            .ok();
        })
        .detach();
    }

    fn apply_local(&mut self, generation: u64, hits: Vec<SearchHit>, cx: &mut Context<Self>) {
        if generation != self.generation {
            return;
        }
        self.local_messages = message_results(
            hits,
            &self.conversations,
            Local::now().date_naive(),
            app_base::format::Zone::Local,
        );
        self.arrange(cx);
    }

    // Typeahead can omit channel posts. Ask for the Messages page once typing
    // pauses, independently of whether suggestions succeeded or came back yet.
    fn schedule_message_query(
        &mut self,
        engine: std::sync::Arc<crate::backend::Engine>,
        query: &str,
        cx: &mut Context<Self>,
    ) {
        let generation = self.generation;
        let session = self.search_session.clone();
        let request = QueryRequest::new(query, QueryScope::Messages);
        self.message_search = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(MESSAGE_QUERY_DEBOUNCE).await;
            let receiver =
                runtime::spawn(async move { engine.server_query(&session, &request).await });
            let messages = match receiver.await {
                Ok(Ok(results)) => results.messages.items,
                _ => Vec::new(),
            };
            this.update(cx, |switcher, cx| {
                switcher.apply_message_query(generation, &messages, cx)
            })
            .ok();
        }));
    }

    fn apply_message_query(
        &mut self,
        generation: u64,
        messages: &[SearchMessage],
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            return;
        }
        self.message_search = None;
        self.queried_messages = self.server_messages(messages);
        self.arrange(cx);
    }

    fn schedule_server_search(&mut self, query: String, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        if let Some(engine) = state.engine.clone() {
            self.schedule_message_query(engine.clone(), &query, cx);
            let generation = self.generation;
            let search_session = self.search_session.clone();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SERVER_DEBOUNCE).await;
                let still_current = this
                    .update(cx, |switcher, _| switcher.generation == generation)
                    .unwrap_or(false);
                if !still_current {
                    return;
                }
                let receiver = runtime::spawn(async move {
                    engine.server_suggestions(&search_session, &query).await
                });
                let suggestions = match receiver.await {
                    Ok(Ok(suggestions)) => suggestions,
                    _ => return,
                };
                this.update(cx, |switcher, cx| {
                    switcher.apply_server(generation, suggestions, cx)
                })
                .ok();
            })
            .detach();
            return;
        }
        // Personal path: resolve emails via middle-tier searchUsers (no Graph engine).
        let Some(session) = state.personal_session.clone() else {
            return;
        };
        if !query.contains('@') {
            return;
        }
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SERVER_DEBOUNCE).await;
            let still_current = this
                .update(cx, |switcher, _| switcher.generation == generation)
                .unwrap_or(false);
            if !still_current {
                return;
            }
            let receiver =
                runtime::spawn(
                    async move { chatsvc::personal::search_people(&session, &query).await },
                );
            let people = match receiver.await {
                Ok(Ok(people)) => people,
                Ok(Err(error)) => {
                    app_base::diagnostics::record(format!("search suggestions: {error}"));
                    return;
                }
                Err(_) => return,
            };
            this.update(cx, |switcher, cx| {
                switcher.apply_personal_people(generation, people, cx)
            })
            .ok();
        })
        .detach();
    }

    fn apply_personal_people(
        &mut self,
        generation: u64,
        people: Vec<chatsvc::personal::PersonalPerson>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            return;
        }
        let my_user_id = my_user_id(self.app.read(cx));
        self.found_people = people
            .into_iter()
            .filter(|person| Some(person.user_id.as_str()) != my_user_id.as_deref())
            .map(|person| {
                let subtitle = [person.email.as_deref(), person.organization.as_deref()]
                    .into_iter()
                    .flatten()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(", ");
                PersonResult {
                    user_id: person.user_id,
                    name: person.display_name,
                    subtitle,
                }
            })
            .collect();
        self.arrange(cx);
    }

    fn apply_server(
        &mut self,
        generation: u64,
        mut suggestions: Suggestions,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            return;
        }
        let my_user_id = self
            .app
            .read(cx)
            .directory
            .me
            .as_ref()
            .map(|me| me.user_id.clone());
        suggestions.put_best_matches_first();
        self.found_people = server_person_results(&suggestions.people, my_user_id.as_deref());
        self.suggestions = Some(suggestions);
        self.arrange(cx);
    }

    fn pointer_moved_over_rows(&mut self) {
        self.pointed = !self.rows.is_empty();
    }

    /// The wheel brings other rows under a resting pointer, so they must stay there.
    fn scrolled_rows(&mut self) {
        self.navigated = !self.rows.is_empty();
    }

    fn pointer_left_rows(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.pointed) {
            self.arrange(cx);
        }
    }

    fn server_messages(&self, messages: &[SearchMessage]) -> Vec<MessageResult> {
        server_message_results(
            messages,
            &self.conversations,
            Local::now().date_naive(),
            app_base::format::Zone::Local,
        )
    }

    /// Best order until the person points at or steps through the rows, then new ones go below.
    fn arrange(&mut self, cx: &mut Context<Self>) {
        let highlighted = self.rows.get(self.highlighted).cloned();
        let ordered = if self.shows_start() {
            self.start.rows()
        } else {
            self.ordered_rows()
        };
        let keeps_place = self.navigated || self.pointed;
        self.rows = if keeps_place {
            kept_in_place(&self.rows, &ordered)
        } else {
            ordered
        };
        self.highlighted = if self.shows_start() {
            self.position_in_start(highlighted)
        } else {
            clamp_highlight(self.highlighted, 0, self.rows.len())
        };
        self.reveals_highlight = self.shows_start() && !keeps_place;
        cx.notify();
    }

    /// The highlight follows its row when a new one comes above it.
    fn position_in_start(&self, highlighted: Option<Row>) -> usize {
        highlighted
            .and_then(|row| self.rows.iter().position(|other| other.is_same(&row)))
            .unwrap_or_else(|| first_highlight(&self.rows))
    }

    fn ordered_rows(&self) -> Vec<Row> {
        let conversations = self.ordered_conversations();
        let shown = self.people_index.shown_in(&conversations);
        let people = self
            .found_people
            .iter()
            .filter(|person| !shown.contains(&person.user_id, &person.name))
            .take(MAX_PEOPLE_RESULTS)
            .cloned();
        let messages = self.ordered_messages();
        let mut rows: Vec<Row> = conversations
            .into_iter()
            .map(Row::Conversation)
            .chain(people.map(Row::Person))
            .chain(messages.into_iter().map(Row::Message))
            .collect();
        if let Some(leading) = self.leading_group(&rows) {
            rows.sort_by_key(|row| row.group() != leading);
        }
        rows
    }

    fn ordered_conversations(&self) -> Vec<Candidate> {
        let mut conversations = match &self.suggestions {
            Some(suggestions) => in_server_order(
                suggestions,
                &confirmed_local(
                    &self.query,
                    suggestions,
                    &self.local_results,
                    &self.people_index,
                    self.local_limit,
                ),
                &self.candidates,
                &self.people_index,
                MAX_RESULTS,
            ),
            None => {
                let shown = self.local_results.iter().take(self.local_limit);
                shown.cloned().collect()
            }
        };
        // Teams' order must not move the chat whose title was typed away from Enter.
        conversations
            .sort_by_key(|candidate| (is_channel(candidate), !self.is_typed_title(candidate)));
        conversations
    }

    /// The section with the best match of Teams, unless a chat has the typed title.
    fn leading_group(&self, rows: &[Row]) -> Option<Group> {
        if rows.iter().any(|row| self.is_typed_chat(row)) {
            return Some(Group::Chats);
        }
        let suggestions = self.suggestions.as_ref()?;
        let best = best_match_ids(suggestions, &self.people_index);
        let row = best
            .iter()
            .find_map(|id| rows.iter().find(|row| row.id() == Some(id)))?;
        Some(row.group())
    }

    fn is_typed_chat(&self, row: &Row) -> bool {
        match row {
            Row::Conversation(candidate) => {
                !is_channel(candidate) && self.is_typed_title(candidate)
            }
            _ => false,
        }
    }

    fn is_typed_title(&self, candidate: &Candidate) -> bool {
        folded_name(&candidate.title) == self.query
    }

    fn ordered_messages(&self) -> Vec<MessageResult> {
        let suggested = self.suggestions.as_ref();
        merge_messages(
            &self.local_messages,
            &suggested.map_or_else(Vec::new, |answer| self.server_messages(&answer.messages)),
            &self.queried_messages,
            MAX_MESSAGE_SUGGESTIONS,
        )
    }

    fn on_input_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                let query = input.read(cx).value().to_string();
                self.refresh(&query, cx);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => self.pick_highlighted(window, cx),
            _ => {}
        }
    }

    fn pick_highlighted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pick) = self.rows.get(self.highlighted).and_then(Row::pick) {
            self.pick(pick, window, cx);
        } else if self.message_search.is_none() {
            cx.emit(SwitcherEvent::Close);
        }
    }

    pub(super) fn pick(&mut self, pick: Pick, window: &mut Window, cx: &mut Context<Self>) {
        match pick {
            Pick::Open(event) => {
                // The text for a person or chat is often only the start of a name.
                if matches!(event, SwitcherEvent::PickMessage(_)) {
                    self.remember_search(&self.input.read(cx).value(), cx);
                }
                cx.emit(event);
            }
            Pick::Search(text) => {
                self.remember_search(&text, cx);
                self.search_for(&text, window, cx);
            }
        }
    }

    fn remember_search(&self, text: &str, cx: &Context<Self>) {
        recent_searches::remember(&self.app.read(cx).store, text);
    }

    fn search_for(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            input.set_value(text.to_owned(), window, cx);
            input.focus(window, cx);
        });
        self.refresh(text, cx);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "down" => self.highlighted = clamp_highlight(self.highlighted, 1, self.rows.len()),
            "up" => self.highlighted = clamp_highlight(self.highlighted, -1, self.rows.len()),
            "left" if self.is_on_top_people() => self.step_person(-1, cx),
            "right" if self.is_on_top_people() => self.step_person(1, cx),
            "escape" => return cx.emit(SwitcherEvent::Close),
            _ => return,
        }
        self.navigated = !self.rows.is_empty();
        self.scroll_to_highlight();
        cx.notify();
    }

    fn is_on_top_people(&self) -> bool {
        matches!(self.rows.get(self.highlighted), Some(Row::TopPeople { .. }))
    }

    fn step_person(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.start.step_person(delta);
        self.arrange(cx);
    }

    /// The scroll handle knows the height of a new list only after its first frame.
    fn reveal_highlight(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.reveals_highlight) {
            cx.on_next_frame(window, |switcher, _, cx| {
                switcher.scroll_to_highlight();
                cx.notify();
            });
        }
    }

    fn scroll_to_highlight(&self) {
        self.rows_scroll
            .scroll_to_item(row_position(&self.rows, self.highlighted));
    }
}

fn group_header(label: String) -> AnyElement {
    div()
        .flex_none()
        .px(px(12.))
        .pt(px(8.))
        .pb(px(4.))
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_muted())
        .child(label)
        .into_any_element()
}

fn row_frame(row: &Row, index: usize, highlighted: bool, height: f32) -> Stateful<Div> {
    h_flex()
        .id(ElementId::Name(
            format!("{}-{index}", row.element_id()).into(),
        ))
        .flex_none()
        .mx(px(6.))
        .px(px(6.))
        .h(px(height))
        .gap(px(10.))
        .items_center()
        .rounded(px(6.))
        .cursor_pointer()
        .when(highlighted, |row| row.bg(theme::popup_hover()))
        .hover(|row| row.bg(theme::popup_hover()))
}

fn conversation_icon(candidate: &Candidate) -> IconName {
    match (&candidate.selection, &candidate.avatar) {
        (Selection::Chat(_), CandidateAvatar::Chat(AvatarSpec::Meeting)) => IconName::Calendar,
        (Selection::Chat(_), _) => IconName::MessageCircle,
        (Selection::Channel(_), _) => IconName::Hash,
    }
}

/// The second click of a double click meets other rows than the first one.
fn is_first_click(event: &ClickEvent) -> bool {
    event.click_count() <= 1
}

fn conversation_row(
    frame: Stateful<Div>,
    candidate: &Candidate,
    directory: &Directory,
) -> Stateful<Div> {
    let avatar = candidate_avatar(directory, &candidate.avatar, 28., theme::popup());
    frame
        .child(avatar)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_size(px(14.))
                        .text_color(theme::text())
                        .child(candidate.title.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(theme::text_muted())
                        .child(candidate.subtitle.clone()),
                ),
        )
        .child(icon(conversation_icon(candidate), 14., theme::text_muted()))
}

fn person_row(
    frame: Stateful<Div>,
    person: &PersonResult,
    app: &Entity<AppState>,
    directory: &Directory,
) -> Stateful<Div> {
    frame
        .child(
            previews_profile(
                div()
                    .id(format!("switch-person-avatar-{}", person.user_id))
                    .flex_none(),
                app,
                &person.user_id,
            )
            .child(person_avatar(
                directory,
                Some(&person.user_id),
                &person.name,
                28.,
            )),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_size(px(14.))
                        .text_color(theme::text())
                        .child(person.name.clone()),
                )
                .when(!person.subtitle.is_empty(), |column| {
                    column.child(
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(theme::text_muted())
                            .child(person.subtitle.clone()),
                    )
                }),
        )
        .child(icon(IconName::User, 14., theme::text_muted()))
}

fn message_row(
    frame: Stateful<Div>,
    message: &MessageResult,
    directory: &Directory,
) -> Stateful<Div> {
    let marks = message
        .matches
        .iter()
        .map(|range| {
            (
                range.clone(),
                HighlightStyle {
                    color: Some(theme::text()),
                    font_weight: Some(FontWeight::BOLD),
                    ..Default::default()
                },
            )
        })
        .collect::<Vec<_>>();
    frame
        .child(person_avatar(directory, None, &message.author, 28.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(1.))
                .child(
                    h_flex()
                        .gap(px(6.))
                        .items_baseline()
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text())
                                .child(message.author.clone()),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(theme::text_muted())
                                .child(tr_with(
                                    "switcher.message_in_conversation",
                                    &[("conversation", &message.conversation)],
                                )),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(11.))
                                .text_color(theme::text_muted())
                                .child(message.date.clone()),
                        ),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.5))
                        .text_color(theme::text_soft())
                        .child(StyledText::new(message.snippet.clone()).with_highlights(marks)),
                ),
        )
}

impl Switcher {
    fn row_element(&self, index: usize, row: &Row, cx: &Context<Self>) -> AnyElement {
        let directory = &self.app.read(cx).directory;
        let highlighted = index == self.highlighted;
        let frame = |height| row_frame(row, index, highlighted, height);
        let element = match row {
            Row::TopPeople { people, chosen } => {
                let chosen = highlighted.then_some(*chosen);
                return top_people_row(people, chosen, directory, cx);
            }
            Row::FindIn(selection) => find_row(frame(36.), selection),
            Row::RecentSearch(text) => recent_search_row(frame(36.), index, text),
            Row::Suggestion(candidate) | Row::Conversation(candidate) => {
                conversation_row(frame(44.), candidate, directory)
            }
            Row::Person(person) => person_row(frame(44.), person, &self.app, directory),
            Row::Message(message) => message_row(frame(52.), message, directory),
        };
        let pick = row.pick();
        element
            .on_click(cx.listener(move |switcher, event, window, cx| {
                if let Some(pick) = pick.clone().filter(|_| is_first_click(event)) {
                    switcher.pick(pick, window, cx);
                }
            }))
            .into_any_element()
    }
}

impl Render for Switcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.reveal_highlight(window, cx);
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut last_group = None;
        for (index, row) in self.rows.iter().enumerate() {
            let group = row.group();
            if last_group != Some(group) {
                last_group = Some(group);
                rows.extend(group.title().map(group_header));
            }
            rows.push(self.row_element(index, row, cx));
        }
        if self.message_search.is_some() {
            rows.push(group_header(tr("new_chat.searching")));
        }
        let window_height = window.viewport_size().height;
        let footer = h_flex()
            .h(px(32.))
            .px(px(12.))
            .gap(px(16.))
            .items_center()
            .text_size(px(11.))
            .text_color(theme::text_muted())
            .child(tr("switcher.hint_open"))
            .child(tr("switcher.hint_select"))
            .child(tr("switcher.hint_close"));
        div()
            .id("switcher-backdrop")
            .absolute()
            .size_full()
            .top_0()
            .left_0()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(CARD_TOP))
            .on_click(cx.listener(|_, event, _, cx| {
                if is_first_click(event) {
                    cx.emit(SwitcherEvent::Close);
                }
            }))
            .child(
                v_flex()
                    .id("switcher-card")
                    .debug_selector(|| CARD_TAG.into())
                    .w(px(CARD_WIDTH))
                    .max_h(px(CARD_MAX_HEIGHT).min(window_height - px(2. * CARD_TOP)))
                    .rounded(px(10.))
                    .flyout_surface()
                    .overflow_hidden()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .on_key_down(cx.listener(Self::on_key_down))
                    .child(
                        h_flex()
                            .p(px(8.))
                            .pl(px(12.))
                            .gap(px(8.))
                            .items_center()
                            .child(icon(IconName::Search, 14., theme::text_muted()))
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.input).appearance(false).bordered(false),
                                ),
                            ),
                    )
                    .child(
                        v_flex()
                            .id("switcher-rows")
                            .track_scroll(&self.rows_scroll)
                            .w_full()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .on_scroll_wheel(cx.listener(|this, _, _, _| this.scrolled_rows()))
                            .on_mouse_move(
                                cx.listener(|this, _, _, _| this.pointer_moved_over_rows()),
                            )
                            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                                if !hovered {
                                    this.pointer_left_rows(cx);
                                }
                            }))
                            .py_1()
                            .children(rows),
                    )
                    .child(footer),
            )
    }
}

#[cfg(test)]
mod start_tests;

#[cfg(test)]
mod tests {
    use super::{
        Candidate, CandidateAvatar, MessageResult, Row, Switcher, SwitcherEvent, clamp_highlight,
        parse_snippet, row_position,
    };
    use crate::app_state::Selection;
    use teams_core::substrate_search::{
        BestMatch, SearchChannel, SearchChat, SearchMessage, SearchPerson, Suggestions,
    };
    use teams_core::{HIGHLIGHT_END, HIGHLIGHT_START};

    #[test]
    fn snippet_markers_become_ranges() {
        let raw = format!("a {HIGHLIGHT_START}Build{HIGHLIGHT_END} 42\nok");
        let (text, matches) = parse_snippet(&raw);
        assert_eq!(text, "a Build 42 ok");
        assert_eq!(matches, vec![2..7]);
    }

    #[test]
    fn unterminated_or_empty_markers_are_ignored() {
        let raw = format!("{HIGHLIGHT_START}{HIGHLIGHT_END}x{HIGHLIGHT_START}y");
        assert_eq!(parse_snippet(&raw), ("xy".to_owned(), Vec::new()));
    }

    #[test]
    fn highlight_stays_inside_the_list() {
        assert_eq!(clamp_highlight(0, -1, 3), 0);
        assert_eq!(clamp_highlight(2, 1, 3), 2);
        assert_eq!(clamp_highlight(1, 1, 3), 2);
        assert_eq!(clamp_highlight(0, 1, 0), 0);
    }

    fn candidate(selection: Selection) -> Candidate {
        Candidate {
            title: String::new(),
            subtitle: String::new(),
            avatar: CandidateAvatar::Team {
                name: String::new(),
                key: String::new(),
            },
            selection,
        }
    }

    const CHANNEL: &str = "19:reviews@thread.tacv2";

    fn search_switcher(cx: &mut gpui_kit::TestAppContext) -> gpui_kit::Entity<Switcher> {
        use crate::app_state::AppState;
        use gpui_kit::{AppContext as _, WindowOptions};
        use std::sync::Arc;

        cx.update(gpui_kit::init);
        cx.update(|cx| {
            let store = Arc::new(store::Store::open_in_memory().unwrap());
            let app = cx.new(|_| AppState::new(store, Default::default()));
            let candidates = vec![
                ("Chat".into(), candidate(Selection::Chat("chat".into()))),
                (
                    "Reviews".into(),
                    candidate(Selection::Channel(CHANNEL.into())),
                ),
            ];
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| Switcher::new(app, candidates, "48217", window, cx))
            })
            .unwrap()
            .1
        })
    }

    #[gpui_kit::test]
    fn global_search_keeps_a_post_missing_from_typeahead_and_beyond_the_preview(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let switcher = search_switcher(cx);
        switcher.update(cx, |switcher, cx| {
            let generation = switcher.generation;
            let mut page: Vec<_> = (0..5)
                .map(|id| SearchMessage {
                    conversation_id: "chat".into(),
                    message_id: id.to_string(),
                    ..Default::default()
                })
                .collect();
            page.push(SearchMessage {
                conversation_id: CHANNEL.into(),
                message_id: "post".into(),
                highlighted_summary: Some("Review PR <c0>48217</c0>".into()),
                ..Default::default()
            });
            switcher.apply_message_query(generation, &page, cx);
            switcher.apply_server(generation, Suggestions::default(), cx);
            switcher.apply_local(generation, Vec::new(), cx);
            let post = messages(switcher)[5];
            assert_eq!(post.key(), (CHANNEL, "post"));
            assert_eq!(&post.snippet[post.matches[0].clone()], "48217");

            switcher.refresh("", cx);
            switcher.apply_message_query(generation, &page, cx);
            assert!(messages(switcher).is_empty());
        });
    }

    #[gpui_kit::test]
    fn a_full_ranked_page_keeps_the_keyboard_selected_channel_reply(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::AppContext as _;

        let switcher = search_switcher(cx);
        let mut events = cx.events(&switcher);
        switcher.update(cx, |switcher, cx| {
            let generation = switcher.generation;
            let page: Vec<_> = (0..5)
                .map(|id| SearchMessage {
                    conversation_id: "chat".into(),
                    message_id: id.to_string(),
                    ..Default::default()
                })
                .collect();
            let reply = SearchMessage {
                conversation_id: CHANNEL.into(),
                message_id: "1".into(),
                root_message_id: Some("root".into()),
                ..Default::default()
            };
            switcher.apply_server(
                generation,
                Suggestions {
                    messages: vec![page[0].clone(), reply],
                    ..Default::default()
                },
                cx,
            );
            switcher.highlighted = 1;
            switcher.navigated = true;
            switcher.apply_message_query(generation, &page, cx);
            switcher.apply_local(generation, Vec::new(), cx);
            assert_eq!(messages(switcher).len(), page.len() + 1);
        });
        let window = cx.windows()[0];
        cx.update_window(window, |_, window, cx| {
            switcher.update(cx, |switcher, cx| switcher.pick_highlighted(window, cx))
        })
        .unwrap();
        let SwitcherEvent::PickMessage(jump) = events.try_recv().unwrap() else {
            panic!("expected a jump to the selected reply");
        };
        assert_eq!(jump.selection, Selection::Channel(CHANNEL.into()));
        assert_eq!(jump.message_id, "1");
        assert_eq!(jump.root_message_id.as_deref(), Some("root"));
    }

    fn message_in_chat(id: &str) -> SearchMessage {
        SearchMessage {
            conversation_id: "chat".into(),
            message_id: id.into(),
            ..Default::default()
        }
    }

    fn messages(switcher: &Switcher) -> Vec<&MessageResult> {
        let rows = switcher.rows.iter();
        rows.filter_map(|row| match row {
            Row::Message(message) => Some(message),
            _ => None,
        })
        .collect()
    }

    fn row_names(switcher: &Switcher) -> Vec<&str> {
        let rows = switcher.rows.iter();
        rows.map(|row| match row {
            Row::Conversation(candidate) => candidate.selection.conversation_id(),
            Row::Person(person) => person.name.as_str(),
            Row::Message(message) => message.key().1,
            _ => panic!("a row of the start list among the results"),
        })
        .collect()
    }

    fn reviews_and_two_messages() -> Suggestions {
        Suggestions {
            channels: vec![SearchChannel {
                thread_id: CHANNEL.into(),
                ..Default::default()
            }],
            messages: vec![message_in_chat("best"), message_in_chat("second")],
            ..Default::default()
        }
    }

    #[gpui_kit::test]
    fn new_rows_come_below_until_the_pointer_leaves(cx: &mut gpui_kit::TestAppContext) {
        let switcher = search_switcher(cx);
        switcher.update(cx, |switcher, cx| {
            let generation = switcher.generation;
            switcher.apply_message_query(generation, &[message_in_chat("second")], cx);
            switcher.pointer_moved_over_rows();
            switcher.apply_server(generation, reviews_and_two_messages(), cx);
            assert_eq!(row_names(switcher), ["second", CHANNEL, "best"]);

            switcher.pointer_left_rows(cx);
            assert_eq!(row_names(switcher), [CHANNEL, "best", "second"]);
        });
    }

    #[gpui_kit::test]
    fn the_arrow_keys_keep_the_rows_and_lose_no_result(cx: &mut gpui_kit::TestAppContext) {
        let switcher = search_switcher(cx);
        switcher.update(cx, |switcher, cx| {
            let generation = switcher.generation;
            switcher.apply_message_query(generation, &[message_in_chat("second")], cx);
            // A key press also ends the hover, so both happen in one go.
            switcher.pointer_moved_over_rows();
            switcher.navigated = true;
            switcher.pointer_left_rows(cx);
            switcher.apply_server(generation, reviews_and_two_messages(), cx);
            assert_eq!(row_names(switcher), ["second", CHANNEL, "best"]);
            assert_eq!(switcher.highlighted, 0);
        });
    }

    #[gpui_kit::test]
    fn an_answer_after_an_arrow_key_fills_an_empty_list(cx: &mut gpui_kit::TestAppContext) {
        let switcher = search_switcher(cx);
        switcher.update(cx, |switcher, cx| {
            switcher.navigated = true;
            switcher.apply_server(switcher.generation, reviews_and_two_messages(), cx);
            assert_eq!(row_names(switcher), [CHANNEL, "best", "second"]);
        });
    }

    #[gpui_kit::test]
    fn personal_people_show_under_the_pointer_too(cx: &mut gpui_kit::TestAppContext) {
        let switcher = search_switcher(cx);
        switcher.update(cx, |switcher, cx| {
            let person = chatsvc::personal::PersonalPerson {
                user_id: "8:live:ada".into(),
                display_name: "Ada".into(),
                email: None,
                aliases: Vec::new(),
                organization: None,
            };
            switcher.apply_message_query(switcher.generation, &[message_in_chat("one")], cx);
            switcher.pointer_moved_over_rows();
            switcher.apply_personal_people(switcher.generation, vec![person], cx);
            assert_eq!(row_names(switcher), ["one", "Ada"]);

            switcher.pointer_left_rows(cx);
            assert_eq!(row_names(switcher), ["Ada", "one"]);
        });
    }

    #[gpui_kit::test]
    fn the_typed_title_stays_first_when_teams_answers(cx: &mut gpui_kit::TestAppContext) {
        let switcher = search_switcher(cx);
        switcher.update(cx, |switcher, cx| {
            let named = |id: &str, title: &str| Candidate {
                title: title.into(),
                ..candidate(Selection::Chat(id.into()))
            };
            switcher.candidates = vec![
                ("Design".into(), named("design", "Design")),
                ("Ada".into(), named("ada", "Ada")),
            ];
            switcher.refresh("design", cx);
            let answer = Suggestions {
                chats: vec![SearchChat {
                    thread_id: "ada".into(),
                    ..Default::default()
                }],
                ..Default::default()
            };
            switcher.apply_server(switcher.generation, answer, cx);
            assert_eq!(row_names(switcher), ["design", "ada"]);
        });
    }

    #[gpui_kit::test]
    fn the_best_match_of_teams_decides_the_first_section(cx: &mut gpui_kit::TestAppContext) {
        let switcher = search_switcher(cx);
        let best = |group: &str, id: &str| BestMatch {
            group: group.into(),
            reference_id: id.into(),
        };
        let answer = Suggestions {
            chats: vec![SearchChat {
                thread_id: "chat".into(),
                ..Default::default()
            }],
            channels: vec![SearchChannel {
                reference_id: Some("ref.1".into()),
                thread_id: CHANNEL.into(),
                ..Default::default()
            }],
            messages: ["one", "two"]
                .map(|id| SearchMessage {
                    reference_id: Some(id.into()),
                    ..message_in_chat(id)
                })
                .into(),
            ..Default::default()
        };
        switcher.update(cx, |switcher, cx| {
            switcher.apply_server(switcher.generation, answer.clone(), cx);
            assert_eq!(row_names(switcher), ["chat", CHANNEL, "one", "two"]);

            let mut with_best = answer.clone();
            with_best.best_matches = vec![best("Message", "two"), best("Channel", "ref.1")];
            switcher.apply_server(switcher.generation, with_best.clone(), cx);
            assert_eq!(row_names(switcher), [CHANNEL, "chat", "two", "one"]);

            let mut stranger_first = with_best.clone();
            stranger_first.people = vec![SearchPerson {
                reference_id: Some("ref.2".into()),
                user_id: Some("stranger".into()),
                display_name: "Stranger".into(),
                ..Default::default()
            }];
            stranger_first
                .best_matches
                .insert(0, best("People", "ref.2"));
            switcher.apply_server(switcher.generation, stranger_first, cx);
            assert_eq!(
                row_names(switcher),
                ["Stranger", "chat", CHANNEL, "two", "one"]
            );

            switcher.candidates[0].1.title = "Typed".into();
            switcher.query = "typed".into();
            switcher.apply_server(switcher.generation, with_best, cx);
            assert_eq!(row_names(switcher), ["chat", CHANNEL, "two", "one"]);
        });
    }

    #[test]
    fn row_positions_count_the_group_headers() {
        let conversation = |selection| Row::Conversation(candidate(selection));
        let rows = [
            conversation(Selection::Chat("a".into())),
            conversation(Selection::Chat("b".into())),
            conversation(Selection::Channel("c".into())),
            conversation(Selection::Chat("d".into())),
        ];
        let positions = [0, 1, 2, 3].map(|index| row_position(&rows, index));
        assert_eq!(positions, [1, 2, 4, 6]);
    }

    #[test]
    fn the_find_row_has_no_header_to_count() {
        let rows = [
            Row::FindIn(Selection::Chat("open".into())),
            Row::TopPeople {
                people: Vec::new(),
                chosen: 0,
            },
            Row::RecentSearch("budget".into()),
            Row::Suggestion(candidate(Selection::Chat("a".into()))),
        ];
        let positions = [0, 1, 2, 3].map(|index| row_position(&rows, index));
        assert_eq!(positions, [0, 2, 4, 5]);
    }
}
