//! "Custom" in the colour menu of a person's calendar.

use app_calendar::views::person_color_dialog::open_custom_color;
use app_calendar_state::{CalendarState, calendar};
use gpui_kit::{AccessibleAction, ClipboardItem, Entity, TestAppContext, VisualTestContext};

use super::calendar_speech_tests::calendar_page;
use super::calls_page_key_tests::press_key;
use super::chat_list_speech_tests::press;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::collect;

const RED: u32 = 0x00ff_0000;
const GREEN: u32 = 0x0000_c853;
const BLUE: u32 = 0x0000_78d4;

/// Opens "Custom" on a colour of the first person, with the keyboard in the hex field.
fn hex_field(visual: &mut VisualTestContext, calendar: &Entity<CalendarState>, color: u32) {
    visual.update(|window, cx| {
        let person = calendar.read(cx).people_calendars.list.people[0].clone();
        open_custom_color(calendar.clone(), &person, color, window, cx);
    });
    collect(visual, None);
    press_key(visual, "tab");
}

fn paste_over(visual: &mut VisualTestContext, text: &str) {
    visual.write_to_clipboard(ClipboardItem::new_string(text.into()));
    press_key(visual, "secondary-a");
    press_key(visual, "secondary-v");
}

fn saved_color(visual: &VisualTestContext, calendar: &Entity<CalendarState>) -> Option<u32> {
    calendar.read_with(visual, |state, _| {
        state.people_calendars.list.people[0].color
    })
}

fn type_over(visual: &mut VisualTestContext, text: &str) {
    press_key(visual, "secondary-a");
    for letter in text.chars() {
        press_key(visual, &letter.to_string());
    }
}

#[gpui_kit::test]
fn a_typed_hex_colour_is_saved(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calendar_page(cx);
    let calendar = visual.update(|_, cx| calendar(&app, cx));
    hex_field(&mut visual, &calendar, RED);
    type_over(&mut visual, "#00c853");
    press_key(&mut visual, "enter");
    assert_eq!(saved_color(&visual, &calendar), Some(GREEN));

    hex_field(&mut visual, &calendar, RED);
    type_over(&mut visual, "0078d4");
    press(&mut visual, "Save", AccessibleAction::Click);
    assert_eq!(saved_color(&visual, &calendar), Some(BLUE));
}

#[gpui_kit::test]
fn a_pasted_hex_colour_is_saved(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calendar_page(cx);
    let calendar = visual.update(|_, cx| calendar(&app, cx));
    // What is pasted one after the other, and the colour that counts in the end.
    let cases: [(&[&str], u32); 6] = [
        (&["#00C853"], GREEN),
        (&["00c853"], GREEN),
        // A double click leaves the old "#" in the field.
        (&["##00C853"], GREEN),
        (&[" #00C853 "], GREEN),
        (&["#00C853", "#0078D4"], BLUE),
        (&["#00C853", "#00C85"], GREEN),
    ];
    for (pasted, expected) in cases {
        hex_field(&mut visual, &calendar, RED);
        for text in pasted {
            paste_over(&mut visual, text);
        }
        press_key(&mut visual, "enter");
        assert_eq!(
            saved_color(&visual, &calendar),
            Some(expected),
            "{pasted:?}"
        );
    }
}

#[gpui_kit::test]
fn the_hex_field_shows_the_exact_colour(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calendar_page(cx);
    let calendar = visual.update(|_, cx| calendar(&app, cx));
    hex_field(&mut visual, &calendar, BLUE);
    press_key(&mut visual, "end");
    // Typing the last digit again counts the whole field.
    press_key(&mut visual, "backspace");
    press_key(&mut visual, "4");
    press_key(&mut visual, "enter");
    assert_eq!(saved_color(&visual, &calendar), Some(BLUE));
}
