//! What a screen reader says for the fields of a form: the label that is drawn beside each one.

use std::rc::Rc;

use app_calendar::views::join_dialog::open_join_with_id;
use app_calendar::views::propose_time_dialog::open_propose_time;
use app_conversation::views::reminder_time_dialog::open_reminder_time;
use app_people::views::channel_admin_dialogs::open_edit_channel_dialog;
use app_people::views::new_meeting_dialog::open_new_meeting;
use app_people::views::out_of_office_dialog::open_out_of_office_dialog;
use app_sidebar::views::create_channel_dialog::open_create_channel_dialog;
use app_sidebar::views::create_team_dialog::open_create_team_dialog;
use app_sidebar::views::team_dialogs::open_edit_team_dialog;
use chatsvc::CalendarEvent;
use gpui_kit::{
    AccessibleAction, App, Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext,
    Window,
};
use serde_json::Value;

use super::button_speech_tests::mute_controls;
use super::chat_list_speech_tests::{node, nodes, press};
use super::message_speech_tests::opened;
use crate::app_state::{AppState, Selection};
use crate::demo::RELEASE_CHAT;
use crate::i18n::{locale_test_lock, tr};
use crate::layout_guard::frames::collect;
use crate::views::composer::{COMPOSER_INPUT_TAG, COMPOSER_SEND_TAG};

/// A channel with the Threads layout.
const CHANNEL: &str = "demo-channel-1-2";
const TEAM: &str = "demo-team-1";

const DATES: [(&str, &str); 2] = [("ComboBox", "Start, Date"), ("ComboBox", "End, Date")];
const TIMES: [(&str, &str); 2] = [("TimeInput", "Start, Time"), ("TimeInput", "End, Time")];

type Open = fn(&Entity<AppState>, &mut Window, &mut App);

fn show(cx: &mut TestAppContext, open: Open) -> VisualTestContext {
    let (mut visual, app) = opened(cx, Selection::Chat(RELEASE_CHAT.into()), 1280.);
    visual.update(|window, cx| open(&app, window, cx));
    visual.run_until_parked();
    collect(&mut visual, None);
    visual
}

fn new_meeting(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    open_new_meeting(app.clone(), window, cx);
}

fn propose_time(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    open_propose_time(app.clone(), CalendarEvent::default(), window, cx);
}

fn out_of_office(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    open_out_of_office_dialog(app.clone(), window, cx);
}

fn reminder(_: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    open_reminder_time(None, Rc::new(|_, _, _| {}), window, cx);
}

fn join_with_id(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    open_join_with_id(app.clone(), window, cx);
}

fn create_team(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    open_create_team_dialog(app.clone(), window, cx);
}

fn edit_team(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    open_edit_team_dialog(app.clone(), TEAM, window, cx);
}

fn create_channel(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    open_create_channel_dialog(app.clone(), TEAM, window, cx);
}

fn edit_channel(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    open_edit_channel_dialog(app.clone(), CHANNEL, window, cx);
}

/// Every control says something, and the form has these fields. Combo boxes hold a date.
#[track_caller]
fn assert_fields(visual: &mut VisualTestContext, fields: &[(&str, &str)]) {
    assert_eq!(mute_controls(visual), Vec::<Value>::new());
    for (role, name) in fields {
        let found = nodes(visual, role, name);
        let exact = found.iter().filter(|field| field["label"] == *name);
        assert_eq!(exact.count(), 1, "{role} {name:?}: {found:?}");
    }
}

fn click(visual: &mut VisualTestContext, name: &str) {
    press(visual, name, AccessibleAction::Click);
}

#[gpui_kit::test]
fn the_fields_of_a_new_meeting_say_their_labels(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = show(cx, new_meeting);
    let fields = [
        ("TextInput", "Title"),
        ("Group", "People"),
        ("Group", "Location"),
        ("Button", "Show as, Busy"),
        ("Button", "Reminder, 15 minutes before"),
        ("Button", "Category, No category"),
        ("MultilineTextInput", "Details"),
    ];
    assert_fields(&mut visual, &fields);
    assert_fields(&mut visual, &DATES);
    assert_fields(&mut visual, &TIMES);
    node(&mut visual, "Button", "Sensitivity, ");
    node(&mut visual, "Button", "Time zone");

    click(&mut visual, "Add optional attendee");
    click(&mut visual, "Recurring");
    let added = [
        ("Group", "People"),
        ("Group", "Optional attendees"),
        ("Button", "Repeat every, 1"),
        ("Button", "Repeat every, week"),
        ("ComboBox", "Until"),
    ];
    assert_fields(&mut visual, &added);

    click(&mut visual, "Clear");
    assert_fields(&mut visual, &[("ComboBox", "Until, Choose an end date")]);
}

#[gpui_kit::test]
fn the_options_of_a_new_meeting_say_what_they_are_about(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = show(cx, new_meeting);
    click(&mut visual, "Meeting options");
    let options = ["bypass_lobby", "presenters", "attendee_mic", "chat"];
    for option in options {
        let title = tr(&format!("calls.options.{option}"));
        assert_fields(&mut visual, &[("Button", &format!("{title}, Default"))]);
    }
}

#[gpui_kit::test]
fn a_date_and_a_time_say_their_value_beside_their_name(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = show(cx, new_meeting);
    for (role, name) in [DATES, TIMES].concat() {
        let field = node(&mut visual, role, name);
        assert!(
            field["value"]
                .as_str()
                .is_some_and(|value| !value.is_empty())
        );
    }
}

#[gpui_kit::test]
fn the_layout_of_a_channel_says_which_one_is_chosen(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = show(cx, edit_channel);
    let chosen = |visual: &mut VisualTestContext, name: &str| {
        node(visual, "RadioButton", name)["toggled"].clone()
    };
    assert_eq!(chosen(&mut visual, "Posts"), "False");
    assert_eq!(chosen(&mut visual, "Threads"), "True");
    click(&mut visual, "Posts");
    assert_eq!(chosen(&mut visual, "Posts"), "True");
    assert_eq!(chosen(&mut visual, "Threads"), "False");
    assert_fields(&mut visual, &[("Group", &tr("channel_dialog.layout"))]);
}

#[gpui_kit::test]
fn the_scheduler_names_its_dates_and_times(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = show(cx, new_meeting);
    click(&mut visual, "Scheduler");
    assert_fields(&mut visual, &DATES);
    assert_fields(&mut visual, &TIMES);
}

#[gpui_kit::test]
fn a_whole_day_names_only_its_dates(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = show(cx, new_meeting);
    click(&mut visual, "All day");
    assert_fields(&mut visual, &DATES);
    assert_eq!(nodes(&mut visual, "TimeInput", ""), Vec::<Value>::new());
}

#[gpui_kit::test]
fn the_time_of_a_scheduled_message_has_a_name(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = opened(cx, Selection::Chat(RELEASE_CHAT.into()), 1280.);
    let input = visual.debug_bounds(COMPOSER_INPUT_TAG).expect("a field");
    visual.simulate_click(input.center(), Modifiers::default());
    visual.simulate_input("See you there");
    collect(&mut visual, None);
    let send = visual.debug_bounds(COMPOSER_SEND_TAG).expect("a button");
    visual.simulate_mouse_down(send.center(), MouseButton::Right, Modifiers::default());
    collect(&mut visual, None);
    click(&mut visual, "Schedule send");
    click(&mut visual, &tr("composer.schedule.custom"));
    assert_fields(&mut visual, &[("TimeInput", "Time")]);
}

#[gpui_kit::test]
fn the_fields_of_the_team_and_channel_forms_say_their_labels(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let forms: [(Open, [&str; 2], &str); 3] = [
        (
            create_team,
            ["Team name", "Description (optional)"],
            "What kind of team will this be?",
        ),
        (edit_team, ["Team name", "Description"], "Privacy"),
        (
            create_channel,
            ["Channel name", "Description (optional)"],
            "Choose a channel type",
        ),
    ];
    for (form, [name, description], choice) in forms {
        let mut visual = show(cx, form);
        let fields = [
            ("TextInput", name),
            ("TextInput", description),
            ("Group", choice),
        ];
        assert_fields(&mut visual, &fields);
    }
}

#[gpui_kit::test]
fn the_other_small_forms_say_their_labels(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let forms: [(Open, &[(&str, &str)]); 4] = [
        (
            edit_channel,
            &[("TextInput", "Channel name"), ("TextInput", "Description")],
        ),
        (
            join_with_id,
            &[("TextInput", "Meeting ID"), ("TextInput", "Passcode")],
        ),
        (
            propose_time,
            &[
                ("ComboBox", "Date"),
                ("TimeInput", "Start"),
                ("TimeInput", "End"),
            ],
        ),
        (reminder, &[("ComboBox", "Date"), ("TimeInput", "Time")]),
    ];
    for (form, fields) in forms {
        assert_fields(&mut show(cx, form), fields);
    }
}

#[gpui_kit::test]
fn the_time_period_of_an_out_of_office_message_says_its_labels(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = show(cx, out_of_office);
    click(&mut visual, "Turn on automatic replies");
    click(&mut visual, &tr("out_of_office.time_period"));
    let message = ("MultilineTextInput", "Out of office message");
    assert_fields(&mut visual, &[message]);
    assert_fields(&mut visual, &DATES);
    assert_fields(&mut visual, &TIMES);
}
