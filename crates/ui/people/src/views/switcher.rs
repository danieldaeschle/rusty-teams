use crate::i18n::{tr, tr_with};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::time::Duration;

use chrono::Local;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::SearchHit;
use teams_core::substrate_search::{
    QueryRequest, QueryScope, SearchMessage, SearchSession, Suggestions,
};
use teams_core::{HIGHLIGHT_END, HIGHLIGHT_START};

use super::avatar::{person_avatar, spec_avatar, team_avatar};
use super::profile_card::previews_profile;
use super::switcher_server::{
    PersonResult, merge_messages, people_results, server_message_results,
};
use super::widgets::icon;
use crate::app_state::{AppState, MessageJump, Selection, chat_title};
use crate::data::{Directory, is_one_on_one};
use crate::format;
use crate::fuzzy;
use crate::runtime;
use crate::sidebar_model::{AvatarSpec, avatar_for};
use crate::theme::{self, ElevatedSurface as _};

const MAX_RESULTS: usize = 9;
const MAX_RESULTS_WITH_MESSAGES: usize = 5;
const MAX_MESSAGE_SUGGESTIONS: usize = 5;
const MIN_MESSAGE_QUERY_CHARS: usize = 2;
const MAX_PEOPLE_RESULTS: usize = 4;
const MIN_SERVER_QUERY_CHARS: usize = 2;
const SERVER_DEBOUNCE: Duration = Duration::from_millis(200);
const MESSAGE_QUERY_DEBOUNCE: Duration = Duration::from_millis(450);
const CARD_WIDTH: f32 = 520.;
const CARD_TOP: f32 = 6.;

#[derive(Clone)]
pub enum SwitcherEvent {
    Pick(Selection),
    PickMessage(MessageJump),
    PickPerson { user_id: String },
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

impl Candidate {
    fn group(&self) -> &'static str {
        match self.selection {
            Selection::Chat(_) => "Chats",
            Selection::Channel(_) => "Channels",
        }
    }
}

pub struct Switcher {
    app: Entity<AppState>,
    input: Entity<InputState>,
    candidates: Vec<(String, Candidate)>,
    conversations: HashMap<String, (String, Selection)>,
    results: Vec<Candidate>,
    people: Vec<PersonResult>,
    local_messages: Vec<MessageResult>,
    suggested_messages: Vec<MessageResult>,
    queried_messages: Vec<MessageResult>,
    message_search: Option<Task<()>>,
    messages: Vec<MessageResult>,
    search_session: SearchSession,
    generation: u64,
    rows_scroll: ScrollHandle,
    highlighted: usize,
    navigated: bool,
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
        let mut switcher = Switcher {
            app,
            input,
            candidates,
            conversations,
            results: Vec::new(),
            people: Vec::new(),
            local_messages: Vec::new(),
            suggested_messages: Vec::new(),
            queried_messages: Vec::new(),
            message_search: None,
            messages: Vec::new(),
            search_session: SearchSession::new(),
            generation: 0,
            rows_scroll: ScrollHandle::new(),
            highlighted: 0,
            navigated: false,
            _subscription: subscription,
        };
        switcher.refresh(initial_query, cx);
        switcher
    }

    fn refresh(&mut self, query: &str, cx: &mut Context<Self>) {
        let wants_messages = query.trim().chars().count() >= MIN_MESSAGE_QUERY_CHARS;
        let limit = if wants_messages {
            MAX_RESULTS_WITH_MESSAGES
        } else {
            MAX_RESULTS
        };
        self.results = fuzzy::rank(query, &self.candidates, limit);
        self.results
            .sort_by_key(|candidate| candidate.group() != "Chats");
        self.local_messages.clear();
        self.suggested_messages.clear();
        self.queried_messages.clear();
        self.message_search = None;
        self.messages.clear();
        self.people.clear();
        self.highlighted = 0;
        self.navigated = false;
        self.rows_scroll.set_offset(Default::default());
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
                        .search_messages(&query, None, MAX_MESSAGE_SUGGESTIONS)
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
        self.refresh_messages(self.people.len(), cx);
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
        self.refresh_messages(self.people.len(), cx);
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
        let shown_titles: HashSet<String> = self
            .results
            .iter()
            .map(|candidate| candidate.title.clone())
            .collect();
        let my_user_id = self
            .app
            .read(cx)
            .directory
            .me
            .as_ref()
            .map(|me| me.user_id.clone())
            .or_else(|| self.app.read(cx).store.meta("me_user_id").ok().flatten());
        self.people = people
            .into_iter()
            .filter(|person| Some(person.user_id.as_str()) != my_user_id.as_deref())
            .filter(|person| !shown_titles.contains(&person.display_name))
            .take(MAX_PEOPLE_RESULTS)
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
        self.highlighted = self.highlighted.min(self.result_count().saturating_sub(1));
        cx.notify();
    }

    fn apply_server(&mut self, generation: u64, suggestions: Suggestions, cx: &mut Context<Self>) {
        if generation != self.generation {
            return;
        }
        let previous_people = self.people.len();
        let shown_titles: HashSet<String> = self
            .results
            .iter()
            .map(|candidate| candidate.title.clone())
            .collect();
        let my_user_id = self
            .app
            .read(cx)
            .directory
            .me
            .as_ref()
            .map(|me| me.user_id.clone());
        self.people = people_results(
            &suggestions.people,
            &shown_titles,
            my_user_id.as_deref(),
            MAX_PEOPLE_RESULTS,
        );
        self.suggested_messages = self.server_messages(&suggestions.messages);
        self.refresh_messages(previous_people, cx);
    }

    fn server_messages(&self, messages: &[SearchMessage]) -> Vec<MessageResult> {
        server_message_results(
            messages,
            &self.conversations,
            Local::now().date_naive(),
            app_base::format::Zone::Local,
        )
    }

    fn refresh_messages(&mut self, previous_people: usize, cx: &mut Context<Self>) {
        let held_message = self
            .highlighted
            .checked_sub(self.results.len() + previous_people)
            .filter(|_| self.navigated)
            .and_then(|index| self.messages.get(index));
        let mut messages = merge_messages(
            &self.local_messages,
            &self.suggested_messages,
            &self.queried_messages,
            MAX_MESSAGE_SUGGESTIONS,
        );
        let held_position = held_message.map(|held| {
            messages
                .iter()
                .position(|message| message.key() == held.key())
                .unwrap_or_else(|| {
                    // A full ranked page can displace the preview row under the keyboard cursor.
                    messages.push(held.clone());
                    messages.len() - 1
                })
        });
        self.messages = messages;
        self.highlighted = match held_position {
            Some(position) => self.results.len() + self.people.len() + position,
            None => self.highlighted.min(self.result_count().saturating_sub(1)),
        };
        if held_position.is_some() {
            self.scroll_to_highlight();
        }
        cx.notify();
    }

    fn result_count(&self) -> usize {
        self.results.len() + self.people.len() + self.messages.len()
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
        let person_index = self.highlighted.checked_sub(self.results.len());
        let message_index = person_index.and_then(|index| index.checked_sub(self.people.len()));
        if let Some(candidate) = self.results.get(self.highlighted) {
            cx.emit(SwitcherEvent::Pick(candidate.selection.clone()));
        } else if let Some(person) = person_index.and_then(|index| self.people.get(index)) {
            cx.emit(SwitcherEvent::PickPerson {
                user_id: person.user_id.clone(),
            });
        } else if let Some(message) = message_index.and_then(|index| self.messages.get(index)) {
            cx.emit(SwitcherEvent::PickMessage(message.jump.clone()));
        } else if self.message_search.is_none() {
            cx.emit(SwitcherEvent::Close);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "down" => self.highlighted = clamp_highlight(self.highlighted, 1, self.result_count()),
            "up" => self.highlighted = clamp_highlight(self.highlighted, -1, self.result_count()),
            "escape" => return cx.emit(SwitcherEvent::Close),
            _ => return,
        }
        self.navigated = true;
        self.scroll_to_highlight();
        cx.notify();
    }

    fn scroll_to_highlight(&self) {
        self.rows_scroll.scroll_to_item(row_position(
            &self.results,
            self.people.len(),
            self.highlighted,
        ));
    }
}

fn row_position(results: &[Candidate], people: usize, highlighted: usize) -> usize {
    let groups = |candidates: &[Candidate]| {
        candidates
            .iter()
            .enumerate()
            .filter(|(index, candidate)| {
                *index == 0 || candidates[index - 1].group() != candidate.group()
            })
            .count()
    };
    if highlighted < results.len() {
        return groups(&results[..=highlighted]) + highlighted;
    }
    let before_people = groups(results) + results.len();
    let person = highlighted - results.len();
    if person < people {
        return before_people + 1 + person;
    }
    let before_messages = before_people + if people > 0 { 1 + people } else { 0 };
    before_messages + 1 + (person - people)
}

fn group_title(group: &str) -> String {
    match group {
        "Chats" => tr("switcher.group_chats"),
        "Channels" => tr("switcher.group_channels"),
        _ => group.to_owned(),
    }
}

fn group_header(label: String) -> AnyElement {
    div()
        .flex_none()
        .px(px(12.))
        .pt(px(8.))
        .pb(px(4.))
        .text_size(theme::text_caption())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_muted())
        .child(label)
        .into_any_element()
}

impl Render for Switcher {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let highlighted = self.highlighted;
        let directory = &self.app.read(cx).directory;
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut last_group = "";
        for (index, candidate) in self.results.iter().enumerate() {
            if candidate.group() != last_group {
                last_group = candidate.group();
                rows.push(group_header(group_title(last_group)));
            }
            let selection = candidate.selection.clone();
            let avatar = candidate_avatar(directory, &candidate.avatar, 28., theme::popup());
            let kind_icon = match candidate.selection {
                Selection::Chat(_) => IconName::MessageCircle,
                Selection::Channel(_) => IconName::Hash,
            };
            rows.push(
                h_flex()
                    .id(ElementId::Name(format!("switch-{index}").into()))
                    .flex_none()
                    .mx(px(6.))
                    .px(px(6.))
                    .h(px(44.))
                    .gap(px(10.))
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(index == highlighted, |row| row.bg(theme::popup_hover()))
                    .hover(|row| row.bg(theme::popup_hover()))
                    .child(avatar)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(theme::text_body())
                                    .text_color(theme::text())
                                    .child(candidate.title.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(theme::text_small())
                                    .text_color(theme::text_muted())
                                    .child(candidate.subtitle.clone()),
                            ),
                    )
                    .child(icon(kind_icon, 14., theme::text_muted()))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(SwitcherEvent::Pick(selection.clone()));
                    }))
                    .into_any_element(),
            );
        }
        if !self.people.is_empty() {
            rows.push(group_header(tr("switcher.group_people")));
        }
        for (offset, person) in self.people.iter().enumerate() {
            let index = self.results.len() + offset;
            let user_id = person.user_id.clone();
            rows.push(
                h_flex()
                    .id(ElementId::Name(format!("switch-person-{index}").into()))
                    .flex_none()
                    .mx(px(6.))
                    .px(px(6.))
                    .h(px(44.))
                    .gap(px(10.))
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(index == highlighted, |row| row.bg(theme::popup_hover()))
                    .hover(|row| row.bg(theme::popup_hover()))
                    .child(
                        previews_profile(
                            div()
                                .id(format!("switch-person-avatar-{}", person.user_id))
                                .flex_none(),
                            &self.app,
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
                                    .text_size(theme::text_body())
                                    .text_color(theme::text())
                                    .child(person.name.clone()),
                            )
                            .when(!person.subtitle.is_empty(), |column| {
                                column.child(
                                    div()
                                        .truncate()
                                        .text_size(theme::text_small())
                                        .text_color(theme::text_muted())
                                        .child(person.subtitle.clone()),
                                )
                            }),
                    )
                    .child(icon(IconName::User, 14., theme::text_muted()))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(SwitcherEvent::PickPerson {
                            user_id: user_id.clone(),
                        });
                    }))
                    .into_any_element(),
            );
        }
        if !self.messages.is_empty() {
            rows.push(group_header(tr("switcher.group_messages")));
        }
        for (offset, message) in self.messages.iter().enumerate() {
            let index = self.results.len() + self.people.len() + offset;
            let jump = message.jump.clone();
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
            rows.push(
                h_flex()
                    .id(ElementId::Name(format!("switch-message-{index}").into()))
                    .flex_none()
                    .mx(px(6.))
                    .px(px(6.))
                    .h(px(52.))
                    .gap(px(10.))
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(index == highlighted, |row| row.bg(theme::popup_hover()))
                    .hover(|row| row.bg(theme::popup_hover()))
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
                                            .text_size(theme::text_label())
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme::text())
                                            .child(message.author.clone()),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(theme::text_small())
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
                                            .text_size(theme::text_caption())
                                            .text_color(theme::text_muted())
                                            .child(message.date.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(theme::text_small())
                                    .text_color(theme::text_soft())
                                    .child(
                                        StyledText::new(message.snippet.clone())
                                            .with_highlights(marks),
                                    ),
                            ),
                    )
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(SwitcherEvent::PickMessage(jump.clone()));
                    }))
                    .into_any_element(),
            );
        }
        if self.message_search.is_some() {
            rows.push(group_header(tr("new_chat.searching")));
        }
        let footer = h_flex()
            .h(px(32.))
            .px(px(12.))
            .gap(px(16.))
            .items_center()
            .text_size(theme::text_caption())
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
            .on_click(cx.listener(|_, _, _, cx| cx.emit(SwitcherEvent::Close)))
            .child(
                v_flex()
                    .id("switcher-card")
                    .w(px(CARD_WIDTH))
                    .max_h(px(640.))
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
                            .py_1()
                            .children(rows),
                    )
                    .child(footer),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Candidate, CandidateAvatar, Switcher, SwitcherEvent, clamp_highlight, parse_snippet,
        row_position,
    };
    use crate::app_state::Selection;
    use teams_core::substrate_search::{SearchMessage, Suggestions};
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
            let post = &switcher.messages[5];
            assert_eq!(post.key(), (CHANNEL, "post"));
            assert_eq!(&post.snippet[post.matches[0].clone()], "48217");

            switcher.refresh("", cx);
            switcher.apply_message_query(generation, &page, cx);
            assert!(switcher.messages.is_empty());
        });
    }

    #[gpui_kit::test]
    fn a_full_ranked_page_keeps_the_keyboard_selected_channel_reply(
        cx: &mut gpui_kit::TestAppContext,
    ) {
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
            assert_eq!(switcher.messages.len(), page.len() + 1);
            switcher.pick(cx);
        });
        let SwitcherEvent::PickMessage(jump) = events.try_recv().unwrap() else {
            panic!("expected a jump to the selected reply");
        };
        assert_eq!(jump.selection, Selection::Channel(CHANNEL.into()));
        assert_eq!(jump.message_id, "1");
        assert_eq!(jump.root_message_id.as_deref(), Some("root"));
    }

    #[test]
    fn row_positions_count_the_group_headers() {
        let results = [
            candidate(Selection::Chat("a".into())),
            candidate(Selection::Chat("b".into())),
            candidate(Selection::Channel("c".into())),
        ];
        assert_eq!(row_position(&results, 2, 0), 1);
        assert_eq!(row_position(&results, 2, 2), 4);
        assert_eq!(row_position(&results, 2, 3), 6);
        assert_eq!(row_position(&results, 2, 5), 9);
        assert_eq!(row_position(&results, 0, 3), 6);
    }
}
