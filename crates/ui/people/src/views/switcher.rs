use crate::i18n::{tr, tr_with};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    h_flex,
    input::{Input, InputEvent, InputState, MoveLeft, MoveRight},
    v_flex,
};
use std::collections::HashMap;
use std::ops::Range;
use std::time::Duration;

use chrono::Local;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use store::{ChatRecord, SearchHit, folded_name};
use teams_core::substrate_search::{
    QueryRequest, QueryScope, SearchFile, SearchMessage, SearchPerson, SearchSession, SearchText,
    Suggestions,
};
use teams_core::{HIGHLIGHT_END, HIGHLIGHT_START};

use super::avatar::{collect_missing_faces, spec_avatar, team_avatar};
use super::shortcuts::keys_for_label;
use super::switcher_meetings::{
    MeetingResult, found_meetings, in_order, known_meetings, meeting_row,
};
use super::switcher_parts::{
    AVATAR_SIZE, ROW_INSET, file_row, group_header, icon_frame, icon_row, message_row,
    person_photo, row_frame, row_ids, row_text, searching_note,
};
use super::switcher_people::PeopleIndex;
use super::switcher_rows::{
    Block, Entry, Group, Row, Step, block_position, blocks, entries, kept_in_place, stepped,
};
use super::switcher_server::{
    PersonResult, best_match_ids, confirmed_local, file_results, in_server_order, merge_messages,
    my_user_id, personal_person_results, server_message_results, server_person_results,
};
use super::widgets::icon;
use crate::app_state::{AppEvent, AppState, MessageJump, Selection, chat_title};
use crate::backend::ConnectionState;
use crate::data::{Directory, Person, is_one_on_one, one_on_one_bot};
use crate::format;
use crate::runtime;
use crate::sidebar_model::{AvatarSpec, avatar_for, shown_channel_name};
use crate::theme::{self, ElevatedSurface as _};
use app_ui_kit::scroll_edge::{EdgeTags, edge_lines};
use app_ui_kit::spoken::{SpokenControl as _, joined};
use app_ui_kit::suggestions::{SuggestionList, Suggestions as _};
use state::search_page::SearchTab;

const MAX_RESULTS: usize = 9;
const MAX_TOP_RESULTS: usize = 3;
/// As many as fit in one line of the card.
const MAX_CONTACTS: usize = 8;
const MAX_RECENT_SEARCHES: usize = 3;
const MAX_RECENT_CONVERSATIONS: usize = 6;
const MAX_FILES: usize = 3;
const MAX_MEETINGS: usize = 3;
/// `TextSuggestionType` of a text that Teams made up and nobody searched for.
const MADE_UP_SEARCH: &str = "PeopleAsText";
const SAVED_ANSWER_META_KEY: &str = "search.last_answer";
const MAX_MESSAGE_SUGGESTIONS: usize = 5;
const MIN_MESSAGE_QUERY_CHARS: usize = 2;
const MAX_PEOPLE_RESULTS: usize = 4;
const MIN_SERVER_QUERY_CHARS: usize = 2;
const SERVER_DEBOUNCE: Duration = Duration::from_millis(200);
const MESSAGE_QUERY_DEBOUNCE: Duration = Duration::from_millis(450);
const CARD_WIDTH: f32 = 580.;
const CARD_TOP: f32 = 6.;
const CHIPS: [SearchTab; 6] = [
    SearchTab::Messages,
    SearchTab::Files,
    SearchTab::Channels,
    SearchTab::GroupChats,
    SearchTab::Meetings,
    SearchTab::Images,
];
const ROWS_EDGES: EdgeTags = EdgeTags {
    start: "shell/switcher/divider-scroll",
    end: "shell/switcher/divider-scroll-end",
};

#[derive(Clone)]
pub enum SwitcherEvent {
    Pick(Selection),
    PickMessage(MessageJump),
    PickPerson {
        user_id: String,
    },
    FindInConversation,
    ShowResults {
        query: String,
        tab: SearchTab,
    },
    ShowMessagesFrom {
        user_id: String,
        name: String,
    },
    OpenLink(String),
    /// Shows the meeting in the calendar.
    OpenMeeting {
        start: chrono::DateTime<chrono::Utc>,
        subject: String,
    },
    Close,
}

/// What Enter does with the typed text. The search field in Teams shows all results, and the
/// shortcut to a chat goes to the first one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Goal {
    AllResults,
    FirstResult,
}

#[derive(Clone)]
pub struct MessageResult {
    pub jump: MessageJump,
    pub author_id: Option<String>,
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
                author_id: hit.sender_id,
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
    /// The typed text without case and accents.
    query: String,
    typed: String,
    /// All of them, as Teams' answer can remove some of the first ones.
    local_results: Vec<Candidate>,
    /// The latest 1:1 chats with people, by conversation id.
    contacts: Vec<String>,
    open_conversation: Option<Selection>,
    goal: Goal,
    /// The chip of the results that Enter shows.
    chosen_tab: Option<SearchTab>,
    /// Teams' own answer, once it is there.
    suggestions: Option<Suggestions>,
    /// Teams' last answer for the empty field, so the list opens complete.
    last_answer: Option<Suggestions>,
    connected: bool,
    found_people: Vec<PersonResult>,
    /// Of the calendar the app has loaded.
    known_meetings: Vec<MeetingResult>,
    local_messages: Vec<MessageResult>,
    queried_messages: Vec<MessageResult>,
    message_search: Option<Task<()>>,
    /// The messages of this computer are still being looked up.
    local_pending: bool,
    rows: Vec<Entry>,
    search_session: SearchSession,
    generation: u64,
    rows_scroll: ScrollHandle,
    highlighted: Option<usize>,
    /// The arrow keys or the wheel were used, so the rows must keep their place.
    navigated: bool,
    /// The pointer moved over the rows, so they must keep their place until it leaves.
    pointed: bool,
    _subscriptions: [Subscription; 3],
}

impl EventEmitter<SwitcherEvent> for Switcher {}

pub(super) fn chat_candidate(chat: &ChatRecord, me: Option<&Person>) -> (String, Candidate) {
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
}

/// A conversation that is cached, but not in the lists on the left.
pub fn stored_candidate(state: &AppState, conversation_id: &str) -> Option<(String, Candidate)> {
    if let Some(chat) = state.store.chat(conversation_id).ok().flatten() {
        return Some(chat_candidate(&chat, state.directory.me.as_ref()));
    }
    let channel = state.store.channel(conversation_id).ok().flatten()?;
    let team = state.store.team(&channel.team_id).ok().flatten()?;
    let channel_name = shown_channel_name(&channel.name);
    Some((
        format!("{} / {}", team.name, channel_name),
        Candidate {
            title: channel_name,
            subtitle: team.name.clone(),
            avatar: CandidateAvatar::Team {
                name: team.name,
                key: team.id,
            },
            selection: Selection::Channel(channel.id),
        },
    ))
}

pub fn candidates_from(state: &AppState) -> Vec<(String, Candidate)> {
    let me = state.directory.me.as_ref();
    let chats = state
        .sidebar
        .chats
        .iter()
        .map(|chat| chat_candidate(chat, me));
    let channels = state.sidebar.channels_once().map(|(team, channel)| {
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
        mut candidates: Vec<(String, Candidate)>,
        initial_query: &str,
        open_conversation: Option<Selection>,
        goal: Goal,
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
        let contacts = contacts_from(app.read(cx));
        for (_, candidate) in &mut candidates {
            if let Some(members) = people_index.member_line(&candidate.selection) {
                candidate.subtitle = members;
            }
        }
        let last_answer = saved_answer(app.read(cx));
        let repaint = cx.observe(&app, |_, _, cx| cx.notify());
        let connected = is_connected(app.read(cx));
        let connection = cx.subscribe(&app, Self::on_app_event);
        let mut switcher = Switcher {
            app,
            input,
            candidates,
            conversations,
            people_index,
            query: String::new(),
            typed: String::new(),
            local_results: Vec::new(),
            contacts,
            open_conversation,
            goal,
            chosen_tab: None,
            suggestions: None,
            last_answer,
            connected,
            found_people: Vec::new(),
            known_meetings: Vec::new(),
            local_messages: Vec::new(),
            queried_messages: Vec::new(),
            message_search: None,
            local_pending: false,
            rows: Vec::new(),
            search_session: SearchSession::new(),
            generation: 0,
            rows_scroll: ScrollHandle::new(),
            highlighted: None,
            navigated: false,
            pointed: false,
            _subscriptions: [subscription, repaint, connection],
        };
        switcher.refresh(initial_query, cx);
        switcher
    }

    fn refresh(&mut self, query: &str, cx: &mut Context<Self>) {
        let wants_messages = query.trim().chars().count() >= MIN_MESSAGE_QUERY_CHARS;
        self.query = folded_name(query.trim());
        self.typed = query.trim().to_owned();
        self.known_meetings = known_meetings(self.app.read(cx), &self.typed);
        self.local_results = self
            .people_index
            .search(query, &self.candidates, usize::MAX);
        self.suggestions = None;
        self.found_people.clear();
        if self.query.is_empty() {
            self.suggestions = self.last_answer.clone();
            self.found_people = self.known_people(cx);
        }
        self.local_messages.clear();
        self.queried_messages.clear();
        self.message_search = None;
        self.local_pending = wants_messages;
        self.highlighted = None;
        self.navigated = false;
        self.pointed = false;
        self.arrange(cx);
        self.rows_scroll.set_offset(Default::default());
        self.generation += 1;
        if wants_messages {
            self.schedule_local_search(query.to_owned(), cx);
        }
        self.ask_teams(cx);
    }

    fn ask_teams(&mut self, cx: &mut Context<Self>) {
        let letters = self.typed.chars().count();
        if letters == 0 || letters >= MIN_SERVER_QUERY_CHARS {
            self.schedule_server_search(self.typed.clone(), cx);
        }
    }

    /// Search can open before the app has connected.
    fn on_app_event(&mut self, _: Entity<AppState>, event: &AppEvent, cx: &mut Context<Self>) {
        if !matches!(event, AppEvent::EngineReady | AppEvent::Status) {
            return;
        }
        let was_connected = std::mem::replace(&mut self.connected, is_connected(self.app.read(cx)));
        if self.connected && !was_connected {
            if self.query.is_empty() {
                self.found_people = self.known_people(cx);
                self.arrange(cx);
            }
            self.ask_teams(cx);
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
        self.local_pending = false;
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
            if !query.is_empty() {
                self.schedule_message_query(engine.clone(), &query, cx);
            }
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
        let log = state.diagnostics.clone();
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
                    log.record(format!("search suggestions: {error}"));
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
        let my_id = my_user_id(self.app.read(cx));
        self.found_people = personal_person_results(people, my_id.as_deref());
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
        suggestions.put_best_matches_first();
        if self.query.is_empty() {
            save_answer(self.app.read(cx), &suggestions, cx);
            self.last_answer = Some(suggestions.clone());
        }
        self.suggestions = Some(suggestions);
        self.found_people = self.server_people(cx);
        self.arrange(cx);
    }

    /// Those of the last answer. Someone without a chat can only be opened while connected.
    fn known_people(&self, cx: &App) -> Vec<PersonResult> {
        if self.connected {
            self.server_people(cx)
        } else {
            Vec::new()
        }
    }

    fn server_people(&self, cx: &App) -> Vec<PersonResult> {
        let me = self.app.read(cx).directory.me.as_ref();
        self.suggestions
            .as_ref()
            .map_or_else(Vec::new, |suggestions| {
                server_person_results(&suggestions.people, me.map(|me| me.user_id.as_str()))
            })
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
        let ordered = if self.query.is_empty() {
            self.rows_before_typing()
        } else {
            self.ordered_rows()
        };
        self.rows = if self.navigated || self.pointed {
            kept_in_place(&self.rows, &ordered)
        } else {
            ordered
        };
        // Rows can move until an arrow key is used, and Enter must still open the first choice.
        self.highlighted = self
            .highlighted
            .filter(|_| self.navigated)
            .or_else(|| self.first_choice())
            .filter(|_| !self.rows.is_empty())
            .map(|index| clamp_highlight(index, 0, self.rows.len()));
        self.load_photos(cx);
        cx.notify();
    }

    /// Enter opens the first result, and none is there yet.
    fn waits_for_first_result(&self) -> bool {
        let is_searching = self.local_pending || self.message_search.is_some();
        self.goal == Goal::FirstResult && self.chosen_tab.is_none() && is_searching
    }

    /// What Enter opens before an arrow key was used: the first result, or the latest
    /// conversation of an empty field.
    fn first_choice(&self) -> Option<usize> {
        if self.goal != Goal::FirstResult || self.chosen_tab.is_some() {
            return None;
        }
        if !self.query.is_empty() {
            return Some(0);
        }
        let latest = self.local_results.first()?.selection.conversation_id();
        let mut rows = self.rows.iter();
        rows.position(|entry| entry.row.id() == Some(latest))
    }

    fn load_photos(&self, cx: &mut Context<Self>) {
        let mut user_ids = Vec::new();
        let directory = &self.app.read(cx).directory;
        for entry in &self.rows {
            match &entry.row {
                Row::Person(person) => user_ids.push(person.user_id.clone()),
                Row::Message(message) => user_ids.extend(message.author_id.clone()),
                Row::Conversation(candidate) => {
                    if let CandidateAvatar::Chat(spec) = &candidate.avatar {
                        collect_missing_faces(spec, directory, &mut user_ids);
                    }
                }
                _ => {}
            }
        }
        if !user_ids.is_empty() {
            let app = self.app.clone();
            cx.defer(move |cx| app.update(cx, |state, cx| state.request_avatars(user_ids, cx)));
        }
    }

    /// What Teams shows for an empty search field.
    fn rows_before_typing(&self) -> Vec<Entry> {
        let find = self.open_conversation.clone().map(Row::FindInConversation);
        let mut rows = entries(Group::Find, find);
        let contacts = self.contacts();
        let contact_ids: Vec<&str> = contacts.iter().filter_map(Row::id).collect();
        let recent = self
            .local_results
            .iter()
            .filter(|candidate| {
                let id = candidate.selection.conversation_id();
                !contact_ids.contains(&id)
                    && !self.contacts.iter().any(|contact| contact == id)
                    && !self.people_index.is_pair_duplicate(&candidate.selection)
            })
            .take(MAX_RECENT_CONVERSATIONS)
            .cloned()
            .map(Row::Conversation);
        let suggested = self
            .recent_searches()
            .map(Row::RecentSearch)
            .chain(recent)
            .chain(self.files());
        let suggested = entries(Group::Suggestions, suggested);
        rows.extend(entries(Group::Contacts, contacts));
        rows.extend(suggested);
        rows
    }

    fn contacts(&self) -> Vec<Row> {
        let local: Vec<Candidate> = self
            .contacts
            .iter()
            .filter_map(|id| {
                let candidates = self.candidates.iter().map(|(_, candidate)| candidate);
                candidates
                    .clone()
                    .find(|candidate| candidate.selection.conversation_id() == id)
            })
            .take(MAX_CONTACTS)
            .cloned()
            .collect();
        let shown = self.people_index.shown_in(&local);
        let others = self
            .found_people
            .iter()
            .filter(|person| !shown.contains(&person.user_id, &person.name))
            .cloned();
        local
            .into_iter()
            .map(Row::Conversation)
            .chain(others.map(Row::Person))
            .take(MAX_CONTACTS)
            .collect()
    }

    fn recent_searches(&self) -> impl Iterator<Item = String> + '_ {
        let texts = self.suggestions.iter().flat_map(|answer| &answer.texts);
        texts
            .filter(|text| text.kind.as_deref() != Some(MADE_UP_SEARCH))
            .map(|text| text.query_text.clone().unwrap_or_else(|| text.text.clone()))
            .filter(|text| !text.trim().is_empty())
            .take(MAX_RECENT_SEARCHES)
    }

    fn files(&self) -> impl Iterator<Item = Row> {
        let files = self.suggestions.as_ref().map(|answer| &answer.files);
        file_results(files.map_or(&[], Vec::as_slice))
            .into_iter()
            .take(MAX_FILES)
            .map(Row::File)
    }

    fn found_meetings(&self) -> impl Iterator<Item = Row> {
        let events = self.suggestions.as_ref().map(|answer| &answer.events);
        let found = found_meetings(events.map_or(&[], Vec::as_slice));
        in_order(self.known_meetings.clone(), found, chrono::Utc::now())
            .into_iter()
            .take(MAX_MEETINGS)
            .map(Row::Meeting)
    }

    fn ordered_rows(&self) -> Vec<Entry> {
        let conversations = self.ordered_conversations();
        let shown = self.people_index.shown_in(&conversations);
        let people = self
            .found_people
            .iter()
            .filter(|person| !shown.contains(&person.user_id, &person.name))
            .take(MAX_PEOPLE_RESULTS)
            .cloned();
        let mut others: Vec<Row> = conversations
            .into_iter()
            .map(Row::Conversation)
            .chain(people.map(Row::Person))
            .collect();
        self.put_top_results_first(&mut others);
        let below = others.split_off(others.len().min(MAX_TOP_RESULTS));
        let messages = self.ordered_messages().into_iter().map(Row::Message);
        let mut rows = entries(Group::Top, others);
        let messages = entries(Group::Messages, messages);
        if !messages.is_empty() {
            rows.extend(messages);
            let more = Row::MoreMessages(self.typed.clone());
            rows.extend(entries(Group::Messages, [more]));
        }
        let in_group = |group| {
            let below = below.iter().filter(move |row| self.group_of(row) == group);
            entries(group, below.cloned())
        };
        rows.extend(in_group(Group::People));
        rows.extend(entries(Group::Files, self.files()));
        rows.extend(in_group(Group::GroupChats));
        rows.extend(in_group(Group::Channels));
        rows.extend(entries(Group::Meetings, self.found_meetings()));
        rows
    }

    fn group_of(&self, row: &Row) -> Group {
        match row {
            Row::Conversation(candidate) if is_channel(candidate) => Group::Channels,
            Row::Conversation(candidate)
                if !self.people_index.is_one_on_one(&candidate.selection) =>
            {
                Group::GroupChats
            }
            _ => Group::People,
        }
    }

    /// The typed title, then the best matches of Teams.
    fn put_top_results_first(&self, rows: &mut [Row]) {
        let suggestions = self.suggestions.as_ref();
        let best = suggestions.map_or_else(Vec::new, |suggestions| {
            best_match_ids(suggestions, &self.people_index)
        });
        rows.sort_by_key(|row| {
            let place = best.iter().position(|id| row.id() == Some(id));
            (!self.is_typed_row(row), place.unwrap_or(best.len()))
        });
    }

    fn is_typed_row(&self, row: &Row) -> bool {
        match row {
            Row::Conversation(candidate) => self.is_typed_title(candidate),
            _ => false,
        }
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
                    MAX_RESULTS,
                ),
                &self.candidates,
                &self.people_index,
                MAX_RESULTS,
            ),
            None => {
                let shown = self.local_results.iter().take(MAX_RESULTS);
                shown.cloned().collect()
            }
        };
        // Teams' order must not move the chat whose title was typed away from Enter.
        conversations
            .sort_by_key(|candidate| (is_channel(candidate), !self.is_typed_title(candidate)));
        conversations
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
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                let query = input.read(cx).value().to_string();
                self.refresh(&query, cx);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => self.pick(cx),
            _ => {}
        }
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
        if let Some(entry) = self.highlighted.and_then(|index| self.rows.get(index)) {
            cx.emit(entry.row.pick_event());
        } else if !self.typed.is_empty() {
            self.show_results(self.chosen_tab.unwrap_or(SearchTab::All), cx);
        }
    }

    fn show_results(&self, tab: SearchTab, cx: &mut Context<Self>) {
        cx.emit(SwitcherEvent::ShowResults {
            query: self.typed.clone(),
            tab,
        });
    }

    /// A chip opens its results, or waits for a text to look for.
    fn choose_tab(&mut self, tab: SearchTab, cx: &mut Context<Self>) {
        if !self.typed.is_empty() {
            self.show_results(tab, cx);
            return;
        }
        self.chosen_tab = (self.chosen_tab != Some(tab)).then_some(tab);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let step = match event.keystroke.key.as_str() {
            "down" => Step::Down,
            "up" => Step::Up,
            "escape" => return cx.emit(SwitcherEvent::Close),
            _ => return,
        };
        self.step(step, cx);
    }

    fn step(&mut self, step: Step, cx: &mut Context<Self>) {
        let blocks = blocks(&self.rows);
        self.highlighted = stepped(&blocks, self.highlighted, step);
        self.navigated = !self.rows.is_empty();
        if let Some(index) = self.highlighted {
            self.rows_scroll
                .scroll_to_item(block_position(&blocks, index));
        }
        cx.notify();
    }

    /// Left and right belong to the text once there is one.
    fn step_sideways(&mut self, step: Step, cx: &mut Context<Self>) {
        let in_strip = self
            .highlighted
            .and_then(|index| self.rows.get(index))
            .is_some_and(|entry| entry.group == Group::Contacts);
        if self.query.is_empty() && in_strip {
            self.step(step, cx);
            cx.stop_propagation();
        }
    }
}

fn is_connected(state: &AppState) -> bool {
    state.engine.is_some() && state.connection == ConnectionState::Online
}

/// What the empty field shows of Teams' answer, kept for the next start.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct SavedAnswer {
    people: Vec<SearchPerson>,
    texts: Vec<SearchText>,
    files: Vec<SearchFile>,
}

fn saved_answer(state: &AppState) -> Option<Suggestions> {
    if state.mode.demo {
        return Some(crate::demo::search_suggestions());
    }
    let saved = state.store.meta(SAVED_ANSWER_META_KEY).ok().flatten()?;
    let saved: SavedAnswer = serde_json::from_str(&saved).ok()?;
    Some(Suggestions {
        people: saved.people,
        texts: saved.texts,
        files: saved.files,
        ..Suggestions::default()
    })
}

/// In the background, as a running sync can hold the cache for a moment.
fn save_answer(state: &AppState, answer: &Suggestions, cx: &App) {
    let answer = SavedAnswer {
        people: answer.people.clone(),
        texts: answer.texts.clone(),
        files: answer.files.clone(),
    };
    let store = state.store.clone();
    cx.background_spawn(async move {
        if let Ok(json) = serde_json::to_string(&answer) {
            let _ = store.set_meta(SAVED_ANSWER_META_KEY, &json);
        }
    })
    .detach();
}

/// The latest 1:1 chats with other people, without bots and one's own notes.
fn contacts_from(state: &AppState) -> Vec<String> {
    let me = state.directory.me.as_ref();
    let chats = state.sidebar.chats.iter();
    chats
        .filter(|chat| {
            is_one_on_one(chat)
                && !teams_core::is_notes_chat(&chat.id)
                && one_on_one_bot(chat, me).is_none()
        })
        .map(|chat| chat.id.clone())
        .collect()
}

pub fn find_label(open_conversation: &Selection) -> String {
    let label = tr(match open_conversation {
        Selection::Chat(_) => "switcher.find_in_this_chat",
        Selection::Channel(_) => "switcher.find_in_this_channel",
    });
    match keys_for_label("Find in chat") {
        Some(keys) => format!("{label} ({keys})"),
        None => label,
    }
}

const CONTACT_AVATAR_SIZE: f32 = 40.;

/// The first and the last name below each other, as Teams shows its contacts.
fn name_lines(name: &str) -> (String, String) {
    // "Lindqvist, Mara" has the last name first.
    if let Some((last, first)) = name.split_once(',')
        && !first.trim().is_empty()
    {
        return (first.trim().to_owned(), last.trim().to_owned());
    }
    match name.trim().split_once(' ') {
        Some((first, last)) => (first.to_owned(), last.trim().to_owned()),
        None => (name.trim().to_owned(), String::new()),
    }
}

fn more_messages_row(frame: Stateful<Div>, query: &str) -> Stateful<Div> {
    let label = format!("{} ", tr("switcher.more_messages_for"));
    let bold = HighlightStyle {
        font_weight: Some(FontWeight::BOLD),
        ..Default::default()
    };
    let marks = [(label.len()..label.len() + query.len(), bold)];
    icon_frame(frame, IconName::Search).child(
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_size(theme::text_body())
            .text_color(theme::text())
            .child(StyledText::new(label + query).with_highlights(marks)),
    )
}

fn chip(id: ElementId, label: String, chosen: bool) -> Stateful<Div> {
    h_flex()
        .id(id)
        .h(px(26.))
        .px(px(12.))
        .flex_none()
        .items_center()
        .rounded_full()
        .cursor_pointer()
        .text_size(theme::text_small())
        .when(chosen, |chip| {
            chip.bg(theme::accent()).text_color(theme::on_accent())
        })
        .when(!chosen, |chip| {
            chip.bg(theme::surface_raised())
                .text_color(theme::text_soft())
                .hover(|chip| chip.bg(theme::border_strong()))
        })
        .button_named(label.clone())
        .child(div().truncate().child(label))
}

fn hint(before: String, key: String, after: String) -> Div {
    h_flex()
        .gap(px(4.))
        .children((!before.is_empty()).then_some(before))
        .child(
            div()
                .px(px(5.))
                .rounded(px(4.))
                .bg(theme::surface_raised())
                .text_color(theme::text_soft())
                .child(key),
        )
        .children((!after.is_empty()).then_some(after))
}

/// "Press [Enter] to view all results", with the key where the language puts it.
fn results_hint() -> Div {
    let text = tr("switcher.hint_all_results");
    let (before, after) = text.split_once("{key}").unwrap_or((&text, ""));
    hint(
        before.trim().to_owned(),
        tr("shortcuts.key.enter"),
        after.trim().to_owned(),
    )
}

impl Switcher {
    fn chips(&self, cx: &Context<Self>) -> Div {
        h_flex()
            .flex_none()
            .px(px(12.))
            .pb(px(6.))
            .gap(px(6.))
            .children(self.typed_person().map(|(user_id, name)| {
                let label = format!("from:{name}");
                chip("switcher-chip-from".into(), label, false)
                    .min_w_0()
                    .flex_shrink(1.)
                    .on_press(cx.listener(move |_, _, _, cx| {
                        cx.emit(SwitcherEvent::ShowMessagesFrom {
                            user_id: user_id.clone(),
                            name: name.clone(),
                        })
                    }))
            }))
            .children(CHIPS.map(|tab| {
                let id = ElementId::Name(format!("switcher-chip-{tab:?}").into());
                let chosen = self.chosen_tab == Some(tab);
                chip(id, tab.label(), chosen)
                    .aria_toggled(chosen.into())
                    .on_press(cx.listener(move |this, _, _, cx| this.choose_tab(tab, cx)))
            }))
    }

    /// The first person among the top results, once their name is being typed.
    fn typed_person(&self) -> Option<(String, String)> {
        if self.query.is_empty() {
            return None;
        }
        let top = self.rows.iter().filter(|entry| entry.group == Group::Top);
        let mut people = top.filter_map(|entry| match &entry.row {
            Row::Person(person) => Some((person.user_id.clone(), person.name.clone())),
            Row::Conversation(candidate) => {
                let user_id = self.people_index.partner(&candidate.selection)?;
                Some((user_id.to_owned(), candidate.title.clone()))
            }
            _ => None,
        });
        people.next()
    }

    fn footer(&self) -> Div {
        let footer = h_flex()
            .h(px(32.))
            .flex_none()
            .px(px(12.))
            .gap(px(16.))
            .items_center()
            .text_size(theme::text_caption())
            .text_color(theme::text_muted());
        if self.highlighted.is_none() && !self.typed.is_empty() {
            footer.child(results_hint())
        } else {
            footer
                .child(tr("switcher.hint_open"))
                .child(tr("switcher.hint_select"))
                .child(tr("switcher.hint_close"))
        }
    }

    fn contact(&self, index: usize, id: ElementId, row: &Row, cx: &Context<Self>) -> AnyElement {
        let directory = &self.app.read(cx).directory;
        let (name, photo) = match row {
            Row::Conversation(candidate) => (
                candidate.title.as_str(),
                candidate_avatar(
                    directory,
                    &candidate.avatar,
                    CONTACT_AVATAR_SIZE,
                    theme::popup(),
                ),
            ),
            Row::Person(person) => (
                person.name.as_str(),
                person_photo(person, &self.app, directory, CONTACT_AVATAR_SIZE),
            ),
            _ => return div().into_any_element(),
        };
        let (first, last) = name_lines(name);
        let line = |text: String| {
            div()
                .w_full()
                .truncate()
                .text_center()
                .text_size(theme::text_small())
                .line_height(px(16.))
                .child(text)
        };
        let event = row.pick_event();
        v_flex()
            .id(id)
            .w(relative(1. / MAX_CONTACTS as f32))
            .min_w_0()
            .px(px(4.))
            .py(px(8.))
            .gap(px(6.))
            .items_center()
            .rounded(px(6.))
            .cursor_pointer()
            .when(self.highlighted == Some(index), |contact| {
                contact.bg(theme::popup_hover())
            })
            .hover(|contact| contact.bg(theme::popup_hover()))
            .child(photo)
            .child(
                v_flex()
                    .w_full()
                    .child(line(first).text_color(theme::text()))
                    .child(line(last).text_color(theme::text())),
            )
            .suggestion_row(name.to_owned(), index, self.highlighted == Some(index))
            .on_press(cx.listener(move |_, _, _, cx| cx.emit(event.clone())))
            .into_any_element()
    }

    fn row_element(
        &self,
        index: usize,
        id: ElementId,
        entry: &Entry,
        cx: &Context<Self>,
    ) -> AnyElement {
        let directory = &self.app.read(cx).directory;
        let row = &entry.row;
        let frame = row_frame(id, self.highlighted == Some(index));
        let element = match row {
            Row::FindInConversation(open) => icon_row(frame, IconName::Search, find_label(open)),
            Row::RecentSearch(text) => icon_row(frame, IconName::Clock, text.clone()),
            Row::File(file) => file_row(frame, file),
            Row::Meeting(meeting) => meeting_row(frame, meeting),
            Row::MoreMessages(query) => more_messages_row(frame, query),
            Row::Conversation(candidate) => frame
                .child(candidate_avatar(
                    directory,
                    &candidate.avatar,
                    AVATAR_SIZE,
                    theme::popup(),
                ))
                .child(row_text(
                    candidate.title.clone(),
                    self.conversation_subtitle(candidate),
                )),
            Row::Person(person) => frame
                .child(person_photo(person, &self.app, directory, AVATAR_SIZE))
                .child(row_text(person.name.clone(), person.subtitle.clone())),
            Row::Message(message) => message_row(frame, message, directory),
        };
        let event = row.pick_event();
        element
            .suggestion_row(self.spoken(entry), index, self.highlighted == Some(index))
            .on_press(cx.listener(move |_, _, _, cx| cx.emit(event.clone())))
            .into_any_element()
    }

    /// The job title of the other person, as soon as Teams has answered.
    fn conversation_subtitle(&self, candidate: &Candidate) -> String {
        if !self.people_index.is_one_on_one(&candidate.selection) {
            return candidate.subtitle.clone();
        }
        let id = candidate.selection.conversation_id();
        let person = self
            .found_people
            .iter()
            .find(|person| self.people_index.one_on_one_with(&person.user_id) == Some(id));
        person.map_or_else(String::new, |person| person.subtitle.clone())
    }

    fn spoken(&self, entry: &Entry) -> String {
        match &entry.row {
            Row::Conversation(candidate) if entry.group == Group::Contacts => {
                candidate.title.clone()
            }
            Row::Conversation(candidate) => joined([
                candidate.title.clone(),
                self.conversation_subtitle(candidate),
            ]),
            row => row.spoken(),
        }
    }

    /// What Enter does now. A job title comes later than its row, which would be said twice.
    fn spoken_choice(&self) -> String {
        match self.highlighted.and_then(|index| self.rows.get(index)) {
            Some(Entry {
                row: Row::Conversation(candidate),
                ..
            }) if self.people_index.is_one_on_one(&candidate.selection) => candidate.title.clone(),
            Some(entry) => self.spoken(entry),
            None if self.typed.is_empty() || self.waits_for_first_result() => String::new(),
            None => tr("switcher.hint_all_results").replace("{key}", &tr("shortcuts.key.enter")),
        }
    }

    /// A group can come twice, when rows were added after the ones that stay in place.
    fn block_element(
        &self,
        position: usize,
        block: &Block,
        ids: &[ElementId],
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        Some(match block {
            Block::Header(group) => group_header(("switcher-group", position), group.title()?),
            Block::Strip(strip) => h_flex()
                .flex_none()
                .mx(px(ROW_INSET))
                .items_start()
                .children(strip.clone().map(|index| {
                    self.contact(index, ids[index].clone(), &self.rows[index].row, cx)
                }))
                .into_any_element(),
            Block::Row(index) => {
                self.row_element(*index, ids[*index].clone(), &self.rows[*index], cx)
            }
        })
    }
}

impl Render for Switcher {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ids = row_ids(self.rows.iter().map(|entry| &entry.row));
        let mut rows: Vec<AnyElement> = blocks(&self.rows)
            .iter()
            .enumerate()
            .filter_map(|(position, block)| self.block_element(position, block, &ids, cx))
            .collect();
        if self.message_search.is_some() {
            rows.push(searching_note());
        }
        let list = v_flex()
            .id("switcher-rows")
            .track_scroll(&self.rows_scroll)
            .w_full()
            .min_h_0()
            .overflow_y_scroll()
            .on_scroll_wheel(cx.listener(|this, _, _, _| this.scrolled_rows()))
            .on_mouse_move(cx.listener(|this, _, _, _| this.pointer_moved_over_rows()))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !hovered {
                    this.pointer_left_rows(cx);
                }
            }))
            .py_1()
            .children(rows)
            .suggestion_list(SuggestionList {
                name: tr("fun_picker.results"),
                count: self.rows.len(),
                highlighted: self.highlighted,
                spoken: self.spoken_choice(),
            });
        let footer = self.footer();
        let chips = self.chips(cx);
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
            .occlude()
            .on_click(cx.listener(|_, _, _, cx| cx.emit(SwitcherEvent::Close)))
            .child(
                v_flex()
                    .id("switcher-card")
                    .w(px(CARD_WIDTH))
                    .max_w_full()
                    .max_h(px(640.))
                    .rounded(px(10.))
                    .flyout_surface()
                    .overflow_hidden()
                    .occlude()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .on_key_down(cx.listener(Self::on_key_down))
                    .capture_action(
                        cx.listener(|this, _: &MoveLeft, _, cx| this.step_sideways(Step::Left, cx)),
                    )
                    .capture_action(
                        cx.listener(|this, _: &MoveRight, _, cx| {
                            this.step_sideways(Step::Right, cx)
                        }),
                    )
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
                    .child(chips)
                    .child(
                        v_flex()
                            .relative()
                            .w_full()
                            .flex_1()
                            .min_h_0()
                            .child(list)
                            .child(edge_lines(&self.rows_scroll, Axis::Vertical, ROWS_EDGES)),
                    )
                    .child(footer),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Candidate, CandidateAvatar, Goal, MessageResult, PeopleIndex, Row, SAVED_ANSWER_META_KEY,
        SearchTab, Switcher, SwitcherEvent, clamp_highlight, name_lines, parse_snippet,
        saved_answer,
    };
    use crate::app_state::{AppEvent, Selection};
    use crate::backend::ConnectionState;
    use teams_core::substrate_search::{
        BestMatch, SearchChannel, SearchChat, SearchFile, SearchMessage, SearchPerson, SearchText,
        Suggestions,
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
                cx.new(|cx| {
                    Switcher::new(
                        app,
                        candidates,
                        "48217",
                        None,
                        Goal::FirstResult,
                        window,
                        cx,
                    )
                })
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
        let switcher = search_switcher(cx);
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
            switcher.highlighted = Some(1);
            switcher.navigated = true;
            switcher.apply_message_query(generation, &page, cx);
            switcher.apply_local(generation, Vec::new(), cx);
            assert_eq!(messages(switcher).len(), page.len() + 1);
        });
        let picked = switcher.read_with(cx, |switcher, _| {
            let entry = &switcher.rows[switcher.highlighted.unwrap()];
            entry.row.pick_event()
        });
        let SwitcherEvent::PickMessage(jump) = picked else {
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
        rows.filter_map(|entry| match &entry.row {
            Row::Message(message) => Some(message),
            _ => None,
        })
        .collect()
    }

    fn row_names(switcher: &Switcher) -> Vec<&str> {
        let rows = switcher.rows.iter();
        rows.map(|entry| match &entry.row {
            Row::Conversation(candidate) => candidate.selection.conversation_id(),
            Row::Person(person) => person.name.as_str(),
            Row::Message(message) => message.key().1,
            Row::RecentSearch(text) => text.as_str(),
            Row::File(file) => file.name.as_str(),
            Row::Meeting(meeting) => meeting.subject.as_str(),
            Row::FindInConversation(_) => "find",
            Row::MoreMessages(_) => "more",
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
            assert_eq!(row_names(switcher), ["second", "more", CHANNEL, "best"]);

            switcher.pointer_left_rows(cx);
            assert_eq!(row_names(switcher), [CHANNEL, "best", "second", "more"]);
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
            assert_eq!(row_names(switcher), ["second", "more", CHANNEL, "best"]);
            assert_eq!(switcher.highlighted, Some(0));
        });
    }

    #[gpui_kit::test]
    fn an_answer_after_an_arrow_key_fills_an_empty_list(cx: &mut gpui_kit::TestAppContext) {
        let switcher = search_switcher(cx);
        switcher.update(cx, |switcher, cx| {
            switcher.navigated = true;
            switcher.apply_server(switcher.generation, reviews_and_two_messages(), cx);
            assert_eq!(row_names(switcher), [CHANNEL, "best", "second", "more"]);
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
            assert_eq!(row_names(switcher), ["one", "more", "Ada"]);

            switcher.pointer_left_rows(cx);
            assert_eq!(row_names(switcher), ["Ada", "one", "more"]);
        });
    }

    #[gpui_kit::test]
    fn enter_is_explained_once_the_search_ended(cx: &mut gpui_kit::TestAppContext) {
        let switcher = search_switcher(cx);
        switcher.update(cx, |switcher, cx| {
            assert_eq!(switcher.spoken_choice(), "");
            switcher.apply_local(switcher.generation, Vec::new(), cx);
            let all_results = switcher.spoken_choice();
            assert!(!all_results.is_empty());
            switcher.goal = Goal::AllResults;
            switcher.refresh("482170", cx);
            assert_eq!(switcher.spoken_choice(), all_results);
        });
    }

    #[gpui_kit::test]
    fn a_late_job_title_does_not_say_the_chosen_row_again(cx: &mut gpui_kit::TestAppContext) {
        let switcher = search_switcher(cx);
        switcher.update(cx, |switcher, cx| {
            let member = |id: &str| store::MemberRecord {
                user_id: Some(id.into()),
                display_name: id.into(),
            };
            let chat = store::ChatRecord {
                id: "ada".into(),
                kind: "oneOnOne".into(),
                members: vec![member("Ada"), member("Me")],
                ..Default::default()
            };
            let index = switcher.app.update(cx, |state, _| {
                state.directory.me = Some(crate::data::Person {
                    user_id: "Me".into(),
                    display_name: "Me".into(),
                });
                state.sidebar.chats = vec![chat];
                PeopleIndex::from_state(state)
            });
            switcher.people_index = index;
            let ada = Candidate {
                title: "Ada".into(),
                ..candidate(Selection::Chat("ada".into()))
            };
            switcher.candidates = vec![("Ada".into(), ada)];
            switcher.refresh("ada", cx);
            assert_eq!(switcher.spoken_choice(), "Ada");
            let answer = Suggestions {
                people: vec![SearchPerson {
                    user_id: Some("Ada".into()),
                    display_name: "Ada".into(),
                    job_title: Some("Designer".into()),
                    ..Default::default()
                }],
                ..Default::default()
            };
            switcher.apply_server(switcher.generation, answer, cx);
            assert_eq!(switcher.spoken(&switcher.rows[0]), "Ada, Designer");
            assert_eq!(switcher.spoken_choice(), "Ada");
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
            assert_eq!(row_names(switcher), ["chat", CHANNEL, "one", "two", "more"]);

            let mut with_best = answer.clone();
            with_best.best_matches = vec![best("Message", "two"), best("Channel", "ref.1")];
            switcher.apply_server(switcher.generation, with_best.clone(), cx);
            assert_eq!(row_names(switcher), [CHANNEL, "chat", "two", "one", "more"]);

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
                ["Stranger", CHANNEL, "chat", "two", "one", "more"]
            );

            switcher.candidates[0].1.title = "Typed".into();
            switcher.query = "typed".into();
            switcher.apply_server(switcher.generation, with_best, cx);
            assert_eq!(row_names(switcher), ["chat", CHANNEL, "two", "one", "more"]);
        });
    }

    fn chat(kind: &str, title: &str, user_ids: &[&str]) -> store::ChatRecord {
        let member = |id: &&str| store::MemberRecord {
            user_id: Some((*id).to_owned()),
            display_name: format!("{id} Doe"),
        };
        store::ChatRecord {
            id: title.to_owned(),
            kind: kind.to_owned(),
            title: title.to_owned(),
            members: user_ids.iter().chain(&["me"]).map(member).collect(),
            ..Default::default()
        }
    }

    fn state_with_chats(store: std::sync::Arc<store::Store>) -> crate::app_state::AppState {
        store.set_meta("me_user_id", "me").unwrap();
        let mut state = crate::app_state::AppState::new(store, Default::default());
        state.sidebar.chats = vec![
            chat("group", "Group", &["ann", "ben"]),
            chat("oneOnOne", "Ann", &["ann"]),
            chat("oneOnOne", "Robot", &["28:robot"]),
        ];
        state
    }

    /// The search field right after a click, with the group chat open.
    fn empty_field(
        state: crate::app_state::AppState,
        cx: &mut gpui_kit::TestAppContext,
    ) -> gpui_kit::Entity<Switcher> {
        use gpui_kit::{AppContext as _, WindowOptions};
        let open = Some(Selection::Chat("Group".into()));
        let (_, switcher) = cx.update(|cx| {
            let app = cx.new(|_| state);
            let candidates = super::candidates_from(app.read(cx));
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| Switcher::new(app, candidates, "", open, Goal::AllResults, window, cx))
            })
            .unwrap()
        });
        switcher
    }

    /// The window with the search open. What lies behind counts what the mouse does to it.
    struct Behind {
        switcher: gpui_kit::Entity<Switcher>,
        reached: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl gpui_kit::Render for Behind {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            _: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            use gpui_kit::{
                InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _,
                Styled as _, div,
            };
            let count = || {
                let reached = self.reached.clone();
                move || reached.set(reached.get() + 1)
            };
            let (moved, clicked) = (count(), count());
            let rows = div().h(gpui_kit::px(5000.)).w_full();
            div()
                .size_full()
                .child(
                    div()
                        .id("behind")
                        .absolute()
                        .size_full()
                        .overflow_y_scroll()
                        .on_mouse_move(move |_, _, _| moved())
                        .on_click(move |_, _, _| clicked())
                        .child(rows.on_scroll_wheel({
                            let scrolled = count();
                            move |_, _, _| scrolled()
                        })),
                )
                .child(self.switcher.clone())
        }
    }

    #[gpui_kit::test]
    fn the_mouse_does_not_reach_what_lies_behind_the_search(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{
            AppContext as _, Modifiers, ScrollDelta, ScrollWheelEvent, VisualTestContext,
            WindowOptions, point, px,
        };
        cx.update(gpui_kit::init);
        let reached = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = reached.clone();
        let (handle, behind) = cx.update(|cx| {
            let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
            let app = cx.new(|_| crate::app_state::AppState::new(store, Default::default()));
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let goal = Goal::AllResults;
                let switcher =
                    cx.new(|cx| Switcher::new(app, Vec::new(), "", None, goal, window, cx));
                cx.new(|_| Behind {
                    switcher,
                    reached: counted,
                })
            })
            .unwrap()
        });
        cx.run_until_parked();
        let switcher = behind.read_with(cx, |behind, _| behind.switcher.clone());
        let closed = std::rc::Rc::new(std::cell::Cell::new(0));
        let closes = closed.clone();
        let _events = cx.update(|cx| {
            cx.subscribe(&switcher, move |_, event: &SwitcherEvent, _| {
                if matches!(event, SwitcherEvent::Close) {
                    closes.set(closes.get() + 1);
                }
            })
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        let width = visual.update(|window, _| window.viewport_size().width);
        // Over the card, then beside it.
        for place in [point(width / 2., px(24.)), point(px(8.), px(300.))] {
            visual.simulate_mouse_move(place, None, Modifiers::default());
            visual.simulate_event(ScrollWheelEvent {
                position: place,
                delta: ScrollDelta::Pixels(point(px(0.), px(-60.))),
                ..Default::default()
            });
            assert_eq!(reached.get(), 0, "{place:?}");
        }
        assert_eq!(closed.get(), 0);
        visual.simulate_click(point(px(8.), px(300.)), Modifiers::default());
        assert_eq!((reached.get(), closed.get()), (0, 1));
    }

    fn answer_for_an_empty_field() -> Suggestions {
        let known = |id: &str, name: &str| SearchPerson {
            user_id: Some(id.into()),
            display_name: name.into(),
            ..Default::default()
        };
        let text = |text: &str, kind: Option<&str>| SearchText {
            text: text.into(),
            kind: kind.map(str::to_owned),
            ..Default::default()
        };
        Suggestions {
            people: vec![
                known("me", "Me Doe"),
                known("ann", "Ann Doe"),
                known("dan", "Dan"),
                known("cleo", "Cleo"),
            ],
            texts: vec![
                text("Messages from Ann", Some("PeopleAsText")),
                text("budget", None),
            ],
            files: vec![SearchFile {
                name: "Plan.docx".into(),
                url: Some("https://example.com/plan".into()),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[gpui_kit::test]
    fn an_empty_field_offers_find_people_and_earlier_searches(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        let switcher = empty_field(state_with_chats(store), cx);
        let answer = answer_for_an_empty_field();
        switcher.update(cx, |switcher, cx| {
            assert_eq!(row_names(switcher), ["find", "Ann", "Group", "Robot"]);
            assert_eq!(switcher.highlighted, None, "Enter must not leave the chat");
            switcher.goal = Goal::FirstResult;
            switcher.refresh("", cx);
            assert_eq!(switcher.highlighted, Some(2), "the latest conversation");
            switcher.goal = Goal::AllResults;
            switcher.refresh("", cx);

            switcher.apply_server(switcher.generation, answer, cx);
            assert_eq!(
                row_names(switcher),
                [
                    "find",
                    "Ann",
                    "Dan",
                    "Cleo",
                    "budget",
                    "Group",
                    "Robot",
                    "Plan.docx"
                ]
            );
            let Row::Conversation(group) = &switcher.rows[5].row else {
                panic!("expected the group chat");
            };
            assert_eq!(group.subtitle, "ann, ben");
        });
        let mut events = cx.events(&switcher);
        switcher.update(cx, |switcher, cx| {
            switcher.highlighted = Some(4);
            switcher.pick(cx);
        });
        assert!(matches!(
            events.try_recv().unwrap(),
            SwitcherEvent::ShowResults { query, tab: SearchTab::All } if query == "budget"
        ));
    }

    #[gpui_kit::test]
    fn the_last_answer_shows_at_once_after_a_restart(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        let before = empty_field(state_with_chats(store.clone()), cx);
        let shown = before.update(cx, |switcher, cx| {
            switcher.apply_server(switcher.generation, answer_for_an_empty_field(), cx);
            row_names(switcher)
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        });
        assert_eq!(shown[..5], ["find", "Ann", "Dan", "Cleo", "budget"]);
        before.update(cx, |switcher, cx| {
            switcher.refresh("ann", cx);
            switcher.apply_server(switcher.generation, Suggestions::default(), cx);
        });
        cx.run_until_parked();

        let offline = ["find", "Ann", "budget", "Group", "Robot", "Plan.docx"];
        let after = empty_field(state_with_chats(store.clone()), cx);
        after.update(cx, |switcher, cx| {
            assert_eq!(row_names(switcher), offline, "only people with a chat open");
            switcher.app.update(cx, |state, cx| {
                state.engine = Some(crate::app_state::test_engine(store));
                cx.emit(AppEvent::EngineReady);
            });
        });
        after.update(cx, |switcher, cx| {
            assert_eq!(row_names(switcher), offline, "not signed in yet");
            switcher.goal = Goal::FirstResult;
            switcher.arrange(cx);
            assert_eq!(switcher.highlighted, Some(3), "Enter opens the last chat");
            switcher.app.update(cx, |state, cx| {
                state.connection = ConnectionState::Online;
                cx.emit(AppEvent::Status);
            });
        });
        after.update(cx, |switcher, _| {
            assert_eq!(row_names(switcher), shown);
            assert_eq!(switcher.highlighted, Some(5), "still the last chat");
        });

        let other_org = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        let other_org = empty_field(state_with_chats(other_org), cx);
        other_org.update(cx, |switcher, _| {
            assert_eq!(row_names(switcher), ["find", "Ann", "Group", "Robot"]);
        });
    }

    #[test]
    fn an_answer_saved_by_another_version_still_opens() {
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        let state = crate::app_state::AppState::new(store.clone(), Default::default());
        let saved = |json: &str| {
            store.set_meta(SAVED_ANSWER_META_KEY, json).unwrap();
            saved_answer(&state)
        };
        let older = saved(r#"{"people": [{"display_name": "Ann", "gone": 1}]}"#).unwrap();
        assert_eq!(older.people[0].display_name, "Ann");
        assert_eq!(saved("not json"), None);
    }

    #[gpui_kit::test]
    fn enter_in_the_search_field_shows_all_results(cx: &mut gpui_kit::TestAppContext) {
        let switcher = search_switcher(cx);
        let mut events = cx.events(&switcher);
        let mut shown = |switcher: &gpui_kit::Entity<Switcher>, cx: &mut _| {
            let _: &mut gpui_kit::TestAppContext = cx;
            switcher.update(cx, |switcher, cx| switcher.pick(cx));
            match events.try_recv() {
                Ok(SwitcherEvent::ShowResults { query, tab }) => Some((query, tab)),
                _ => None,
            }
        };
        switcher.update(cx, |switcher, cx| {
            switcher.goal = Goal::AllResults;
            switcher.refresh("", cx);
        });
        assert_eq!(shown(&switcher, cx), None);
        switcher.update(cx, |switcher, cx| {
            switcher.choose_tab(SearchTab::Files, cx);
            switcher.refresh("Reviews ", cx);
            assert_eq!(row_names(switcher), [CHANNEL]);
        });
        assert_eq!(
            shown(&switcher, cx),
            Some(("Reviews".into(), SearchTab::Files))
        );
        switcher.update(cx, |switcher, cx| {
            switcher.chosen_tab = None;
            switcher.goal = Goal::FirstResult;
            switcher.refresh("Reviews", cx);
        });
        assert_eq!(shown(&switcher, cx), None, "the shortcut goes to the chat");
    }

    #[test]
    fn contacts_show_the_first_name_above_the_rest() {
        let lines = |name| {
            let (first, last) = name_lines(name);
            [first, last]
        };
        assert_eq!(lines("Ada King Lovelace"), ["Ada", "King Lovelace"]);
        assert_eq!(lines("Lindqvist, Mara"), ["Mara", "Lindqvist"]);
        assert_eq!(lines(" Ada "), ["Ada", ""]);
    }
    #[gpui_kit::test]
    fn a_group_that_comes_twice_is_read_twice(cx: &mut gpui_kit::TestAppContext) {
        use super::{Entry, Group};
        use gpui_kit::{AppContext as _, VisualTestContext, WindowOptions};

        cx.update(gpui_kit::init);
        let rows = [Group::Files, Group::Meetings, Group::Files].map(|group| Entry {
            group,
            row: Row::RecentSearch("budget".into()),
        });
        let handle = cx.update(|cx| {
            let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
            let app = cx.new(|_| crate::app_state::AppState::new(store, Default::default()));
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                window.activate_a11y_for_test();
                let goal = Goal::AllResults;
                cx.new(|cx| Switcher {
                    rows: rows.into(),
                    ..Switcher::new(app, Vec::new(), "", None, goal, window, cx)
                })
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle.0, cx);
        let tree = visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            window.debug_a11y_tree_json().unwrap()
        });
        assert_eq!(tree.matches("\"Heading\"").count(), 3, "{tree}");
    }
}
