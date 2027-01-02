//! Sliders with the keyboard and a screen reader: the colour of a calendar, the ends of a video
//! clip and the volume of a call.

use std::time::Duration;

use app_calendar::views::person_color_dialog::open_custom_color;
use app_calendar_state::calendar;
use chatsvc::outlook_people_calendars::PersonCalendar;
use gpui_kit::accesskit::ActionData;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::slider::{Slider, SliderState};
use gpui_kit::{
    AccessibleAction, AppContext as _, Context, Entity, IntoElement, Modifiers, MouseButton,
    ParentElement as _, Render, Styled as _, TestAppContext, VisualTestContext, Window, div, point,
    px, set_mirrored_on_this_thread,
};

use super::agent_cards_speech_tests::live_texts;
use super::calendar_speech_tests::calendar_page;
use super::call_speaker::SPEAKER_PERCENT_TAG;
use super::calls_page_key_tests::{focused_name, press_key, tab_to_name};
use super::chat_list_speech_tests::{change, node, nodes, offers, press};
use super::composer::plus_menu::{COMPOSER_PLUS_TAG, PlusAction};
use super::message_inside_tests::take_lost_keyboard_as_the_main_window;
use super::message_speech_tests::opened;
use crate::app_state::{AppState, Selection};
use crate::call::SpeakerLevel;
use crate::demo::RELEASE_CHAT;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{call_window_context, collect, gallery_call, mount};

const RED: u32 = 0x00ff_0000;
const CLIP_START: &str = "Start of the clip";
const CLIP_END: &str = "End of the clip";

fn value(visual: &mut VisualTestContext, slider: &str) -> f64 {
    visual.run_until_parked();
    collect(visual, None);
    let slider = node(visual, "Slider", slider);
    slider["numeric_value"].as_f64().unwrap()
}

fn value_after(visual: &mut VisualTestContext, slider: &str, key: &str) -> f64 {
    press_key(visual, key);
    value(visual, slider)
}

/// "Custom" in the colour menu of Priya's calendar.
fn custom_color(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (mut visual, app) = calendar_page(cx);
    visual.update(|window, cx| {
        cx.set_reduce_motion(true);
        let priya = PersonCalendar {
            id: "priya".into(),
            name: "Priya Nair".into(),
            email: "priya@contoso.com".into(),
            color: Some(RED),
            selected: true,
            group: String::new(),
            order: String::new(),
        };
        let state = calendar(&app, cx);
        open_custom_color(state, &priya, RED, window, cx);
    });
    visual.run_until_parked();
    collect(&mut visual, None);
    (visual, app)
}

#[gpui_kit::test]
fn a_colour_is_mixed_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = custom_color(cx);
    tab_to_name(&mut visual, "Hex value");
    for slider in ["Hue", "Saturation", "Brightness"] {
        press_key(&mut visual, "tab");
        assert_eq!(focused_name(&mut visual), slider);
    }
    let brightness = "Brightness";
    assert_eq!(value(&mut visual, brightness), 0.5);
    for (key, place) in [
        ("right", 0.51),
        ("up", 0.52),
        ("left", 0.51),
        ("down", 0.5),
        ("pageup", 0.6),
        ("pagedown", 0.5),
        ("end", 1.),
        ("right", 1.),
        ("home", 0.),
        ("left", 0.),
        ("ctrl-right", 0.),
    ] {
        assert_eq!(value_after(&mut visual, brightness, key), place, "{key}");
    }
    assert_eq!(focused_name(&mut visual), brightness);
    visual.update(|window, cx| assert!(window.has_active_dialog(cx)));
}

#[gpui_kit::test]
fn a_screen_reader_moves_a_slider(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = custom_color(cx);
    let saturation = "Saturation";
    press(&mut visual, saturation, AccessibleAction::Decrement);
    assert_eq!(value(&mut visual, saturation), 0.99);
    press(&mut visual, saturation, AccessibleAction::Increment);
    assert_eq!(value(&mut visual, saturation), 1.);
    let slider = node(&mut visual, "Slider", saturation);
    assert!(offers(&slider, "SetValue"), "{slider}");
    assert!(!offers(&slider, "Click"), "{slider}");
    for (asked, place) in [(0.254, 0.25), (7., 1.), (-1., 0.)] {
        set_value(&mut visual, saturation, asked);
        assert_eq!(value(&mut visual, saturation), place, "{asked}");
    }
}

/// Windows and Linux ask for a value.
fn set_value(visual: &mut VisualTestContext, slider: &str, value: f64) {
    let value = Some(ActionData::NumericValue(value));
    visual.update(|window, cx| {
        let action = AccessibleAction::SetValue;
        window.request_a11y_action_with_for_test(slider, action, value, cx);
    });
}

#[gpui_kit::test]
fn the_side_keys_follow_an_interface_read_from_the_right(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = custom_color(cx);
    tab_to_name(&mut visual, "Brightness");
    set_mirrored_on_this_thread(Some(true));
    let left = value_after(&mut visual, "Brightness", "left");
    let up = value_after(&mut visual, "Brightness", "up");
    set_mirrored_on_this_thread(None);
    assert_eq!((left, up), (0.51, 0.52));
}

#[gpui_kit::test]
fn the_keyboard_goes_on_from_a_click_on_a_slider(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = custom_color(cx);
    let dialog = visual.debug_bounds("person-color").unwrap();
    // On the track of the lowest slider, near its right end.
    let place = point(dialog.right() - px(20.), dialog.bottom() - px(12.));
    visual.simulate_click(place, Modifiers::default());
    let clicked = value(&mut visual, "Brightness");
    assert!(clicked > 0.8, "{clicked}");
    assert_eq!(focused_name(&mut visual), "Brightness");
    let next = value_after(&mut visual, "Brightness", "left");
    assert!((clicked - next - 0.01).abs() < 0.0001, "{clicked} {next}");
    press_key(&mut visual, "shift-tab");
    assert_eq!(focused_name(&mut visual), "Saturation");
    visual.simulate_mouse_down(place, MouseButton::Left, Modifiers::default());
    collect(&mut visual, None);
    assert_eq!(focused_name(&mut visual), "Brightness", "on its thumb");
    visual.simulate_mouse_up(place, MouseButton::Left, Modifiers::default());
}

/// Lets a recording of the demo go on, which takes real time.
fn wait(visual: &mut VisualTestContext, time: u64) {
    std::thread::sleep(Duration::from_millis(time));
    visual.executor().advance_clock(Duration::from_millis(150));
    visual.run_until_parked();
    collect(visual, None);
}

fn record_a_clip(visual: &mut VisualTestContext) {
    for tag in [COMPOSER_PLUS_TAG, PlusAction::RecordClip.tag()] {
        collect(visual, Some(tag));
        let entry = visual.debug_bounds(tag).expect("menu entry");
        visual.simulate_click(entry.center(), Modifiers::default());
    }
    wait(visual, 400);
    press_when_it_can(visual, "Start recording");
    wait(visual, 1500);
    press_when_it_can(visual, "Stop recording");
    wait_for(visual, "Slider", CLIP_START);
}

fn press_when_it_can(visual: &mut VisualTestContext, button: &str) {
    wait_for(visual, "Button", button);
    press(visual, button, AccessibleAction::Click);
}

fn wait_for(visual: &mut VisualTestContext, role: &str, name: &str) {
    for _ in 0..50 {
        let found = nodes(visual, role, name);
        if found.iter().any(|node| node["disabled"] != true) {
            return;
        }
        wait(visual, 100);
    }
    panic!("no {name}");
}

fn clip_to_trim(cx: &mut TestAppContext) -> VisualTestContext {
    cx.executor().allow_parking();
    let (mut visual, _) = opened(cx, Selection::Chat(RELEASE_CHAT.into()), 1280.);
    visual.update(|_, cx| cx.set_reduce_motion(true));
    take_lost_keyboard_as_the_main_window(&mut visual);
    record_a_clip(&mut visual);
    visual
}

#[gpui_kit::test]
fn a_clip_is_trimmed_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut visual = clip_to_trim(cx);
    let length = value(&mut visual, CLIP_END);
    assert!(length > 1., "{length}");

    tab_to_name(&mut visual, CLIP_START);
    assert_eq!(value_after(&mut visual, CLIP_START, "right"), 0.1);
    assert_eq!(value(&mut visual, CLIP_END), length);
    assert_eq!(value_after(&mut visual, CLIP_START, "left"), 0.);
    press_key(&mut visual, "tab");
    assert_eq!(focused_name(&mut visual), CLIP_END);
    let shorter = value_after(&mut visual, CLIP_END, "left");
    assert!(
        (length - 0.16..length).contains(&shorter),
        "{shorter} of {length}"
    );
    assert_eq!(value_after(&mut visual, CLIP_END, "end"), length);
    press_key(&mut visual, "left");
    press_key(&mut visual, "shift-tab");
    let start = value_after(&mut visual, CLIP_START, "end");
    assert_eq!(start, shorter, "the start stays before the end");

    press(&mut visual, CLIP_START, AccessibleAction::Decrement);
    let earlier = value(&mut visual, CLIP_START);
    assert!(earlier < start, "{earlier}");
    set_value(&mut visual, CLIP_START, 0.5);
    assert_eq!(value(&mut visual, CLIP_START), 0.5);
    assert_eq!(value(&mut visual, CLIP_END), shorter);

    // The slider goes away with the keyboard on it.
    press(&mut visual, "Retake", AccessibleAction::Click);
    visual.run_until_parked();
    collect(&mut visual, None);
    assert!(nodes(&mut visual, "Slider", CLIP_START).is_empty());
    visual.update(|window, cx| assert!(window.has_active_dialog(cx)));
    press_key(&mut visual, "escape");
    visual.update(|window, cx| assert!(!window.has_active_dialog(cx)));
}

struct SliderThatIsOff(Entity<SliderState>);

impl Render for SliderThatIsOff {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(
            Slider::new(&self.0)
                .accessibility_label("Off")
                .disabled(true),
        )
    }
}

#[gpui_kit::test]
fn a_slider_that_is_off_stays_where_it_is(cx: &mut TestAppContext) {
    let (_, _) = mount(cx);
    let state = cx.new(|_| SliderState::new().default_value(40.));
    let shown = state.clone();
    let window = cx.add_window(|_, _| SliderThatIsOff(shown));
    let mut visual = VisualTestContext::from_window(window.into(), cx);
    visual.update(|window, _| window.activate_a11y_for_test());
    collect(&mut visual, None);
    let slider = node(&mut visual, "Slider", "Off");
    assert_eq!(slider["disabled"], true, "{slider}");
    assert!(!offers(&slider, "Increment") && !offers(&slider, "Focus"));
    press(&mut visual, "Off", AccessibleAction::Increment);
    press_key(&mut visual, "tab");
    assert_eq!(value_after(&mut visual, "Off", "right"), 40.);
}

/// The menu beside the microphone of a call, which has the volume too.
fn call_menu(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (handle, app) = mount(cx);
    let mut main = VisualTestContext::from_window(handle, cx);
    change(&mut main, &app, |state, cx| {
        state.call = Some(gallery_call());
        cx.notify();
    });
    let mut visual = call_window_context(&mut main);
    visual.update(|window, _| window.activate_a11y_for_test());
    collect(&mut visual, None);
    press(&mut visual, "More, Mic", AccessibleAction::Expand);
    collect(&mut visual, None);
    (visual, app)
}

fn volume(visual: &VisualTestContext, app: &Entity<AppState>) -> SpeakerLevel {
    app.read_with(visual, |state, _| state.call_speaker())
}

#[gpui_kit::test]
fn the_volume_of_a_call_is_set_in_its_menu(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = call_menu(cx);
    let row = "Mute speaker";
    for _ in 0..10 {
        if node(&mut visual, "MenuItemCheckBox", row)["selected"] == true {
            break;
        }
        press_key(&mut visual, "down");
        collect(&mut visual, None);
    }
    press_key(&mut visual, "enter");
    assert_eq!(volume(&visual, &app).heard(), 0);
    for (key, heard) in [("right", 100), ("left", 95), ("left", 90), ("right", 95)] {
        press_key(&mut visual, key);
        assert_eq!(volume(&visual, &app).heard(), heard, "{key}");
    }
    collect(&mut visual, None);
    assert!(visual.debug_bounds(SPEAKER_PERCENT_TAG).is_some());
    assert!(live_texts(&mut visual).any(|words| words == "95 %"));
    visual.executor().advance_clock(Duration::from_secs(2));
    assert_eq!(value(&mut visual, "Speaker"), 95.);
    assert!(visual.debug_bounds(SPEAKER_PERCENT_TAG).is_none());

    press(&mut visual, row, AccessibleAction::Click);
    assert_eq!(volume(&visual, &app).heard(), 0);
    press_key(&mut visual, "left");
    assert_eq!(volume(&visual, &app).heard(), 90, "it is heard again");
    assert!(!nodes(&mut visual, "MenuItemCheckBox", row).is_empty());
}
