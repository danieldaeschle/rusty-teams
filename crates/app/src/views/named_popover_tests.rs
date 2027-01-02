//! What a screen reader says when a popover opens: its name, as it gets the keyboard.

use calling::{CallHealth, MediaPath, NetworkLevel, SharePicker};
use gpui_kit::{AccessibleAction, Entity, TestAppContext, VisualTestContext, px, size};
use serde_json::Value;

use super::button_speech_tests::mute_controls;
use super::calendar_speech_tests::calendar_page;
use super::chat_list_speech_tests::{change, nodes, press, tree};
use super::dialog_speech_tests::{chat, focused};
use super::message_speech_tests::opened;
use crate::app_state::{AppState, Selection};
use crate::call::ActiveCall;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{call_window_context, collect, gallery_call, mount};

/// Whether the node with the keyboard is the dialog of this name or lies in it.
fn has_keyboard(visual: &mut VisualTestContext, name: &str) -> bool {
    let nodes = tree(visual);
    let shown = visual.update(|window, _| window.debug_a11y_tree_json());
    let shown: Value = serde_json::from_str(&shown.unwrap()).unwrap();
    let is_popover =
        |node: &Value| node["aria"]["role"] == "Dialog" && node["aria"]["label"] == name;
    let popovers = nodes.iter().filter(|(_, node)| is_popover(node));
    let mut inside: Vec<&str> = popovers.map(|(id, _)| id.as_str()).collect();
    while let Some(id) = inside.pop() {
        if shown["gpui_focus"] == id {
            return true;
        }
        let children = nodes[id]["children"].as_array().into_iter().flatten();
        inside.extend(children.filter_map(Value::as_str));
    }
    false
}

/// Opens the popover of each button, which then is the only one with its name, and closes it.
fn every_popover_is_named(visual: &mut VisualTestContext, popovers: &[(&str, &str)]) {
    for (button, name) in popovers {
        press(visual, button, AccessibleAction::Click);
        assert_eq!(nodes(visual, "Dialog", name).len(), 1, "{button}");
        assert!(has_keyboard(visual, name), "{button}: {}", focused(visual));
        assert_eq!(mute_controls(visual), Vec::<Value>::new(), "{button}");
        visual.simulate_keystrokes("escape");
        collect(visual, None);
        assert!(nodes(visual, "Dialog", "").is_empty(), "{button} is closed");
    }
}

#[gpui_kit::test]
fn the_popovers_of_a_chat_have_a_name(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = chat(cx);
    let popovers = [
        ("View and add participants", "View and add participants"),
        ("Name group chat", "Name group chat"),
        ("Emoji, GIFs and Stickers", "Emoji, GIFs and Stickers"),
        ("More apps", "More apps"),
    ];
    every_popover_is_named(&mut visual, &popovers);

    visual.simulate_keystrokes("ctrl-f");
    collect(&mut visual, None);
    every_popover_is_named(&mut visual, &[("Date", "Select a date")]);

    change(&mut visual, &app, |state, cx| {
        state.set_downloads_open(true, cx)
    });
    assert_eq!(nodes(&mut visual, "Dialog", "Downloads").len(), 1);
}

#[gpui_kit::test]
fn the_reactions_of_a_post_have_a_name(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let channel = Selection::Channel("demo-channel-1-1".into());
    let (mut visual, _) = opened(cx, channel, 1280.);
    let reactions = ("Choose an emoji", "Choose an emoji");
    every_popover_is_named(&mut visual, &[reactions]);
}

/// A menu in a popover is a menu only, not a dialog around it.
#[gpui_kit::test]
fn the_menu_of_a_button_is_no_dialog(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = chat(cx);
    press(&mut visual, "Settings and more", AccessibleAction::Click);
    let roles = tree(&mut visual).into_values();
    let roles: Vec<Value> = roles.map(|node| node["aria"]["role"].clone()).collect();
    assert!(roles.contains(&"Menu".into()));
    assert!(!roles.contains(&"Dialog".into()));
}

#[gpui_kit::test]
fn the_date_picker_of_the_calendar_has_a_name(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calendar_page(cx);
    every_popover_is_named(&mut visual, &[("November 1", "Select a date")]);
}

fn open_call_window(
    call: ActiveCall,
    cx: &mut TestAppContext,
) -> (VisualTestContext, Entity<AppState>) {
    let (handle, app) = mount(cx);
    let mut main = VisualTestContext::from_window(handle, cx);
    change(&mut main, &app, |state, cx| {
        state.call = Some(call);
        cx.notify();
    });
    let mut visual = call_window_context(&mut main);
    visual.simulate_resize(size(px(1700.), px(900.)));
    visual.update(|window, _| window.activate_a11y_for_test());
    collect(&mut visual, None);
    (visual, app)
}

#[gpui_kit::test]
fn the_popovers_of_a_call_have_a_name(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut call = gallery_call();
    call.model.health.apply(CallHealth {
        level: NetworkLevel::Good,
        cpu_limited: false,
        sample: Default::default(),
        transport: Default::default(),
        path: MediaPath::Mixer,
    });
    let (mut visual, _app) = open_call_window(call, cx);
    let popovers = [("Reactions", "Reactions"), ("Call health", "Call health")];
    every_popover_is_named(&mut visual, &popovers);
}

/// Another meeting closes the menu without a key or a click in it.
#[gpui_kit::test]
fn the_share_menu_has_the_keyboard_each_time_it_opens(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut call = gallery_call();
    call.model.share_picker = SharePicker::Portal;
    let (mut visual, app) = open_call_window(call, cx);
    for _ in 0..2 {
        press(&mut visual, "Share", AccessibleAction::Click);
        collect(&mut visual, None);
        assert_eq!(focused(&mut visual)["role"], "Menu");
        change(&mut visual, &app, |state, cx| {
            state.set_call_share_menu(false, cx);
        });
    }
}
