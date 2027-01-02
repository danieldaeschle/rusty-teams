//! The keyboard in the files of a chat or channel.

use app_conversation::views::shared_tab::SHARED_CURSOR_TAG;
use app_ui_kit::channel_tabs::CHAT_SHARED_TAB_TAG;
use gpui_kit::{
    AccessibleAction, Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px,
    size,
};
use teams_core::CoreEvent;

use super::calls_page_key_tests::{focused_name, press_key, press_mouse, tab_to_name};
use super::chat_list_menu_key_tests::{close_menu, menu_of_key, pick};
use super::chat_list_speech_tests::{change, node, press, row_with_the_keyboard};
use super::message_speech_tests::opened;
use super::overlay_focus_tests::open_picture;
use crate::app_state::{AppState, Selection};
use crate::backend::BackendEvent;
use crate::demo;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, mount};

const FIRST_FOLDER: &str = "Meeting notes, Folder";

/// The keyboard on the files, which come after this control.
fn files_after(
    cx: &mut TestAppContext,
    selection: Selection,
    control: &str,
) -> (VisualTestContext, Entity<AppState>) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut visual, app) = opened(cx, selection, 1280.);
    press(&mut visual, "Shared", AccessibleAction::Click);
    tab_to_name(&mut visual, control);
    visual.simulate_keystrokes("tab");
    (visual, app)
}

fn chat() -> Selection {
    Selection::Chat("demo-chat-release".into())
}

fn channel() -> Selection {
    Selection::Channel("demo-channel-1-1".into())
}

fn files_of_a_chat(cx: &mut TestAppContext) -> VisualTestContext {
    files_after(cx, chat(), "Upload").0
}

fn files_of_a_channel(cx: &mut TestAppContext) -> VisualTestContext {
    files_after(cx, channel(), "Select all files").0
}

fn file(visual: &mut VisualTestContext) -> String {
    row_with_the_keyboard(visual).1
}

#[gpui_kit::test]
fn the_arrow_keys_go_through_the_files_of_a_chat(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = files_of_a_chat(cx);
    for (keys, name) in [
        ("up", "https://example.com/notes, Jonas Ortega"),
        ("down", "https://example.com/notes, Dana Demo"),
        ("end", "https://example.com/checklist, Mara Lindqvist"),
        ("up up", "Rollout-Plan.pdf, Mara Lindqvist"),
        ("home", "https://example.com/notes, Jonas Ortega"),
    ] {
        visual.simulate_keystrokes(keys);
        assert_eq!(file(&mut visual), name, "{keys}");
    }
}

#[gpui_kit::test]
fn the_menu_key_goes_from_a_file_to_its_message(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = files_of_a_chat(cx);
    visual.simulate_keystrokes("down down");
    let build = file(&mut visual);
    assert!(build.starts_with("https://example.com/build/42"), "{build}");
    menu_of_key(&mut visual, "menu");
    close_menu(&mut visual);
    assert_eq!(file(&mut visual), build);
    menu_of_key(&mut visual, "shift-f10");
    pick(&mut visual, "Go to message");
    assert_eq!(node(&mut visual, "Tab", "Shared")["selected"], false);
}

#[gpui_kit::test]
fn enter_opens_a_folder_and_its_first_file_gets_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = files_of_a_channel(cx);
    assert!(file(&mut visual).starts_with(FIRST_FOLDER));
    visual.simulate_keystrokes("down");
    assert!(file(&mut visual).starts_with("Specs, Folder"));
    press_key(&mut visual, "enter");
    node(&mut visual, "Heading", "Specs");
    let first = file(&mut visual);
    visual.simulate_keystrokes("down up up");
    assert_eq!(file(&mut visual), first);
    tab_to_name(&mut visual, "Platform / General");
    press_key(&mut visual, "enter");
    node(&mut visual, "Heading", "Platform / General");
    assert!(file(&mut visual).starts_with(FIRST_FOLDER));
}

/// Else Tab would stop twice at every file.
#[gpui_kit::test]
fn tab_stops_only_at_the_controls_of_the_file_with_the_cursor(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = files_of_a_channel(cx);
    visual.simulate_keystrokes("down down tab");
    assert_eq!(focused_name(&mut visual), "Postmortem-Draft.docx");
    press_key(&mut visual, "space");
    assert_eq!(
        node(&mut visual, "CheckBox", "Postmortem-Draft.docx")["toggled"],
        "True"
    );
    visual.simulate_keystrokes("tab");
    assert_eq!(
        focused_name(&mut visual),
        "More actions: Postmortem-Draft.docx"
    );
    visual.simulate_keystrokes("tab");
    let next = focused_name(&mut visual);
    assert!(
        !next.contains("More actions: ") && !next.contains(".xlsx"),
        "{next}"
    );
}

#[gpui_kit::test]
fn the_arrow_keys_go_on_from_a_clicked_file(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = files_of_a_channel(cx);
    let first = visual.debug_bounds(SHARED_CURSOR_TAG).expect("a ring");
    let second = first.center() + point(px(0.), first.size.height);
    let mouse = MouseButton::Right;
    visual.simulate_mouse_down(second, mouse, Modifiers::default());
    visual.simulate_mouse_up(second, mouse, Modifiers::default());
    close_menu(&mut visual);
    assert!(file(&mut visual).starts_with("Specs, Folder"));
    visual.simulate_keystrokes("down");
    assert!(file(&mut visual).starts_with("Postmortem-Draft.docx"));
}

const KEYS: [&str; 7] = [
    "end",
    "up up up",
    "home",
    "pagedown",
    "down down down down",
    "pagedown",
    "pageup",
];

#[gpui_kit::test]
fn a_click_below_the_files_takes_the_keyboard_out_of_the_header(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = files_of_a_channel(cx);
    visual.simulate_keystrokes("shift-tab");
    assert_eq!(focused_name(&mut visual), "Select all files");
    visual.simulate_click(point(px(800.), px(2000.)), Modifiers::default());
    assert_ne!(focused_name(&mut visual), "Select all files");
    tab_to_name(&mut visual, "Select all files");
}

/// The field goes, and the keyboard with it.
#[gpui_kit::test]
fn the_file_has_the_keyboard_again_after_it_was_renamed(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = files_of_a_channel(cx);
    for (key, name) in [("escape", "Specs, Folder"), ("enter", "Plans, Folder")] {
        visual.simulate_keystrokes("home down");
        menu_of_key(&mut visual, "menu");
        pick(&mut visual, "Rename");
        visual.simulate_keystrokes("secondary-a");
        visual.simulate_input("Plans");
        visual.simulate_keystrokes(key);
        visual.run_until_parked();
        assert!(file(&mut visual).starts_with(name), "{key}");
    }
}

#[gpui_kit::test]
fn the_file_has_the_keyboard_again_after_a_picture_is_closed(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = files_after(cx, chat(), "Upload");
    visual.simulate_keystrokes("down");
    let chosen = file(&mut visual);
    open_picture(&mut visual, &app);
    visual.run_until_parked();
    collect(&mut visual, None);
    assert_ne!(focused_name(&mut visual), chosen);
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert_eq!(file(&mut visual), chosen);
}

fn receive_many_links(visual: &mut VisualTestContext, app: &Entity<AppState>) {
    let links = |at: u32| store::MessageRecord {
        conversation_id: "demo-chat-release".to_owned(),
        message_id: format!("link-{at}"),
        sender_name: Some("Priya Nair".to_owned()),
        created_at: demo::at(0, 8, at),
        body_html: format!(r#"<p><a href="https://example.com/{at}">Link {at}</a></p>"#),
        links_json: format!(r#"["https://example.com/{at}"]"#),
        attachments_json: "[]".to_owned(),
        reactions_json: "[]".to_owned(),
        mentions_json: "[]".to_owned(),
        ..Default::default()
    };
    change(visual, app, |state, cx| {
        let messages: Vec<_> = (0..60).map(links).collect();
        state.store.upsert_messages(&messages).unwrap();
        let conversation_id = messages[0].conversation_id.clone();
        let changed = CoreEvent::MessagesChanged { conversation_id };
        state.apply(BackendEvent::Core(changed), cx);
    });
}

fn assert_in_view(visual: &mut VisualTestContext, keys: &str) {
    visual.simulate_keystrokes(keys);
    collect(visual, None);
    let ring = visual.debug_bounds(SHARED_CURSOR_TAG).expect("a ring");
    let in_view = ring.top() >= px(150.) && ring.bottom() <= px(400.);
    assert!(in_view, "{keys} {ring:?}");
}

#[gpui_kit::test]
fn the_file_with_the_cursor_scrolls_into_view(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for in_chat in [true, false] {
        let (mut visual, app) = match in_chat {
            true => files_after(cx, chat(), "Upload"),
            false => files_after(cx, channel(), "Select all files"),
        };
        if in_chat {
            receive_many_links(&mut visual, &app);
        }
        visual.simulate_resize(size(px(1280.), px(400.)));
        for keys in KEYS {
            assert_in_view(&mut visual, keys);
        }
    }
}

/// The list draws only the files in the window then.
#[gpui_kit::test]
fn the_file_with_the_cursor_scrolls_into_view_without_a_screen_reader(cx: &mut TestAppContext) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(400.)));
    change(&mut visual, &app, |state, cx| state.select(chat(), cx));
    receive_many_links(&mut visual, &app);
    press_mouse(&mut visual, CHAT_SHARED_TAB_TAG, MouseButton::Left);
    for _ in 0..30 {
        visual.simulate_keystrokes("tab");
        if visual.debug_bounds(SHARED_CURSOR_TAG).is_some() {
            break;
        }
    }
    for keys in KEYS {
        assert_in_view(&mut visual, keys);
    }
}
