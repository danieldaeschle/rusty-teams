//! What the accessibility tree says on the card of a meeting and in its full view.

use app_calendar_state::CalendarState;
use chatsvc::{CalendarEvent, CalendarSource, EventReminder};
use gpui_kit::{AccessibleAction, KeyUpEvent, Keystroke, TestAppContext, VisualTestContext};
use serde_json::Value;

use super::calendar_speech_tests::{calendar_page, change_calendar, click};
use super::chat_list_menu_tests::focus_shell;
use super::chat_list_speech_tests::{node, nodes, offers, press, spoken_texts};
use super::dialog_speech_tests::focused;
use crate::call::week_grid::CalendarSpan;
use crate::i18n::locale_test_lock;
use crate::views::shortcuts::ShowShortcuts;

const SUBJECT: &str = "Q4 all-hands";
const FULL_VIEW: &str = "Open meeting details in the full view";

fn shown_event(calendar: &CalendarState, subject: &str) -> CalendarEvent {
    let mut events = calendar.calendar_week.events.iter();
    events
        .find(|event| event.subject == subject)
        .unwrap()
        .clone()
}

/// The card of the demo meeting that has people and a text, after `change`.
fn card(cx: &mut TestAppContext, change: impl FnOnce(&mut CalendarEvent)) -> VisualTestContext {
    let (mut visual, app) = calendar_page(cx);
    change_calendar(&mut visual, &app, |calendar, cx| {
        calendar.set_calendar_span(CalendarSpan::Week, cx);
        calendar.calendar_to_today(cx);
        let mut event = shown_event(calendar, SUBJECT);
        // A key of its own, so the card doesn't take the details of the demo meeting.
        event.object_id = "meeting-card".into();
        change(&mut event);
        calendar.request_calendar_event_peek(event, cx);
    });
    visual
}

fn full_view(
    cx: &mut TestAppContext,
    change: impl FnOnce(&mut CalendarEvent),
) -> VisualTestContext {
    let mut visual = card(cx, change);
    click(&mut visual, FULL_VIEW);
    visual
}

fn description(dialog: &Value) -> &str {
    dialog["description"].as_str().unwrap()
}

#[gpui_kit::test]
fn the_card_says_the_meeting_when_it_opens(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = card(cx, |event| event.series = true);
    let dialog = node(&mut visual, "Dialog", SUBJECT);
    assert!(description(&dialog).contains(" AM - "), "{dialog:?}");
    let details = "Series, Microsoft Teams meeting, Jonas Ortega, 3 of 5 accepted";
    assert!(description(&dialog).ends_with(details), "{dialog:?}");
    assert_eq!(nodes(&mut visual, "Heading", SUBJECT).len(), 1);
    let texts = spoken_texts(&mut visual);
    for text in ["Microsoft Teams meeting", "Jonas Ortega, 3 of 5 accepted"] {
        assert!(texts.contains(&text.to_owned()), "{texts:?}");
    }
    let entry = "Mara Lindqvist, ";
    let mut visual = card(cx, |event| {
        event.source = CalendarSource::OutlookOther;
        event.calendar_name = Some("Mara Lindqvist".into());
    });
    let dialog = node(&mut visual, "Dialog", SUBJECT);
    assert!(description(&dialog).starts_with(entry), "{dialog:?}");
}

#[gpui_kit::test]
fn the_buttons_say_their_choice(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = full_view(cx, |event| {
        event.reminder = Some(EventReminder::MinutesBefore(15));
        event.categories = vec!["Red".into(), "Travel".into()];
    });
    for button in [
        "RSVP, Accepted",
        "Show as, Busy",
        "Reminder, 15 minutes before",
        "Categorize, Red, Travel",
        "More actions, Join",
    ] {
        assert!(!nodes(&mut visual, "Button", button).is_empty(), "{button}");
    }
}

#[gpui_kit::test]
fn the_full_view_reads_the_text_and_the_people(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = full_view(cx, |_| ());
    assert_eq!(node(&mut visual, "Button", FULL_VIEW)["toggled"], "True");
    for heading in [SUBJECT, "Tracking", "Organizer", "Attendees"] {
        assert_eq!(nodes(&mut visual, "Heading", heading).len(), 1, "{heading}");
    }
    let texts = spoken_texts(&mut visual);
    for text in [
        "Attendees, Jonas Ortega; Dana Demo; Mara Lindqvist; Priya Nair; and 2 more",
        "Q4 all-hands follow-up and the hiring plan.",
        "You responded \"Accept\"",
        "Lena Brandt, Optional",
    ] {
        assert!(texts.contains(&text.to_owned()), "{text}: {texts:?}");
    }
    assert!(!texts.iter().any(|text| text.contains("___")), "{texts:?}");
    assert_eq!(nodes(&mut visual, "Image", "Q4 all-hands banner").len(), 1);
    assert!(offers(&node(&mut visual, "Link", "Click here"), "Click"));

    click(&mut visual, "Close");
    assert!(nodes(&mut visual, "Dialog", SUBJECT).is_empty());
}

#[gpui_kit::test]
fn a_press_folds_the_people_with_one_answer(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = full_view(cx, |_| ());
    let group = node(&mut visual, "Button", "Accepted: 3");
    assert!(offers(&group, "Collapse"));
    let name = group["label"].as_str().unwrap().to_owned();
    press(&mut visual, &name, AccessibleAction::Collapse);
    let texts = spoken_texts(&mut visual);
    assert!(!texts.contains(&"Mara Lindqvist, Required".to_owned()));
    assert!(texts.contains(&"Lea Schneider, Required".to_owned()));
}

#[gpui_kit::test]
fn the_answers_for_a_series_say_what_they_answer(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = card(cx, |event| {
        event.series = true;
        event.series_master_id = Some("master".into());
    });
    press(&mut visual, "RSVP, Accepted", AccessibleAction::Expand);
    // The answer already given is checked, and the whole series has no state.
    for (role, scope) in [
        ("MenuItemCheckBox", "This occurrence"),
        ("MenuItem", "Entire series"),
    ] {
        for answer in ["Accept", "Decline"] {
            let answer = format!("{answer}, {scope}");
            let rows = nodes(&mut visual, role, &answer);
            assert_eq!(rows.len(), 1, "{answer}");
            let given = answer == "Accept, This occurrence";
            assert_eq!(rows[0]["toggled"] == "True", given, "{answer}");
        }
    }
}

#[gpui_kit::test]
fn the_keyboard_stays_on_the_card_when_it_changes_to_the_full_view(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = card(cx, |_| ());
    for wide in [true, false] {
        for _ in 0..30 {
            visual.simulate_keystrokes("tab");
            if focused(&mut visual)["label"] == FULL_VIEW {
                break;
            }
        }
        assert_eq!(focused(&mut visual)["label"], FULL_VIEW);
        visual.simulate_keystrokes("enter");
        let keystroke = Keystroke::parse("enter").unwrap();
        visual.simulate_event(KeyUpEvent { keystroke });
        visual.run_until_parked();
        let headings = nodes(&mut visual, "Heading", "Tracking");
        assert_eq!(headings.len(), usize::from(wide));
    }
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(nodes(&mut visual, "Dialog", SUBJECT).is_empty());
}

#[gpui_kit::test]
fn escape_closes_the_card_after_its_button_went(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = card(cx, |_| ());
    visual.dispatch_action(ShowShortcuts);
    focus_shell(&mut visual);
    assert_ne!(focused(&mut visual)["label"], SUBJECT);
    visual.dispatch_action(ShowShortcuts);
    focus_shell(&mut visual);
    assert_eq!(focused(&mut visual)["label"], SUBJECT);
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(nodes(&mut visual, "Dialog", SUBJECT).is_empty());
}

#[gpui_kit::test]
fn a_picture_says_its_words_and_opens_its_link(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let picture = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNgAAAAAgABSK+kcQAAAABJRU5ErkJggg==";
    let mut visual = full_view(cx, |event| {
        event.body_html = Some(format!(
            "<p>Map</p><a href=\"https://example.com/map\"><img src=\"{picture}\" alt=\"Way to the office\"></a>\
             <p>Logo</p><img src=\"{picture}\"><p>Gone</p><a href=\"https://example.com/gone\"><img src=\"cid:gone\"></a>"
        ));
    });
    for link in ["Way to the office", "Image, example.com"] {
        assert!(offers(&node(&mut visual, "Link", link), "Click"), "{link}");
    }
    assert_eq!(nodes(&mut visual, "Image", "Image").len(), 1);
}

#[gpui_kit::test]
fn the_text_keeps_its_numbers_and_drops_drawn_lines(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = full_view(cx, |event| {
        let steps = "<ol><li>Intro</li><li>Budget</li></ol><p>-::~:~::~:~::-</p>";
        event.body_html = Some(steps.into());
    });
    assert!(spoken_texts(&mut visual).contains(&"1. Intro\n2. Budget".to_owned()));
    let mut visual = full_view(cx, |event| {
        event.body_html = None;
        event.body_preview = Some("9:00 --- Agenda\r\n__________\r\nJoin online".into());
    });
    assert!(spoken_texts(&mut visual).contains(&"9:00 --- Agenda\nJoin online".to_owned()));
}

#[gpui_kit::test]
fn the_rows_of_a_google_event_are_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = full_view(cx, |event| {
        event.source = CalendarSource::Google;
        event.calendar_name = Some("Family".into());
        event.reminders = vec![10, 60];
        event.source_link = Some(("Tickets".into(), "https://example.com/tickets".into()));
        event.body_html = None;
        event.body_preview = Some("Bring the tickets.".into());
    });
    let texts = spoken_texts(&mut visual);
    for text in [
        "Family",
        "Reminder, 10 minutes before",
        "Reminder, 1 hour before",
        "Tickets",
        "Bring the tickets.",
    ] {
        assert!(texts.contains(&text.to_owned()), "{text}: {texts:?}");
    }
    let source = node(&mut visual, "Link", "View source, Tickets");
    assert!(offers(&source, "Click"));
}
