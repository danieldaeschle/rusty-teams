//! What the accessibility tree says on the calendar page.

use app_calendar_state::CalendarState;
use chatsvc::CalendarEvent;
use chrono::{Local, NaiveDate, NaiveTime, TimeDelta, TimeZone, Weekday};
use gpui_kit::{AccessibleAction, Context, Entity, Modifiers, TestAppContext, VisualTestContext};
use serde_json::Value;

use super::chat_list_speech_tests::{change, node, nodes, offers, press, spoken_texts, tree};
use super::message_speech_tests::opened;
use crate::app_state::{AppState, Selection};
use crate::call::week_grid::CalendarSpan;
use crate::demo::RELEASE_CHAT;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::collect;
use app_base::regional::{ClockPreference, Region, RegionalPrefs};

pub(super) fn change_calendar(
    visual: &mut VisualTestContext,
    app: &Entity<AppState>,
    change: impl FnOnce(&mut CalendarState, &mut Context<CalendarState>),
) {
    visual.update(|_, cx| app_calendar_state::calendar(app, cx).update(cx, change));
    visual.run_until_parked();
    collect(visual, None);
}

fn november(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, day).unwrap()
}

/// The page with the work week of Monday, November 16, 2026.
pub(super) fn calendar_page(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (mut visual, app) = opened(cx, Selection::Chat(RELEASE_CHAT.into()), 1400.);
    let american = RegionalPrefs {
        region: Some(Region::UnitedStates),
        clock: ClockPreference::Hours12,
        first_day: Some(Weekday::Sun),
    };
    change(&mut visual, &app, |state, cx| {
        state.set_regional_prefs(american, cx)
    });
    visual.simulate_keystrokes("ctrl-4");
    change_calendar(&mut visual, &app, |calendar, cx| {
        calendar.show_calendar_date(november(18), cx)
    });
    (visual, app)
}

fn show(visual: &mut VisualTestContext, app: &Entity<AppState>, span: CalendarSpan) {
    change_calendar(visual, app, |calendar, cx| {
        calendar.set_calendar_span(span, cx)
    });
}

/// A press without a listener of its own would still click there with the mouse.
pub(super) fn click(visual: &mut VisualTestContext, name: &str) {
    let named = tree(visual).into_values().map(|node| node["aria"].clone());
    let named: Vec<Value> = named.filter(|aria| aria["label"] == name).collect();
    assert_eq!(named.len(), 1, "{name}: {named:?}");
    assert!(offers(&named[0], "Click"), "{named:?}");
    press(visual, name, AccessibleAction::Click);
    visual.run_until_parked();
    collect(visual, None);
}

fn is_ticked(visual: &mut VisualTestContext, calendar: &str) -> Value {
    node(visual, "CheckBox", calendar)["toggled"].clone()
}

const FULL_VIEW: &str = "Open meeting details in the full view";
/// The answer on the card of an open meeting.
const OPEN_CARD: &str = "RSVP, Accepted";
/// The name of the meeting on this Monday of November 2026.
fn standup(day: u32) -> String {
    let time = "9:30 AM - 9:45 AM, Mara Lindqvist, Microsoft Teams meeting";
    format!("Team standup, Mon 11/{day}/2026 {time}")
}

#[gpui_kit::test]
fn the_week_reads_its_days_and_meetings(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calendar_page(cx);
    let days = nodes(&mut visual, "Heading", "Monday, November 16, 2026");
    assert_eq!(days.len(), 1);
    assert_eq!(
        nodes(&mut visual, "Group", "Monday, November 16, 2026").len(),
        1
    );
    for meeting in [
        standup(16).as_str(),
        "Customer sync, Mon 11/16/2026 11:30 AM - 12:30 PM, Priya Nair, Microsoft Teams meeting, Tentative",
        "Lena Brandt away, All day, Tue 11/17/2026, Out of office",
        "Jonas Ortega: vacation, All day, Mon 11/16/2026 - Tue 11/17/2026, Team vacation, Free",
    ] {
        assert!(offers(&node(&mut visual, "Button", meeting), "Click"));
    }
}

#[gpui_kit::test]
fn a_press_on_a_meeting_opens_it_in_every_view(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    // The demo has meetings in the first week that is shown.
    for (span, day) in [
        (CalendarSpan::Day, 16),
        (CalendarSpan::Week, 16),
        (CalendarSpan::Month, 2),
        (CalendarSpan::Agenda, 16),
    ] {
        let (mut visual, app) = calendar_page(cx);
        change_calendar(&mut visual, &app, |calendar, cx| {
            calendar.show_calendar_day(november(16), cx);
        });
        show(&mut visual, &app, span);
        assert!(nodes(&mut visual, "Button", OPEN_CARD).is_empty());
        click(&mut visual, &standup(day));
        assert_eq!(nodes(&mut visual, "Button", OPEN_CARD).len(), 1, "{span:?}");
    }
}

#[gpui_kit::test]
fn the_card_of_a_cancelled_event_only_removes_it_and_does_not_ask(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calendar_page(cx);
    let meeting = "Canceled: Vendor check-in, Wed 11/18/2026 11:00 AM - 11:30 AM, Priya Nair, Microsoft Teams meeting, Free";
    click(&mut visual, meeting);
    for hidden in ["Chat", "RSVP"] {
        assert!(nodes(&mut visual, "Button", hidden).is_empty(), "{hidden}");
    }
    let texts = spoken_texts(&mut visual);
    assert!(texts.contains(&"Priya Nair".to_owned()), "{texts:?}");
    assert!(!texts.contains(&"Microsoft Teams meeting".to_owned()));
    click(&mut visual, "Remove event");
    assert!(nodes(&mut visual, "Button", "Remove event").is_empty());
    assert!(nodes(&mut visual, "Button", meeting).is_empty());
}

fn news(visual: &mut VisualTestContext) -> Vec<String> {
    let nodes = tree(visual).into_values().map(|node| node["aria"].clone());
    nodes
        .filter(|aria| aria["live"] == "Polite")
        .filter_map(|aria| aria["value"].as_str().map(str::to_owned))
        .collect()
}

#[gpui_kit::test]
fn the_page_says_its_days_when_they_change(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calendar_page(cx);
    assert_eq!(news(&mut visual), ["November 16-20, 2026"]);
    click(&mut visual, "Go to next week");
    assert_eq!(news(&mut visual), ["November 23-27, 2026"]);

    // The arrows of the small month leave the page where it is.
    click(&mut visual, "Next month");
    let mut said = news(&mut visual);
    said.sort();
    assert_eq!(said, ["December 2026", "November 23-27, 2026"]);
    click(&mut visual, "Go to next week");
    assert_eq!(news(&mut visual).len(), 1);

    show(&mut visual, &app, CalendarSpan::Day);
    click(&mut visual, "Go to next day");
    assert_eq!(news(&mut visual), ["Monday, November 30, 2026"]);
}

#[gpui_kit::test]
fn the_month_opens_a_day_from_its_number_or_the_rest_of_its_meetings(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calendar_page(cx);
    let shown = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| {
            let calendar = app_calendar_state::calendar(&app, cx).read(cx);
            (calendar.calendar_week.span, calendar.calendar_dates()[0])
        })
    };
    show(&mut visual, &app, CalendarSpan::Month);
    let numbers = nodes(&mut visual, "Button", "Tuesday, November 17, 2026");
    assert!(numbers.iter().all(|number| offers(number, "Click")));
    // The other one is in the small month.
    assert_eq!(numbers.len(), 2);
    click(&mut visual, "+2 more, Monday, November 2, 2026");
    assert_eq!(shown(&mut visual), (CalendarSpan::Day, november(2)));

    show(&mut visual, &app, CalendarSpan::Month);
    change_calendar(&mut visual, &app, |calendar, cx| {
        calendar.update_calendar_prefs(|prefs| prefs.pane_hidden = true, cx);
    });
    click(&mut visual, "Tuesday, November 17, 2026");
    assert_eq!(shown(&mut visual), (CalendarSpan::Day, november(17)));
}

#[gpui_kit::test]
fn the_list_of_days_reads_the_days_and_the_empty_ones(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calendar_page(cx);
    show(&mut visual, &app, CalendarSpan::Agenda);
    let monday = "Monday, November 16, 2026";
    assert_eq!(nodes(&mut visual, "Heading", monday).len(), 1);
    assert_eq!(nodes(&mut visual, "Button", &standup(16)).len(), 1);

    let empty = "You don't have any meetings on Sun, 11/15.";
    assert!(spoken_texts(&mut visual).contains(&empty.to_owned()));

    // The title is a month, so the first day tells which week is shown.
    click(&mut visual, "Go to next week");
    assert_eq!(news(&mut visual), ["Sunday, November 22, 2026"]);
}

#[gpui_kit::test]
fn the_list_of_calendars_is_ticked_and_folded_by_a_press(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calendar_page(cx);
    assert_eq!(is_ticked(&mut visual, "Marketing, No access"), "True");
    assert_eq!(is_ticked(&mut visual, "Groups"), "Mixed");
    assert_eq!(is_ticked(&mut visual, "Priya Nair"), "False");
    click(&mut visual, "Priya Nair");
    assert_eq!(is_ticked(&mut visual, "Priya Nair"), "True");
    assert_eq!(nodes(&mut visual, "Heading", "Priya Nair").len(), 6);
    assert_eq!(
        nodes(&mut visual, "Button", "Hide this calendar, Priya Nair").len(),
        1
    );
    let entry = "Priya Nair, Busy, Tue 11/17/2026 10:00 AM - 11:00 AM";
    assert_eq!(nodes(&mut visual, "Button", entry).len(), 1);
    // Without a subject the state stands in its place, and is said once.
    click(&mut visual, "Mara Lindqvist");
    let unsure = "Mara Lindqvist, Tentative, Tue 11/17/2026 1:00 PM - 2:00 PM";
    assert_eq!(nodes(&mut visual, "Button", unsure).len(), 1);

    let arrow = node(&mut visual, "Button", "People's calendars");
    assert!(offers(&arrow, "Collapse"));
    // Windows tells the state itself. There the arrow has the name of the box, and no press by name.
    if cfg!(not(target_os = "windows")) {
        let arrow = "People's calendars, Expanded";
        press(&mut visual, arrow, AccessibleAction::Collapse);
        assert!(nodes(&mut visual, "CheckBox", "Priya Nair").is_empty());
    }
}

#[gpui_kit::test]
fn the_menu_of_a_calendar_opens_without_a_mouse(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calendar_page(cx);
    let menu = "More actions, Priya Nair";
    press(&mut visual, menu, AccessibleAction::Expand);
    assert_eq!(nodes(&mut visual, "MenuItem", "Show this only").len(), 1);
    assert_eq!(is_ticked(&mut visual, "Priya Nair"), "False");
}

/// Meetings that run now side by side, in columns with no room to draw Join. They stay within the
/// day, or each would have a second block.
fn running_side_by_side(count: usize) -> Vec<CalendarEvent> {
    let now = Local::now();
    let midnight = |date: NaiveDate| {
        let midnight = date.and_time(NaiveTime::MIN);
        Local.from_local_datetime(&midnight).earliest()
    };
    let (today, hour) = (now.date_naive(), TimeDelta::hours(1));
    let start = midnight(today).map_or(now - hour, |day| day.max(now - hour));
    let end = midnight(today + TimeDelta::days(1)).map_or(now + hour, |day| day.min(now + hour));
    let meeting = |number| CalendarEvent {
        object_id: format!("huddle-{number}"),
        subject: format!("Huddle {number}"),
        start: start.to_utc(),
        end: end.to_utc(),
        online: true,
        join_url: Some("https://example.com/huddle".into()),
        ..CalendarEvent::default()
    };
    (1..=count).map(meeting).collect()
}

#[gpui_kit::test]
fn a_press_on_join_works_in_a_column_too_narrow_to_draw_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calendar_page(cx);
    change_calendar(&mut visual, &app, |calendar, cx| {
        calendar.set_calendar_span(CalendarSpan::Week, cx);
        calendar.show_calendar_date(Local::now().date_naive(), cx);
        calendar.calendar_week.events = running_side_by_side(8);
    });
    // The link leads nowhere, and only an attempt to join says so.
    let refused =
        |visual: &mut VisualTestContext| visual.update(|_, cx| app.read(cx).notice.is_some());
    assert!(!refused(&mut visual));
    click(&mut visual, "Join, Huddle 8");
    assert!(refused(&mut visual));
}

#[gpui_kit::test]
fn copying_the_join_info_is_confirmed_by_a_notice(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calendar_page(cx);
    click(&mut visual, &standup(16));
    press(&mut visual, "More actions, Join", AccessibleAction::Click);
    press(&mut visual, "Copy join info", AccessibleAction::Click);
    let copied = visual.read_from_clipboard().and_then(|item| item.text());
    assert!(copied.is_some_and(|text| text.contains("https://")));
    let notice = visual.update(|_, cx| app.read(cx).notice.as_ref().map(|one| one.text.clone()));
    assert_eq!(notice.as_deref(), Some("Copied to clipboard"));
}

#[gpui_kit::test]
fn the_organizer_sets_up_rooms_before_the_meeting(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calendar_page(cx);
    let others = nodes(&mut visual, "Button", "Customer sync, ");
    press(
        &mut visual,
        others[0]["label"].as_str().unwrap(),
        AccessibleAction::Click,
    );
    press(&mut visual, FULL_VIEW, AccessibleAction::Click);
    assert!(nodes(&mut visual, "Button", "Breakout rooms").is_empty());
    press(&mut visual, "Close", AccessibleAction::Click);

    let own = nodes(&mut visual, "Button", "Release review, ");
    press(
        &mut visual,
        own[0]["label"].as_str().unwrap(),
        AccessibleAction::Click,
    );
    press(&mut visual, FULL_VIEW, AccessibleAction::Click);
    click(&mut visual, "Breakout rooms");
    // The co-organizer runs the meeting, so three of the four invited people get a room.
    node(
        &mut visual,
        "RadioButton",
        "Automatically assign 1 - 2 people to each room",
    );
    press(
        &mut visual,
        "Manually assign people to rooms",
        AccessibleAction::Click,
    );
    click(&mut visual, "Create rooms");
    node(&mut visual, "Group", "Room 1, People: 0");
    node(&mut visual, "Heading", "Unassigned (3)");
    for call_only in ["Open Rooms", "Close Rooms"] {
        assert!(nodes(&mut visual, "Button", call_only).is_empty());
    }

    click(&mut visual, "Priya Nair, Select a room");
    press(&mut visual, "Room 2", AccessibleAction::Click);
    visual.run_until_parked();
    collect(&mut visual, None);
    node(&mut visual, "Group", "Room 2, People: 1");
    node(&mut visual, "Heading", "Unassigned (2)");

    click(&mut visual, "More, Breakout rooms");
    assert!(nodes(&mut visual, "MenuItem", "Make an announcement").is_empty());
    press(&mut visual, "Rooms settings", AccessibleAction::Click);
    visual.run_until_parked();
    press(
        &mut visual,
        "Assign presenters to manage rooms",
        AccessibleAction::Click,
    );
    // Others in the window have the same name, so this one is pressed by its place.
    let lea = visual.debug_bounds("rooms-manager-8:orgid:demo-lea");
    visual.simulate_click(lea.expect("a presenter").center(), Modifiers::default());
    collect(&mut visual, None);
    click(&mut visual, "Save");
    // A manager gets no room of their own any more.
    node(&mut visual, "Heading", "Unassigned (1)");

    change(&mut visual, &app, |state, cx| {
        let thread = "19:meeting_demoweek1@thread.v2";
        state.demo_live_meetings();
        let meeting = state.live_meetings["demo-chat-meeting-standup"].clone();
        state.live_meetings.insert(thread.into(), meeting);
        cx.notify();
    });
    assert!(nodes(&mut visual, "Heading", "Unassigned").is_empty());
    let started = "If a meeting is in progress or breakout rooms are open, you need to join to view or edit rooms";
    let read = tree(&mut visual).into_values();
    let read: Vec<Value> = read.map(|node| node["aria"]["value"].clone()).collect();
    assert!(read.contains(&started.into()), "{read:?}");
}

#[gpui_kit::test]
fn the_keyboard_stays_in_the_rooms_dialog(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calendar_page(cx);
    let own = nodes(&mut visual, "Button", "Release review, ");
    press(
        &mut visual,
        own[0]["label"].as_str().unwrap(),
        AccessibleAction::Click,
    );
    press(&mut visual, FULL_VIEW, AccessibleAction::Click);
    click(&mut visual, "Breakout rooms");
    click(&mut visual, "Create rooms");
    click(&mut visual, "More, Room 1");
    press(&mut visual, "Rename", AccessibleAction::Click);
    visual.run_until_parked();
    collect(&mut visual, None);
    visual.simulate_input(" B");
    visual.simulate_keystrokes("enter");
    collect(&mut visual, None);
    assert_eq!(nodes(&mut visual, "Group", "Room 1 B, ").len(), 1);
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    collect(&mut visual, None);
    assert!(nodes(&mut visual, "Group", "Room 1 B, ").is_empty());
}
