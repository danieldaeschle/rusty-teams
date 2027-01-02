use std::collections::{HashMap, HashSet};

use chrono::{Local, NaiveDate, Utc};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::{ChatRecord, MessageScope, SearchHit, Store};
use teams_core::needs_email_lookup;
use teams_core::substrate_search::{
    FileKind, QueryRequest, QueryResults, QueryScope, SearchPerson, SearchSession, Suggestions,
};

use super::search_operators::{self, Known};
use super::search_page_filters::{Filters, Kind, Place};
use super::search_page_images::{CARD_GAP, FoundPicture, found_pictures, picture_card};
use super::switcher::{
    Candidate, MessageResult, SwitcherEvent, candidate_avatar, candidates_from, chat_candidate,
    message_results, stored_candidate,
};
use super::switcher_meetings::{found_meetings, in_order, known_meetings, meeting_row};
use super::switcher_parts::{
    AVATAR_SIZE, file_row, message_row, person_photo, row_frame, row_ids, row_text,
};
use super::switcher_people::PeopleIndex;
use super::switcher_rows::Row;
use super::switcher_server::{
    PersonResult, file_results, in_server_order, merge_messages, my_user_id,
    personal_person_results, server_message_results, server_person_results,
};
use crate::active_locale::ActiveLocale;
use crate::app_state::{AppState, Selection};
use crate::i18n::{tr, tr_with};
use crate::runtime;
use crate::theme;
use app_ui_kit::channel_tabs::tab_label;
use app_ui_kit::date_filter::DateFilter;
use app_ui_kit::scroll_edge::with_top_edge;
use app_ui_kit::search_filters::{DateRange, Sender, bare_user_id, file_kind_name};
use app_ui_kit::spoken::{
    SpokenControl as _, announcement, counted, joined, read_heading, read_news, read_text,
};
use state::search_page::{SearchPage, SearchTab};

pub const SEARCH_PAGE_TAG: &str = "shell/islands/main/search-page";
const HEADER_HEIGHT: f32 = 48.;
const FILTERS_HEIGHT: f32 = 44.;
const CHIP_HEIGHT: f32 = 26.;
const PAGE_PADDING: f32 = 20.;
const LIST_WIDTH: f32 = 760.;
const CACHED_MESSAGES: usize = 500;
/// Rows of the cache that show at first, and with each "More".
const CACHED_PAGE: usize = 25;
/// What the All tab shows of each kind, as Teams asks for it.
const SECTION_ROWS: usize = 3;
const PEOPLE_SECTION_ROWS: usize = 4;
const MAX_CHOICES: usize = 20;
const SUGGESTION_PLACEHOLDER: &str = "%{suggestion}";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Loading,
    Ready,
    Failed,
}

/// All results of a search, by tab. Cached ones show at once, and Teams' own come on top.
pub struct SearchPageView {
    app: Entity<AppState>,
    page: Option<SearchPage>,
    /// The query without the operators that became filters.
    text: String,
    filters: Filters,
    candidates: Vec<(String, Candidate)>,
    conversations: HashMap<String, (String, Selection)>,
    /// Hidden chats of the results, which only Teams knows.
    fetched_chats: HashMap<String, ChatRecord>,
    asked_chats: HashSet<String>,
    people_index: PeopleIndex,
    local: Vec<Candidate>,
    local_messages: Vec<MessageResult>,
    cached_shown: usize,
    /// Found by their address, for a personal account.
    personal_people: Vec<PersonResult>,
    server: Suggestions,
    /// The words that Teams thinks were meant.
    suggested_text: Option<String>,
    more_available: bool,
    next_from: usize,
    status: Status,
    session: SearchSession,
    generation: u64,
    /// Lookups of this search that can still bring results: in what this computer has, and for
    /// found chats that are in none of the lists on the left.
    pending_lookups: usize,
    scroll: ScrollHandle,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<SwitcherEvent> for SearchPageView {}

fn scope_of(tab: SearchTab) -> QueryScope {
    match tab {
        SearchTab::All => QueryScope::All,
        SearchTab::Messages => QueryScope::Messages,
        SearchTab::Files => QueryScope::Files,
        SearchTab::People => QueryScope::People,
        SearchTab::Channels => QueryScope::Channels,
        SearchTab::GroupChats => QueryScope::Chats,
        SearchTab::Meetings => QueryScope::Meetings,
        SearchTab::Images => QueryScope::Images,
    }
}

fn more_label(tab: SearchTab) -> Option<String> {
    Some(tr(match tab {
        SearchTab::All | SearchTab::Images => return None,
        SearchTab::Messages => "search_page.more_messages",
        SearchTab::Files => "search_page.more_files",
        SearchTab::People => "search_page.more_people",
        SearchTab::Channels => "search_page.more_channels",
        SearchTab::GroupChats => "search_page.more_group_chats",
        SearchTab::Meetings => "search_page.more_meetings",
    }))
}

impl SearchPageView {
    pub fn new(app: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let subscriptions = [
            cx.observe(&app, |this, _, cx| this.follow_page(cx)),
            cx.observe_global::<ActiveLocale>(Self::translate_rows),
        ];
        let people_index = PeopleIndex::from_state(app.read(cx));
        SearchPageView {
            app,
            page: None,
            text: String::new(),
            filters: Filters::default(),
            candidates: Vec::new(),
            conversations: HashMap::new(),
            fetched_chats: HashMap::new(),
            asked_chats: HashSet::new(),
            people_index,
            local: Vec::new(),
            local_messages: Vec::new(),
            cached_shown: CACHED_PAGE,
            personal_people: Vec::new(),
            server: Suggestions::default(),
            suggested_text: None,
            more_available: false,
            next_from: 0,
            status: Status::Ready,
            session: SearchSession::new(),
            generation: 0,
            pending_lookups: 0,
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    fn follow_page(&mut self, cx: &mut Context<Self>) {
        let page = self.app.read(cx).search_page.clone();
        if self.page == page {
            if page.is_some() {
                cx.notify();
            }
            return;
        }
        let search = |page: &Option<SearchPage>| {
            let page = page.as_ref()?;
            Some((page.query.clone(), page.from.clone()))
        };
        let new_search = search(&self.page) != search(&page);
        self.page = page;
        if self.page.is_some() {
            self.read_conversations(cx);
        }
        if new_search {
            self.read_query(cx);
        }
        self.search(cx);
    }

    fn read_query(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.page.clone() else {
            self.text.clear();
            self.filters = Filters::default();
            return;
        };
        let read = search_operators::read(&page.query, &self.known(), |user_id| {
            let chat_id = self.people_index.one_on_one_with(user_id)?;
            let (title, selection) = self.conversations.get(chat_id)?.clone();
            Some(Place { selection, title })
        });
        self.text = read.text;
        self.filters = read.filters;
        if let Some((user_id, name)) = page.from {
            self.filters.from = Some(Sender { user_id, name });
        }
        let has_filters = matches!(page.tab, SearchTab::Messages | SearchTab::Files);
        let tab = read
            .tab
            .or_else(|| (self.filters.is_active() && !has_filters).then_some(SearchTab::Messages))
            .filter(|tab| *tab != page.tab);
        if let (Some(tab), Some(page)) = (tab, self.page.as_mut()) {
            page.tab = tab;
            self.app
                .update(cx, |state, cx| state.show_search_tab(tab, cx));
        }
    }

    /// Everyone and everything that `from:`, `with:` and `in:` can name.
    fn known(&self) -> Known {
        let partners = self.candidates.iter().filter_map(|(_, candidate)| {
            Some(Sender {
                user_id: self.people_index.partner(&candidate.selection)?.to_owned(),
                name: candidate.title.clone(),
            })
        });
        let members = self.people_index.members().filter_map(|member| {
            Some(Sender {
                user_id: member.user_id.clone()?,
                name: member.name.clone(),
            })
        });
        let places = self.candidates.iter().map(|(title, candidate)| Place {
            selection: candidate.selection.clone(),
            title: title.clone(),
        });
        Known {
            people: partners.chain(members).collect(),
            places: places.collect(),
        }
    }

    fn read_conversations(&mut self, cx: &App) {
        let state = self.app.read(cx);
        self.people_index = PeopleIndex::from_state(state);
        self.candidates = candidates_from(state);
        for (_, candidate) in &mut self.candidates {
            if let Some(members) = self.people_index.member_line(&candidate.selection) {
                candidate.subtitle = members;
            }
        }
        let by_id = self.candidates.iter().map(|(title, candidate)| {
            let id = candidate.selection.conversation_id().to_owned();
            (id, (title.clone(), candidate.selection.clone()))
        });
        self.conversations = by_id.collect();
    }

    fn tab(&self) -> SearchTab {
        self.page.as_ref().map_or(SearchTab::All, |page| page.tab)
    }

    fn change_filters(&mut self, change: impl FnOnce(&mut Filters), cx: &mut Context<Self>) {
        change(&mut self.filters);
        self.name_sender_on_page(cx);
        self.search(cx);
    }

    /// The person in the search field follows the filter.
    fn name_sender_on_page(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.page.as_mut().filter(|page| page.query.is_empty()) else {
            return;
        };
        let sender = self.filters.from.clone();
        page.from = sender.map(|sender| (sender.user_id, sender.name));
        let from = page.from.clone();
        self.app
            .update(cx, |state, cx| state.set_search_person(from, cx));
    }

    /// Searches for the words that Teams suggests. The tab and the filters stay.
    fn search_suggested(&mut self, cx: &mut Context<Self>) {
        let Some((words, page)) = self.suggested_text.take().zip(self.page.as_mut()) else {
            return;
        };
        page.query = search_operators::with_text(&page.query, &self.text, &words);
        self.text = words;
        let query = page.query.clone();
        self.app
            .update(cx, |state, cx| state.set_search_query(query, cx));
        self.search(cx);
    }

    /// Only messages and files have a filter bar, so the other tabs search without filters.
    fn filters_in_use(&self) -> Filters {
        match self.tab() {
            SearchTab::Messages => self.filters.of_messages(),
            SearchTab::Files => self.filters.of_files(),
            _ => Filters::default(),
        }
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.asked_chats.clear();
        self.server = Suggestions::default();
        self.suggested_text = None;
        self.local.clear();
        self.local_messages.clear();
        self.cached_shown = CACHED_PAGE;
        self.personal_people.clear();
        self.next_from = 0;
        self.more_available = false;
        self.scroll.set_offset(Default::default());
        self.status = Status::Ready;
        self.pending_lookups = 0;
        cx.notify();
        if self.search_known(cx) {
            self.ask_teams(cx);
        }
    }

    /// Finds what this computer has. False when there is nothing to search for.
    fn search_known(&mut self, cx: &mut Context<Self>) -> bool {
        if self.page.is_none() || (self.text.is_empty() && !self.filters_in_use().is_active()) {
            return false;
        }
        if !self.text.is_empty() {
            self.local = self
                .people_index
                .search(&self.text, &self.candidates, usize::MAX);
        }
        self.search_cache(self.text.clone(), cx);
        true
    }

    /// The found rows store dates and titles. The answer of Teams and the scroll position stay.
    fn translate_rows(&mut self, cx: &mut Context<Self>) {
        if self.page.is_none() {
            return;
        }
        self.read_conversations(cx);
        self.add_stored_conversations(cx);
        self.search_known(cx);
        cx.notify();
    }

    fn search_cache(&mut self, query: String, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        let store = state.store.clone();
        let my_id = state.directory.me.as_ref().map(|me| me.user_id.clone());
        let generation = self.generation;
        let filters = self.filters_in_use();
        let conversations = self.conversations.clone();
        self.pending_lookups += 1;
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    cached_messages(&store, &query, &filters, &conversations, my_id.as_deref())
                })
                .await;
            this.update(cx, |view, cx| {
                if view.generation == generation {
                    view.pending_lookups -= 1;
                    // The labels of the dates depend on settings of the main thread.
                    view.local_messages = message_results(
                        found,
                        &view.conversations,
                        today(),
                        app_base::format::Zone::Local,
                    );
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn ask_teams(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.page.clone() else {
            return;
        };
        if self.app.read(cx).mode.demo {
            let filters = self.filters_in_use();
            self.suggested_text = crate::demo::suggested_text(&self.text);
            self.server.files = crate::demo::found_files(&self.text);
            self.server.files.retain(|file| filters.admits_file(file));
            if page.tab == SearchTab::Images {
                self.server.messages = crate::demo::found_picture_messages(&self.text);
                self.load_pictures(cx);
            }
        }
        let Some(engine) = self.app.read(cx).engine.clone() else {
            self.ask_personal(self.text.clone(), cx);
            return;
        };
        self.status = Status::Loading;
        let filters = self.filters_in_use();
        let place = filters.place.as_ref().map(|place| &place.selection);
        let team_id = match place {
            Some(Selection::Channel(id)) => self.app.read(cx).channel_team_id(id),
            _ => None,
        };
        let request = QueryRequest::new(self.text.clone(), scope_of(page.tab))
            .with_filters(filters.server_filters(today()))
            .with_file_filters(filters.file_filters(team_id))
            .page(self.next_from);
        let page_size = request.size;
        let generation = self.generation;
        let session = self.session.clone();
        let receiver = runtime::spawn(async move { engine.server_query(&session, &request).await });
        cx.spawn(async move |this, cx| {
            let answer = receiver.await.ok().and_then(Result::ok);
            this.update(cx, |view, cx| {
                if view.generation == generation {
                    // A page that failed is asked for again.
                    if answer.is_some() {
                        view.next_from += page_size;
                    }
                    view.apply_teams(answer, cx);
                    if view.misses_person_with_email() {
                        view.ask_directory(cx);
                    }
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Teams' search leaves out people of other organizations, also by their full email.
    fn misses_person_with_email(&self) -> bool {
        self.status == Status::Ready
            && matches!(self.tab(), SearchTab::All | SearchTab::People)
            && needs_email_lookup(&self.server.people, &self.text)
    }

    fn ask_directory(&mut self, cx: &mut Context<Self>) {
        let query = self.page.is_some().then(|| self.text.clone());
        let Some((query, engine)) = query.zip(self.app.read(cx).engine.clone()) else {
            return;
        };
        self.status = Status::Loading;
        let generation = self.generation;
        let receiver = runtime::spawn(async move { engine.people_with_email(&query).await });
        cx.spawn(async move |this, cx| {
            let found = receiver.await.ok().and_then(Result::ok);
            this.update(cx, |view, cx| {
                if view.generation == generation {
                    view.add_directory_people(found, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// They come first, because the All tab shows only a few people.
    fn add_directory_people(&mut self, found: Option<Vec<SearchPerson>>, cx: &mut Context<Self>) {
        cx.notify();
        let Some(found) = found else {
            self.status = Status::Failed;
            return;
        };
        self.status = Status::Ready;
        self.server.people.splice(0..0, found);
        self.load_photos(cx);
    }

    /// A personal account finds people by their address only.
    fn ask_personal(&mut self, query: String, cx: &mut Context<Self>) {
        let Some(session) = self.app.read(cx).personal_session.clone() else {
            return;
        };
        if !query.contains('@') || !matches!(self.tab(), SearchTab::All | SearchTab::People) {
            return;
        }
        self.status = Status::Loading;
        let generation = self.generation;
        let receiver =
            runtime::spawn(async move { chatsvc::personal::search_people(&session, &query).await });
        cx.spawn(async move |this, cx| {
            let found = receiver.await.ok().and_then(Result::ok);
            this.update(cx, |view, cx| {
                if view.generation != generation {
                    return;
                }
                view.status = match found {
                    Some(_) => Status::Ready,
                    None => Status::Failed,
                };
                let my_id = my_user_id(view.app.read(cx));
                view.personal_people =
                    personal_person_results(found.unwrap_or_default(), my_id.as_deref());
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Cached rows that are still hidden, or a next page of Teams.
    fn has_more(&self) -> bool {
        let cached = match self.tab() {
            SearchTab::All | SearchTab::Files | SearchTab::Meetings | SearchTab::Images => 0,
            SearchTab::Messages => self.local_messages.len(),
            tab => {
                let wanted = self.local.iter();
                wanted
                    .filter(|candidate| self.belongs_to(tab, &candidate.selection))
                    .count()
            }
        };
        self.more_available || cached > self.cached_shown
    }

    fn show_more(&mut self, cx: &mut Context<Self>) {
        self.cached_shown += CACHED_PAGE;
        if self.more_available {
            self.ask_teams(cx);
        }
        cx.notify();
    }

    fn belongs_to(&self, tab: SearchTab, selection: &Selection) -> bool {
        let one_on_one = self.people_index.is_one_on_one(selection);
        match tab {
            SearchTab::People => one_on_one,
            SearchTab::GroupChats => matches!(selection, Selection::Chat(_)) && !one_on_one,
            SearchTab::Channels => matches!(selection, Selection::Channel(_)),
            _ => false,
        }
    }

    fn apply_teams(&mut self, answer: Option<QueryResults>, cx: &mut Context<Self>) {
        cx.notify();
        let Some(answer) = answer else {
            self.status = Status::Failed;
            return;
        };
        self.status = Status::Ready;
        self.more_available = match self.tab() {
            SearchTab::All | SearchTab::Images => false,
            SearchTab::Messages => answer.messages.more_available,
            SearchTab::Files => answer.files.more_available,
            SearchTab::People => answer.people.more_available,
            SearchTab::Channels => answer.channels.more_available,
            SearchTab::GroupChats => answer.chats.more_available,
            SearchTab::Meetings => answer.events.more_available,
        };
        self.suggested_text = answer.suggested_text.or(self.suggested_text.take());
        self.server.people.extend(answer.people.items);
        self.server.chats.extend(answer.chats.items);
        self.server.channels.extend(answer.channels.items);
        self.server.messages.extend(answer.messages.items);
        self.server.files.extend(answer.files.items);
        self.server.events.extend(answer.events.items);
        self.add_stored_conversations(cx);
        self.load_hidden_chats(cx);
        self.load_photos(cx);
        self.load_pictures(cx);
    }

    /// Teams also finds what is in none of the lists on the left, such as a hidden chat.
    fn add_stored_conversations(&mut self, cx: &App) {
        let state = self.app.read(cx);
        let messages = self.server.messages.iter();
        let ids = messages
            .map(|message| &message.conversation_id)
            .chain(self.server.chats.iter().map(|chat| &chat.thread_id))
            .chain(self.server.channels.iter().map(|found| &found.thread_id));
        for id in ids {
            if self.conversations.contains_key(id) {
                continue;
            }
            let fetched = || {
                let chat = self.fetched_chats.get(id)?;
                Some(chat_candidate(chat, state.directory.me.as_ref()))
            };
            if let Some((title, candidate)) = stored_candidate(state, id).or_else(fetched) {
                let place = (title.clone(), candidate.selection.clone());
                self.conversations.insert(id.clone(), place);
                self.candidates.push((title, candidate));
            }
        }
    }

    /// The results name a chat by its id alone. Without its title they cannot be shown.
    fn load_hidden_chats(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.app.read(cx).engine.clone() else {
            return;
        };
        let messages = self.server.messages.iter();
        let ids = messages
            .map(|message| &message.conversation_id)
            .chain(self.server.chats.iter().map(|chat| &chat.thread_id));
        let mut unknown = Vec::new();
        for id in ids {
            if !self.conversations.contains_key(id) && self.asked_chats.insert(id.clone()) {
                unknown.push(id.clone());
            }
        }
        if unknown.is_empty() {
            return;
        }
        self.pending_lookups += 1;
        let generation = self.generation;
        let receiver = runtime::spawn(async move { engine.chats_outside_the_list(unknown).await });
        cx.spawn(async move |this, cx| {
            let chats = receiver.await.unwrap_or_default();
            this.update(cx, |view, cx| {
                if view.generation == generation {
                    view.pending_lookups -= 1;
                }
                view.add_hidden_chats(chats, cx)
            })
            .ok();
        })
        .detach();
    }

    fn add_hidden_chats(&mut self, chats: Vec<ChatRecord>, cx: &mut Context<Self>) {
        let chats = chats.into_iter().map(|chat| (chat.id.clone(), chat));
        self.fetched_chats.extend(chats);
        self.add_stored_conversations(cx);
        self.load_photos(cx);
        self.load_pictures(cx);
        cx.notify();
    }

    fn load_photos(&self, cx: &mut Context<Self>) {
        let people = self.server.people.iter();
        let mut user_ids: Vec<String> =
            people.filter_map(|person| person.user_id.clone()).collect();
        let messages = self.rows(SearchTab::Messages, cx).into_iter();
        user_ids.extend(messages.filter_map(|row| match row {
            Row::Message(message) => message.author_id,
            _ => None,
        }));
        let app = self.app.clone();
        cx.defer(move |cx| app.update(cx, |state, cx| state.request_avatars(user_ids, cx)));
    }

    fn pictures(&self) -> Vec<FoundPicture> {
        if self.tab() != SearchTab::Images {
            return Vec::new();
        }
        found_pictures(
            &self.server.messages,
            &self.server.files,
            &self.conversations,
        )
    }

    fn load_pictures(&self, cx: &mut Context<Self>) {
        let pictures = self.pictures();
        if pictures.is_empty() {
            return;
        }
        let app = self.app.clone();
        cx.defer(move |cx| {
            app.update(cx, |state, cx| {
                let people = pictures.iter();
                let people = people.filter_map(|picture| picture.author_id.clone());
                state.request_avatars(people.collect(), cx);
                let images = pictures.into_iter().map(|picture| picture.image);
                state.request_images(images.collect(), cx);
            })
        });
    }

    fn rows(&self, tab: SearchTab, cx: &App) -> Vec<Row> {
        match tab {
            SearchTab::All | SearchTab::Images => Vec::new(),
            SearchTab::Messages => self.messages().into_iter().map(Row::Message).collect(),
            SearchTab::Files => {
                let files = file_results(&self.server.files);
                files.into_iter().map(Row::File).collect()
            }
            SearchTab::People => self.people(cx),
            SearchTab::Channels | SearchTab::GroupChats => self.conversations_of(tab),
            SearchTab::Meetings => {
                let query = self.page.as_ref().map_or("", |page| page.query.as_str());
                let known = known_meetings(self.app.read(cx), query);
                in_order(known, found_meetings(&self.server.events), Utc::now())
                    .into_iter()
                    .map(Row::Meeting)
                    .collect()
            }
        }
    }

    fn messages(&self) -> Vec<MessageResult> {
        let server = server_message_results(
            &self.server.messages,
            &self.conversations,
            today(),
            app_base::format::Zone::Local,
        );
        let shown = self.local_messages.len().min(self.cached_shown);
        merge_messages(&self.local_messages[..shown], &server, &[], usize::MAX)
    }

    fn conversations_of(&self, tab: SearchTab) -> Vec<Row> {
        let wanted = |selection: &Selection| self.belongs_to(tab, selection);
        let local: Vec<Candidate> = self
            .local
            .iter()
            .filter(|candidate| wanted(&candidate.selection))
            .take(self.cached_shown)
            .cloned()
            .collect();
        in_server_order(
            &self.server,
            &local,
            &self.candidates,
            &self.people_index,
            usize::MAX,
        )
        .into_iter()
        .filter(|candidate| wanted(&candidate.selection))
        .map(Row::Conversation)
        .collect()
    }

    fn people(&self, cx: &App) -> Vec<Row> {
        let me = self.app.read(cx).directory.me.as_ref();
        let mut known = self.conversations_of(SearchTab::People);
        let mut found =
            server_person_results(&self.server.people, me.map(|me| me.user_id.as_str()));
        found.extend(self.personal_people.iter().cloned());
        for row in &mut known {
            let Row::Conversation(candidate) = row else {
                continue;
            };
            let id = candidate.selection.conversation_id();
            let person = found
                .iter()
                .find(|person| self.people_index.one_on_one_with(&person.user_id) == Some(id));
            candidate.subtitle = person.map_or_else(String::new, |person| person.subtitle.clone());
        }
        let shown: Vec<Candidate> = known
            .iter()
            .filter_map(|row| match row {
                Row::Conversation(candidate) => Some(candidate.clone()),
                _ => None,
            })
            .collect();
        let shown = self.people_index.shown_in(&shown);
        let others = found
            .into_iter()
            .filter(|person| !shown.contains(&person.user_id, &person.name));
        known.into_iter().chain(others.map(Row::Person)).collect()
    }

    fn show_tab(&self, tab: SearchTab, cx: &mut Context<Self>) {
        self.app
            .update(cx, |state, cx| state.show_search_tab(tab, cx));
    }

    fn tabs(&self, cx: &Context<Self>) -> Stateful<Div> {
        let view = cx.weak_entity();
        let tabs = SearchTab::ALL.map(|tab| {
            let view = view.clone();
            tab_label(
                ElementId::Name(format!("search-tab-{tab:?}").into()),
                &tab.label(),
                tab == self.tab(),
                false,
                move |_, cx| {
                    view.update(cx, |view, cx| view.show_tab(tab, cx)).ok();
                },
            )
        });
        h_flex()
            .id("search-tabs")
            .role(Role::TabList)
            .h(px(HEADER_HEIGHT))
            .w_full()
            .flex_none()
            .px(px(PAGE_PADDING - 10.))
            .gap(px(4.))
            .children(tabs)
    }

    fn filter_bar(&self, cx: &Context<Self>) -> Div {
        let place = self.filters.place.as_ref();
        let from = self.filters.from.as_ref();
        let in_files = self.tab() == SearchTab::Files;
        let person_label = if in_files {
            "search_page.modified_by"
        } else {
            "search_page.person"
        };
        let kinds = [Kind::Chat, Kind::Channel].map(|kind| (kind_name(kind), kind));
        let places = self
            .place_choices()
            .into_iter()
            .map(|place| (place.title.clone(), place));
        let people = self
            .person_choices()
            .into_iter()
            .map(|sender| (sender.name.clone(), sender));
        h_flex()
            .min_h(px(FILTERS_HEIGHT))
            .w_full()
            .flex_none()
            .flex_wrap()
            .px(px(PAGE_PADDING))
            .py(px(6.))
            .gap(px(6.))
            .items_center()
            .when(!in_files, |bar| {
                bar.child(self.choice(
                    "search-type",
                    ChipLabel::new("search_page.type", self.filters.kind.map(kind_name)),
                    self.filters.kind,
                    kinds.into(),
                    |filters| &mut filters.kind,
                    cx,
                ))
            })
            .child(self.choice(
                "search-in",
                ChipLabel::new("search_page.in", place.map(|place| place.title.clone())),
                self.filters.place.clone(),
                places.collect(),
                |filters| &mut filters.place,
                cx,
            ))
            .child(self.choice(
                "search-person",
                ChipLabel::new(person_label, from.map(|from| from.name.clone())),
                self.filters.from.clone(),
                people.collect(),
                |filters| &mut filters.from,
                cx,
            ))
            .when(in_files, |bar| {
                let kinds = FileKind::ALL.map(|kind| (file_kind_name(kind), kind));
                bar.child(self.choice(
                    "search-file-type",
                    ChipLabel::new(
                        "search_page.file_type",
                        self.filters.file_kind.map(file_kind_name),
                    ),
                    self.filters.file_kind,
                    kinds.into(),
                    |filters| &mut filters.file_kind,
                    cx,
                ))
            })
            .when(!in_files, |bar| self.message_chips(bar, cx))
            .when(self.filters_in_use().is_active(), |bar| {
                bar.child(
                    Button::new("search-clear")
                        .ghost()
                        .compact()
                        .h(px(CHIP_HEIGHT))
                        .text_size(theme::text_small())
                        .label(tr("search_page.clear_all"))
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.change_filters(|filters| *filters = Filters::default(), cx)
                        })),
                )
            })
    }

    fn message_chips(&self, bar: Div, cx: &Context<Self>) -> Div {
        bar.child(self.date_chip(cx))
            .child(self.toggle(
                "search-mentions",
                tr("state.find.mentions"),
                self.filters.mentions_me,
                |filters| filters.mentions_me = !filters.mentions_me,
                cx,
            ))
            .child(self.toggle(
                "search-attachment",
                tr("state.find.has_attachment"),
                self.filters.has_attachment,
                |filters| filters.has_attachment = !filters.has_attachment,
                cx,
            ))
            .child(self.toggle(
                "search-hide-apps",
                tr("search_page.hide_apps"),
                self.filters.hide_apps,
                |filters| filters.hide_apps = !filters.hide_apps,
                cx,
            ))
    }

    fn date_chip(&self, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let chosen = self.filters.date;
        let label = ChipLabel::new("state.find.date", chosen.map(DateRange::label));
        let chip = chip_button("search-date", label);
        DateFilter::new(chip, chosen, move |range, _, cx| {
            view.update(cx, |view, cx| {
                view.change_filters(|filters| filters.date = range, cx)
            })
            .ok();
        })
    }

    /// A chip with a menu. A second click on the chosen entry takes the filter away.
    fn choice<T: Clone + PartialEq + 'static>(
        &self,
        id: &'static str,
        label: ChipLabel,
        chosen: Option<T>,
        choices: Vec<(String, T)>,
        field: fn(&mut Filters) -> &mut Option<T>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let view = cx.weak_entity();
        chip_button(id, label).dropdown_menu(move |menu: PopupMenu, _, _| {
            choices.iter().fold(menu, |menu, (label, value)| {
                let checked = chosen.as_ref() == Some(value);
                let (view, value) = (view.clone(), value.clone());
                menu.item(PopupMenuItem::new(label.clone()).checked(checked).on_click(
                    move |_, _, cx| {
                        let value = (!checked).then(|| value.clone());
                        view.update(cx, |view, cx| {
                            view.change_filters(|filters| *field(filters) = value, cx)
                        })
                        .ok();
                    },
                ))
            })
        })
    }

    fn toggle(
        &self,
        id: &'static str,
        label: String,
        selected: bool,
        change: fn(&mut Filters),
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        h_flex()
            .id(id)
            .h(px(CHIP_HEIGHT))
            .px(px(12.))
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
            .on_press(cx.listener(move |view, _, _, cx| view.change_filters(change, cx)))
    }

    /// The conversations of the results first, then the latest ones.
    fn place_choices(&self) -> Vec<Place> {
        let mut places: Vec<Place> = self.filters.place.clone().into_iter().collect();
        let of_results = self.messages().into_iter().map(|message| Place {
            selection: message.jump.selection,
            title: message.conversation,
        });
        let latest = self.candidates.iter().map(|(title, candidate)| Place {
            selection: candidate.selection.clone(),
            title: title.clone(),
        });
        for place in of_results.chain(latest) {
            if places.len() >= MAX_CHOICES {
                break;
            }
            if !places
                .iter()
                .any(|other| other.selection == place.selection)
            {
                places.push(place);
            }
        }
        places
    }

    /// The writers of the results first, then the people of the latest 1:1 chats.
    fn person_choices(&self) -> Vec<Sender> {
        let mut people: Vec<Sender> = self.filters.from.clone().into_iter().collect();
        let writers = self.messages().into_iter().filter_map(|message| {
            Some(Sender {
                user_id: message.author_id?,
                name: message.author,
            })
        });
        let partners = self.candidates.iter().filter_map(|(_, candidate)| {
            Some(Sender {
                user_id: self.people_index.partner(&candidate.selection)?.to_owned(),
                name: candidate.title.clone(),
            })
        });
        for sender in writers.chain(partners) {
            if people.len() >= MAX_CHOICES {
                break;
            }
            let known = |other: &Sender| {
                app_ui_kit::search_filters::same_user(&other.user_id, &sender.user_id)
            };
            if !people.iter().any(known) {
                people.push(sender);
            }
        }
        people
    }

    fn row_element(&self, id: ElementId, row: &Row, cx: &Context<Self>) -> AnyElement {
        let directory = &self.app.read(cx).directory;
        let frame = row_frame(id, false);
        let element = match row {
            Row::Conversation(candidate) => frame
                .child(candidate_avatar(
                    directory,
                    &candidate.avatar,
                    AVATAR_SIZE,
                    theme::surface(),
                ))
                .child(row_text(
                    candidate.title.clone(),
                    candidate.subtitle.clone(),
                )),
            Row::Person(person) => frame
                .child(person_photo(person, &self.app, directory, AVATAR_SIZE))
                .child(row_text(person.name.clone(), person.subtitle.clone())),
            Row::Message(message) => message_row(frame, message, directory),
            Row::File(file) => file_row(frame, file),
            Row::Meeting(meeting) => meeting_row(frame, meeting),
            Row::FindInConversation(_) | Row::RecentSearch(_) | Row::MoreMessages(_) => frame,
        };
        let event = row.pick_event();
        element
            .button_named(row.spoken())
            .on_press(cx.listener(move |_, _, _, cx| cx.emit(event.clone())))
            .into_any_element()
    }

    /// What the page lists: each kind of the All tab with a way to its tab, or one tab alone.
    fn sections(&self, cx: &App) -> Vec<(SearchTab, Vec<Row>, bool)> {
        if self.tab() != SearchTab::All {
            return vec![(self.tab(), self.rows(self.tab(), cx), false)];
        }
        [
            (SearchTab::People, PEOPLE_SECTION_ROWS),
            (SearchTab::GroupChats, SECTION_ROWS),
            (SearchTab::Messages, SECTION_ROWS),
            (SearchTab::Files, SECTION_ROWS),
            (SearchTab::Channels, SECTION_ROWS),
            (SearchTab::Meetings, SECTION_ROWS),
        ]
        .into_iter()
        .map(|(tab, limit)| {
            let mut rows = self.rows(tab, cx);
            let more = rows.len() >= limit;
            rows.truncate(limit);
            (tab, rows, more)
        })
        .filter(|(_, rows, _)| !rows.is_empty())
        .collect()
    }

    fn section_title(&self, tab: SearchTab) -> impl IntoElement {
        read_heading(("search-section", tab as usize), tab.label())
            .px(px(12.))
            .pt(px(16.))
            .pb(px(6.))
            .text_size(theme::text_body())
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text())
    }

    fn link(
        &self,
        id: String,
        label: String,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(ElementId::Name(id.into()))
            .self_start()
            .mx(px(12.))
            .my(px(6.))
            .cursor_pointer()
            .text_size(theme::text_label())
            .text_color(theme::accent_text())
            .hover(|link| link.underline())
            .role(Role::Link)
            .aria_label(label.clone())
            .child(label)
            .on_press(cx.listener(move |view, _, _, cx| on_click(view, cx)))
    }

    /// "Did you mean release?" Only the word is the link.
    fn suggestion(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        let words = self.suggested_text.as_ref()?;
        let question = tr("search_page.did_you_mean");
        let (before, after) = question.split_once(SUGGESTION_PLACEHOLDER)?;
        let gap = |spaced: bool| px(if spaced { 4. } else { 0. });
        let link = div()
            .id("search-suggestion")
            .min_w_0()
            .ml(gap(before.ends_with(' ')))
            .mr(gap(after.starts_with(' ')))
            .cursor_pointer()
            .text_color(theme::accent_text())
            .font_weight(FontWeight::SEMIBOLD)
            .hover(|link| link.underline())
            .role(Role::Link)
            .aria_label(words.clone())
            .child(words.clone())
            .on_press(cx.listener(|view, _, _, cx| view.search_suggested(cx)));
        let row = h_flex()
            .flex_wrap()
            .px(px(12.))
            .py(px(6.))
            .text_size(theme::text_label())
            .text_color(theme::text())
            .child(before.trim_end().to_owned())
            .child(link)
            .child(after.trim_start().to_owned());
        let question = tr_with("search_page.did_you_mean", &[("suggestion", words)]);
        let said = announcement(("search-suggestion-said", self.generation), question);
        Some(v_flex().w_full().child(said).child(row))
    }

    fn note(&self, is_empty: bool) -> Option<String> {
        match self.status {
            Status::Loading => Some(tr("state.find.loading")),
            Status::Failed => Some(tr("state.find.load_error")),
            Status::Ready => is_empty.then(|| self.empty_note()),
        }
    }

    /// False while a lookup can still bring the first results.
    fn is_settled(&self) -> bool {
        self.status != Status::Ready || self.pending_lookups == 0
    }

    /// Said once for each search, and again when more results came. The All tab shows only the
    /// first rows of each kind, so it names the kinds.
    fn spoken_results(&self, sections: &[(SearchTab, Vec<Row>, bool)]) -> Option<String> {
        if self.status == Status::Loading || !self.is_settled() {
            return None;
        }
        let results = tr("fun_picker.results");
        if self.tab() == SearchTab::All {
            let kinds = sections.iter().map(|(tab, _, _)| tab.label());
            return (!sections.is_empty()).then(|| counted(&results, joined(kinds)));
        }
        let rows = sections.iter().map(|(_, rows, _)| rows.len());
        let count = rows.sum::<usize>() + self.pictures().len();
        let more = more_label(self.tab()).filter(|_| self.has_more());
        (count > 0).then(|| joined([counted(&results, count), more.unwrap_or_default()]))
    }

    /// An empty list can be drawn before its first results come, and is not said then.
    fn note_element(&self, note: String) -> Stateful<Div> {
        match self.is_settled() {
            true => read_news(("search-note", self.generation), note),
            false => read_text("search-early-note", note),
        }
        .px(px(12.))
        .py(px(10.))
        .text_size(theme::text_label())
        .text_color(theme::text_muted())
    }

    fn empty_note(&self) -> String {
        let query = self.page.as_ref().map_or("", |page| page.query.as_str());
        let filters = self.filters_in_use();
        let person = filters.from.as_ref().map_or("", |from| &from.name);
        let term = if query.is_empty() { person } else { query };
        match (term.is_empty(), filters.is_active()) {
            (true, true) => tr("composer.slash.no_results"),
            (true, false) => tr("switcher.placeholder"),
            (false, true) => tr_with("state.find.no_results_filters", &[("term", term)]),
            (false, false) => tr_with("search_page.no_results", &[("term", term)]),
        }
    }

    fn list(&self, cx: &Context<Self>) -> Div {
        let sections = self.sections(cx);
        let in_all = self.tab() == SearchTab::All;
        let pictures = self.pictures();
        let is_empty = pictures.is_empty() && sections.iter().all(|(_, rows, _)| rows.is_empty());
        let mut list = v_flex()
            .w_full()
            .max_w(px(LIST_WIDTH))
            .pt(px(8.))
            .pb(px(24.))
            .children(self.suggestion(cx));
        let mut ids = row_ids(sections.iter().flat_map(|(_, rows, _)| rows)).into_iter();
        for (tab, rows, more) in &sections {
            if in_all {
                list = list.child(self.section_title(*tab));
            }
            for (row, id) in rows.iter().zip(ids.by_ref()) {
                list = list.child(self.row_element(id, row, cx));
            }
            let tab = *tab;
            if *more && let Some(label) = more_label(tab) {
                list = list.child(self.link(
                    format!("search-more-{tab:?}"),
                    label,
                    move |view, cx| view.show_tab(tab, cx),
                    cx,
                ));
            }
        }
        if !pictures.is_empty() {
            let cards = pictures.iter();
            list = list.child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_start()
                    .gap(px(CARD_GAP))
                    .p(px(12.))
                    .children(cards.map(|found| picture_card(found, &self.app, cx))),
            );
        }
        if self.has_more()
            && self.status != Status::Loading
            && let Some(label) = more_label(self.tab())
        {
            list = list.child(self.link(
                "search-load-more".to_owned(),
                label,
                |view, cx| view.show_more(cx),
                cx,
            ));
        }
        let results = self.spoken_results(&sections);
        list.children(results.map(|text| announcement(("search-results", self.generation), text)))
            .children(self.note(is_empty).map(|note| self.note_element(note)))
    }
}

/// A chip shows the name of its filter, or what is chosen there.
struct ChipLabel {
    filter: String,
    chosen: Option<String>,
}

impl ChipLabel {
    fn new(filter: &str, chosen: Option<String>) -> Self {
        Self {
            filter: tr(filter),
            chosen,
        }
    }

    fn spoken(&self) -> String {
        joined([self.filter.clone(), self.chosen.clone().unwrap_or_default()])
    }
}

fn chip_button(id: &'static str, label: ChipLabel) -> Button {
    let selected = label.chosen.is_some();
    Button::new(id)
        .ghost()
        .compact()
        .accessibility_label(label.spoken())
        .label(label.chosen.unwrap_or(label.filter))
        .dropdown_caret(true)
        .rounded(px(CHIP_HEIGHT / 2.))
        .h(px(CHIP_HEIGHT))
        .max_w(px(200.))
        .text_size(theme::text_small())
        .when(selected, |chip| {
            chip.bg(theme::accent()).text_color(theme::on_accent())
        })
        .when(!selected, |chip| {
            chip.bg(theme::surface_raised())
                .text_color(theme::text_soft())
        })
}

fn kind_name(kind: Kind) -> String {
    tr(match kind {
        Kind::Chat => "common.chat",
        Kind::Channel => "search_page.channel",
    })
}

fn today() -> NaiveDate {
    Local::now().date_naive()
}

fn cached_messages(
    store: &Store,
    query: &str,
    filters: &Filters,
    conversations: &HashMap<String, (String, Selection)>,
    my_id: Option<&str>,
) -> Vec<SearchHit> {
    let sender = filters
        .from
        .as_ref()
        .map(|from| bare_user_id(&from.user_id));
    let today = today();
    let sent = filters.date.map(|range| range.times(today));
    // The index compares ids as they were stored, and some answers write them in capitals.
    let spellings: Vec<Option<String>> = match &sender {
        Some(sender) if sender.to_uppercase() != *sender => {
            vec![Some(sender.clone()), Some(sender.to_uppercase())]
        }
        sender => vec![sender.clone()],
    };
    let mut hits: Vec<SearchHit> = Vec::new();
    for sender in spellings {
        let sent = sent.clone();
        let found = match &sender {
            Some(sender) if query.is_empty() => store.messages_from(sender, sent, CACHED_MESSAGES),
            _ => {
                let user_id = sender.as_deref();
                store.best_messages_within(query, MessageScope { user_id, sent }, CACHED_MESSAGES)
            }
        };
        let found = found.unwrap_or_default();
        if !hits.is_empty() && !found.is_empty() {
            hits.extend(found);
            hits.sort_by_key(|hit| std::cmp::Reverse(hit.created_at));
            hits.truncate(CACHED_MESSAGES);
        } else if hits.is_empty() {
            hits = found;
        }
    }
    if filters.is_active() {
        hits.retain(|hit| {
            let Some((_, selection)) = conversations.get(&hit.conversation_id) else {
                return false;
            };
            let ids = std::slice::from_ref(&hit.message_id);
            let records = store.messages_by_id(&hit.conversation_id, ids);
            let record = records
                .ok()
                .and_then(|mut found| found.remove(&hit.message_id));
            filters.admits(hit, record.as_ref(), selection, my_id, today)
        });
    }
    if let Some(from) = &filters.from {
        for hit in &mut hits {
            hit.sender_name.get_or_insert_with(|| from.name.clone());
        }
    }
    hits
}

impl Render for SearchPageView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_filters = matches!(self.tab(), SearchTab::Messages | SearchTab::Files);
        v_flex()
            .debug_selector(|| SEARCH_PAGE_TAG.into())
            .flex_1()
            .w_full()
            .min_w_0()
            .h_full()
            .rounded(px(10.))
            .bg(theme::surface())
            .overflow_hidden()
            .child(self.tabs(cx))
            .child(div().w_full().h(px(1.)).flex_none().bg(theme::border()))
            .when(has_filters, |page| page.child(self.filter_bar(cx)))
            .child(with_top_edge(
                v_flex()
                    .id("search-page-list")
                    .flex_1()
                    .min_h_0()
                    .px(px(PAGE_PADDING - 12.))
                    .overflow_y_scrollbar()
                    .track_scroll(&self.scroll)
                    .child(self.list(cx)),
                &self.scroll,
                "shell/islands/main/search-divider-scroll",
            ))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Datelike as _;
    use gpui_kit::{
        AppContext as _, Bounds, Entity, KeyUpEvent, Keystroke, Pixels, TestAppContext,
        VisualTestContext, WindowOptions,
    };
    use store::{ChatRecord, MemberRecord, MessageRecord, Store};
    use teams_core::substrate_search::{QueryResults, SearchMessage, SearchPerson};

    use super::{SearchPageView, Status};
    use crate::app_state::AppState;
    use crate::data::Person;
    use crate::views::search_page_filters::Kind;
    use crate::views::switcher_rows::Row;
    use app_ui_kit::search_filters::{DateRange, Sender};
    use state::search_page::SearchTab;

    fn chat(id: &str, kind: &str, title: &str, others: &[&str]) -> ChatRecord {
        let member = |name: &&str| MemberRecord {
            user_id: Some(name.to_lowercase()),
            display_name: (*name).to_owned(),
        };
        ChatRecord {
            id: id.to_owned(),
            kind: kind.to_owned(),
            title: title.to_owned(),
            members: others.iter().chain(&["Me"]).map(member).collect(),
            last_message_at: Some(chrono::Utc::now()),
            ..Default::default()
        }
    }

    fn message(id: &str, sender: &str) -> MessageRecord {
        MessageRecord {
            conversation_id: "group".into(),
            message_id: id.into(),
            sender_id: Some(sender.to_lowercase()),
            sender_name: Some(sender.into()),
            created_at: chrono::Utc::now(),
            body_html: "<p>budget is ready</p>".into(),
            ..Default::default()
        }
    }

    fn open_page(cx: &mut TestAppContext) -> (Entity<AppState>, Entity<SearchPageView>) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let chats = vec![
            chat("group", "group", "Budget round", &["Ann", "Ben"]),
            chat("ann", "oneOnOne", "", &["Ann"]),
        ];
        store.upsert_chats(&chats).unwrap();
        let hidden = chat("hidden", "group", "Old round", &["Cleo"]);
        store.upsert_chats(&[hidden]).unwrap();
        let messages = [message("1", "Ann"), message("2", "Ben")];
        store.upsert_messages(&messages).unwrap();
        cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store, Default::default());
                state.directory.me = Some(Person {
                    user_id: "me".into(),
                    display_name: "Me".into(),
                });
                state.sidebar.chats = chats;
                state
            });
            let view = cx.new(|cx| SearchPageView::new(app.clone(), cx));
            (app, view)
        })
    }

    fn names(view: &SearchPageView, tab: SearchTab, cx: &gpui_kit::App) -> Vec<String> {
        let rows = view.rows(tab, cx).into_iter();
        rows.map(|row| match row {
            Row::Conversation(candidate) => candidate.selection.conversation_id().to_owned(),
            Row::Person(person) => person.name,
            Row::Message(message) => message.key().1.to_owned(),
            Row::File(file) => file.name,
            Row::Meeting(meeting) => meeting.subject,
            _ => unreachable!("not on the results page"),
        })
        .collect()
    }

    #[gpui_kit::test]
    fn cached_results_show_first_and_those_of_teams_join_them(cx: &mut TestAppContext) {
        let (app, view) = open_page(cx);
        app.update(cx, |state, cx| {
            state.open_search_page("budget ", SearchTab::All, cx)
        });
        cx.run_until_parked();
        let shown = |cx: &mut TestAppContext, tab| {
            view.update(cx, |view, cx| {
                let mut names = names(view, tab, cx);
                names.sort();
                names
            })
        };
        assert_eq!(shown(cx, SearchTab::GroupChats), ["group"]);
        assert_eq!(shown(cx, SearchTab::Messages), ["1", "2"]);

        view.update(cx, |view, cx| {
            let mut answer = QueryResults::default();
            answer.people.items = vec![SearchPerson {
                user_id: Some("cleo".into()),
                display_name: "Cleo Budget".into(),
                ..Default::default()
            }];
            answer.messages.items = [("group", "2"), ("hidden", "old"), ("unknown", "x")]
                .map(|(conversation, id)| SearchMessage {
                    conversation_id: conversation.into(),
                    message_id: id.into(),
                    ..Default::default()
                })
                .into();
            view.apply_teams(Some(answer), cx);
        });
        assert_eq!(shown(cx, SearchTab::Messages), ["1", "2", "old"]);
        assert_eq!(shown(cx, SearchTab::People), ["Cleo Budget"]);

        view.update(cx, |view, cx| {
            let found = chat("unknown", "group", "Left behind", &["Dan"]);
            view.add_hidden_chats(vec![found], cx);
            let messages = view.messages();
            let message = messages.iter().find(|message| message.key().1 == "x");
            assert_eq!(message.unwrap().conversation, "Left behind");
        });
        assert_eq!(shown(cx, SearchTab::Messages), ["1", "2", "old", "x"]);

        view.update(cx, |view, cx| {
            view.apply_teams(None, cx);
            assert_eq!(view.status, Status::Failed);
        });
        assert_eq!(shown(cx, SearchTab::Messages).len(), 4, "nothing is lost");
    }

    #[gpui_kit::test]
    fn an_empty_list_is_final_after_every_lookup(cx: &mut TestAppContext) {
        let (app, view) = open_page(cx);
        app.update(cx, |state, cx| {
            state.open_search_page("nowhere", SearchTab::Messages, cx)
        });
        let settled = |cx: &mut TestAppContext| view.read_with(cx, |view, _| view.is_settled());
        assert!(!settled(cx), "the messages of this computer are missing");
        cx.run_until_parked();
        assert!(settled(cx));
        view.update(cx, |view, _| view.pending_lookups = 1);
        assert!(!settled(cx), "a found chat is still unknown");
        view.update(cx, |view, cx| view.search(cx));
        cx.run_until_parked();
        assert!(settled(cx));
    }

    #[gpui_kit::test]
    fn a_new_language_during_a_search_waits_for_both_lookups(cx: &mut TestAppContext) {
        let (_, view) = open_page(cx);
        view.update(cx, |view, cx| {
            view.search_cache("nowhere".into(), cx);
            view.search_cache("nowhere".into(), cx);
        });
        let mut settled = Vec::new();
        while cx.executor().tick() {
            settled.push(view.read_with(cx, |view, _| (view.pending_lookups, view.is_settled())));
        }
        assert!(settled.contains(&(1, false)), "{settled:?}");
        assert_eq!(settled.last(), Some(&(0, true)));
    }

    #[gpui_kit::test]
    fn the_results_are_said_as_far_as_they_show(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        let (app, view) = open_page(cx);
        let says = |cx: &mut TestAppContext| {
            view.read_with(cx, |view, cx| view.spoken_results(&view.sections(cx)))
        };
        for (tab, words) in [
            (SearchTab::Messages, Some("Results: 2")),
            (SearchTab::All, Some("Results: Group chats, Messages")),
            (SearchTab::Channels, None),
        ] {
            app.update(cx, |state, cx| state.open_search_page("budget", tab, cx));
            cx.run_until_parked();
            assert_eq!(says(cx).as_deref(), words);
        }
        app.update(cx, |state, cx| {
            state.open_search_page("budget", SearchTab::Messages, cx)
        });
        cx.run_until_parked();
        view.update(cx, |view, _| view.more_available = true);
        assert_eq!(says(cx).as_deref(), Some("Results: 2, More messages"));
        view.update(cx, |view, _| view.status = Status::Loading);
        assert_eq!(says(cx), None);
        view.update(cx, |view, cx| view.apply_teams(None, cx));
        assert!(says(cx).is_some(), "what this computer has still shows");
    }

    #[gpui_kit::test]
    fn found_messages_follow_the_language(cx: &mut TestAppContext) {
        use app_base::ui_locale::LocalePreference;

        let _guard = crate::i18n::locale_test_lock();
        let (app, view) = open_page(cx);
        let old = MessageRecord {
            created_at: chrono::Utc::now() - chrono::Duration::days(1),
            ..message("0", "Ann")
        };
        app.update(cx, |state, cx| {
            state.store.upsert_messages(&[old]).unwrap();
            state.open_search_page("budget", SearchTab::Messages, cx)
        });
        cx.run_until_parked();
        let mut dates_in = |language| {
            cx.update(|cx| {
                let store = app.read(cx).store.clone();
                crate::active_locale::set_preference(LocalePreference::Fixed(language), &store, cx);
            });
            cx.run_until_parked();
            view.read_with(cx, |view, _| {
                let messages = view.local_messages.iter();
                messages
                    .map(|message| message.date.clone())
                    .collect::<Vec<_>>()
            })
        };
        let german = dates_in("de");
        assert_eq!(german.len(), 3);
        // Yesterday shows as "Mi" or "Wed".
        assert_ne!(german, dates_in("en"));
    }

    #[gpui_kit::test]
    fn meetings_of_the_calendar_and_of_teams_are_listed_together(cx: &mut TestAppContext) {
        let (app, view) = open_page(cx);
        let next_hour = chrono::Utc::now() + chrono::Duration::hours(1);
        app.update(cx, |state, cx| {
            state.calendar_events = [("Budget review", false), ("Budget call", true)]
                .map(|(subject, cancelled)| chatsvc::CalendarEvent {
                    subject: subject.into(),
                    start: next_hour,
                    end: next_hour,
                    cancelled,
                    ..Default::default()
                })
                .into();
            state.open_search_page("budget", SearchTab::Meetings, cx)
        });
        cx.run_until_parked();
        view.update(cx, |view, cx| {
            assert_eq!(names(view, SearchTab::Meetings, cx), ["Budget review"]);
            let found = |subject: &str, start| teams_core::substrate_search::SearchEvent {
                subject: subject.into(),
                start: Some(start),
                ..Default::default()
            };
            let mut answer = QueryResults::default();
            answer.events.items = vec![
                found("Budget review", next_hour),
                found("Budget 2026", next_hour - chrono::Duration::days(300)),
            ];
            view.apply_teams(Some(answer), cx);
            assert_eq!(
                names(view, SearchTab::Meetings, cx),
                ["Budget review", "Budget 2026"]
            );
        });
    }

    #[gpui_kit::test]
    fn a_complete_email_finds_a_person_that_teams_left_out(cx: &mut TestAppContext) {
        const EMAIL: &str = "ada@other.example";
        let (app, view) = open_page(cx);
        let person = |name: &str, user_id: Option<&str>, email: &str| SearchPerson {
            user_id: user_id.map(str::to_owned),
            display_name: name.into(),
            email_addresses: vec![email.into()],
            ..Default::default()
        };
        let mut search = |query: &str, tab, people: Vec<SearchPerson>| {
            app.update(cx, |state, cx| state.open_search_page(query, tab, cx));
            cx.run_until_parked();
            view.update(cx, |view, cx| {
                let mut answer = QueryResults::default();
                answer.people.items = people;
                view.apply_teams(Some(answer), cx);
                view.misses_person_with_email()
            })
        };
        let ada = person("Ada", Some("ada"), EMAIL);
        let contact = person("Ada", None, EMAIL);
        assert!(search(EMAIL, SearchTab::All, Vec::new()));
        assert!(!search("ada", SearchTab::People, Vec::new()));
        assert!(!search(EMAIL, SearchTab::Files, Vec::new()));
        assert!(!search(EMAIL, SearchTab::All, vec![ada.clone()]));
        let adam = person("Adam", Some("adam"), "adam@other.example");
        // Teams knows her without that address, and as a mail contact that can't be opened.
        let other_address = person("Ada", Some("ada"), "a.lace@other.example");
        let answer = vec![contact, adam, other_address];
        assert!(search(EMAIL, SearchTab::People, answer));

        view.update(cx, |view, cx| {
            view.add_directory_people(None, cx);
            assert_eq!(view.status, Status::Failed);
            assert_eq!(
                names(view, SearchTab::People, cx),
                ["Adam", "Ada"],
                "nothing is lost"
            );
            view.add_directory_people(Some(vec![ada]), cx);
            assert_eq!(view.status, Status::Ready);
            assert_eq!(names(view, SearchTab::People, cx), ["Ada", "Adam"]);
            assert!(!view.misses_person_with_email());
        });
    }

    #[gpui_kit::test]
    fn filters_narrow_cached_messages_and_go_with_the_next_search(cx: &mut TestAppContext) {
        let (app, view) = open_page(cx);
        app.update(cx, |state, cx| {
            state.open_search_page("budget", SearchTab::Messages, cx)
        });
        cx.run_until_parked();
        view.update(cx, |view, cx| {
            let ann = Sender {
                user_id: "8:orgid:ann".into(),
                name: "Ann".into(),
            };
            view.change_filters(|filters| filters.from = Some(ann), cx);
        });
        cx.run_until_parked();
        view.update(cx, |view, cx| {
            assert_eq!(names(view, SearchTab::Messages, cx), ["1"]);
            view.change_filters(|filters| filters.kind = Some(Kind::Channel), cx);
        });
        cx.run_until_parked();
        view.update(cx, |view, cx| {
            assert!(names(view, SearchTab::Messages, cx).is_empty());
            assert!(!view.has_more());
            assert!(view.note(true).unwrap().contains("budget"));
        });
        app.update(cx, |state, cx| state.open_messages_from("ben", "Ben", cx));
        view.update(cx, |view, _| {
            assert_eq!(view.filters.from.as_ref().unwrap().name, "Ben");
            assert_eq!(view.filters.kind, None);
        });
        cx.run_until_parked();
        view.update(cx, |view, cx| {
            assert_eq!(
                names(view, SearchTab::Messages, cx),
                ["2"],
                "from the cache"
            );
        });
        app.update(cx, |state, cx| {
            state.open_search_page("ready", SearchTab::Messages, cx)
        });
        cx.run_until_parked();
        view.update(cx, |view, cx| {
            assert!(!view.filters.is_active());
            assert_eq!(view.rows(SearchTab::Messages, cx).len(), 2);
            view.cached_shown = 1;
            assert_eq!(view.rows(SearchTab::Messages, cx).len(), 1);
            assert!(view.has_more(), "the cache holds another message");
            view.show_more(cx);
            assert_eq!(view.rows(SearchTab::Messages, cx).len(), 2);
            assert!(!view.has_more());
        });
    }

    fn person(name: &str) -> Sender {
        Sender {
            user_id: format!("8:orgid:{}", name.to_uppercase()),
            name: name.into(),
        }
    }

    fn open_person(app: &Entity<AppState>, name: &str, cx: &mut TestAppContext) {
        let Sender { user_id, name } = person(name);
        app.update(cx, |state, cx| {
            state.open_messages_from(&user_id, &name, cx)
        });
    }

    fn listed(view: &Entity<SearchPageView>, cx: &mut TestAppContext) -> Vec<String> {
        cx.run_until_parked();
        view.update(cx, |view, cx| names(view, view.tab(), cx))
    }

    fn page_label(app: &Entity<AppState>, cx: &mut TestAppContext) -> Option<String> {
        app.read_with(cx, |state, _| state.search_page.as_ref()?.label())
    }

    #[gpui_kit::test]
    fn cached_messages_of_a_person_need_no_matching_name(cx: &mut TestAppContext) {
        let (app, view) = open_page(cx);
        let minutes_ago = |minutes| chrono::Utc::now() - chrono::Duration::minutes(minutes);
        let renamed = MessageRecord {
            sender_name: Some("Annika Maiden".into()),
            created_at: minutes_ago(5),
            ..message("renamed", "Ann")
        };
        let nameless = MessageRecord {
            sender_name: None,
            created_at: minutes_ago(9),
            ..message("nameless", "Ann")
        };
        let namesake = MessageRecord {
            sender_name: Some("Ann".into()),
            ..message("namesake", "Other")
        };
        let store = app.read_with(cx, |state, _| state.store.clone());
        store
            .upsert_messages(&[renamed, nameless, namesake])
            .unwrap();
        let in_capitals = MessageRecord {
            sender_id: Some("CARA".into()),
            ..message("capitals", "Cara")
        };
        store.upsert_messages(&[in_capitals]).unwrap();
        open_person(&app, "Cara", cx);
        assert_eq!(listed(&view, cx), ["capitals"]);
        open_person(&app, "Ann", cx);
        assert_eq!(listed(&view, cx), ["1", "renamed", "nameless"]);
        view.read_with(cx, |view, _| {
            let names = view.local_messages.iter().map(|hit| hit.author.as_str());
            assert_eq!(names.collect::<Vec<_>>(), ["Ann", "Annika Maiden", "Ann"]);
        });

        app.update(cx, |state, cx| {
            state.open_search_page("budget", SearchTab::Messages, cx)
        });
        assert_eq!(listed(&view, cx).len(), 6);
        view.update(cx, |view, cx| {
            view.change_filters(|filters| filters.from = Some(person("Ann")), cx)
        });
        let mut with_query = listed(&view, cx);
        with_query.sort();
        assert_eq!(with_query, ["1", "nameless", "renamed"]);
        assert_eq!(page_label(&app, cx).as_deref(), Some("budget"));
    }

    #[gpui_kit::test]
    fn operators_in_the_search_choose_filters_and_the_tab(cx: &mut TestAppContext) {
        let (app, view) = open_page(cx);
        app.update(cx, |state, cx| {
            state.open_search_page("from:ann budget", SearchTab::All, cx)
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.tab(), SearchTab::Messages);
            assert_eq!(view.text, "budget");
            assert_eq!(view.filters.from.as_ref().unwrap().name, "Ann");
        });
    }

    #[gpui_kit::test]
    fn the_suggested_words_keep_the_operators_the_tab_and_the_filters(cx: &mut TestAppContext) {
        let (app, view) = open_page(cx);
        app.update(cx, |state, cx| {
            state.open_search_page("from:ann budgte", SearchTab::All, cx)
        });
        assert!(listed(&view, cx).is_empty());
        view.update(cx, |view, cx| {
            view.change_filters(|filters| filters.kind = Some(Kind::Chat), cx);
            let answer = QueryResults {
                suggested_text: Some("budget".into()),
                ..Default::default()
            };
            view.apply_teams(Some(answer), cx);
            view.apply_teams(Some(QueryResults::default()), cx);
            assert_eq!(view.suggested_text.as_deref(), Some("budget"), "next page");
            view.search_suggested(cx);
            assert_eq!(view.suggested_text, None);
        });
        assert_eq!(listed(&view, cx), ["1"]);
        assert_eq!(page_label(&app, cx).as_deref(), Some("budget from:ann"));
        view.read_with(cx, |view, _| {
            assert_eq!(view.tab(), SearchTab::Messages);
            assert_eq!(view.filters.kind, Some(Kind::Chat));
            assert_eq!(view.filters.from.as_ref().unwrap().name, "Ann");
        });
    }

    #[gpui_kit::test]
    fn the_search_field_names_the_person_of_the_filter(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        let (app, view) = open_page(cx);
        open_person(&app, "Ben", cx);
        assert_eq!(listed(&view, cx), ["2"]);
        let change = |change: fn(&mut super::Filters), cx: &mut TestAppContext| {
            view.update(cx, |view, cx| view.change_filters(change, cx));
            let rows = listed(&view, cx);
            let note = view.read_with(cx, |view, _| view.empty_note());
            (rows, page_label(&app, cx), note)
        };
        let (rows, label, _) = change(|filters| filters.from = Some(person("Ann")), cx);
        assert_eq!((rows, label), (vec!["1".into()], Some("from:Ann".into())));
        let (rows, label, note) = change(|filters| filters.kind = Some(Kind::Channel), cx);
        assert!(rows.is_empty() && note.contains("'Ann'"), "{note}");
        assert_eq!(label.as_deref(), Some("from:Ann"));
        let (_, label, note) = change(|filters| filters.from = None, cx);
        assert_eq!((label, note.as_str()), (None, "No results"));
        let (_, label, note) = change(|filters| *filters = Default::default(), cx);
        assert_eq!(label, None);
        assert!(note.starts_with("Look for people"), "{note}");

        open_person(&app, "Ben", cx);
        assert_eq!(
            listed(&view, cx),
            ["2"],
            "the chip of the first person again"
        );
    }

    #[gpui_kit::test]
    fn the_person_stays_between_tabs_and_goes_with_a_typed_search(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        let (app, view) = open_page(cx);
        open_person(&app, "Ann", cx);
        for (tab, rows) in [
            (SearchTab::All, vec![]),
            (SearchTab::People, vec![]),
            (SearchTab::Messages, vec!["1"]),
        ] {
            app.update(cx, |state, cx| state.show_search_tab(tab, cx));
            assert_eq!(listed(&view, cx), rows, "{tab:?}");
            view.read_with(cx, |view, _| {
                let nothing_searched = view.empty_note().starts_with("Look for people");
                assert_eq!(nothing_searched, tab != SearchTab::Messages, "{tab:?}");
            });
        }
        app.update(cx, |state, cx| {
            state.open_search_page("budget", SearchTab::Messages, cx)
        });
        assert_eq!(listed(&view, cx).len(), 2);
        view.read_with(cx, |view, _| assert!(!view.filters.is_active()));
    }

    #[gpui_kit::test]
    fn own_dates_find_the_messages_of_those_days(cx: &mut TestAppContext) {
        let (app, view) = open_page(cx);
        let today = super::today();
        let last_month = today.with_day(1).unwrap() - chrono::Duration::days(1);
        let sent_on = |id: &str, day: chrono::NaiveDate| MessageRecord {
            created_at: DateRange::Between(day, day).times(today).start,
            ..message(id, "Ann")
        };
        let store = app.read_with(cx, |state, _| state.store.clone());
        store
            .upsert_messages(&[sent_on("old", last_month)])
            .unwrap();
        // More newer matches than one search of the cache takes.
        let newer: Vec<_> = (0..=super::CACHED_MESSAGES)
            .map(|index| message(&format!("new-{index}"), "Ben"))
            .collect();
        store.upsert_messages(&newer).unwrap();
        app.update(cx, |state, cx| {
            state.open_search_page("budget", SearchTab::Messages, cx)
        });
        let hosted = view.clone();
        let window = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, _| hosted)
                .unwrap()
                .0
        });
        let mut cx = VisualTestContext::from_window(window, cx);
        cx.update(|window, _| window.activate_window());

        let back = "date-picker-back";
        let day = format!("date-filter-day-{last_month}");
        click("date-filter/chip", &mut cx);
        for tag in ["date-filter/from", back, &day, "date-filter/to", back, &day] {
            click(tag, &mut cx);
        }
        click("date-filter/apply", &mut cx);
        cx.run_until_parked();
        view.update(&mut cx, |view, cx| {
            let range = DateRange::Between(last_month, last_month);
            assert_eq!(view.filters.date, Some(range));
            assert_eq!(names(view, SearchTab::Messages, cx), ["old"]);
        });

        press_enter(&mut cx);
        assert!(
            bounds_of("date-filter/clear", &mut cx).is_some(),
            "the chip has the keyboard"
        );
        click("date-filter/clear", &mut cx);
        view.read_with(&cx, |view, _| assert_eq!(view.filters.date, None));
    }

    fn press_enter(cx: &mut VisualTestContext) {
        cx.simulate_keystrokes("enter");
        let keystroke = Keystroke::parse("enter").unwrap();
        cx.simulate_event(KeyUpEvent { keystroke });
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
}
