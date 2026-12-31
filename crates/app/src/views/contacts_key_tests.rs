//! The keyboard in the list of contacts.

use std::sync::Arc;

use chatsvc::outlook_contacts::Contact;
use gpui_kit::{
    Bounds, Entity, MouseButton, Pixels, ScrollDelta, ScrollWheelEvent, TestAppContext,
    VisualTestContext, point, px, size,
};

use super::calls_page_key_tests::{
    focused_name, names, press_key, press_mouse, tab_to, tab_to_name,
};
use super::chat_list_menu_key_tests::{close_menu, menu_of_key, pick};
use super::chat_list_speech_tests::{change, row_with_the_keyboard, rows_until_the_end};
use super::contacts_tests::contacts_page;
use super::contacts_view::{CONTACTS_CURSOR_TAG, CONTACTS_VIEW_TAG};
use super::shortcuts::OpenCallsTab;
use crate::app_state::{AppEvent, AppState};
use crate::demo::MARA_ID;
use crate::i18n::locale_test_lock;

const FORM: &str = "contact-form";
const SEARCH: &str = "Find a contact";
const MANY_CONTACTS: usize = 60;

fn contacts(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (mut visual, app) = contacts_page(cx);
    visual.update(|window, _| window.activate_a11y_for_test());
    change(&mut visual, &app, |_, _| {});
    (visual, app)
}

/// Contacts "Person 00" to "Person 59", who have no account.
fn many_contacts(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (mut visual, app) = contacts(cx);
    let person = |index| Contact {
        id: format!("person-{index}"),
        display_name: format!("Person {index:02}"),
        first_name: format!("Person {index:02}"),
        ..Contact::default()
    };
    change(&mut visual, &app, |state, cx| {
        state.contacts.list = (0..MANY_CONTACTS).map(person).collect();
        cx.emit(AppEvent::Contacts);
    });
    visual.simulate_resize(size(px(1280.), px(420.)));
    visual.run_until_parked();
    tab_to(&mut visual, CONTACTS_CURSOR_TAG);
    (visual, app)
}

fn person(visual: &mut VisualTestContext) -> String {
    let name = row_with_the_keyboard(visual).1;
    name.chars().take("Person 00".len()).collect()
}

fn ring_is_in_view(visual: &mut VisualTestContext) {
    let ring = visual.debug_bounds(CONTACTS_CURSOR_TAG).expect("a ring");
    let page = visual.debug_bounds(CONTACTS_VIEW_TAG).unwrap();
    let sort = visual.debug_bounds("contacts-sort").unwrap();
    let titles = px(32.);
    assert!(
        ring.top() >= sort.bottom() + titles && ring.bottom() <= page.bottom(),
        "{ring:?} {page:?}"
    );
}

fn turn_the_wheel(visual: &mut VisualTestContext, by: f32) {
    let page = visual.debug_bounds(CONTACTS_VIEW_TAG).unwrap();
    visual.simulate_event(ScrollWheelEvent {
        position: page.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(by))),
        ..Default::default()
    });
    visual.run_until_parked();
}

#[gpui_kit::test]
fn the_arrow_keys_go_through_every_contact(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = many_contacts(cx);
    assert_eq!(person(&mut visual), "Person 00");
    let rows = names(&rows_until_the_end(&mut visual, "down"));
    assert_eq!(rows.len(), MANY_CONTACTS);
    assert!(rows.iter().is_sorted(), "{rows:?}");
    ring_is_in_view(&mut visual);
    for (key, name) in [("home", "Person 00"), ("end", "Person 59")] {
        visual.simulate_keystrokes(key);
        assert_eq!(person(&mut visual), name);
        ring_is_in_view(&mut visual);
    }
    turn_the_wheel(&mut visual, 2500.);
    assert_eq!(person(&mut visual), "Person 59");
    visual.simulate_keystrokes("up");
    assert_eq!(person(&mut visual), "Person 58");
    ring_is_in_view(&mut visual);
}

#[gpui_kit::test]
fn the_list_is_one_stop_of_the_tab_key(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = many_contacts(cx);
    let first = row_with_the_keyboard(&mut visual);
    let mut stops = Vec::new();
    loop {
        visual.simulate_keystrokes("tab");
        if row_with_the_keyboard(&mut visual) == first {
            break;
        }
        stops.push(focused_name(&mut visual));
        assert!(stops.len() < 60, "{stops:?}");
    }
    assert!(!stops.contains(&"More options".to_owned()), "{stops:?}");
    assert!(stops.contains(&"Close".to_owned()), "{stops:?}");
}

#[gpui_kit::test]
fn enter_opens_a_contact_and_the_menu_changes_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = many_contacts(cx);
    visual.simulate_keystrokes("down down enter");
    visual.run_until_parked();
    assert!(visual.debug_bounds(FORM).is_some());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(visual.debug_bounds(FORM).is_none());
    assert_eq!(person(&mut visual), "Person 02");
    let entries = menu_of_key(&mut visual, "menu");
    assert!(entries.contains(&"\"Delete\"".to_owned()), "{entries:?}");
    close_menu(&mut visual);
    visual.simulate_keystrokes("shift-f10");
    pick(&mut visual, "Delete");
    tab_to_name(&mut visual, "Delete");
    press_key(&mut visual, "space");
    assert_eq!(person(&mut visual), "Person 03");
}

/// Opens the card of a colleague with Enter.
fn card_of_mara(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (mut visual, app) = contacts(cx);
    app.update(&mut visual, |state, _| {
        let profile = crate::demo_profiles::profile(MARA_ID).map(Arc::new);
        let entry = state.profiles.entry(MARA_ID.to_owned()).or_default();
        (entry.profile, entry.fetching) = (profile, true);
    });
    tab_to(&mut visual, CONTACTS_CURSOR_TAG);
    while !row_with_the_keyboard(&mut visual)
        .1
        .starts_with("Mara Lindqvist")
    {
        visual.simulate_keystrokes("down");
    }
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(visual.debug_bounds(FORM).is_none());
    assert!(visual.debug_bounds("profile-save-contact").is_some());
    (visual, app)
}

#[gpui_kit::test]
fn enter_opens_the_card_of_a_colleague(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = card_of_mara(cx);
    visual.simulate_keystrokes("escape");
    let row = row_with_the_keyboard(&mut visual).1;
    assert!(row.starts_with("Mara Lindqvist"), "{row}");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    press_mouse(&mut visual, "profile-save-contact", MouseButton::Left);
    assert_eq!(focused_name(&mut visual), "First name");
}

#[gpui_kit::test]
fn a_search_and_another_order_start_at_the_first_row(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = many_contacts(cx);
    visual.simulate_keystrokes("end");
    tab_to_name(&mut visual, SEARCH);
    visual.simulate_input("person");
    visual.run_until_parked();
    tab_to(&mut visual, CONTACTS_CURSOR_TAG);
    assert_eq!(person(&mut visual), "Person 00");
    visual.simulate_keystrokes("down down");
    press_mouse(&mut visual, "contacts-sort", MouseButton::Left);
    pick(&mut visual, "Z to A");
    tab_to(&mut visual, CONTACTS_CURSOR_TAG);
    assert_eq!(person(&mut visual), "Person 59");
}

/// The rows of the contacts that a frame draws, by their place in the window.
fn drawn_rows(visual: &mut VisualTestContext) -> Vec<Bounds<Pixels>> {
    let rows = (0..MANY_CONTACTS).filter_map(|index| {
        let tag = format!("contact/Person {index:02}");
        visual.debug_bounds(tag.leak())
    });
    rows.collect()
}

#[gpui_kit::test]
fn a_taller_window_has_no_empty_rows(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = many_contacts(cx);
    visual.simulate_keystrokes("end");
    visual.run_until_parked();
    visual.simulate_resize(size(px(1280.), px(1400.)));
    let first = drawn_rows(&mut visual)[0];
    let sort = visual.debug_bounds("contacts-sort").unwrap();
    assert!(first.top() <= sort.bottom() + px(60.), "{first:?}");
}

#[gpui_kit::test]
fn an_empty_list_gives_the_keyboard_to_the_page(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = card_of_mara(cx);
    change(&mut visual, &app, |state, cx| {
        state.contacts.list.clear();
        cx.emit(AppEvent::Contacts);
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    let page_has_keys = visual.update(|window, cx| window.is_action_available(&OpenCallsTab, cx));
    assert!(page_has_keys, "the shortcuts of the app work");
}

#[gpui_kit::test]
fn a_mouse_button_leaves_the_keyboard_and_marks_the_row(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = many_contacts(cx);
    tab_to_name(&mut visual, SEARCH);
    press_mouse(&mut visual, "contact/Person 03", MouseButton::Middle);
    assert_eq!(focused_name(&mut visual), SEARCH);
    tab_to(&mut visual, CONTACTS_CURSOR_TAG);
    assert_eq!(person(&mut visual), "Person 03");
    press_mouse(&mut visual, "contact/Person 01", MouseButton::Right);
    close_menu(&mut visual);
    assert_eq!(person(&mut visual), "Person 01");
}
