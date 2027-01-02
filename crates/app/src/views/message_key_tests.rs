//! The keyboard in the messages of a chat or a channel.

use app_conversation::views::conversation::TIMELINE_TAG;
use app_conversation::views::message_keys::MESSAGE_RING_TAG;
use gpui_kit::{
    Bounds, Entity, Modifiers, MouseButton, Pixels, ScrollDelta, ScrollWheelEvent, TestAppContext,
    VisualTestContext, point, px, size,
};

use super::calls_page_key_tests::{focused_name, tab_to_name};
use super::chat_list_menu_key_tests::{close_menu, menu, menu_of_key, pick};
use super::chat_list_speech_tests::{change, node, nodes, row_with_the_keyboard};
use super::message_speech_tests::opened;
use crate::app_state::{AppState, Selection};
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::collect;

pub(super) const MESSAGES: &str = "Messages";
/// Room for the pinned message above the others.
const PIN_BANNER: f32 = 60.;
pub(super) const RELEASE: &str = "demo-chat-release";
const NO_BANNER: &str = "demo-chat-atlas";
pub(super) const POSTS: &str = "demo-channel-1-1";

pub(super) fn messages_of(
    cx: &mut TestAppContext,
    selection: Selection,
    height: f32,
) -> (VisualTestContext, Entity<AppState>) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut visual, app) = opened(cx, selection, 1280.);
    visual.simulate_resize(size(px(1280.), px(height)));
    collect(&mut visual, None);
    tab_to_name(&mut visual, MESSAGES);
    (visual, app)
}

fn chat(cx: &mut TestAppContext, height: f32) -> (VisualTestContext, Entity<AppState>) {
    messages_of(cx, Selection::Chat(RELEASE.into()), height)
}

/// What is read for the message with the keyboard.
pub(super) fn message(visual: &mut VisualTestContext) -> String {
    row_with_the_keyboard(visual).1
}

/// Some of what a key does happens in the frame after it.
pub(super) fn press(visual: &mut VisualTestContext, key: &str) {
    visual.simulate_keystrokes(key);
    visual.update(|window, cx| window.simulate_next_frame(cx));
}

/// The messages that a key goes through until it has no further effect.
fn messages_until_the_end(visual: &mut VisualTestContext, key: &str) -> Vec<String> {
    let mut messages = vec![message(visual)];
    loop {
        press(visual, key);
        let next = message(visual);
        if messages.last() == Some(&next) {
            return messages;
        }
        assert!(!next.is_empty(), "{messages:?}");
        assert_shown(visual, &next);
        messages.push(next);
        assert!(messages.len() < 200, "{messages:?}");
    }
}

fn assert_shown(visual: &mut VisualTestContext, name: &str) {
    collect(visual, None);
    let ring = visual.debug_bounds(MESSAGE_RING_TAG).expect("a ring");
    let view = visual.debug_bounds(TIMELINE_TAG).unwrap();
    let fits = ring.size.height <= view.size.height - px(PIN_BANNER);
    let starts_in_view = ring.top() >= view.top() - px(1.) && ring.top() < view.bottom();
    let ends_in_view = ring.bottom() <= view.bottom() + px(1.);
    assert!(
        starts_in_view && (ends_in_view || !fits),
        "{name}: {ring:?} in {view:?}"
    );
}

#[gpui_kit::test]
fn the_arrow_keys_go_through_the_messages_of_a_chat(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for height in [3000., 560.] {
        let (mut visual, _) = chat(cx, height);
        let newest = message(&mut visual);
        let up = messages_until_the_end(&mut visual, "up");
        assert!(up.len() > 8, "{up:?}");
        let mut down = messages_until_the_end(&mut visual, "down");
        assert_eq!(down.last(), Some(&newest));
        down.reverse();
        assert_eq!(up, down);
    }
}

#[gpui_kit::test]
fn home_end_and_the_page_keys_take_the_keyboard_along(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = chat(cx, 560.);
    let newest = message(&mut visual);
    let up = messages_until_the_end(&mut visual, "up");
    for (key, name) in [("end", &newest), ("home", up.last().unwrap())] {
        visual.simulate_keystrokes(key);
        assert_eq!(&message(&mut visual), name, "{key}");
        assert_shown(&mut visual, key);
    }
    let before = message(&mut visual);
    press(&mut visual, "pagedown");
    assert_ne!(message(&mut visual), before);
    assert_shown(&mut visual, "pagedown");
}

#[gpui_kit::test]
fn the_menu_of_a_message_gives_the_keyboard_back(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for height in [3000., 560.] {
        let (mut visual, _) = chat(cx, height);
        visual.simulate_keystrokes("up up");
        let chosen = message(&mut visual);
        for key in ["menu", "shift-f10"] {
            let entries = menu_of_key(&mut visual, key);
            assert!(
                entries.contains(&"\"Copy text\"".to_owned()),
                "{key}: {entries:?}"
            );
            close_menu(&mut visual);
            assert_eq!(menu(&mut visual), Vec::<String>::new(), "{key}");
            assert_eq!(message(&mut visual), chosen, "{key}");
        }
    }
}

#[gpui_kit::test]
fn reply_from_the_menu_goes_to_the_message_box(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = chat(cx, 800.);
    visual.simulate_keystrokes("up menu");
    pick(&mut visual, "Reply");
    visual.simulate_input("On it");
    let drafts = node(&mut visual, "MultilineTextInput", "")["value"].clone();
    assert_eq!(drafts, "On it");
}

/// In Teams these keys go into the message, and the menu has keys of its own.
#[gpui_kit::test]
fn enter_and_space_open_no_menu(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    // Enter goes into a message, and the newest one here has nothing to press.
    let standup = Selection::Chat("demo-chat-meeting-standup".into());
    let (mut visual, _) = messages_of(cx, standup, 800.);
    let newest = message(&mut visual);
    let place = ring(&mut visual);
    for key in ["enter", "space"] {
        press(&mut visual, key);
        assert!(menu(&mut visual).is_empty(), "{key}");
        assert_eq!(message(&mut visual), newest, "{key}");
        assert_eq!(ring(&mut visual), place, "{key}");
    }
}

pub(super) fn ring(visual: &mut VisualTestContext) -> Bounds<Pixels> {
    collect(visual, None);
    visual.debug_bounds(MESSAGE_RING_TAG).expect("a ring")
}

pub(super) fn scroll(visual: &mut VisualTestContext, by: f32) {
    let position = visual.debug_bounds(TIMELINE_TAG).unwrap().center();
    visual.simulate_event(ScrollWheelEvent {
        position,
        delta: ScrollDelta::Pixels(point(px(0.), px(by))),
        ..Default::default()
    });
    collect(visual, None);
}

/// Nothing moves when a key starts at a message that is in view already.
#[gpui_kit::test]
fn an_arrow_key_goes_on_with_what_was_scrolled_into_view(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for selection in [
        Selection::Chat(RELEASE.into()),
        Selection::Channel(POSTS.into()),
    ] {
        let (mut visual, _) = messages_of(cx, selection, 900.);
        let first = messages_until_the_end(&mut visual, "up").pop().unwrap();
        scroll(&mut visual, -900.);
        visual.simulate_keystrokes("down");
        let chosen = message(&mut visual);
        assert_ne!(chosen, first);
        let place = ring(&mut visual);
        visual.simulate_keystrokes("down");
        assert_ne!(message(&mut visual), chosen);
        visual.simulate_keystrokes("up");
        assert_eq!(message(&mut visual), chosen);
        assert_eq!(ring(&mut visual), place, "{chosen}");
    }
}

/// A click that moves the messages hits something else than what the pointer is on.
#[gpui_kit::test]
fn a_click_on_a_message_moves_nothing_and_the_keys_go_on_from_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = chat(cx, 560.);
    visual.simulate_keystrokes("up up up up");
    let to_click = message(&mut visual);
    let mut place = ring(&mut visual);
    visual.simulate_keystrokes("down");
    assert_ne!(message(&mut visual), to_click);
    let half = (place.size.height / 2.).round();
    scroll(&mut visual, -f32::from(half));
    place.origin.y -= half;
    visual.simulate_keystrokes("tab");
    let edge = point(place.left() + px(3.), place.bottom() - px(6.));
    visual.simulate_click(edge, Modifiers::default());
    assert_ne!(focused_name(&mut visual), MESSAGES);
    visual.simulate_keystrokes("up");
    assert_eq!(focused_name(&mut visual), MESSAGES);
    assert_eq!(message(&mut visual), to_click);
    assert_eq!(ring(&mut visual), place);
}

/// The user has read to the middle of the message, and the menu opens there.
#[gpui_kit::test]
fn a_message_taller_than_the_view_stays_where_it_was_read_to(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = chat(cx, 400.);
    let room = visual.debug_bounds(TIMELINE_TAG).unwrap().size.height;
    while ring(&mut visual).size.height < room {
        press(&mut visual, "up");
    }
    let height = ring(&mut visual).size.height;
    scroll(&mut visual, -f32::from(height / 2.));
    let place = ring(&mut visual);
    press(&mut visual, "menu");
    assert!(!menu(&mut visual).is_empty());
    press(&mut visual, "escape");
    assert_eq!(ring(&mut visual), place);
}

#[gpui_kit::test]
fn the_page_keys_choose_a_message_that_is_in_view(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for selection in [
        Selection::Chat(RELEASE.into()),
        Selection::Channel(POSTS.into()),
    ] {
        let (mut visual, _) = messages_of(cx, selection, 480.);
        messages_until_the_end(&mut visual, "up");
        for key in ["pagedown", "pagedown", "pageup", "pagedown", "pageup"] {
            let before = message(&mut visual);
            press(&mut visual, key);
            collect(&mut visual, None);
            let name = message(&mut visual);
            assert!(!name.is_empty() && name != before, "{key}: {name}");
            let (ring, view) = (
                ring(&mut visual),
                visual.debug_bounds(TIMELINE_TAG).unwrap(),
            );
            assert!(
                ring.top() < view.bottom() && ring.bottom() > view.top(),
                "{key} {name}: {ring:?} in {view:?}"
            );
        }
    }
}

/// Above the topmost message there can be a line with the day, which is not part of it.
#[gpui_kit::test]
fn up_never_gets_stuck_at_the_edge_of_the_view(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = messages_of(cx, Selection::Chat(NO_BANNER.into()), 3000.);
    let all = messages_until_the_end(&mut visual, "up");
    for height in (300..620).step_by(20) {
        visual.simulate_keystrokes("end");
        visual.simulate_resize(size(px(1280.), px(height as f32)));
        collect(&mut visual, None);
        visual.simulate_keystrokes("end");
        let up = messages_until_the_end(&mut visual, "up");
        assert_eq!(up, all, "{height}");
    }
}

#[gpui_kit::test]
fn the_shortcut_to_the_messages_gives_a_message_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = chat(cx, 800.);
    let newest = message(&mut visual);
    visual.simulate_keystrokes("tab");
    assert_ne!(focused_name(&mut visual), MESSAGES);
    // Ctrl+M is Return in the message box on a Mac.
    let to_the_messages = if cfg!(target_os = "macos") {
        "cmd-p"
    } else {
        "ctrl-m"
    };
    visual.simulate_keystrokes(to_the_messages);
    assert_eq!(message(&mut visual), newest);
}

/// A line about a call has no menu, and none opens later.
#[gpui_kit::test]
fn the_menu_key_on_a_message_without_a_menu_does_nothing(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = messages_of(cx, Selection::Channel(POSTS.into()), 3000.);
    while !message(&mut visual).contains("Meeting ended") {
        visual.simulate_keystrokes("down");
    }
    visual.simulate_keystrokes("menu");
    assert!(menu(&mut visual).is_empty());
    visual.simulate_keystrokes("up");
    assert!(menu(&mut visual).is_empty());
}

#[gpui_kit::test]
fn a_right_click_gives_the_keyboard_back_to_the_message_box(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = chat(cx, 800.);
    change(&mut visual, &app, |state, cx| {
        state.set_actions_on_right_click(true, cx)
    });
    let row = visual.debug_bounds(MESSAGE_RING_TAG).unwrap().center();
    visual.simulate_keystrokes("tab");
    while focused_name(&mut visual).is_empty() {
        visual.simulate_keystrokes("tab");
    }
    let before = focused_name(&mut visual);
    visual.simulate_mouse_down(row, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(row, MouseButton::Right, Modifiers::default());
    assert!(!menu(&mut visual).is_empty());
    close_menu(&mut visual);
    assert_eq!(focused_name(&mut visual), before);
}

/// The posts and replies of a window that is high enough to draw them all.
fn all_messages(cx: &mut TestAppContext, channel: &str) -> Vec<String> {
    let (mut visual, _) = messages_of(cx, Selection::Channel(channel.into()), 6000.);
    let rows = nodes(&mut visual, "ListItem", "");
    let names = rows.iter().filter_map(|row| row["label"].as_str());
    names.map(str::to_owned).collect()
}

#[gpui_kit::test]
fn the_keys_reach_each_reply_of_a_post(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for (channel, post, reply) in [
        (POSTS, "Release build 42 is green", "All green from QA"),
        (
            "demo-channel-1-2",
            "The nightly backup failed",
            "duplicate c",
        ),
    ] {
        let all = all_messages(cx, channel);
        for words in [post, reply] {
            assert!(all.iter().any(|name| name.contains(words)), "{all:?}");
        }
        for height in [3000., 560.] {
            let (mut visual, _) = messages_of(cx, Selection::Channel(channel.into()), height);
            messages_until_the_end(&mut visual, "down");
            let mut up = messages_until_the_end(&mut visual, "up");
            up.reverse();
            assert_eq!(up, all, "{channel} {height}");
            assert_eq!(messages_until_the_end(&mut visual, "down"), all);
            let entries = menu_of_key(&mut visual, "menu");
            assert!(entries.contains(&"\"Copy text\"".to_owned()), "{entries:?}");
        }
    }
}

#[gpui_kit::test]
fn space_picks_the_messages_to_forward(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = chat(cx, 560.);
    let picked = |visual: &mut VisualTestContext| {
        visual.run_until_parked();
        visual.read(|cx| {
            let selection = app.read(cx).forward_selection.clone();
            selection.map_or(0, |selection| selection.len())
        })
    };
    let newest = message(&mut visual);
    visual.simulate_keystrokes("menu");
    while message(&mut visual) != "Forward" {
        visual.simulate_keystrokes("down");
    }
    // The side of the submenu is known once it was drawn.
    for _ in 0..2 {
        if message(&mut visual) == "Forward" {
            visual.simulate_keystrokes("right");
        }
    }
    pick(&mut visual, "Multiple messages");
    assert_eq!(picked(&mut visual), 1);
    assert_eq!(message(&mut visual), newest);
    visual.simulate_keystrokes("up up up up");
    let place = ring(&mut visual);
    press(&mut visual, "space");
    assert_eq!(picked(&mut visual), 2);
    assert_eq!(ring(&mut visual), place);
    visual.simulate_keystrokes("enter");
    assert_eq!(picked(&mut visual), 1);
}
