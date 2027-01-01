//! Who has the keyboard after a card, a dialog or a picture over the window was closed.

use gpui_kit::{Entity, Modifiers, Pixels, Point, TestAppContext, VisualTestContext, point, px};
use state::image_view_gallery::{GalleryItem, ViewerRequest};
use teams_core::ImageRef;

use super::calls_page_key_tests::{focused_name, tab_to_name};
use super::chat_list_speech_tests::{change, node};
use super::message_speech_tests::opened;
use crate::app_state::{AppState, Selection};
use crate::demo::{self, RELEASE_CHAT};
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::collect;
use crate::views::actions::OpenSwitcher;
use crate::views::shortcuts::{OpenSettings, ShowShortcuts};

const MESSAGE_BOX: &str = "Type a message";
const PROFILE_CARD: &str = "profile-card";

type Open = fn(&mut VisualTestContext, &Entity<AppState>);

pub(super) fn open_picture(visual: &mut VisualTestContext, app: &Entity<AppState>) {
    let item = GalleryItem {
        message_key: "message".into(),
        image: ImageRef {
            id: "picture".into(),
            url: "https://example.com/picture.png".into(),
            width: Some(60),
            height: Some(30),
            alt: None,
        },
        sender_id: None,
        author: "Priya Nair".into(),
        time: "10:00".into(),
        caption: String::new(),
    };
    let request = ViewerRequest {
        conversation_id: RELEASE_CHAT.into(),
        conversation_title: "Release planning".into(),
        items: vec![item],
        index: 0,
        file: None,
    };
    let window = visual.update(|window, _| window.window_handle().window_id());
    change(visual, app, |state, cx| {
        state.request_image_viewer(window, request, cx)
    });
}

fn open_profile(visual: &mut VisualTestContext, app: &Entity<AppState>) {
    change(visual, app, |state, cx| {
        state.open_profile_card(demo::PRIYA_ID, point(px(600.), px(200.)), cx)
    });
}

fn open_forward(visual: &mut VisualTestContext, app: &Entity<AppState>) {
    change(visual, app, |state, cx| {
        state.request_forward(RELEASE_CHAT, "m2a", cx)
    });
}

const OVERLAYS: [(&str, Open); 8] = [
    ("picture", open_picture),
    ("profile card", open_profile),
    ("settings", |visual, _| visual.dispatch_action(OpenSettings)),
    ("shortcuts", |visual, _| {
        visual.dispatch_action(ShowShortcuts)
    }),
    ("search", |visual, _| visual.dispatch_action(OpenSwitcher)),
    ("status message", |visual, app| {
        change(visual, app, |state, cx| state.request_status_message(cx))
    }),
    ("forwarding", open_forward),
    ("settings over a picture", |visual, app| {
        open_picture(visual, app);
        visual.dispatch_action(OpenSettings);
    }),
];

fn message_box(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut visual, app) = opened(cx, Selection::Chat(RELEASE_CHAT.into()), 1280.);
    change(&mut visual, &app, |state, _| {
        for sender in [demo::PRIYA_ID, demo::MARA_ID, demo::JONAS_ID, demo::LEA_ID] {
            // Else the profile loads on a thread of its own.
            let profile = state.profiles.entry(sender.to_owned()).or_default();
            profile.fetching = true;
        }
    });
    tab_to_name(&mut visual, MESSAGE_BOX);
    (visual, app)
}

fn assert_escape_gives_it_back(visual: &mut VisualTestContext, overlay: &str) {
    visual.run_until_parked();
    collect(visual, None);
    assert_ne!(focused_name(visual), MESSAGE_BOX, "{overlay}");
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert_eq!(focused_name(visual), MESSAGE_BOX, "{overlay}");
}

fn click(visual: &mut VisualTestContext, at: Point<Pixels>) {
    visual.simulate_click(at, Modifiers::default());
    visual.run_until_parked();
    collect(visual, None);
}

fn click_on(visual: &mut VisualTestContext, tag: &'static str) {
    let control = visual.debug_bounds(tag).expect(tag);
    click(visual, control.center());
}

/// The "..." button, left of the own picture.
fn open_the_app_menu(visual: &mut VisualTestContext) {
    let own_status = visual.debug_bounds("shell/title-bar/own-status").unwrap();
    click(
        visual,
        point(own_status.left() - px(22.), own_status.center().y),
    );
}

/// Clicks the picture of Lea next to their message.
fn click_a_sender(visual: &mut VisualTestContext) {
    tab_to_name(visual, MESSAGE_BOX);
    let bubble = visual.debug_bounds("message-bubble/10").expect("a message");
    click(visual, bubble.origin + point(px(-28.), px(-14.)));
    assert!(visual.debug_bounds(PROFILE_CARD).is_some());
}

#[gpui_kit::test]
fn the_message_box_has_the_keyboard_again_after_escape(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = message_box(cx);
    for (overlay, open) in OVERLAYS {
        open(&mut visual, &app);
        assert_escape_gives_it_back(&mut visual, overlay);
    }
}

/// The click itself moves the keyboard, before the card opens.
#[gpui_kit::test]
fn the_message_box_has_the_keyboard_again_after_a_click(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = message_box(cx);
    click_on(&mut visual, "shell/title-bar/search");
    assert_escape_gives_it_back(&mut visual, "search");
    click_a_sender(&mut visual);
    assert_escape_gives_it_back(&mut visual, "profile card");
    open_the_app_menu(&mut visual);
    assert_escape_gives_it_back(&mut visual, "menu");
    open_the_app_menu(&mut visual);
    click_on(&mut visual, "popup-menu/item-0");
    node(&mut visual, "Dialog", "Settings");
    assert_escape_gives_it_back(&mut visual, "settings from the menu");
}

/// Typing goes on there after a look at the shortcuts.
#[gpui_kit::test]
fn a_dialog_below_the_shortcuts_has_the_keyboard_again(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = message_box(cx);
    open_forward(&mut visual, &app);
    let field = focused_name(&mut visual);
    visual.dispatch_action(ShowShortcuts);
    visual.run_until_parked();
    assert_ne!(focused_name(&mut visual), field);
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert_eq!(focused_name(&mut visual), field);
    assert_escape_gives_it_back(&mut visual, "forwarding");
}

#[gpui_kit::test]
fn what_a_card_opens_keeps_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = message_box(cx);
    click_a_sender(&mut visual);
    click_on(&mut visual, "profile-chat");
    let chat = app.read_with(&visual, |state, _| state.selection.clone());
    assert_ne!(chat, Some(Selection::Chat(RELEASE_CHAT.into())));
    assert_eq!(focused_name(&mut visual), MESSAGE_BOX, "of the new chat");

    change(&mut visual, &app, |state, cx| {
        state.select(Selection::Chat(RELEASE_CHAT.into()), cx)
    });
    click_a_sender(&mut visual);
    click_on(&mut visual, "profile-schedule-meeting");
    assert!(visual.debug_bounds(PROFILE_CARD).is_none());
    assert_eq!(focused_name(&mut visual), "Title");
}
