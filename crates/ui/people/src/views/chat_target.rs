//! The "To" field of a dialog that sends something: a chat, a channel, or people of the
//! organization, who get a chat of their own when there is none yet.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ElementExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::avatar::person_avatar;
use super::new_chat::{Pick, find_people, floating_list, search_failed_note, search_results};
use super::switcher::{Candidate, candidate_avatar, clamp_highlight};
use super::widgets::icon;
use crate::app_state::{AppState, Selection};
use crate::data::{existing_group, existing_one_on_one, is_one_on_one, others};
use crate::fuzzy;
use crate::i18n::tr;
use crate::theme::{self, ElevatedSurface as _};

const MAX_RESULTS: usize = 8;
/// Chats shown while somebody types, so people without a chat find room below them.
const MAX_CHATS_IN_SEARCH: usize = 5;
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(200);
const ROW_HEIGHT: f32 = 40.;
/// The cut row at the end shows that the list goes on.
const LIST_MAX_HEIGHT: f32 = 6.5 * ROW_HEIGHT;
const AVATAR_SIZE: f32 = 28.;
const CHIP_AVATAR_SIZE: f32 = 20.;
const FIELD_MIN_HEIGHT: f32 = 36.;
const INPUT_MIN_WIDTH: f32 = 140.;

#[derive(Clone)]
pub enum Chosen {
    Conversation(Candidate),
    People(Vec<Pick>),
}

/// Where the message goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    Existing(Selection),
    /// Nobody has this chat yet: it is created with these people.
    New(Vec<String>),
}

#[derive(Clone)]
enum Row {
    Conversation(Candidate),
    Person(Pick),
}

pub enum ChatTargetEvent {
    Changed,
    /// The target is complete, the next field gets the focus.
    Done,
}

pub struct ChatTarget {
    app: Entity<AppState>,
    candidates: Vec<(String, Candidate)>,
    input: Entity<InputState>,
    chosen: Chosen,
    remote: Vec<Pick>,
    search_failed: bool,
    rows: Vec<Row>,
    highlighted: usize,
    search: Option<Task<()>>,
    list_open: bool,
    /// Where the field was drawn, for the list below it.
    bounds: Bounds<Pixels>,
    _subscription: Subscription,
}

impl EventEmitter<ChatTargetEvent> for ChatTarget {}

fn rows_for(
    candidates: &[(String, Candidate)],
    people: Vec<Pick>,
    query: &str,
    has_people: bool,
) -> Vec<Row> {
    let limit = if query.trim().is_empty() {
        MAX_RESULTS
    } else {
        MAX_CHATS_IN_SEARCH
    };
    // Beside people only more people make sense: a group or channel stands alone.
    let chats = if has_people {
        Vec::new()
    } else {
        fuzzy::rank(query, candidates, limit)
    };
    chats
        .into_iter()
        .map(Row::Conversation)
        .chain(people.into_iter().map(Row::Person))
        .take(MAX_RESULTS)
        .collect()
}

impl ChatTarget {
    pub fn new(
        app: Entity<AppState>,
        candidates: Vec<(String, Candidate)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("forward.people_placeholder")));
        let subscription = cx.subscribe_in(&input, window, Self::on_input_event);
        let mut target = ChatTarget {
            app,
            candidates,
            input,
            chosen: Chosen::People(Vec::new()),
            remote: Vec::new(),
            search_failed: false,
            rows: Vec::new(),
            highlighted: 0,
            search: None,
            list_open: true,
            bounds: Bounds::default(),
            _subscription: subscription,
        };
        target.rebuild_rows(cx);
        target
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    pub fn is_empty(&self) -> bool {
        matches!(&self.chosen, Chosen::People(people) if people.is_empty())
    }

    /// Several people get the message in a group chat.
    pub fn is_group_of_people(&self) -> bool {
        matches!(&self.chosen, Chosen::People(people) if people.len() > 1)
    }

    pub fn title(&self) -> String {
        match &self.chosen {
            Chosen::Conversation(candidate) => candidate.title.clone(),
            Chosen::People(people) => people
                .iter()
                .map(|person| person.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        }
    }

    pub fn destination(&self, cx: &App) -> Option<Destination> {
        let people = match &self.chosen {
            Chosen::Conversation(candidate) => {
                return Some(Destination::Existing(candidate.selection.clone()));
            }
            Chosen::People(people) => people,
        };
        let state = self.app.read(cx);
        let (chats, me) = (&state.sidebar.chats, state.directory.me.as_ref());
        let user_ids: Vec<&str> = people.iter().map(|pick| pick.user_id.as_str()).collect();
        let existing = match user_ids.as_slice() {
            [] => return None,
            [user_id] => existing_one_on_one(chats, me, user_id),
            _ => existing_group(chats, me, &user_ids),
        };
        Some(match existing {
            Some(chat) => Destination::Existing(Selection::Chat(chat.id.clone())),
            None => Destination::New(user_ids.into_iter().map(str::to_owned).collect()),
        })
    }

    /// Somebody of another organization would get the message.
    pub fn reaches_outside(&self, cx: &App) -> bool {
        let state = self.app.read(cx);
        match &self.chosen {
            Chosen::Conversation(candidate) => match &candidate.selection {
                Selection::Chat(chat_id) => state.chat_has_external_member(chat_id),
                _ => false,
            },
            Chosen::People(people) => people.iter().any(|person| {
                // Somebody just searched for is not in the directory yet.
                state.directory.is_external(&person.user_id)
                    || (state.engine.as_ref())
                        .is_some_and(|engine| engine.met_outside(&person.user_id))
            }),
        }
    }

    fn people(&self) -> &[Pick] {
        match &self.chosen {
            Chosen::People(people) => people,
            Chosen::Conversation(_) => &[],
        }
    }

    fn query(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_owned()
    }

    fn rebuild_rows(&mut self, cx: &App) {
        let query = self.query(cx);
        let state = self.app.read(cx);
        let me = state.directory.me.as_ref();
        let with_chat: Vec<String> = if self.people().is_empty() {
            state
                .sidebar
                .chats
                .iter()
                .filter(|chat| is_one_on_one(chat))
                .flat_map(|chat| others(chat, me))
                .filter_map(|(user_id, _)| user_id)
                .collect()
        } else {
            Vec::new()
        };
        let known = if self.people().is_empty() {
            Vec::new()
        } else {
            super::new_chat::suggested_people(&state.sidebar.chats, me, self.people(), usize::MAX)
        };
        let people = search_results(
            known,
            self.remote.clone(),
            &query,
            me,
            self.people(),
            MAX_RESULTS,
        )
        .into_iter()
        // The chat with this person is in the list already.
        .filter(|pick| !with_chat.contains(&pick.user_id))
        .collect();
        self.rows = rows_for(&self.candidates, people, &query, !self.people().is_empty());
        self.highlighted = clamp_highlight(self.highlighted, 0, self.rows.len());
    }

    fn on_input_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.list_open = true;
                self.on_query_changed(cx);
            }
            InputEvent::PressEnter { .. } => {
                if self.query(cx).is_empty() && !self.is_empty() {
                    cx.emit(ChatTargetEvent::Done);
                } else if !self.list_open {
                    self.list_open = true;
                    cx.notify();
                } else {
                    self.choose(self.highlighted, window, cx);
                }
            }
            _ => {}
        }
    }

    fn on_query_changed(&mut self, cx: &mut Context<Self>) {
        let query = self.query(cx);
        self.highlighted = 0;
        self.remote.clear();
        self.search_failed = false;
        self.search = (!query.is_empty()).then(|| {
            let app = self.app.clone();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SEARCH_DEBOUNCE).await;
                let Ok(found) = this.update(cx, |_, cx| find_people(&app, &query, cx)) else {
                    return;
                };
                let found = found.await;
                this.update(cx, |this, cx| {
                    this.search_failed = found.is_err();
                    this.remote = found.unwrap_or_default();
                    this.rebuild_rows(cx);
                    cx.notify();
                })
                .ok();
            })
        });
        self.rebuild_rows(cx);
        cx.notify();
    }

    /// The other person of a one-on-one chat, who can be joined by more people.
    fn person_of(&self, candidate: &Candidate, cx: &App) -> Option<Pick> {
        let Selection::Chat(chat_id) = &candidate.selection else {
            return None;
        };
        let state = self.app.read(cx);
        let chat = state
            .sidebar
            .chats
            .iter()
            .find(|chat| &chat.id == chat_id && is_one_on_one(chat))?;
        let me = state.directory.me.as_ref();
        others(chat, me).into_iter().find_map(|(user_id, name)| {
            Some(Pick {
                user_id: user_id?,
                name,
                mail: None,
                aliases: Vec::new(),
                organization: None,
            })
        })
    }

    fn choose(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        let person = match &row {
            Row::Person(pick) => Some(pick.clone()),
            Row::Conversation(candidate) => self.person_of(candidate, cx),
        };
        match (person, row) {
            (Some(pick), _) => {
                let mut people = self.people().to_vec();
                people.push(pick);
                self.chosen = Chosen::People(people);
                self.focus(window, cx);
            }
            (None, Row::Conversation(candidate)) => {
                self.chosen = Chosen::Conversation(candidate);
                cx.emit(ChatTargetEvent::Done);
            }
            (None, Row::Person(_)) => return,
        }
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.on_query_changed(cx);
        cx.emit(ChatTargetEvent::Changed);
    }

    fn remove(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let mut people = self.people().to_vec();
        if index < people.len() {
            people.remove(index);
        }
        self.chosen = Chosen::People(people);
        self.highlighted = 0;
        self.rebuild_rows(cx);
        self.focus(window, cx);
        cx.emit(ChatTargetEvent::Changed);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let delta = match event.keystroke.key.as_str() {
            "down" => 1,
            "up" => -1,
            "backspace" if self.query(cx).is_empty() && !self.people().is_empty() => {
                self.remove(self.people().len() - 1, window, cx);
                return;
            }
            _ => return,
        };
        self.list_open = true;
        self.highlighted = clamp_highlight(self.highlighted, delta, self.rows.len());
        cx.notify();
    }

    fn chip(
        &self,
        index: usize,
        avatar: AnyElement,
        name: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        h_flex()
            .id(ElementId::Name(format!("chat-target-chip-{index}").into()))
            .h(px(26.))
            .max_w_full()
            .min_w_0()
            .pl(px(3.))
            .pr(px(4.))
            .gap(px(6.))
            .items_center()
            .rounded(px(13.))
            .bg(theme::surface_raised())
            .child(avatar)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::text_label())
                    .child(name),
            )
            .child(
                div()
                    .id(ElementId::Name(
                        format!("chat-target-remove-{index}").into(),
                    ))
                    .size(px(18.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::popup_hover()))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.remove(index, window, cx)),
                    )
                    .child(icon(IconName::X, 12., theme::text_muted())),
            )
    }

    fn field(&self, cx: &mut Context<Self>) -> Div {
        let chips: Vec<_> = match &self.chosen {
            Chosen::Conversation(candidate) => {
                let avatar = candidate_avatar(
                    &self.app.read(cx).directory,
                    &candidate.avatar,
                    CHIP_AVATAR_SIZE,
                    theme::surface_raised(),
                );
                vec![self.chip(0, avatar, candidate.title.clone(), cx)]
            }
            Chosen::People(people) => people
                .iter()
                .enumerate()
                .map(|(index, pick)| {
                    let avatar = person_avatar(
                        &self.app.read(cx).directory,
                        Some(&pick.user_id),
                        &pick.name,
                        CHIP_AVATAR_SIZE,
                    )
                    .into_any_element();
                    self.chip(index, avatar, pick.name.clone(), cx)
                })
                .collect(),
        };
        let searching = matches!(self.chosen, Chosen::People(_));
        h_flex()
            .w_full()
            .flex_none()
            .min_h(px(FIELD_MIN_HEIGHT))
            .flex_wrap()
            .px(px(10.))
            .py(px(4.))
            .gap(px(6.))
            .items_center()
            .rounded(px(6.))
            .bg(theme::popup_hover())
            .when(self.is_empty(), |field| {
                field.child(icon(IconName::Search, 14., theme::text_muted()))
            })
            .children(chips)
            .when(searching, |field| {
                field.child(
                    div()
                        .flex_1()
                        .min_w(px(INPUT_MIN_WIDTH))
                        .child(Input::new(&self.input).appearance(false).bordered(false)),
                )
            })
    }

    fn row(&self, index: usize, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let directory = &self.app.read(cx).directory;
        let (avatar, title, subtitle) = match row {
            Row::Conversation(candidate) => (
                candidate_avatar(directory, &candidate.avatar, AVATAR_SIZE, theme::popup()),
                candidate.title.clone(),
                candidate.subtitle.clone(),
            ),
            Row::Person(pick) => (
                person_avatar(directory, Some(&pick.user_id), &pick.name, AVATAR_SIZE)
                    .into_any_element(),
                pick.name.clone(),
                pick.organization
                    .clone()
                    .or_else(|| pick.mail.clone())
                    .unwrap_or_default(),
            ),
        };
        h_flex()
            .id(ElementId::Name(format!("chat-target-{index}").into()))
            .debug_selector(move || format!("chat-target-{index}"))
            .h(px(ROW_HEIGHT))
            .flex_none()
            .px(px(8.))
            .gap(px(10.))
            .items_center()
            .rounded(px(6.))
            .cursor_pointer()
            .when(index == self.highlighted, |row| {
                row.bg(theme::popup_hover())
            })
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
                            .child(title),
                    )
                    .when(!subtitle.is_empty(), |text| {
                        text.child(
                            div()
                                .truncate()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted())
                                .child(subtitle),
                        )
                    }),
            )
            .on_click(cx.listener(move |this, _, window, cx| this.choose(index, window, cx)))
            .into_any_element()
    }
}

impl Render for ChatTarget {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Once somebody is chosen the list comes back only for a search.
        let show_rows = self.list_open
            && matches!(self.chosen, Chosen::People(_))
            && (self.is_empty() || !self.query(cx).is_empty());
        let rows: Vec<AnyElement> = if show_rows {
            let rows = self.rows.clone();
            rows.iter()
                .enumerate()
                .map(|(index, row)| self.row(index, row, cx))
                .collect()
        } else {
            Vec::new()
        };
        let failed = show_rows && self.search_failed;
        // A scrolling list has no height of its own.
        let list_height = (ROW_HEIGHT * rows.len() as f32).min(LIST_MAX_HEIGHT);
        let view = cx.weak_entity();
        v_flex()
            .w_full()
            .flex_none()
            .on_key_down(cx.listener(Self::on_key_down))
            .child(
                div()
                    .relative()
                    .w_full()
                    // Before the field: what measures sits where the next child would.
                    .on_prepaint(move |bounds, _, cx| {
                        view.update(cx, |this, cx| {
                            if this.bounds != bounds {
                                this.bounds = bounds;
                                cx.notify();
                            }
                        })
                        .ok();
                    })
                    .child(self.field(cx))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.list_open = true;
                            cx.notify();
                        }),
                    ),
            )
            // The first frame does not know yet where the field is.
            .when(
                (!rows.is_empty() || failed) && self.bounds != Bounds::default(),
                |target| {
                    let list = v_flex()
                        .p(px(6.))
                        .rounded(px(10.))
                        .flyout_surface()
                        .occlude()
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            this.list_open = false;
                            cx.notify();
                        }))
                        .child(
                            v_flex()
                                .id("chat-target-rows")
                                .w_full()
                                .h(px(list_height))
                                .overflow_y_scrollbar()
                                .children(rows),
                        )
                        .when(failed, |list| list.child(search_failed_note()));
                    target.child(floating_list(self.bounds, list))
                },
            )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{
        AnyWindowHandle, AppContext as _, Entity, TestAppContext, VisualTestContext, WindowOptions,
        px,
    };

    use super::{
        ChatTarget, MAX_CHATS_IN_SEARCH, MAX_RESULTS, Pick, Row, SEARCH_DEBOUNCE, rows_for,
    };
    use crate::app_state::{AppState, Selection};
    use crate::views::switcher::{Candidate, CandidateAvatar};

    fn chats(count: usize) -> Vec<(String, Candidate)> {
        (0..count)
            .map(|number| {
                let title = format!("Release {number:02}");
                let candidate = Candidate {
                    title: title.clone(),
                    subtitle: "Chat".to_owned(),
                    avatar: CandidateAvatar::Team {
                        name: title.clone(),
                        key: title.clone(),
                    },
                    selection: Selection::Chat(format!("id-{number}")),
                };
                (title, candidate)
            })
            .collect()
    }

    fn open(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<ChatTarget>) {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        cx.update(|cx| {
            gpui_kit::init(cx);
            let app = cx.new(|_| AppState::new(store, Default::default()));
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ChatTarget::new(app, Vec::new(), window, cx))
            })
            .unwrap()
        })
    }

    #[gpui_kit::test]
    fn the_list_opens_right_below_the_field(cx: &mut TestAppContext) {
        let (window, view) = open(cx);
        let mut drawn = VisualTestContext::from_window(window, cx);
        drawn.update(|window, cx| window.draw(cx).clear(cx));
        let field = view.read_with(&drawn, |target, _| target.bounds);
        assert_eq!(field.top(), px(0.));
    }

    #[gpui_kit::test]
    fn a_failed_search_says_so_until_the_next_one(cx: &mut TestAppContext) {
        let (window, view) = open(cx);
        let search = |demo: bool, cx: &mut TestAppContext| {
            window
                .update(cx, |_, window, cx| {
                    view.update(cx, |target, cx| {
                        target.app.update(cx, |state, _| state.mode.demo = demo);
                        let input = target.input.clone();
                        input.update(cx, |input, cx| input.set_value("lea", window, cx));
                        target.on_query_changed(cx);
                        assert!(!target.search_failed, "a new search starts");
                    })
                })
                .unwrap();
            cx.executor().advance_clock(SEARCH_DEBOUNCE);
            cx.run_until_parked();
            let mut drawn = VisualTestContext::from_window(window, cx);
            drawn.update(|window, cx| window.draw(cx).clear(cx));
            drawn.debug_bounds("people-note").is_some()
        };
        assert!(search(false, cx), "nobody is signed in");
        assert!(!search(true, cx));
    }

    fn person(name: &str) -> Pick {
        Pick {
            user_id: name.to_owned(),
            name: name.to_owned(),
            mail: None,
            aliases: Vec::new(),
            organization: None,
        }
    }

    #[test]
    fn without_a_search_the_recent_chats_fill_the_list() {
        let rows = rows_for(&chats(12), Vec::new(), "", false);
        assert_eq!(rows.len(), MAX_RESULTS);
        assert!(matches!(&rows[0], Row::Conversation(chat) if chat.title == "Release 00"));
    }

    #[test]
    fn a_search_leaves_room_for_people_without_a_chat() {
        let rows = rows_for(&chats(12), vec![person("Relja")], "rel", false);
        assert_eq!(rows.len(), MAX_CHATS_IN_SEARCH + 1);
        assert!(matches!(rows.last(), Some(Row::Person(pick)) if pick.name == "Relja"));
    }

    #[test]
    fn beside_a_person_only_people_can_be_added() {
        let rows = rows_for(&chats(3), vec![person("Relja")], "rel", true);
        assert!(matches!(rows.as_slice(), [Row::Person(pick)] if pick.name == "Relja"));
    }
}
