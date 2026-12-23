//! Search before anything is typed.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::{
    AppContext as _, Bounds, Entity, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels,
    Point, Size, TestAppContext, VisualTestContext, WindowBounds, WindowOptions, px, size,
};
use store::{ChatRecord, SearchHit, Store};

use super::super::switcher_people::tests::chat;
use super::super::switcher_start_rows::FIND_ROW_TAG;
use super::{
    CARD_TAG, Row, Switcher, SwitcherEvent, candidates_from, conversation_icon, row_position,
};
use crate::app_state::{AppState, Selection};
use crate::data::Person;
use crate::recent_searches;
use crate::top_people::{self, tests::person};

/// An open search with everything it sent.
struct Search {
    switcher: Entity<Switcher>,
    events: Rc<RefCell<Vec<String>>>,
    store: Arc<Store>,
}

fn open(
    cx: &mut TestAppContext,
    chats: Vec<ChatRecord>,
    prepare: impl FnOnce(&mut AppState),
) -> (Search, &mut VisualTestContext) {
    open_in(cx, size(px(1280.), px(800.)), chats, prepare)
}

fn open_in(
    cx: &mut TestAppContext,
    window_size: Size<Pixels>,
    chats: Vec<ChatRecord>,
    prepare: impl FnOnce(&mut AppState),
) -> (Search, &mut VisualTestContext) {
    if cx.windows().is_empty() {
        cx.update(gpui_kit::init);
    }
    let store = Arc::new(Store::open_in_memory().unwrap());
    let events = Rc::new(RefCell::new(Vec::new()));
    let (window, switcher) = cx.update(|cx| {
        let app = cx.new(|_| {
            let mut state = AppState::new(store.clone(), Default::default());
            state.directory.me = Some(Person {
                user_id: "me".into(),
                display_name: "Me".into(),
            });
            state.sidebar.chats = chats;
            prepare(&mut state);
            state
        });
        let candidates = candidates_from(app.read(cx));
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                Point::default(),
                window_size,
            ))),
            ..Default::default()
        };
        let (window, switcher) = gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| Switcher::new(app, candidates, "", window, cx))
        })
        .unwrap();
        let sent = events.clone();
        cx.subscribe(&switcher, move |_, event, _| {
            sent.borrow_mut().push(event_name(event));
        })
        .detach();
        (window, switcher)
    });
    let visual = VisualTestContext::from_window(window, cx).into_mut();
    visual.run_until_parked();
    let search = Search {
        switcher,
        events,
        store,
    };
    (search, visual)
}

fn event_name(event: &SwitcherEvent) -> String {
    match event {
        SwitcherEvent::Pick(selection) => format!("open {}", selection.conversation_id()),
        SwitcherEvent::PickMessage(jump) => format!("message {}", jump.message_id),
        SwitcherEvent::PickPerson { user_id } => format!("person {user_id}"),
        SwitcherEvent::FindInConversation => "find".into(),
        SwitcherEvent::Close => "close".into(),
    }
}

fn row_name(row: &Row) -> String {
    match row {
        Row::FindIn(selection) => format!("find in {}", selection.conversation_id()),
        Row::TopPeople { people, .. } => {
            let names: Vec<&str> = people.iter().map(|person| person.name_lines().0).collect();
            format!("people {}", names.join(" "))
        }
        Row::RecentSearch(text) => format!("search {text}"),
        Row::Suggestion(candidate) => candidate.title.clone(),
        Row::Conversation(candidate) => format!("result {}", candidate.title),
        Row::Person(person) => format!("result {}", person.name),
        Row::Message(message) => format!("result {}", message.snippet),
    }
}

impl Search {
    fn rows(&self, cx: &VisualTestContext) -> Vec<String> {
        self.switcher.read_with(cx, |switcher, _| {
            switcher.rows.iter().map(row_name).collect()
        })
    }

    /// The highlighted row, with the chosen one of the people.
    fn highlight(&self, cx: &VisualTestContext) -> String {
        self.switcher.read_with(cx, |switcher, _| {
            match &switcher.rows[switcher.highlighted] {
                Row::TopPeople { people, chosen } => format!("person {}", people[*chosen].user_id),
                row => row_name(row),
            }
        })
    }

    fn text(&self, cx: &VisualTestContext) -> String {
        self.switcher.read_with(cx, |switcher, cx| {
            switcher.input.read(cx).value().to_string()
        })
    }

    /// How far the list is scrolled down, after a check that the highlight is inside it.
    fn scrolled_to_highlight(&self, cx: &mut VisualTestContext) -> Pixels {
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        self.switcher.read_with(cx, |switcher, _| {
            let scroll = &switcher.rows_scroll;
            let (list, offset) = (scroll.bounds(), scroll.offset().y);
            let position = row_position(&switcher.rows, switcher.highlighted);
            let row = scroll.bounds_for_item(position).unwrap();
            assert!(row.top() + offset >= list.top(), "above the list");
            assert!(row.bottom() + offset <= list.bottom(), "below the list");
            -offset
        })
    }

    fn sent(&self) -> Vec<String> {
        self.events.take()
    }
}

fn click(cx: &mut VisualTestContext, tag: &'static str) {
    let bounds = cx.debug_bounds(tag).expect(tag);
    cx.simulate_click(bounds.center(), Modifiers::default());
    cx.run_until_parked();
}

fn double_click(cx: &mut VisualTestContext, tag: &'static str) {
    let position = cx.debug_bounds(tag).expect(tag).center();
    for click_count in [1, 2] {
        cx.simulate_event(MouseDownEvent {
            position,
            click_count,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            position,
            click_count,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
        });
        cx.run_until_parked();
    }
}

fn one_on_one(name: &str) -> ChatRecord {
    chat("oneOnOne", "", &[name])
}

fn some_chats() -> Vec<ChatRecord> {
    vec![
        one_on_one("Ada"),
        chat("group", "Trip", &["Ada", "Grace"]),
        one_on_one("Grace"),
        chat("meeting", "Budget", &["Ada", "Grace"]),
    ]
}

fn with_two_searches(state: &mut AppState) {
    recent_searches::remember(&state.store, "retro");
    recent_searches::remember(&state.store, "budget");
}

#[gpui_kit::test]
fn people_then_searches_then_chats_and_enter_opens_the_latest_chat(cx: &mut TestAppContext) {
    let (search, cx) = open(cx, some_chats(), with_two_searches);
    assert_eq!(
        search.rows(cx),
        [
            "people Ada Grace",
            "search budget",
            "search retro",
            "Ada",
            "Trip",
            "Grace",
            "Budget"
        ]
    );
    assert_eq!(search.highlight(cx), "Ada");
    cx.simulate_keystrokes("enter");
    assert_eq!(search.sent(), ["open oneOnOne: Ada"]);
}

#[gpui_kit::test]
fn down_and_enter_open_the_second_chat_also_of_someone_in_the_people_row(cx: &mut TestAppContext) {
    let chats = || vec![one_on_one("Ada"), one_on_one("Grace"), one_on_one("Linus")];
    for (keys, opened) in [("down enter", "Grace"), ("down down enter", "Linus")] {
        let (search, cx) = open(cx, chats(), with_two_searches);
        assert_eq!(search.rows(cx)[0], "people Ada Grace Linus");
        cx.simulate_keystrokes(keys);
        assert_eq!(search.sent(), [format!("open oneOnOne: {opened}")]);
    }
}

#[gpui_kit::test]
fn the_latest_chat_is_inside_the_list_when_search_opens(cx: &mut TestAppContext) {
    for (width, height, scrolls) in [
        (1280., 800., false),
        (640., 480., false),
        (640., 384., true),
    ] {
        let (search, cx) = open_in(cx, size(px(width), px(height)), some_chats(), |state| {
            for text in ["one", "two", "three"] {
                recent_searches::remember(&state.store, text);
            }
            state.selection = Some(Selection::Chat("open".into()));
        });
        assert_eq!(search.highlight(cx), "Ada");
        let scrolled = search.scrolled_to_highlight(cx);
        assert_eq!(scrolled > px(0.), scrolls, "{width} x {height}");

        cx.simulate_input("p");
        assert_eq!(search.scrolled_to_highlight(cx), px(0.));
        cx.simulate_keystrokes("backspace");
        assert_eq!(search.scrolled_to_highlight(cx), scrolled);
    }
}

#[gpui_kit::test]
fn first_people_do_not_push_the_latest_chat_out_of_a_low_list(cx: &mut TestAppContext) {
    let groups = vec![chat("group", "Trip", &["Ada", "Grace"])];
    let (search, cx) = open_in(cx, size(px(640.), px(384.)), groups, |state| {
        for text in ["one", "two", "three"] {
            recent_searches::remember(&state.store, text);
        }
        state.selection = Some(Selection::Chat("open".into()));
    });
    assert_eq!(search.scrolled_to_highlight(cx), px(0.));
    answer(&search, cx, &["linus"]);
    assert_eq!(search.highlight(cx), "Trip");
    assert!(search.scrolled_to_highlight(cx) > px(0.));
}

#[gpui_kit::test]
fn no_more_than_three_recent_searches_show(cx: &mut TestAppContext) {
    let (search, cx) = open(cx, Vec::new(), |state| {
        for text in ["one", "two", "three", "four"] {
            recent_searches::remember(&state.store, text);
        }
    });
    assert_eq!(
        search.rows(cx),
        ["search four", "search three", "search two"]
    );
}

#[gpui_kit::test]
fn an_account_without_chats_opens_empty(cx: &mut TestAppContext) {
    let (search, cx) = open(cx, Vec::new(), |_| {});
    assert!(search.rows(cx).is_empty());
    cx.simulate_keystrokes("down left enter");
    assert_eq!(search.sent(), ["close"]);
}

#[gpui_kit::test]
fn the_find_row_shows_only_for_a_visible_conversation(cx: &mut TestAppContext) {
    type Prepare = fn(&mut AppState);
    let cases: [(Prepare, Option<&str>); 5] = [
        (|_| {}, None),
        (
            |state| state.selection = Some(Selection::Chat("trip".into())),
            Some("find in trip"),
        ),
        (
            |state| state.selection = Some(Selection::Channel("news".into())),
            Some("find in news"),
        ),
        (
            |state| {
                state.selection = Some(Selection::Chat("trip".into()));
                state.conversation_covered = true;
            },
            None,
        ),
        (
            |state| {
                state.selection = Some(Selection::Chat("trip".into()));
                state.new_chat = true;
            },
            None,
        ),
    ];
    for (prepare, expected) in cases {
        let (search, cx) = open(cx, some_chats(), prepare);
        let first = search.rows(cx).remove(0);
        assert_eq!(first, expected.unwrap_or("people Ada Grace"));
        assert_eq!(search.highlight(cx), "Ada");
        if expected.is_some() {
            click(cx, FIND_ROW_TAG);
            assert_eq!(search.sent(), ["find"]);
        }
    }
}

#[gpui_kit::test]
fn typing_shows_results_and_an_empty_box_the_start_again(cx: &mut TestAppContext) {
    let (search, cx) = open(cx, some_chats(), with_two_searches);
    let start = search.rows(cx);
    cx.simulate_keystrokes("up up up right");
    cx.simulate_input("p");
    assert_eq!(search.rows(cx), ["result Trip"]);
    assert_eq!(search.highlight(cx), "result Trip");

    cx.simulate_keystrokes("backspace");
    assert_eq!(search.rows(cx), start);
    assert_eq!(search.highlight(cx), "Ada");
}

#[gpui_kit::test]
fn a_recent_search_fills_the_box_and_leads_the_next_time(cx: &mut TestAppContext) {
    let (search, cx) = open(cx, some_chats(), |state| {
        recent_searches::remember(&state.store, "tri");
        recent_searches::remember(&state.store, "budget");
    });
    click(cx, "switcher/search/2");
    assert_eq!(search.text(cx), "tri");
    assert_eq!(search.rows(cx), ["result Trip"]);
    assert!(search.sent().is_empty());

    // The box keeps the keyboard, with the caret behind the text.
    cx.simulate_input("P");
    assert_eq!(search.text(cx), "triP");
    cx.simulate_keystrokes("enter");
    assert_eq!(search.sent(), ["open group: TripAda+Grace"]);
    assert_eq!(recent_searches::load(&search.store), ["tri", "budget"]);
}

#[gpui_kit::test]
fn enter_on_a_recent_search_searches_for_it(cx: &mut TestAppContext) {
    let (search, cx) = open(cx, some_chats(), with_two_searches);
    cx.simulate_keystrokes("up up enter");
    assert_eq!(search.text(cx), "budget");
    assert_eq!(search.rows(cx), ["result Budget"]);
    assert!(search.sent().is_empty());
}

#[gpui_kit::test]
fn a_double_click_on_a_recent_search_only_searches(cx: &mut TestAppContext) {
    // The second click meets the result "Trip", or the free space below a short card.
    for (searches, tag, text) in [
        (["one", "two", "tri"], "switcher/search/0", "tri"),
        (["zzz", "one", "two"], "switcher/search/2", "zzz"),
    ] {
        let groups = vec![chat("group", "Trip", &["Ada", "Grace"])];
        let (search, cx) = open(cx, groups, |state| {
            for text in searches {
                recent_searches::remember(&state.store, text);
            }
        });
        double_click(cx, tag);
        assert_eq!(search.text(cx), text);
        assert!(search.sent().is_empty(), "{text}");
    }
}

fn find_a_message(search: &Search, cx: &mut VisualTestContext) {
    search.switcher.update(cx, |switcher, cx| {
        let hit = SearchHit {
            conversation_id: some_chats()[1].id.clone(),
            message_id: "found".into(),
            sender_name: None,
            created_at: Default::default(),
            snippet: "The trip is on Monday".into(),
        };
        switcher.apply_local(switcher.generation, vec![hit], cx);
    });
}

#[gpui_kit::test]
fn a_search_is_remembered_only_when_a_message_is_picked(cx: &mut TestAppContext) {
    for (text, keys, sent, remembered) in [
        ("tri", "down enter", "message found", Some("tri")),
        ("tri", "enter", "open group: TripAda+Grace", None),
        ("tri", "down escape", "close", None),
        // One letter is not a search. It finds two chats.
        ("t", "down down enter", "message found", None),
        ("", "enter", "open oneOnOne: Ada", None),
        ("", "up enter", "person ada", None),
    ] {
        let (search, cx) = open(cx, some_chats(), |_| {});
        if !text.is_empty() {
            cx.simulate_input(text);
            find_a_message(&search, cx);
        }
        cx.simulate_keystrokes(keys);
        assert_eq!(search.sent(), [sent], "{text} {keys}");
        let searches = recent_searches::load(&search.store);
        assert_eq!(searches.first().map(String::as_str), remembered);
    }
}

#[gpui_kit::test]
fn a_recent_search_that_runs_again_leads_the_next_time(cx: &mut TestAppContext) {
    let (search, cx) = open(cx, some_chats(), with_two_searches);
    cx.simulate_keystrokes("up enter escape");
    assert_eq!(search.text(cx), "retro");
    assert_eq!(recent_searches::load(&search.store), ["retro", "budget"]);
}

#[gpui_kit::test]
fn a_meeting_chat_has_a_calendar_before_and_after_typing(cx: &mut TestAppContext) {
    let (search, cx) = open(cx, some_chats(), |_| {});
    let icons = |cx: &VisualTestContext| {
        search.switcher.read_with(cx, |switcher, _| {
            let candidates = switcher.rows.iter().filter_map(|row| match row {
                Row::Suggestion(candidate) | Row::Conversation(candidate) => Some(candidate),
                _ => None,
            });
            candidates.map(conversation_icon).collect::<Vec<_>>()
        })
    };
    let chat = IconName::MessageCircle;
    assert_eq!(icons(cx), [chat, chat, chat, IconName::Calendar]);
    cx.simulate_input("budget");
    assert_eq!(icons(cx), [IconName::Calendar]);
}

#[gpui_kit::test]
fn the_arrow_keys_take_the_people_as_one_row(cx: &mut TestAppContext) {
    let (search, cx) = open(cx, some_chats(), |state| {
        recent_searches::remember(&state.store, "retro");
        state.selection = Some(Selection::Chat("open".into()));
    });
    let mut press = |keys: &str| {
        cx.simulate_keystrokes(keys);
        search.highlight(cx)
    };
    // On a chat, Left and Right do nothing.
    assert_eq!(press("right left"), "Ada");
    assert_eq!(press("up"), "search retro");
    assert_eq!(press("up"), "person ada");
    assert_eq!(press("left"), "person ada");
    assert_eq!(press("right"), "person grace");
    assert_eq!(press("right"), "person grace");
    assert_eq!(press("up"), "find in open");
    assert_eq!(press("up"), "find in open");
    assert_eq!(press("down"), "person grace");
    assert_eq!(press("down down down"), "Trip");
    press("up up up enter");
    assert_eq!(search.sent(), ["person grace"]);
}

#[gpui_kit::test]
fn left_and_right_move_the_caret_in_a_typed_text(cx: &mut TestAppContext) {
    let (search, cx) = open(cx, some_chats(), |_| {});
    cx.simulate_keystrokes("up t p left r i right enter");
    assert_eq!(search.text(cx), "trip");
    assert_eq!(search.sent(), ["open group: TripAda+Grace"]);
}

#[gpui_kit::test]
fn a_click_on_a_person_opens_their_chat(cx: &mut TestAppContext) {
    let (search, cx) = open(cx, some_chats(), |_| {});
    click(cx, "switcher/people/1");
    assert_eq!(search.sent(), ["person grace"]);
}

fn answer(search: &Search, cx: &mut VisualTestContext, people: &[&str]) {
    let ranked = people.iter().map(|id| person(id)).collect();
    search
        .switcher
        .update(cx, |switcher, cx| switcher.add_top_people(ranked, cx));
    cx.run_until_parked();
}

#[gpui_kit::test]
fn the_answer_of_teams_adds_people_and_moves_nothing(cx: &mut TestAppContext) {
    for keys in ["", "down", "up", "up up"] {
        let (search, cx) = open(cx, some_chats(), |state| {
            recent_searches::remember(&state.store, "retro");
        });
        cx.simulate_keystrokes(keys);
        let (rows, highlight) = (search.rows(cx), search.highlight(cx));

        answer(&search, cx, &["grace", "Ada"]);
        assert_eq!(search.rows(cx), rows);

        answer(&search, cx, &["linus", "grace"]);
        assert_eq!(search.rows(cx)[0], "people Ada Grace linus");
        assert_eq!(search.rows(cx)[1..], rows[1..]);
        assert_eq!(search.highlight(cx), highlight, "{keys}");
    }
}

#[gpui_kit::test]
fn the_first_people_come_above_an_untouched_list_and_below_a_used_one(cx: &mut TestAppContext) {
    let groups = || vec![chat("group", "Trip", &["Ada", "Grace"])];
    let (search, visual) = open(cx, groups(), |_| {});
    answer(&search, visual, &["linus"]);
    assert_eq!(search.rows(visual), ["people linus", "Trip"]);
    assert_eq!(search.highlight(visual), "Trip");

    let (search, visual) = open(cx, groups(), |_| {});
    visual.simulate_keystrokes("down");
    answer(&search, visual, &["linus"]);
    assert_eq!(search.rows(visual), ["Trip", "people linus"]);
    assert_eq!(search.highlight(visual), "Trip");

    let (search, visual) = open(cx, groups(), |_| {});
    search
        .switcher
        .update(visual, |switcher, _| switcher.pointer_moved_over_rows());
    answer(&search, visual, &["linus"]);
    assert_eq!(search.rows(visual), ["Trip", "people linus"]);
    search
        .switcher
        .update(visual, |switcher, cx| switcher.pointer_left_rows(cx));
    assert_eq!(search.rows(visual), ["people linus", "Trip"]);
    assert_eq!(search.highlight(visual), "Trip");
}

#[gpui_kit::test]
fn an_answer_while_typing_waits_for_the_empty_box(cx: &mut TestAppContext) {
    let (search, cx) = open(cx, some_chats(), |_| {});
    cx.simulate_input("p");
    answer(&search, cx, &["linus"]);
    assert_eq!(search.rows(cx), ["result Trip"]);
    cx.simulate_keystrokes("backspace");
    assert_eq!(search.rows(cx)[0], "people Ada Grace linus");
}

#[gpui_kit::test]
fn eight_long_names_stay_inside_the_card(cx: &mut TestAppContext) {
    let names = [
        "Maximiliane-Friederike Schulze-Wartenhausen",
        "عبدالرحمن-المستنصر الشهرستاني-الأندلسي",
        "Wolfeschlegelsteinhausenbergerdorff",
        "Anna van der Westhuizen-Oosthuizen",
        "Bo Li",
        "Constantinopolitanus Maior",
        "王小明",
        "Hubert Blaine",
    ];
    let (search, cx) = open(cx, some_chats(), |state| {
        let people: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(number, name)| top_people::TopPerson {
                user_id: number.to_string(),
                name: (*name).into(),
            })
            .collect();
        top_people::save(&state.store, &people);
        state.selection = Some(Selection::Chat("open".into()));
    });
    for (width, height) in [(640., 480.), (900., 600.), (1920., 1080.)] {
        cx.simulate_resize(size(px(width), px(height)));
        search.switcher.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        let card = cx.debug_bounds(CARD_TAG).unwrap();
        assert!(card.bottom() <= px(height), "{width} x {height}");
        let first = cx.debug_bounds("switcher/people/0").unwrap();
        let last = cx.debug_bounds("switcher/people/7").unwrap();
        assert!(card.left() < first.left() && last.right() < card.right());
        assert!((first.size.width - last.size.width).abs() < px(1.));
        assert_eq!(first.top(), last.top());
        assert_eq!(first.size.height, last.size.height);
    }
}
