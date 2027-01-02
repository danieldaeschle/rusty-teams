//! What the accessibility tree says about the settings.

use std::time::Duration;

use gpui_kit::{AccessibleAction, Entity, Modifiers, TestAppContext, VisualTestContext, px, size};
use serde_json::{Value, json};
use store::CalendarAccounts;

use super::button_speech_tests::mute_controls;
use super::chat_list_speech_tests::{change, node, nodes, press, spoken_texts, tree};
use super::message_speech_tests::opened;
use crate::app_state::{AppState, Selection};
use crate::demo::RELEASE_CHAT;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::collect;
use crate::settings_section::SettingsSection;
use state::presence_follow::FollowedPerson;

const PAGES: [(SettingsSection, &str); 15] = [
    (SettingsSection::General, "General"),
    (SettingsSection::Accounts, "Accounts and orgs"),
    (SettingsSection::Privacy, "Privacy"),
    (SettingsSection::Notifications, "Notifications and activity"),
    (SettingsSection::Appearance, "Appearance and accessibility"),
    (SettingsSection::Files, "Files and links"),
    (SettingsSection::Chats, "Chats and channels"),
    (SettingsSection::Calls, "Calls"),
    (SettingsSection::Calendar, "Calendar"),
    (SettingsSection::CalendarAccounts, "Calendar accounts"),
    (SettingsSection::Devices, "Devices"),
    (SettingsSection::Agents, "Agents"),
    (SettingsSection::Mcp, "MCP"),
    (SettingsSection::Help, "Help"),
    (SettingsSection::About, "About"),
];

fn demo(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    opened(cx, Selection::Chat(RELEASE_CHAT.into()), 1280.)
}

fn show(visual: &mut VisualTestContext, app: &Entity<AppState>, page: SettingsSection) {
    change(visual, app, |state, cx| state.open_settings(page, cx));
}

fn click(visual: &mut VisualTestContext, name: &str) {
    press(visual, name, AccessibleAction::Click);
}

#[gpui_kit::test]
fn every_page_is_a_tab_with_a_heading_and_named_controls(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = demo(cx);
    for (page, name) in PAGES {
        show(&mut visual, &app, page);
        node(&mut visual, "Dialog", "Settings");
        let chosen = nodes(&mut visual, "Tab", name);
        assert!(chosen.iter().any(|tab| tab["selected"] == true), "{name}");
        assert!(!nodes(&mut visual, "Heading", name).is_empty(), "{name}");
        assert_eq!(mute_controls(&mut visual), Vec::<Value>::new(), "{name}");
    }
}

/// The switch is near the end of a long page: a click in its middle would hit nothing.
#[gpui_kit::test]
fn a_switch_says_what_it_is_for_and_turns_also_out_of_view(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    const SWITCH: &str = "Weekly pause";
    let (mut visual, app) = demo(cx);
    visual.simulate_resize(size(px(1280.), px(500.)));
    show(&mut visual, &app, SettingsSection::Notifications);
    let switch = node(&mut visual, "Switch", SWITCH);
    assert_eq!(switch["toggled"], "False");
    assert!(
        switch["description"]
            .as_str()
            .is_some_and(|detail| !detail.is_empty())
    );

    click(&mut visual, SWITCH);
    assert_eq!(node(&mut visual, "Switch", SWITCH)["toggled"], "True");
    let off = node(&mut visual, "Button", "Saturday");
    assert_eq!(off["toggled"], "False");
}

#[gpui_kit::test]
fn what_cannot_be_changed_now_says_so(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = demo(cx);
    show(&mut visual, &app, SettingsSection::Calendar);
    for day in ["Tuesday", "Wednesday", "Thursday", "Friday"] {
        assert_ne!(node(&mut visual, "Button", day)["disabled"], true);
        click(&mut visual, day);
    }
    let last_work_day = node(&mut visual, "Button", "Monday");
    assert_eq!(last_work_day["toggled"], "True");
    assert_eq!(last_work_day["disabled"], true);

    let zone = node(&mut visual, "Switch", "Show in calendar");
    assert_eq!(zone["disabled"], true);
}

fn calendars_with_the_same_names() -> CalendarAccounts {
    let team = json!([{"id": "team", "summary": "Team"}]);
    let nextcloud = json!([{"id": "/team/", "summary": "Team", "writable": true}]);
    serde_json::from_value(json!({
        "google_accounts": [
            {"id": "a", "email": "ann@example.com", "calendars": team},
            {"id": "b", "email": "ann@example.org", "calendars": team},
        ],
        "caldav_accounts": [
            {"id": "c", "url": "https://a.example", "username": "ann", "display_name": "Nextcloud", "calendars": nextcloud},
            {"id": "d", "url": "https://a.example", "username": "team", "display_name": "Nextcloud", "calendars": nextcloud},
        ],
        "ics_subscriptions": [
            {"id": "e", "url": "https://a.example/1.ics", "summary": "Holidays"},
            {"id": "f", "url": "https://a.example/2.ics", "summary": "Holidays"},
        ],
    }))
    .unwrap()
}

#[gpui_kit::test]
fn rows_with_the_same_title_are_all_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = demo(cx);
    change(&mut visual, &app, |state, _| {
        store::save_calendar_accounts(&state.store, &calendars_with_the_same_names()).unwrap();
        state.followed_presence = ["ann-1", "ann-2"]
            .map(|user_id| FollowedPerson {
                user_id: user_id.into(),
                name: "Ann Berg".into(),
                on_account: false,
            })
            .into();
    });

    show(&mut visual, &app, SettingsSection::CalendarAccounts);
    for (role, name, count) in [
        ("Group", "Holidays", 2),
        ("Switch", "Google · Team", 2),
        ("Switch", "CalDAV · Team", 2),
    ] {
        assert_eq!(nodes(&mut visual, role, name).len(), count, "{name}");
    }

    let calendars = nodes(&mut visual, "Switch", "Team");
    for account in [
        "ann@example.com",
        "ann@example.org",
        "ann, https://a.example",
        "team, https://a.example",
    ] {
        let description = format!("{account}, Show in calendar grid");
        let of_account = calendars
            .iter()
            .filter(|calendar| calendar["description"] == *description);
        assert_eq!(of_account.count(), 1, "{account}");
    }

    show(&mut visual, &app, SettingsSection::Notifications);
    assert_eq!(nodes(&mut visual, "Group", "Ann Berg").len(), 2);
}

#[gpui_kit::test]
fn a_search_without_a_result_is_said(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = demo(cx);
    show(&mut visual, &app, SettingsSection::About);
    click(&mut visual, "Find in Settings");
    visual.simulate_input("zzz");
    collect(&mut visual, None);
    let said = spoken_texts(&mut visual);
    assert!(
        said.iter().any(|text| text == "No settings found"),
        "{said:?}"
    );
}

/// The same text is said again only in a new element.
fn ids_of(visual: &mut VisualTestContext, text: &str) -> Vec<Value> {
    let nodes = tree(visual).into_values();
    let with_text = nodes.filter(|node| node["aria"]["value"] == text);
    with_text.map(|node| node["accesskit_id"].clone()).collect()
}

#[gpui_kit::test]
fn each_copy_is_said(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = demo(cx);
    show(&mut visual, &app, SettingsSection::Mcp);
    assert_eq!(ids_of(&mut visual, "Copied"), Vec::<Value>::new());

    click(&mut visual, "Copy, URL");
    let first = ids_of(&mut visual, "Copied");
    assert_eq!(first.len(), 1);
    click(&mut visual, "Copied, URL");
    let second = ids_of(&mut visual, "Copied");
    assert_eq!(second.len(), 1);
    assert_ne!(first, second);
}

#[gpui_kit::test]
fn a_port_that_is_wrong_is_said_after_each_enter(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = demo(cx);
    show(&mut visual, &app, SettingsSection::Mcp);
    let wrong = "Enter a port from 1 to 65535. Nothing was saved.";
    let field = visual.debug_bounds("settings/mcp-port").unwrap().center();
    visual.simulate_click(field, Modifiers::default());
    visual.simulate_input("x");
    assert_eq!(ids_of(&mut visual, wrong), Vec::<Value>::new());

    visual.simulate_keystrokes("enter");
    let first = ids_of(&mut visual, wrong);
    assert_eq!(first.len(), 1);
    visual.simulate_keystrokes("enter");
    let second = ids_of(&mut visual, wrong);
    assert_eq!(second.len(), 1);
    assert_ne!(first, second);
    visual.simulate_keystrokes("tab");
    assert_eq!(ids_of(&mut visual, wrong), second);
}

#[gpui_kit::test]
fn a_copy_button_says_copied_and_keeps_its_name(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = demo(cx);
    for (page, button) in [
        (SettingsSection::About, "Copy"),
        (SettingsSection::Help, "Copy"),
    ] {
        show(&mut visual, &app, page);
        click(&mut visual, button);
        assert!(visual.read_from_clipboard().is_some(), "{button}");
        let first = ids_of(&mut visual, "Copied");
        assert_eq!(first.len(), 1, "{button}");
        click(&mut visual, button);
        let second = ids_of(&mut visual, "Copied");
        assert_eq!(second.len(), 1, "{button}");
        assert_ne!(first, second, "{button}");

        visual.executor().advance_clock(Duration::from_secs(2));
        visual.run_until_parked();
        collect(&mut visual, None);
        assert!(ids_of(&mut visual, "Copied").is_empty(), "{button}");
    }
}
