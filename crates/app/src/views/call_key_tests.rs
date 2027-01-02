//! The keyboard in the window of a call.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use app_call::views::call_layouts::HIDDEN_LIST_TAG;
use app_call::views::call_organizer::LOBBY_MUTE_TAG;
use app_call_model::demo::demo_options;
use app_call_model::fullscreen::{CHROME_IDLE, FullscreenState};
use calling::{CallCommand, CallUpdate, RosterEntry};
use gpui_kit::base::GlobalState;
use gpui_kit::component::WindowExt as _;
use gpui_kit::{
    AccessibleAction, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, MouseButton, TestAppContext,
    VisualTestContext, point, px,
};

use super::call_speech_tests::{CallWindow, open_side_panels, organized_meeting};
use super::calls_page_key_tests::{focused_name, press_key, press_mouse, tab_to_name};
use super::chat_list_speech_tests::{node, nodes, offers, press};
use super::shortcuts::ZoomShareIn;
use crate::call::{ActiveCall, OptionsDialog, ZoomStep};
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, gallery_call, sharing_call};

const CALL_MIC_TAG: &str = "shell/islands/main/call-header/controls/mic";

/// The names of the buttons that can be pressed now.
fn buttons(window: &mut CallWindow) -> BTreeSet<String> {
    let nodes = nodes(&mut window.visual, "Button", "").into_iter();
    nodes
        .filter(|button| button["disabled"] != true && offers(button, "Click"))
        .map(|button| button["label"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// What Tab doesn't stop at on its way round the window.
fn skipped_buttons(window: &mut CallWindow) -> Vec<String> {
    let mut left = buttons(window);
    assert!(left.len() > 5, "{left:?}");
    for _ in 0..80 {
        window.visual.simulate_keystrokes("tab");
        left.remove(&focused_name(&mut window.visual));
    }
    left.into_iter().collect()
}

fn in_full_screen(call: &mut ActiveCall) {
    let long_ago = Instant::now() - CHROME_IDLE - Duration::from_secs(5);
    call.fullscreen = Some(FullscreenState::new(long_ago));
}

fn wait_until_idle(window: &mut CallWindow) {
    window.change(|call| {
        let fullscreen = call.fullscreen.as_mut().unwrap();
        fullscreen.active_at = Instant::now() - CHROME_IDLE;
    });
}

fn tab_reaches_every_button(cx: &mut TestAppContext, mut call: ActiveCall) {
    let _english = locale_test_lock();
    call.model.view.hide_me = true;
    let mut window = CallWindow::open(cx, call, 1700.);
    open_side_panels(&mut window);
    for width in [1700., 760.] {
        window.resize(width);
        let skipped = skipped_buttons(&mut window);
        assert_eq!(skipped, Vec::<String>::new(), "{width}");
    }
}

#[gpui_kit::test]
fn tab_reaches_every_button_of_a_meeting_i_organize(cx: &mut TestAppContext) {
    tab_reaches_every_button(cx, organized_meeting());
}

#[gpui_kit::test]
fn tab_reaches_every_button_beside_shared_content(cx: &mut TestAppContext) {
    tab_reaches_every_button(cx, sharing_call());
}

#[gpui_kit::test]
fn tab_reaches_every_button_of_a_gallery(cx: &mut TestAppContext) {
    tab_reaches_every_button(cx, gallery_call());
}

#[gpui_kit::test]
fn enter_presses_a_tool_and_leaves_the_keyboard_on_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, organized_meeting(), 1700.);
    for _ in 0..2 {
        tab_to_name(&mut window.visual, "Mic");
        press_key(&mut window.visual, "enter");
        let sent = window.commands();
        assert!(matches!(&sent[..], [CallCommand::Mute(_)]), "{sent:?}");
        assert_eq!(focused_name(&mut window.visual), "Mic");
    }
    window.change(|call| call.model.audio_off = true);
    assert_eq!(
        focused_name(&mut window.visual),
        "Mic",
        "it says why it is off"
    );
    press_key(&mut window.visual, "enter");
    assert!(window.commands().is_empty());
}

#[gpui_kit::test]
fn a_reaction_is_sent_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, organized_meeting(), 1700.);
    tab_to_name(&mut window.visual, "Reactions");
    press_key(&mut window.visual, "enter");
    tab_to_name(&mut window.visual, "Applause");
    press_key(&mut window.visual, "enter");
    let sent = window.commands();
    assert!(
        matches!(&sent[..], [CallCommand::SendReaction(..)]),
        "{sent:?}"
    );
    assert_eq!(focused_name(&mut window.visual), "Reactions");
}

/// Somebody can type in the chat while they answer a banner with the mouse.
#[gpui_kit::test]
fn a_click_on_a_banner_leaves_the_keyboard_where_it_is(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, organized_meeting(), 1700.);
    tab_to_name(&mut window.visual, "Camera");
    press_mouse(&mut window.visual, LOBBY_MUTE_TAG, MouseButton::Left);
    assert!(nodes(&mut window.visual, "Button", "Mute notifications").is_empty());
    assert_eq!(focused_name(&mut window.visual), "Camera");
}

#[gpui_kit::test]
fn tab_shows_the_toolbar_of_a_full_screen_and_keeps_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut call = gallery_call();
    in_full_screen(&mut call);
    let mut window = CallWindow::open(cx, call, 1700.);
    window.visual.update(|window, _| window.activate_window());
    assert!(nodes(&mut window.visual, "Button", "Mic").is_empty());
    tab_to_name(&mut window.visual, "Mic");

    wait_until_idle(&mut window);
    node(&mut window.visual, "Button", "Mic");
    assert_eq!(focused_name(&mut window.visual), "Mic");

    window.change(|call| call.fullscreen.as_mut().unwrap().active_at = Instant::now());
    window.visual.deactivate_window();
    window.visual.update(|window, _| window.activate_window());
    collect(&mut window.visual, None);
    wait_until_idle(&mut window);
    node(&mut window.visual, "Button", "Mic");

    let on_stage = point(px(800.), px(700.));
    window
        .visual
        .simulate_mouse_move(on_stage, None, Modifiers::default());
    window.visual.run_until_parked();
    wait_until_idle(&mut window);
    assert!(nodes(&mut window.visual, "Button", "Mic").is_empty());

    tab_to_name(&mut window.visual, "Mic");
    press_key(&mut window.visual, "escape");
    node(&mut window.visual, "Button", "Mic");
    let app = window.app.clone();
    let is_full = app.read_with(&window.visual, |state, _| state.call_fullscreen());
    assert!(!is_full);
}

/// Clicked once, a tool keeps the keyboard, which is no reason to keep the toolbar.
#[gpui_kit::test]
fn a_shortcut_after_a_click_does_not_keep_the_toolbar(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut call = gallery_call();
    call.fullscreen = Some(FullscreenState::new(Instant::now()));
    let mut window = CallWindow::open(cx, call, 1700.);
    press_mouse(&mut window.visual, CALL_MIC_TAG, MouseButton::Left);
    assert_eq!(focused_name(&mut window.visual), "Mic");
    let on_stage = point(px(800.), px(700.));
    window
        .visual
        .simulate_mouse_move(on_stage, None, Modifiers::default());
    press_key(&mut window.visual, "ctrl-shift-k");
    wait_until_idle(&mut window);
    assert!(nodes(&mut window.visual, "Button", "Mic").is_empty());
}

/// Ctrl+Space talks while it is held. With Ctrl let go first, the rest is a held Space.
#[gpui_kit::test]
fn the_end_of_push_to_talk_presses_no_button(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, organized_meeting(), 1700.);
    let key = |text: &str| Keystroke::parse(text).unwrap();
    let down = |text: &str, is_held| KeyDownEvent {
        keystroke: key(text),
        is_held,
        prefer_character_input: false,
    };
    for name in ["Mic", "Share", "Leave", "Admit all", "Mute notifications"] {
        tab_to_name(&mut window.visual, name);
        window.commands();
        window.visual.simulate_event(down("ctrl-space", false));
        window.visual.simulate_event(down("space", true));
        let keystroke = key("space");
        window.visual.simulate_event(KeyUpEvent { keystroke });
        assert_eq!(focused_name(&mut window.visual), name);
        let sent = window.commands();
        assert!(sent.is_empty(), "{name}: {sent:?}");
    }
}

#[gpui_kit::test]
fn the_shortcuts_work_after_a_button_that_goes(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, organized_meeting(), 1700.);
    tab_to_name(&mut window.visual, "Mute notifications");
    press_key(&mut window.visual, "enter");
    assert!(nodes(&mut window.visual, "Button", "Mute notifications").is_empty());
    window.commands();
    press_key(&mut window.visual, "ctrl-shift-k");
    let sent = window.commands();
    assert!(matches!(&sent[..], [CallCommand::RaiseHand(_)]), "{sent:?}");
}

/// The buttons below a cover can't be seen, so they must not be pressed.
fn assert_tab_stays_on(window: &mut CallWindow, names: &[&str]) {
    for key in ["tab", "shift-tab"] {
        for _ in 0..4 {
            window.visual.simulate_keystrokes(key);
            let name = focused_name(&mut window.visual);
            assert!(names.contains(&name.as_str()), "{key}: {name}");
        }
    }
}

fn tab_stays_in_the_cover(cx: &mut TestAppContext, appears: fn(&mut ActiveCall), names: &[&str]) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, sharing_call(), 1700.);
    tab_to_name(&mut window.visual, "Leave");
    window.change(appears);
    assert_tab_stays_on(&mut window, names);
}

fn ask_about_the_recording(call: &mut ActiveCall) {
    call.model.consent_required = true;
}

fn fill_the_window(call: &mut ActiveCall) {
    call.stage_fullscreen = true;
}

#[gpui_kit::test]
fn tab_stays_in_the_recording_notice(cx: &mut TestAppContext) {
    tab_stays_in_the_cover(cx, ask_about_the_recording, &["OK"]);
}

#[gpui_kit::test]
fn tab_stays_in_the_question_whether_to_wait_alone(cx: &mut TestAppContext) {
    tab_stays_in_the_cover(cx, |call| call.alone_minutes = Some(3), &["Stay", "Leave"]);
}

#[gpui_kit::test]
fn tab_stays_in_shared_content_that_fills_the_window(cx: &mut TestAppContext) {
    tab_stays_in_the_cover(cx, fill_the_window, &["Shared content"]);
}

/// Each of them has a Tab stop in the list of people.
#[gpui_kit::test]
fn tab_finds_back_to_the_question_in_a_large_meeting(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut call = organized_meeting();
    let guests = (0..150).map(|index| RosterEntry {
        mri: format!("8:orgid:guest-{index}"),
        display_name: format!("Guest {index}"),
        ..Default::default()
    });
    call.model.apply(CallUpdate::Roster(guests.collect()));
    let mut window = CallWindow::open(cx, call, 1700.);
    window.change(ask_about_the_recording);
    assert_tab_stays_on(&mut window, &["OK"]);
}

#[gpui_kit::test]
fn the_keyboard_goes_back_after_a_question(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, sharing_call(), 1700.);
    tab_to_name(&mut window.visual, "Camera");
    window.change(ask_about_the_recording);
    tab_to_name(&mut window.visual, "OK");
    window.change(|call| call.model.consent_required = false);
    assert_eq!(focused_name(&mut window.visual), "Camera");
}

#[gpui_kit::test]
fn a_question_below_shared_content_waits_for_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, sharing_call(), 1700.);
    tab_to_name(&mut window.visual, "Camera");
    window.change(fill_the_window);
    window.change(ask_about_the_recording);
    assert_tab_stays_on(&mut window, &["Shared content"]);

    window.change(|call| call.stage_fullscreen = false);
    assert_tab_stays_on(&mut window, &["OK"]);
    window.change(|call| call.model.consent_required = false);
    assert_eq!(focused_name(&mut window.visual), "Camera");
}

#[gpui_kit::test]
fn tab_stays_in_shared_content_after_its_zoom_is_reset(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, sharing_call(), 1700.);
    window.change(fill_the_window);
    let app = window.app.clone();
    app.update(&mut window.visual, |state, cx| {
        state.zoom_share(ZoomStep::In, cx)
    });
    window.visual.simulate_keystrokes("tab");
    let name = focused_name(&mut window.visual);
    assert!(name.starts_with("Reset zoom"), "{name}");
    press_key(&mut window.visual, "enter");
    assert_tab_stays_on(&mut window, &["Shared content"]);
}

/// A dialog gives the keyboard back to where it was, and that can lie below a question by then.
#[gpui_kit::test]
fn a_question_waits_for_an_open_dialog(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, sharing_call(), 1700.);
    tab_to_name(&mut window.visual, "Camera");
    let visual = &mut window.visual;
    visual.update(|window, cx| window.open_dialog(cx, |dialog, _, _| dialog.title("Rename")));
    window.change(ask_about_the_recording);
    window.visual.simulate_keystrokes("tab");
    assert_ne!(focused_name(&mut window.visual), "OK");

    window.visual.update(|window, cx| window.close_dialog(cx));
    assert_tab_stays_on(&mut window, &["OK"]);
    window.change(|call| call.model.consent_required = false);
    assert_eq!(focused_name(&mut window.visual), "Camera");
}

/// An open menu lies above the question, and Escape closes it only while it has the keyboard.
#[gpui_kit::test]
fn a_question_waits_for_an_open_menu(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, sharing_call(), 1700.);
    tab_to_name(&mut window.visual, "Reactions");
    press_key(&mut window.visual, "enter");
    tab_to_name(&mut window.visual, "Applause");
    window.change(ask_about_the_recording);
    assert_eq!(focused_name(&mut window.visual), "Applause");

    press_key(&mut window.visual, "escape");
    assert!(nodes(&mut window.visual, "Button", "Applause").is_empty());
    assert_tab_stays_on(&mut window, &["OK"]);
    window.change(|call| call.model.consent_required = false);
    assert_eq!(focused_name(&mut window.visual), "Reactions");
}

#[gpui_kit::test]
fn the_keyboard_goes_back_after_a_menu_of_the_meeting_options(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, organized_meeting(), 1700.);
    tab_to_name(&mut window.visual, "Camera");
    window.change(|call| {
        let mut dialog = OptionsDialog::loading();
        dialog.loaded(Ok(demo_options()));
        call.options_dialog = Some(dialog);
    });
    while !focused_name(&mut window.visual).starts_with("Who can bypass the lobby") {
        window.visual.simulate_keystrokes("tab");
    }
    press_key(&mut window.visual, "enter");
    press_key(&mut window.visual, "down");
    press_key(&mut window.visual, "enter");
    let name = focused_name(&mut window.visual);
    assert!(name.starts_with("Who can bypass the lobby"), "{name}");
    window.change(|call| call.options_dialog = None);
    assert_eq!(focused_name(&mut window.visual), "Camera");
}

/// The next question has the keyboard at once, or a screen reader doesn't say it.
#[gpui_kit::test]
fn the_keyboard_goes_from_one_question_to_the_next(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, sharing_call(), 1700.);
    window.change(|call| call.alone_minutes = Some(3));
    window.change(ask_about_the_recording);
    tab_to_name(&mut window.visual, "OK");
    window.change(|call| call.model.consent_required = false);
    let question = focused_name(&mut window.visual);
    assert!(!question.is_empty());
    node(&mut window.visual, "Dialog", &question);
}

/// A menu of the main window has nothing to do with a question in the window of the call.
#[gpui_kit::test]
fn a_question_does_not_wait_for_a_menu_of_another_window(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, sharing_call(), 1700.);
    let _menu = (window.visual).update(|_, cx| GlobalState::register_deferred_popover(cx));
    window.change(ask_about_the_recording);
    assert_tab_stays_on(&mut window, &["OK"]);
}

/// Somebody joins a meeting that is recorded already.
#[gpui_kit::test]
fn a_question_is_there_when_the_window_opens(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut call = sharing_call();
    ask_about_the_recording(&mut call);
    let _menu = cx.update(|cx| {
        GlobalState::init(cx);
        GlobalState::register_deferred_popover(cx)
    });
    let mut window = CallWindow::open(cx, call, 1700.);
    assert_tab_stays_on(&mut window, &["OK"]);
}

/// Goes round with Tab, and the buttons of the people have to be in the visible part of the area.
fn assert_stops_in_view(window: &mut CallWindow, area: &'static str, stops: usize) {
    let mut inside = BTreeSet::new();
    for _ in 0..90 {
        window.visual.simulate_keystrokes("tab");
        window.visual.run_until_parked();
        let area = window.visual.debug_bounds(area).unwrap();
        let stop = window.visual.update(|window, _| window.focused_bounds());
        let name = focused_name(&mut window.visual);
        let Some(stop) = stop.filter(|_| name.contains("Person")) else {
            continue;
        };
        let is_seen = stop.top() >= area.top() && stop.bottom() <= area.bottom();
        assert!(is_seen, "{name}: {stop:?} in {area:?}");
        inside.insert(name);
    }
    assert!(inside.len() >= stops, "{inside:?}");
}

fn with_people(mut call: ActiveCall, people: usize) -> ActiveCall {
    let person = |index| RosterEntry {
        mri: format!("8:orgid:guard-{index}"),
        display_name: format!("Person {index}"),
        ..Default::default()
    };
    let roster = (0..people).map(person).collect();
    call.model.apply(CallUpdate::Roster(roster));
    call
}

#[gpui_kit::test]
fn the_list_of_hidden_people_scrolls_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, with_people(sharing_call(), 70), 1700.);
    let button = node(&mut window.visual, "Button", "Show more people");
    let name = button["label"].as_str().unwrap();
    press(&mut window.visual, name, AccessibleAction::Click);
    assert_stops_in_view(&mut window, HIDDEN_LIST_TAG, 15);
}

#[gpui_kit::test]
fn the_people_of_a_call_scroll_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, with_people(gallery_call(), 40), 1700.);
    window.change(|call| call.people_open = true);
    assert_stops_in_view(&mut window, "shell/islands/main/call-people", 25);
}

/// The button that resets the zoom goes with the press.
#[gpui_kit::test]
fn the_shortcuts_work_after_the_zoom_of_a_popped_out_share_is_reset(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut call = CallWindow::open(cx, sharing_call(), 1700.);
    let app = call.app.clone();
    let windows = |call: &mut CallWindow| call.visual.update(|_, cx| cx.windows());
    let before = windows(&mut call);
    call.change(|call| call.share_stage.popped = true);
    call.visual.run_until_parked();
    let mut after = windows(&mut call).into_iter();
    let pop_out = after.find(|window| !before.contains(window)).unwrap();
    let mut visual = VisualTestContext::from_window(pop_out, &call.visual);
    visual.update(|window, _| {
        window.activate_window();
        window.activate_a11y_for_test();
    });
    collect(&mut visual, None);
    visual.dispatch_action(ZoomShareIn);
    visual.simulate_keystrokes("tab");
    let name = focused_name(&mut visual);
    assert!(name.starts_with("Reset zoom"), "{name}");
    press_key(&mut visual, "enter");

    let is_zoomed = |visual: &VisualTestContext| {
        app.read_with(visual, |state, _| {
            state.call.as_ref().unwrap().share_stage.view.is_zoomed()
        })
    };
    assert!(!is_zoomed(&visual));
    visual.dispatch_action(ZoomShareIn);
    assert!(is_zoomed(&visual));
}
