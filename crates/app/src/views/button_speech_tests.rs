//! What the accessibility tree of the whole shell says about its buttons.

use std::sync::Arc;

use gpui_kit::{
    AccessibleAction, KeyUpEvent, Keystroke, Modifiers, TestAppContext, VisualTestContext, point,
    px,
};
use serde_json::Value;
use state::manage_team_settings::JoinCodeLoad;
use state::manage_team_tags::TeamPageTab;
use state::notice::short_error;

use super::chat_list_speech_tests::{change, node, nodes, offers, press, spoken_texts, tree};
use super::message_speech_tests::opened;
use crate::app_state::Selection;
use crate::demo;
use crate::demo_profiles;
use crate::i18n::locale_test_lock;

const CHAT: &str = "demo-chat-release";

fn chat() -> Selection {
    Selection::Chat(CHAT.into())
}

/// The buttons, fields, menu entries and popups that say nothing, or can neither be pressed nor say that they are off.
pub(super) fn mute_controls(visual: &mut VisualTestContext) -> Vec<Value> {
    let is_pressed = |role: &str| {
        role.starts_with("MenuItem")
            || ["Button", "Switch", "CheckBox", "RadioButton"].contains(&role)
    };
    let needs_name = |role: &str| {
        role.ends_with("Input") || ["ComboBox", "Dialog", "AlertDialog"].contains(&role)
    };
    let is_mute = |aria: &&Value| {
        let role = aria["role"].as_str().unwrap_or_default();
        let named = aria["label"].as_str().is_some_and(|name| !name.is_empty());
        let is_chosen = role == "RadioButton" && aria["toggled"] == "True";
        let usable = offers(aria, "Click") || aria["disabled"] == true || is_chosen;
        (is_pressed(role) && !(named && usable)) || (needs_name(role) && !named)
    };
    let nodes = tree(visual);
    let controls = nodes.values().map(|node| &node["aria"]);
    controls.filter(is_mute).cloned().collect()
}

fn click(visual: &mut VisualTestContext, name: &str) {
    press(visual, name, AccessibleAction::Click);
}

#[gpui_kit::test]
fn every_button_beside_the_messages_has_a_name(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for selection in [chat(), Selection::Channel("demo-channel-1-1".into())] {
        for width in [1280., 700.] {
            let (mut visual, _) = opened(cx, selection.clone(), width);
            assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
        }
    }
}

#[gpui_kit::test]
fn a_menu_opens_and_closes_at_the_request_of_a_screen_reader(cx: &mut TestAppContext) {
    use AccessibleAction::{Click, Collapse, Expand};
    let _english = locale_test_lock();
    let (mut visual, _) = opened(cx, chat(), 1280.);
    let entries = |visual: &mut VisualTestContext| nodes(visual, "MenuItem", "").len();
    // Windows asks for the first pair, macOS and Linux for the second.
    for (open, close) in [(Expand, Collapse), (Click, Click)] {
        for button in ["More chat options", "New items"] {
            assert_eq!(node(&mut visual, "Button", button)["expanded"], false);
            press(&mut visual, button, open);
            assert_eq!(node(&mut visual, "Button", button)["expanded"], true);
            assert!(entries(&mut visual) > 1, "{button}");
            press(&mut visual, button, close);
            assert_eq!(entries(&mut visual), 0, "{button}");
        }
    }
    // Like a click, a request for the second menu closes the first one.
    press(&mut visual, "More chat options", Expand);
    press(&mut visual, "New items", Expand);
    assert_eq!(
        node(&mut visual, "Button", "More chat options")["expanded"],
        false
    );
    assert_eq!(node(&mut visual, "Button", "New items")["expanded"], true);
}

#[gpui_kit::test]
fn the_menus_of_the_message_box_can_be_pressed(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = opened(cx, chat(), 1280.);
    assert_eq!(node(&mut visual, "Button", "Send")["disabled"], true);

    click(&mut visual, "Attach file");
    node(&mut visual, "MenuItem", "Attach cloud files");
    click(&mut visual, "Actions and apps");
    click(&mut visual, "Set delivery options");
    let standard = node(&mut visual, "MenuItemRadio", "Standard, ");
    assert_eq!(standard["toggled"], "True", "{standard}");
    click(&mut visual, "Important, ");
    click(&mut visual, "Actions and apps");
    click(&mut visual, "Set delivery options");
    let important = node(&mut visual, "MenuItemRadio", "Important, ");
    assert_eq!(important["toggled"], "True", "{important}");
    click(&mut visual, "Actions and apps");
    click(&mut visual, "Schedule message");
    let schedule = node(
        &mut visual,
        "MenuItem",
        "Schedule send, Nothing to schedule yet",
    );
    assert_eq!(schedule["disabled"], true, "{schedule}");
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());

    click(&mut visual, "Show Formatting options");
    assert_eq!(node(&mut visual, "Button", "Bold")["toggled"], "False");
    click(&mut visual, "Bold");
    assert_eq!(node(&mut visual, "Button", "Bold")["toggled"], "True");
    for no_toggle in ["Increase indent", "Link"] {
        assert!(node(&mut visual, "Button", no_toggle)["toggled"].is_null());
    }
    press(&mut visual, "Font size", AccessibleAction::Expand);
    assert_eq!(node(&mut visual, "Button", "Font size")["expanded"], true);
    let medium = node(&mut visual, "MenuItemRadio", "Medium");
    assert_eq!(medium["toggled"], "True", "{medium}");
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
}

#[gpui_kit::test]
fn the_emoji_and_the_reactions_can_be_chosen(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = opened(cx, chat(), 1280.);
    click(&mut visual, "Emoji, GIFs and Stickers");
    assert_eq!(node(&mut visual, "Tab", "Emoji")["selected"], true);
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
    click(&mut visual, "😂");
    assert_ne!(node(&mut visual, "Button", "Send")["disabled"], true);

    let channel = Selection::Channel("demo-channel-1-1".into());
    let (mut visual, _) = opened(cx, channel, 1280.);
    let mine = |visual: &mut VisualTestContext| {
        let buttons = nodes(visual, "Button", "🎉: 1, ").into_iter();
        buttons.filter(|pill| pill["toggled"] == "True").count()
    };
    let before = mine(&mut visual);
    click(&mut visual, "Choose an emoji");
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
    visual.update(|window, cx| {
        window.request_a11y_action_for_test("🎉", AccessibleAction::Click, cx)
    });
    assert_eq!(mine(&mut visual), before + 1);
}

#[gpui_kit::test]
fn the_menus_of_the_title_bar_have_no_row_without_a_name(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, chat(), 1280.);
    let me = app.read_with(&visual, |state, _| state.directory.me.clone().unwrap());
    let button = node(&mut visual, "Button", &format!("{}, ", me.display_name));
    click(&mut visual, &text(&button));
    node(&mut visual, "MenuItem", &format!("{}, ", me.display_name));
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
    click(&mut visual, "View account");
    assert!(
        nodes(&mut visual, "MenuItem", "").is_empty(),
        "the menu is closed"
    );

    click(&mut visual, "Settings and more");
    node(&mut visual, "MenuItem", "Zoom");
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
    assert_eq!(node(&mut visual, "Button", "Reset zoom")["disabled"], true);
    click(&mut visual, "Zoom in");
    assert!(node(&mut visual, "Button", "Reset zoom")["disabled"].is_null());
}

#[gpui_kit::test]
fn the_banner_of_pinned_messages_is_read_and_its_buttons_can_be_pressed(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, chat(), 1280.);
    let one = node(&mut visual, "Group", "Pinned, ");
    let pinned = one["label"].as_str().unwrap().to_owned();
    assert!(offers(&one, "Click"), "{one}");
    assert!(nodes(&mut visual, "Button", "Next pinned message").is_empty());

    let second = app.read_with(&visual, |state, _| {
        let messages = state.store.messages(CHAT, None, 5).unwrap();
        let pins = state.pinned_messages(CHAT);
        let other = messages
            .iter()
            .find(|one| pins[0].message_id != one.message_id);
        other.unwrap().message_id.clone()
    });
    change(&mut visual, &app, |state, cx| {
        state.set_pinned(CHAT, &second, true, cx)
    });
    let first = node(&mut visual, "Group", "Pinned, ");
    assert!(
        first["label"].as_str().unwrap().ends_with(", 1 of 2"),
        "{first}"
    );
    for button in ["Next pinned message", "Previous pinned message"] {
        click(&mut visual, button);
        let shown = node(&mut visual, "Group", "Pinned, ");
        let turned = button.starts_with("Next");
        let expected = if turned {
            format!("{pinned}, 2 of 2")
        } else {
            text(&first)
        };
        assert_eq!(text(&shown), expected, "{button}");
    }
    click(&mut visual, "Unpin for everyone");
    assert_eq!(text(&node(&mut visual, "Group", "Pinned, ")), pinned);
}

#[gpui_kit::test]
fn the_card_of_a_person_is_read_and_its_buttons_can_be_pressed(cx: &mut TestAppContext) {
    use AccessibleAction::{Click, Collapse, Expand};
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, chat(), 1280.);
    change(&mut visual, &app, |state, cx| {
        for user in [demo::PRIYA_ID, demo::JONAS_ID] {
            let profile = demo_profiles::profile(user).map(Arc::new);
            let entry = state.profiles.entry(user.to_owned()).or_default();
            (entry.profile, entry.fetching) = (profile, true);
        }
        state.open_profile_card(demo::PRIYA_ID, point(px(600.), px(200.)), cx)
    });
    let card = node(&mut visual, "Dialog", "Priya Nair, ");
    let details = card["description"].as_str().unwrap_or_default();
    assert!(
        details.contains("Engineering Manager, Engineering, In the planning"),
        "{card}"
    );
    assert!(!details.contains("local time"), "{card}");
    let mut read = spoken_texts(&mut visual);
    read.retain(|text| text != "Release 42 rollout");
    assert!(
        read[0].contains("Work hours: ") && read[0].contains("local time, Engineering Manager"),
        "{read:?}"
    );
    assert_eq!(read[1..], ["Office: Berlin, Building A"]);
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());

    // Windows asks for the state it wants, and can ask twice before the next frame.
    let email = "Email: priya.nair@example.com";
    for (request, shown) in [(Collapse, 0), (Expand, 1)] {
        visual.update(|window, cx| {
            window.request_a11y_action_for_test("Contact", request, cx);
            window.request_a11y_action_for_test("Contact", request, cx);
        });
        visual.run_until_parked();
        assert_eq!(
            nodes(&mut visual, "Button", email).len(),
            shown,
            "{request:?}"
        );
    }
    click(&mut visual, email);
    let copied = visual.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("priya.nair@example.com"));
    assert!(spoken_texts(&mut visual).contains(&"Copied".to_owned()));

    press(&mut visual, "4 direct reports", Click);
    click(&mut visual, "Jonas Ortega, Backend Engineer");
    node(&mut visual, "Dialog", "Jonas Ortega, ");
    assert_eq!(
        nodes(&mut visual, "Button", "Back").len(),
        2,
        "of the window and of the card"
    );
}

#[gpui_kit::test]
fn the_card_says_the_pronouns_and_offers_the_recorded_name(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, chat(), 1280.);
    for (user, pronouns, recorded) in [
        (demo::MARA_ID, "She/Her, ", 1),
        (demo::JONAS_ID, "He/Him, ", 0),
    ] {
        change(&mut visual, &app, |state, cx| {
            let profile = demo_profiles::profile(user).map(Arc::new);
            let entry = state.profiles.entry(user.to_owned()).or_default();
            (entry.profile, entry.fetching) = (profile, true);
            state.open_profile_card(user, point(px(600.), px(200.)), cx)
        });
        let card = node(&mut visual, "Dialog", "");
        let details = card["description"].as_str().unwrap_or_default();
        assert!(details.starts_with(pronouns), "{card}");
        let play = nodes(&mut visual, "Button", "Play name pronunciation");
        assert_eq!(play.len(), recorded, "{user}");
    }
}

#[gpui_kit::test]
fn the_own_card_changes_the_pronouns_and_the_recorded_name(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, chat(), 1280.);
    let open_card = |visual: &mut VisualTestContext| {
        change(visual, &app, |state, cx| {
            let entry = state.profiles.entry(demo::DEMO_USER_ID.into()).or_default();
            entry.fetching = true;
            state.open_profile_card(demo::DEMO_USER_ID, point(px(600.), px(200.)), cx)
        })
    };
    let click = |visual: &mut VisualTestContext, tag: &'static str| {
        // A dialog slides in by the clock on the wall, so its buttons move for a moment.
        let mut place = visual.debug_bounds(tag).unwrap_or_else(|| panic!("{tag}"));
        loop {
            std::thread::sleep(std::time::Duration::from_millis(50));
            visual.update(|window, cx| window.draw(cx).clear(cx));
            let now = visual.debug_bounds(tag).unwrap();
            if now == place {
                break;
            }
            place = now;
        }
        visual.simulate_click(place.center(), Modifiers::default());
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    };
    let pronouns = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| {
            let name = &app.read(cx).profiles[demo::DEMO_USER_ID].name;
            name.pronouns.clone()
        })
    };
    open_card(&mut visual);
    assert_eq!(nodes(&mut visual, "Button", "Add pronouns").len(), 1);
    let record = nodes(&mut visual, "Button", "Record name pronunciation");
    assert_eq!(record.len(), 1);

    // By keyboard alone: the microphone, then the pronouns.
    for (tabs, form) in [("tab", "recorded-name-form"), ("tab tab", "pronouns-form")] {
        open_card(&mut visual);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.simulate_keystrokes(&format!("{tabs} enter"));
        let keystroke = Keystroke::parse("enter").unwrap();
        visual.simulate_event(KeyUpEvent { keystroke });
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual.debug_bounds(form).is_some(), "{form}");
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
    }

    open_card(&mut visual);
    click(&mut visual, "profile-pronouns");
    click(&mut visual, "pronouns-They/Them");
    click(&mut visual, "pronouns-save");
    assert_eq!(pronouns(&mut visual).as_deref(), Some("They/Them"));
    assert!(visual.debug_bounds("name-preview").is_some());
    click(&mut visual, "pronouns-done");
    assert!(visual.debug_bounds("pronouns-form").is_none());

    open_card(&mut visual);
    assert_eq!(
        nodes(&mut visual, "Button", "Edit pronouns, They/Them").len(),
        1
    );
    click(&mut visual, "profile-pronouns");
    visual.simulate_keystrokes("secondary-a backspace enter");
    visual.run_until_parked();
    assert_eq!(pronouns(&mut visual), None);
    visual.simulate_keystrokes("escape");

    open_card(&mut visual);
    click(&mut visual, "profile-record-name");
    assert!(visual.debug_bounds("recorded-name-start").is_some());
    visual.update(|window, cx| {
        let start = window.focused(cx).unwrap();
        window.focus_next(cx);
        assert_ne!(window.focused(cx), Some(start));
    });
    visual.simulate_keystrokes("enter");
    let keystroke = Keystroke::parse("enter").unwrap();
    visual.simulate_event(KeyUpEvent { keystroke });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("recorded-name-stop").is_some());
    // The button that had the keyboard is gone; the dialog still answers, and asks first.
    std::thread::sleep(std::time::Duration::from_millis(600));
    visual.simulate_keystrokes("escape");
    click(&mut visual, "recorded-name-keep");
    assert!(visual.debug_bounds("recorded-name-drop").is_none());
    assert!(visual.debug_bounds("recorded-name-again").is_some());

    let recorded = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| {
            let name = &app.read(cx).profiles[demo::DEMO_USER_ID].name;
            name.recording.is_some()
        })
    };
    click(&mut visual, "recorded-name-save");
    assert!(recorded(&mut visual));
    assert!(visual.debug_bounds("recorded-name-form").is_none());

    open_card(&mut visual);
    click(&mut visual, "profile-record-name");
    click(&mut visual, "recorded-name-delete");
    click(&mut visual, "recorded-name-delete-confirm");
    assert!(!recorded(&mut visual));

    for way_out in ["recorded-name-cancel", "dialog-close"] {
        click(&mut visual, "recorded-name-start");
        std::thread::sleep(std::time::Duration::from_millis(600));
        match way_out {
            "dialog-close" => press(&mut visual, "Close", AccessibleAction::Click),
            tag => click(&mut visual, tag),
        }
        assert!(
            visual.debug_bounds("recorded-name-form").is_some(),
            "{way_out}"
        );
        click(&mut visual, "recorded-name-drop");
        assert!(
            visual.debug_bounds("recorded-name-form").is_none(),
            "{way_out}"
        );
        open_card(&mut visual);
        click(&mut visual, "profile-record-name");
    }
}

#[gpui_kit::test]
fn the_source_behind_a_number_is_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = opened(cx, Selection::Chat("demo-chat-wiki-bot".into()), 1280.);
    click(&mut visual, "[1]");
    node(&mut visual, "Dialog", "1. Release handbook");
    click(&mut visual, "Open link");
    assert!(nodes(&mut visual, "Dialog", "").is_empty());
}

#[gpui_kit::test]
fn the_card_of_a_person_and_of_a_source_take_the_place_of_each_other(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, Selection::Chat("demo-chat-wiki-bot".into()), 1280.);
    for _ in 0..2 {
        click(&mut visual, "[1]");
        assert_eq!(nodes(&mut visual, "Dialog", "").len(), 1);
        node(&mut visual, "Dialog", "1. Release handbook");
        change(&mut visual, &app, |state, cx| {
            let entry = state.profiles.entry(demo::PRIYA_ID.to_owned()).or_default();
            entry.fetching = true;
            state.open_profile_card(demo::PRIYA_ID, point(px(600.), px(200.)), cx)
        });
        assert_eq!(nodes(&mut visual, "Dialog", "").len(), 1);
        node(&mut visual, "Dialog", "Priya Nair");
    }
}

fn text(aria: &Value) -> String {
    aria["label"].as_str().unwrap_or_default().to_owned()
}

/// The words "Copied" are said once and the button keeps its name.
fn copies(visual: &mut VisualTestContext, button: &str) -> String {
    click(visual, button);
    let said = spoken_texts(visual);
    let times = said.iter().filter(|text| *text == "Copied").count();
    assert_eq!(times, 1, "{button}: {said:?}");
    let named = nodes(visual, "Button", button);
    assert!(named.iter().any(|node| node["label"] == button));
    let copied = visual.read_from_clipboard().and_then(|item| item.text());
    copied.unwrap_or_default()
}

#[gpui_kit::test]
fn the_error_of_a_pop_up_is_copied_out_loud(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    // A pop-up that still slides in can be outside the window, where nothing is clicked.
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut visual, app) = opened(cx, chat(), 1280.);
    let error = short_error(&"The disk is full".to_owned());
    change(&mut visual, &app, |state, cx| {
        state.raise_notice(error, None, cx)
    });
    assert_eq!(copies(&mut visual, "Copy"), "The disk is full");

    change(&mut visual, &app, |state, cx| state.dismiss_notice(cx));
    let said = spoken_texts(&mut visual);
    assert!(!said.contains(&"Copied".to_owned()), "said while it closes");
}

#[gpui_kit::test]
fn a_new_team_code_is_not_the_copied_one(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, chat(), 1280.);
    let show_code = |visual: &mut VisualTestContext, code: &str| {
        change(visual, &app, |state, cx| {
            let page = state.manage_team.as_mut().expect("the page is open");
            page.settings.code = JoinCodeLoad::Loaded(Some(code.into()));
            cx.notify();
        })
    };
    change(&mut visual, &app, |state, cx| {
        let team_id = state.sidebar.teams[0].team.id.clone();
        state.open_manage_team(&team_id, cx);
        state.show_team_tab(TeamPageTab::Settings, cx);
    });
    show_code(&mut visual, "ab12cd3");
    assert_eq!(copies(&mut visual, "Team code: Copy"), "ab12cd3");
    show_code(&mut visual, "ef45gh6");
    assert!(!spoken_texts(&mut visual).contains(&"Copied".to_owned()));
}
