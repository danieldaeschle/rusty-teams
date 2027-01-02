//! Naming a colleague in the status message.

use gpui_kit::{Entity, TestAppContext, VisualTestContext};

use crate::app_state::AppState;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, mount};

fn typed(cx: &mut TestAppContext, text: &str) -> (VisualTestContext, Entity<AppState>) {
    cx.executor().allow_parking();
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    app.update(&mut visual, |state, cx| state.request_status_message(cx));
    visual.run_until_parked();
    collect(&mut visual, None);
    visual.simulate_input(text);
    visual.run_until_parked();
    collect(&mut visual, None);
    (visual, app)
}

fn press(visual: &mut VisualTestContext, keys: &str) {
    visual.simulate_keystrokes(keys);
    visual.run_until_parked();
    collect(visual, None);
}

fn saved(visual: &mut VisualTestContext, app: &Entity<AppState>) -> (String, Vec<String>) {
    press(visual, "secondary-enter");
    app.read_with(visual, |state, _| {
        let note = state.own_status.note.clone().expect("a status message");
        (
            note.text,
            note.mentions.into_iter().map(|named| named.name).collect(),
        )
    })
}

#[gpui_kit::test]
fn enter_takes_the_suggested_person_into_the_status(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = typed(cx, "Ask @Jo");
    assert!(visual.debug_bounds("status-mention-0").is_some());
    press(&mut visual, "enter");
    assert!(visual.debug_bounds("status-mention-0").is_none());
    let (text, named) = saved(&mut visual, &app);
    assert_eq!(text, "Ask Jonas Ortega");
    assert_eq!(named, ["Jonas Ortega"]);
}

#[gpui_kit::test]
fn the_arrows_choose_another_person_and_escape_keeps_the_dialog(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = typed(cx, "@");
    assert!(visual.debug_bounds("status-mention-1").is_some());
    press(&mut visual, "escape");
    assert!(visual.debug_bounds("status-mention-0").is_none());
    assert!(visual.debug_bounds("status-message-card").is_some());

    press(&mut visual, "backspace");
    visual.simulate_input("@");
    collect(&mut visual, None);
    press(&mut visual, "down");
    press(&mut visual, "tab");
    let (text, named) = saved(&mut visual, &app);
    assert_eq!(named, [text.clone()]);
    let first = crate::demo::mention_candidates("", "", None);
    let teams_core::MentionCandidate::Person(first) = &first[0] else {
        panic!("the first suggestion is a person");
    };
    assert_ne!(text, first.display_name);
}

#[gpui_kit::test]
fn a_name_stays_with_its_place_while_the_text_changes(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = typed(cx, "Jonas Ortega: ask @Jo");
    press(&mut visual, "enter");
    press(&mut visual, "home");
    visual.simulate_input("Hi, ");
    collect(&mut visual, None);
    press(&mut visual, "secondary-enter");
    app.read_with(&visual, |state, _| {
        let note = state.own_status.note.clone().expect("a status message");
        assert_eq!(note.text, "Hi, Jonas Ortega: ask Jonas Ortega");
        let places: Vec<usize> = note.mentions.iter().map(|named| named.at).collect();
        assert_eq!(places, [22]);
    });
}

#[gpui_kit::test]
fn no_name_is_taken_once_the_cursor_left_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = typed(cx, "Ask @Jo");
    press(&mut visual, "home");
    assert!(visual.debug_bounds("status-mention-0").is_none());
    press(&mut visual, "enter");
    let (text, named) = saved(&mut visual, &app);
    assert_eq!(text, "Ask @Jo");
    assert!(named.is_empty());
}
