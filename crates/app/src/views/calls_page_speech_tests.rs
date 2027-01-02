//! What the accessibility tree says about calls before they run: the calls page, the screen
//! before a meeting, the cards of an incoming call and the call buttons of a chat.

use std::collections::HashSet;
use std::time::Instant;

use calling::{Caller, IncomingRing};
use chatsvc::CalendarEvent;
use chrono::{Duration, Utc};
use gpui_kit::{
    AccessibleAction, AppContext as _, Entity, TestAppContext, VisualTestContext, px, size,
};
use serde_json::Value;

use super::button_speech_tests::mute_controls;
use super::chat_list_speech_tests::{change, node, nodes, offers, press, tree};
use crate::activity_center::ActivityCenter;
use crate::app_state::{AppEvent, AppState, Selection};
use crate::call::{CallKind, MeetingRoom};
use crate::demo::{MARA_ID, meeting_rooms};
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{call_window_context, collect, gallery_call, mount};
use crate::notify::{InAppNotifications, NotificationCenter};
use crate::views::shortcuts::OpenCallsTab;

const CALLER: &str = "Ann Berg";
const RUNNING_CALL_CHAT: &str = "demo-chat-muted-lunch";
const MEETING_CHAT: &str = "demo-chat-meeting-retro";
const MEETING_LINK: &str = "https://teams.microsoft.com/l/meetup-join/19%3ameeting_speech%40thread.v2/0?context=%7b%22Tid%22%3a%22t%22%2c%22Oid%22%3a%22o%22%7d";

fn click(visual: &mut VisualTestContext, name: &str) {
    press(visual, name, AccessibleAction::Click);
}

fn opened(cx: &mut TestAppContext, width: f32) -> (VisualTestContext, Entity<AppState>) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(width), px(900.)));
    visual.update(|window, _| window.activate_a11y_for_test());
    collect(&mut visual, None);
    (visual, app)
}

pub(super) fn calls_page(
    cx: &mut TestAppContext,
    width: f32,
) -> (VisualTestContext, Entity<AppState>) {
    let (mut visual, app) = opened(cx, width);
    visual.dispatch_action(OpenCallsTab);
    change(&mut visual, &app, |state, cx| {
        state.add_to_speed_dial(MARA_ID, "Mara Lindqvist", cx)
    });
    (visual, app)
}

/// The window that asks for the devices before a meeting is joined.
fn before_a_meeting(cx: &mut TestAppContext) -> VisualTestContext {
    let (mut main, app) = opened(cx, 1280.);
    change(&mut main, &app, |state, cx| {
        state.join_meeting_link(MEETING_LINK, cx)
    });
    let mut visual = call_window_context(&mut main);
    visual.simulate_resize(size(px(1280.), px(900.)));
    visual.update(|window, _| window.activate_a11y_for_test());
    collect(&mut visual, None);
    visual
}

fn read_texts(visual: &mut VisualTestContext) -> Vec<String> {
    let read = tree(visual);
    let texts = read
        .values()
        .filter_map(|node| node["aria"]["value"].as_str());
    texts.map(str::to_owned).collect()
}

fn assert_every_control_has_a_name(visual: &mut VisualTestContext) {
    for width in [1400., 1000., 700.] {
        visual.simulate_resize(size(px(width), px(900.)));
        collect(visual, None);
        assert_eq!(mute_controls(visual), Vec::<Value>::new());
    }
}

#[gpui_kit::test]
fn every_control_of_the_calls_page_has_a_name(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calls_page(cx, 1400.);
    assert_every_control_has_a_name(&mut visual);
}

#[gpui_kit::test]
fn every_control_before_a_meeting_has_a_name(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = before_a_meeting(cx);
    assert_every_control_has_a_name(&mut visual);
}

#[gpui_kit::test]
fn past_calls_are_read_and_open_at_a_press(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calls_page(cx, 1400.);
    for title in ["Calls", "History", "Speed dial"] {
        node(&mut visual, "Heading", title);
    }
    let missed = nodes(&mut visual, "Button", "")
        .into_iter()
        .filter_map(|row| row["label"].as_str().map(str::to_owned))
        .find(|name| name.contains(", Missed call, "))
        .expect("a missed call");

    click(&mut visual, &missed);
    node(&mut visual, "Heading", "Call details");
    assert!(read_texts(&mut visual).contains(&"Missed call".to_owned()));
    app.read_with(&visual, |state, _| assert!(state.call.is_none()));

    // The button that shows only under the mouse can't be pressed, the one of the details can.
    assert!(nodes(&mut visual, "Button", "Call back").is_empty());
    let calls = nodes(&mut visual, "Button", "Call");
    assert!(calls.iter().any(|call| offers(call, "Click")), "{calls:?}");
    let shown = nodes(&mut visual, "Button", "Back");
    assert!(shown.iter().all(|back| offers(back, "Click")), "{shown:?}");
}

#[gpui_kit::test]
fn the_filters_say_which_one_is_on(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calls_page(cx, 1400.);
    assert_eq!(node(&mut visual, "Button", "All")["toggled"], "True");
    click(&mut visual, "Missed");
    assert_eq!(node(&mut visual, "Button", "All")["toggled"], "False");
    assert_eq!(node(&mut visual, "Button", "Missed")["toggled"], "True");
}

/// Read-only mode stops the call, so that no call runs in the test.
#[gpui_kit::test]
fn a_press_on_a_speed_dial_entry_calls_the_person(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calls_page(cx, 1400.);
    change(&mut visual, &app, |state, cx| {
        state.add_to_speed_dial("new-person", "Ann Berg", cx);
        state.mode.read_only = true;
    });
    click(&mut visual, "Start an audio call with Ann Berg");
    app.read_with(&visual, |state, _| {
        let notice = state.notice.as_ref().expect("a notice");
        assert_eq!(notice.text, "Read-only mode: chat not created");
    });
}

#[gpui_kit::test]
fn the_screen_before_a_meeting_says_what_each_choice_is_for(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = before_a_meeting(cx);
    for switch in ["Camera", "Microphone"] {
        assert!(offers(&node(&mut visual, "Switch", switch), "Click"));
    }
    for menu in ["Camera, ", "Microphone, ", "Speaker, "] {
        node(&mut visual, "Button", menu);
    }

    assert_eq!(
        node(&mut visual, "RadioButton", "Computer audio")["toggled"],
        "True"
    );
    click(&mut visual, "Room audio");
    assert_eq!(
        node(&mut visual, "RadioButton", "Room audio")["toggled"],
        "True"
    );
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
}

/// In a low window "Join now" is drawn where the last choices would be.
#[gpui_kit::test]
fn a_choice_that_is_scrolled_away_is_still_picked_by_a_press(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = before_a_meeting(cx);
    for height in [560., 520., 480.] {
        visual.simulate_resize(size(px(600.), px(height)));
        collect(&mut visual, None);
        for choice in ["Don't use audio", "Computer audio", "Room audio"] {
            click(&mut visual, choice);
            let radio = node(&mut visual, "RadioButton", choice);
            assert_eq!(radio["toggled"], "True", "{choice} at {height}");
        }
    }
}

#[gpui_kit::test]
fn a_room_is_read_with_its_seats_and_picked_by_a_press(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = before_a_meeting(cx);
    click(&mut visual, "Room audio");
    let room: MeetingRoom = meeting_rooms().remove(0);
    let spoken = format!("{} ({}), ", room.name, room.capacity.unwrap());
    let row = node(&mut visual, "Button", &spoken);
    click(&mut visual, row["label"].as_str().unwrap());
    node(&mut visual, "Group", &spoken);

    click(&mut visual, &format!("Remove, {}", room.name));
    node(&mut visual, "Button", &spoken);
}

fn ring(ring_id: u64, video: bool) -> IncomingRing {
    IncomingRing {
        ring_id,
        caller: Caller {
            mri: "8:orgid:ann".into(),
            display_name: CALLER.into(),
        },
        thread_id: None,
        message_id: None,
        video,
        is_group: false,
        subject: None,
        call_type: Default::default(),
    }
}

/// The cards of calls and meetings, drawn inside the window.
fn cards(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (_, app) = mount(cx);
    let cards_app = app.clone();
    let (handle, _) = cx.update(|cx| {
        gpui_kit::open_window(Default::default(), cx, |window, cx| {
            let activity = cx.new(|cx| ActivityCenter::new(cards_app.clone(), window, cx));
            let center = cx.new(|cx| NotificationCenter::new(cards_app, activity, window, cx));
            center.update(cx, |center, cx| {
                center.update_settings(cx, |settings| settings.in_app_only = true)
            });
            cx.new(|cx| InAppNotifications::new(center, cx))
        })
        .unwrap()
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_a11y_for_test());
    (visual, app)
}

#[gpui_kit::test]
fn an_incoming_call_says_who_calls_and_how_to_answer(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = cards(cx);
    for (video, kind, answers) in [
        (false, "Incoming audio call", vec!["Accept"]),
        (
            true,
            "Incoming video call",
            vec!["Accept audio call", "Accept video call"],
        ),
    ] {
        change(&mut visual, &app, |state, cx| {
            state.rings.push(ring(1, video), false, Instant::now());
            cx.emit(AppEvent::Ring);
            cx.notify();
        });
        node(&mut visual, "Group", CALLER);
        node(&mut visual, "Heading", CALLER);
        let texts = read_texts(&mut visual);
        assert!(texts.contains(&kind.to_owned()), "{texts:?}");
        for answer in answers {
            node(&mut visual, "Button", answer);
        }
        assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());

        click(&mut visual, "Decline");
        assert_eq!(nodes(&mut visual, "Heading", CALLER).len(), 0);
    }
}

#[gpui_kit::test]
fn a_meeting_that_starts_soon_is_read_and_closed_by_a_press(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = cards(cx);
    let now = Utc::now();
    let standup = CalendarEvent {
        object_id: "standup".into(),
        subject: "Standup".into(),
        start: now + Duration::seconds(60),
        end: now + Duration::seconds(1860),
        online: true,
        join_url: Some(MEETING_LINK.into()),
        ..Default::default()
    };
    change(&mut visual, &app, |state, cx| {
        (state.meeting_toasts).update(&[&standup], &HashSet::new(), now, true);
        state.calendar_events = vec![standup];
        cx.notify();
    });
    node(&mut visual, "Heading", "Standup");
    let texts = read_texts(&mut visual);
    assert!(texts.iter().any(|text| text.contains("1 min")), "{texts:?}");
    for button in ["Snooze", "Join", "Close"] {
        assert!(offers(&node(&mut visual, "Button", button), "Click"));
    }
    let said_after = |visual: &mut VisualTestContext, seconds| -> Vec<String> {
        change(visual, &app, |state, cx| {
            let events = state.calendar_events.clone();
            let events: Vec<_> = events.iter().collect();
            let now = now + Duration::seconds(seconds);
            (state.meeting_toasts).update(&events, &HashSet::new(), now, true);
            cx.notify();
        });
        let texts = read_texts(visual).into_iter();
        texts.filter(|text| text.starts_with("Standup, ")).collect()
    };
    let soon = said_after(&mut visual, 1);
    assert_eq!(soon.len(), 1);
    assert_eq!(said_after(&mut visual, 59), soon);
    let started = said_after(&mut visual, 61);
    assert!(started[0].ends_with("started"), "{started:?}");
    click(&mut visual, "Close");
    app.read_with(&visual, |state, _| assert!(state.meeting_toasts.is_empty()));
}

fn select_chat(visual: &mut VisualTestContext, app: &Entity<AppState>, chat: &str) {
    change(visual, app, |state, cx| {
        state.select(Selection::Chat(chat.into()), cx)
    });
}

/// The header, the card in the messages and the banner each have one.
fn assert_every_join_can_be_pressed(visual: &mut VisualTestContext) {
    let joins = nodes(visual, "Button", "Join");
    assert!(joins.len() > 1, "{joins:?}");
    assert!(joins.iter().all(|join| offers(join, "Click")), "{joins:?}");
}

#[gpui_kit::test]
fn the_people_in_a_running_call_are_read_without_joining(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for width in [1280., 760.] {
        let (mut visual, app) = opened(cx, width);
        select_chat(&mut visual, &app, RUNNING_CALL_CHAT);
        assert_every_join_can_be_pressed(&mut visual);
        click(&mut visual, "View participants");
        node(&mut visual, "Dialog", "In this call");
        node(&mut visual, "Heading", "In this call");
        assert!(read_texts(&mut visual).contains(&"Jonas Ortega".to_owned()));
        app.read_with(&visual, |state, _| assert!(state.prejoin.is_none()));
    }
}

#[gpui_kit::test]
fn the_meeting_of_a_chat_is_found_again_by_a_press(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for width in [1280., 760.] {
        let (mut visual, app) = opened(cx, width);
        select_chat(&mut visual, &app, MEETING_CHAT);
        assert_every_join_can_be_pressed(&mut visual);

        change(&mut visual, &app, |state, cx| {
            let mut call = gallery_call();
            call.conversation_id = Some(MEETING_CHAT.into());
            call.model.kind = CallKind::Meeting;
            call.viewing = false;
            state.call = Some(call);
            cx.notify();
        });
        click(&mut visual, "Back to meeting");
        app.read_with(&visual, |state, _| assert!(state.viewing_call()));
    }
}
