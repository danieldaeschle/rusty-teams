//! Tab reaches the tabs over a conversation and the filters over the chat list.

use app_conversation::views::chat_tab_dialog::TAB_DIALOG_CONFIRM;
use app_ui_kit::channel_tabs::CHAT_SHARED_TAB_TAG;
use gpui_kit::{
    AccessibleAction, Entity, MouseButton, TestAppContext, VisualTestContext, px, size,
};
use state::search_page::SearchTab;

use super::calls_page_key_tests::{focused_name, press_key, press_mouse, tab_to_name};
use super::chat_list_menu_key_tests::{close_menu, menu_of_key, pick};
use super::chat_list_speech_tests::{change, node, nodes, press, row_with_the_keyboard};
use crate::app_state::{AppState, Selection};
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, mount};
use crate::views::shortcuts::{FilterMutedChats, OpenChannelsTab, OpenChatFilter};

const CHAT: &str = "demo-chat-release";
const CHANNEL: &str = "demo-channel-1-1";

fn open(cx: &mut TestAppContext, selection: Selection) -> (VisualTestContext, Entity<AppState>) {
    let (handle, app) = mount(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1700.), px(900.)));
    visual.update(|window, _| window.activate_a11y_for_test());
    change(&mut visual, &app, |state, cx| state.select(selection, cx));
    (visual, app)
}

fn is_on(visual: &mut VisualTestContext, tab: &str) -> bool {
    node(visual, "Tab", tab)["selected"] == true
}

#[gpui_kit::test]
fn the_keyboard_changes_the_tab_of_a_chat_and_a_channel(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = open(cx, Selection::Chat(CHAT.to_owned()));
    for (selection, first) in [
        (Selection::Chat(CHAT.to_owned()), "Chat"),
        (Selection::Channel(CHANNEL.to_owned()), "Posts"),
    ] {
        change(&mut visual, &app, |state, cx| state.select(selection, cx));
        for key in ["enter", "space"] {
            for tab in ["Shared", first] {
                tab_to_name(&mut visual, tab);
                press_key(&mut visual, key);
                collect(&mut visual, None);
                assert_eq!(
                    is_on(&mut visual, "Shared"),
                    tab == "Shared",
                    "{first}, {key}"
                );
                assert_eq!(focused_name(&mut visual), tab);
            }
        }
    }
}

#[gpui_kit::test]
fn the_menu_key_opens_the_menu_of_an_added_tab(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = open(cx, Selection::Chat(CHAT.to_owned()));
    let tabs = |visual: &VisualTestContext| {
        app.read_with(visual, |state, _| {
            let tabs = state.chat_tabs[CHAT].iter();
            tabs.map(|tab| tab.name.clone()).collect::<Vec<_>>()
        })
    };
    let before = tabs(&visual);
    tab_to_name(&mut visual, &before[1]);
    for key in ["menu", "shift-f10"] {
        assert!(!menu_of_key(&mut visual, key).is_empty(), "{key}");
        close_menu(&mut visual);
        assert_eq!(focused_name(&mut visual), before[1]);
    }
    menu_of_key(&mut visual, "menu");
    pick(&mut visual, "Remove");
    press_mouse(&mut visual, TAB_DIALOG_CONFIRM, MouseButton::Left);
    assert!(!tabs(&visual).contains(&before[1]));
}

#[gpui_kit::test]
fn the_keyboard_changes_the_tab_of_the_search_page(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = open(cx, Selection::Chat(CHAT.to_owned()));
    change(&mut visual, &app, |state, cx| {
        state.open_search_page("release", SearchTab::All, cx)
    });
    tab_to_name(&mut visual, "Files");
    press_key(&mut visual, "enter");
    assert_eq!(focused_name(&mut visual), "Files");
    let tab = app.read_with(&visual, |state, _| state.search_page.as_ref().unwrap().tab);
    assert_eq!(tab, SearchTab::Files);
}

fn is_pressed(visual: &mut VisualTestContext, pill: &str) -> bool {
    let pills = nodes(visual, "Button", pill).into_iter();
    let mut states = pills.filter_map(|pill| pill["toggled"].as_str().map(|state| state == "True"));
    states.next().expect("a button that is on or off")
}

#[gpui_kit::test]
fn the_keyboard_filters_the_chat_list(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = open(cx, Selection::Chat(CHAT.to_owned()));
    for (key, pressed, pill_before) in [("enter", true, "Unread"), ("space", false, "Chats")] {
        tab_to_name(&mut visual, "Meeting chats");
        press_key(&mut visual, key);
        assert_eq!(is_pressed(&mut visual, "Meeting chats"), pressed);
        assert_eq!(focused_name(&mut visual), "Meeting chats");
        // "Chats" can't be pressed while only meetings show.
        visual.simulate_keystrokes("shift-tab");
        assert_eq!(focused_name(&mut visual), pill_before);
    }
}

#[gpui_kit::test]
fn the_list_gets_the_keyboard_of_a_filter_that_goes(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = open(cx, Selection::Chat(CHAT.to_owned()));
    for with_a_screen_reader in [false, true] {
        let press_it = |visual: &mut VisualTestContext, name: &str| {
            tab_to_name(visual, name);
            match with_a_screen_reader {
                true => press(visual, name, AccessibleAction::Click),
                false => press_key(visual, "enter"),
            }
            assert!(nodes(visual, "Button", name).is_empty(), "{name}");
            assert!(!row_with_the_keyboard(visual).1.is_empty(), "{name}");
        };
        visual.dispatch_action(FilterMutedChats);
        press_it(&mut visual, "Muted");
        visual.dispatch_action(OpenChatFilter);
        visual.simulate_input("no chat is called this");
        press_it(&mut visual, "Clear filters");
        visual.dispatch_action(OpenChatFilter);
    }
}

#[gpui_kit::test]
fn the_filter_text_gets_the_keyboard_when_no_chat_is_left(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = open(cx, Selection::Channel(CHANNEL.to_owned()));
    visual.dispatch_action(FilterMutedChats);
    visual.dispatch_action(OpenChatFilter);
    visual.simulate_input("no chat is called this");
    let filter_text = focused_name(&mut visual);
    tab_to_name(&mut visual, "Muted");
    press_key(&mut visual, "enter");
    assert!(nodes(&mut visual, "Button", "Muted").is_empty());
    assert_eq!(focused_name(&mut visual), filter_text);
}

/// "Shared" takes the message box away, which had the keyboard.
#[gpui_kit::test]
fn a_click_on_a_tab_keeps_the_keyboard_in_the_chat(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = open(cx, Selection::Chat(CHAT.to_owned()));
    tab_to_name(&mut visual, "Type a message");
    press_mouse(&mut visual, CHAT_SHARED_TAB_TAG, MouseButton::Left);
    assert!(nodes(&mut visual, "MultilineTextInput", "Type a message").is_empty());
    assert_eq!(focused_name(&mut visual), "Shared");
}

#[gpui_kit::test]
fn the_keyboard_filters_the_channel_list(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = open(cx, Selection::Channel(CHANNEL.to_owned()));
    visual.dispatch_action(OpenChannelsTab);
    for pressed in [true, false] {
        tab_to_name(&mut visual, "Unread");
        press_key(&mut visual, "enter");
        assert_eq!(is_pressed(&mut visual, "Unread"), pressed);
    }
}
