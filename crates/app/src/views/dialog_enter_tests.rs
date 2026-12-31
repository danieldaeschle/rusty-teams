//! Enter in a dialog: it presses the button that Tab went to, and sends the form elsewhere.

use app_conversation::views::chat_tab_dialog::open_add_tab_dialog;
use app_people::views::channel_admin_dialogs::open_edit_channel_dialog;
use app_people::views::chat_menu::confirm_leave;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::radio::Radio;
use gpui_kit::component::select::{Select, SelectState};
use gpui_kit::{
    App, AppContext as _, Entity, Global, KeyUpEvent, Keystroke, ParentElement as _,
    TestAppContext, VisualTestContext, Window,
};

use super::chat_list_speech_tests::node;
use super::dialog_speech_tests::{chat, focused, show};
use crate::app_state::AppState;
use crate::demo::RELEASE_CHAT;
use crate::i18n::locale_test_lock;

const TAB_NAME: &str = "Plan of the week";

fn add_tab(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let link = "https://example.com/plan";
    open_add_tab_dialog(app.clone(), RELEASE_CHAT.into(), link, window, cx);
}

fn leave(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    confirm_leave(app, RELEASE_CHAT, "Release", 3, window, cx);
}

fn tab_to(visual: &mut VisualTestContext, button: &str) {
    for _ in 0..12 {
        if focused(visual)["label"] == button {
            return;
        }
        visual.simulate_keystrokes("tab");
        visual.run_until_parked();
    }
    panic!("Tab does not reach {button}");
}

/// A focused button is pressed when the key comes up.
fn press(visual: &mut VisualTestContext, key: &str) {
    visual.simulate_keystrokes(key);
    let keystroke = Keystroke::parse(key).unwrap();
    visual.simulate_event(KeyUpEvent { keystroke });
    visual.run_until_parked();
}

fn has_dialog(visual: &mut VisualTestContext) -> bool {
    visual.update(|window, cx| window.has_active_dialog(cx))
}

fn has_tab(visual: &VisualTestContext, app: &Entity<AppState>) -> bool {
    app.read_with(visual, |state, _| {
        state.tab_name_taken(RELEASE_CHAT, TAB_NAME, None)
    })
}

fn is_in_the_chat(visual: &VisualTestContext, app: &Entity<AppState>) -> bool {
    app.read_with(visual, |state, _| {
        let mut chats = state.sidebar.chats.iter();
        chats.any(|chat| chat.id == RELEASE_CHAT)
    })
}

#[gpui_kit::test]
fn on_cancel_it_closes_a_form_without_sending_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for key in ["enter", "space"] {
        let (mut visual, app) = chat(cx);
        show(&mut visual, &app, add_tab);
        visual.simulate_keystrokes("tab");
        visual.simulate_input(TAB_NAME);
        tab_to(&mut visual, "Cancel");
        press(&mut visual, key);
        assert!(!has_tab(&visual, &app), "{key}");
        assert!(!has_dialog(&mut visual), "{key}");
    }
}

#[gpui_kit::test]
fn in_a_field_it_sends_the_form(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = chat(cx);
    show(&mut visual, &app, add_tab);
    visual.simulate_keystrokes("tab");
    visual.simulate_input(TAB_NAME);
    press(&mut visual, "enter");
    assert!(!has_dialog(&mut visual));
    assert!(has_tab(&visual, &app));
}

#[gpui_kit::test]
fn on_a_button_of_a_question_it_answers_the_question(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for (button, stays) in [("Cancel", true), ("Leave", false)] {
        let (mut visual, app) = chat(cx);
        show(&mut visual, &app, leave);
        press(&mut visual, "enter");
        assert!(has_dialog(&mut visual), "no button has the keyboard yet");
        tab_to(&mut visual, button);
        press(&mut visual, "enter");
        assert!(!has_dialog(&mut visual), "{button}");
        assert_eq!(is_in_the_chat(&visual, &app), stays, "{button}");
    }
}

/// Counts how often the dialog of `choices` was confirmed.
#[derive(Default)]
struct Confirmed(usize);

impl Global for Confirmed {}

/// A dialog with a drop-down button, a select and a radio button.
fn choices(_: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    cx.set_global(Confirmed::default());
    let languages = vec!["German", "French"];
    let select = cx.new(|cx| SelectState::new(languages, None, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title("Choices")
            .child(
                Button::new("sort")
                    .label("Sort by")
                    .dropdown_menu(|menu, _, _| menu.item(PopupMenuItem::new("Name"))),
            )
            .child(Select::new(&select).accessibility_label("Language"))
            .child(Radio::new("reason").label("Reason").checked(true))
            .on_ok(|_, _, cx| {
                cx.global_mut::<Confirmed>().0 += 1;
                false
            })
    });
}

#[gpui_kit::test]
fn on_other_controls_it_opens_a_list_or_confirms(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = chat(cx);
    show(&mut visual, &app, choices);
    let confirmed =
        |visual: &mut VisualTestContext| visual.update(|_, cx| cx.global::<Confirmed>().0);
    tab_to(&mut visual, "Sort by");
    press(&mut visual, "enter");
    node(&mut visual, "MenuItem", "Name");
    press(&mut visual, "escape");
    assert_eq!(confirmed(&mut visual), 0);
    tab_to(&mut visual, "Language");
    press(&mut visual, "enter");
    assert_eq!(confirmed(&mut visual), 0);
    press(&mut visual, "down");
    press(&mut visual, "enter");
    assert_eq!(confirmed(&mut visual), 0, "Enter chose a language");
    tab_to(&mut visual, "Reason");
    press(&mut visual, "enter");
    assert_eq!(confirmed(&mut visual), 1);
}

/// The buttons that a question has without a footer of its own.
fn plain_question(_: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    cx.set_global(Confirmed::default());
    window.open_alert_dialog(cx, |alert, _, _| {
        alert.title("Question").on_ok(|_, _, cx| {
            cx.global_mut::<Confirmed>().0 += 1;
            true
        })
    });
}

#[gpui_kit::test]
fn on_the_button_of_a_plain_question_it_confirms_once(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = chat(cx);
    show(&mut visual, &app, plain_question);
    tab_to(&mut visual, "OK");
    press(&mut visual, "enter");
    assert!(!has_dialog(&mut visual));
    assert_eq!(visual.update(|_, cx| cx.global::<Confirmed>().0), 1);
}

fn edit_channel(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let channel = app.read_with(cx, |state, _| {
        let channels = state.sidebar.teams.iter().flat_map(|team| &team.channels);
        let mut ids = channels.map(|channel| channel.id.clone());
        ids.find(|id| state.editable_channel_layout(id).is_some())
    });
    let channel = channel.expect("a channel to edit");
    open_edit_channel_dialog(app.clone(), &channel, window, cx);
}

#[gpui_kit::test]
fn on_a_layout_card_it_chooses_that_layout(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = chat(cx);
    show(&mut visual, &app, edit_channel);
    for layout in ["Threads", "Posts", "Threads"] {
        tab_to(&mut visual, layout);
        press(&mut visual, "enter");
        assert!(has_dialog(&mut visual), "{layout}");
        assert_eq!(node(&mut visual, "RadioButton", layout)["toggled"], "True");
    }
}
