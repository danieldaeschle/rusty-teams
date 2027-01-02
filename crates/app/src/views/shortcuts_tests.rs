use std::collections::HashMap;

use gpui_kit::{KeyContext, Keystroke, Modifiers, TestAppContext};

use super::custom_keys;
use super::shortcuts::{
    Group, MAC_TEXT_FIELD_KEYS, SHORTCUTS, Scope, Shortcut, display_keys, label_text,
    may_share_keys, number_tabs, push_to_talk_modifier_held, set_english_keyboard, shortcuts_in,
};
use crate::views::shell::bind_keys;

fn bound_action(cx: &mut TestAppContext, keys: &str, contexts: &[&str]) -> Option<String> {
    bound_actions(cx, keys, contexts).into_iter().next()
}

/// The first one goes first.
fn bound_actions(cx: &mut TestAppContext, keys: &str, contexts: &[&str]) -> Vec<String> {
    let stack: Vec<KeyContext> = contexts
        .iter()
        .map(|context| KeyContext::parse(context).unwrap())
        .collect();
    let keystroke = Keystroke::parse(keys).unwrap();
    cx.update(|cx| {
        let keymap = cx.key_bindings();
        let (bindings, _) = keymap.borrow().bindings_for_input(&[keystroke], &stack);
        bindings
            .iter()
            .map(|binding| binding.action().name().to_owned())
            .collect()
    })
}

fn registered(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(bind_keys);
}

fn action_name(shortcut: &Shortcut) -> String {
    (shortcut.action)().name().to_owned()
}

fn action_for(label: &str) -> String {
    action_name(
        SHORTCUTS
            .iter()
            .find(|shortcut| shortcut.label == label)
            .unwrap(),
    )
}

#[test]
fn push_to_talk_lasts_while_its_modifier_is_held() {
    let option = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    assert!(push_to_talk_modifier_held(&Modifiers::control()));
    assert_eq!(
        push_to_talk_modifier_held(&option),
        cfg!(target_os = "macos")
    );
    assert!(!push_to_talk_modifier_held(&Modifiers::shift()));
}

#[test]
fn shortcut_keys_are_displayed_in_french() {
    let _guard = crate::i18n::locale_test_lock();
    app_base::ui_locale::apply_locale("fr");
    assert_eq!(display_keys("ctrl-shift-a"), "Ctrl+Maj+A");
    assert_eq!(display_keys("pageup"), "Page préc.");
    assert_eq!(display_keys("home"), "Début");
    assert_eq!(display_keys("alt-shift--"), "Alt+Maj+Moins");
}

#[test]
fn every_shortcut_label_resolves_in_english_german_and_french() {
    let _guard = crate::i18n::locale_test_lock();
    for locale in ["en", "de", "fr"] {
        app_base::ui_locale::apply_locale(locale);
        for shortcut in SHORTCUTS {
            let text = label_text(shortcut.label);
            assert!(
                !text.starts_with("shortcuts.label.") && !text.is_empty(),
                "{locale}: {} resolved to {text}",
                shortcut.label
            );
            if locale == "en" {
                assert_eq!(text, shortcut.label);
            }
        }
    }
    assert_eq!(
        label_text("Scroll messages to the top"),
        "Aller au début de la conversation"
    );
}

#[gpui_kit::test]
fn every_listed_shortcut_resolves_to_its_action(cx: &mut TestAppContext) {
    registered(cx);
    for shortcut in SHORTCUTS {
        let contexts: &[&str] = match shortcut.scope {
            Scope::Global | Scope::OutsideComposer => &["AppShell"],
            Scope::GlobalOverTextFields
            | Scope::OutsideTextFields
            | Scope::OutsideMacTextFields => &["AppShell"],
            Scope::Calendar => &["AppShell", "Calendar"],
            Scope::Composer => &["AppShell", "Composer"],
            Scope::MeetingForm => &["MeetingForm", "Input"],
            Scope::EventDialog => &["AppShell", "EventDialog"],
        };
        assert_eq!(
            bound_action(cx, shortcut.keys, contexts),
            Some(action_name(shortcut)),
            "{} ({})",
            shortcut.label,
            shortcut.keys
        );
    }
}

#[gpui_kit::test]
fn global_shortcuts_survive_typing_in_the_composer(cx: &mut TestAppContext) {
    registered(cx);
    for shortcut in SHORTCUTS
        .iter()
        .filter(|shortcut| shortcut.scope == Scope::GlobalOverTextFields)
        .filter(|shortcut| {
            !(cfg!(target_os = "macos")
                && (MAC_TEXT_FIELD_KEYS.contains(&shortcut.keys)
                    || shortcut.yields_to_typing(shortcut.keys)))
        })
    {
        assert_eq!(
            bound_action(cx, shortcut.keys, &["AppShell", "Composer", "Input"]),
            Some(action_name(shortcut)),
            "{} ({})",
            shortcut.label,
            shortcut.keys
        );
    }
}

#[gpui_kit::test]
fn push_to_talk_is_not_bound_while_typing_in_a_text_field(cx: &mut TestAppContext) {
    registered(cx);
    assert!(bound_action(cx, "ctrl-space", &["AppShell"]).is_some());
    assert_eq!(
        bound_action(cx, "ctrl-space", &["AppShell", "Composer", "Input"]),
        None
    );
}

/// On a Mac, Option+Shift+A is Å. Teams has other keys there, which also work while typing.
#[gpui_kit::test]
fn mac_keys_of_teams_leave_option_to_typing(cx: &mut TestAppContext) {
    registered(cx);
    let mac = cfg!(target_os = "macos");
    let typing = ["AppShell", "Composer", "Input"];
    for (keys, mac_keys, label) in [
        (
            "alt-shift-a",
            "cmd-alt-s",
            "Start an audio call in this chat",
        ),
        (
            "alt-shift-v",
            "cmd-shift-s",
            "Start a video call in this chat",
        ),
        ("alt-shift-c", "cmd-shift-a", "Toggle live captions"),
        ("alt-shift-o", "cmd-alt-o", "Attach file"),
        (
            "alt-r",
            "cmd-shift-r",
            "Reply to the message under the pointer",
        ),
        (
            "alt-shift-k",
            "alt-shift-i",
            "Set presence status to Be Right Back",
        ),
    ] {
        let action = Some(action_for(label));
        let while_typing = action.clone().filter(|_| !mac);
        assert_eq!(bound_action(cx, keys, &typing), while_typing, "{keys}");
        if mac {
            let actions = bound_actions(cx, mac_keys, &typing);
            assert!(
                actions.contains(&action.unwrap()),
                "{mac_keys}: {actions:?}"
            );
        }
    }
}

/// A new version can bring default keys that the user has already given to something else.
fn saved_keys_win_over_the_default_ones_of(label: &str, cx: &mut TestAppContext) {
    let shortcut = SHORTCUTS.iter().find(|shortcut| shortcut.label == label);
    let shortcut = shortcut.unwrap();
    let keys = shortcut.keys_for_platform();
    // As the dialog saves them, with another order of the modifiers than in the list.
    let pressed = Keystroke::parse(keys).unwrap().unparse();
    let store = store::Store::open_in_memory().unwrap();
    let saved = format!(r#"{{"Settings":"{pressed}"}}"#);
    store.set_meta("shortcuts", &saved).unwrap();
    custom_keys::load(&store);
    registered(cx);
    let actions = bound_actions(cx, keys, &["AppShell"]);
    let shown = shortcut.current_keys();
    cx.update(|cx| custom_keys::reset_all(None, cx));
    assert!(actions.contains(&action_for("Settings")), "{actions:?}");
    assert!(!actions.contains(&action_for(label)), "{actions:?}");
    assert_eq!(shown, None, "the list shows no key");
}

#[gpui_kit::test]
fn saved_keys_win_over_the_new_ones_of_a_video_call(cx: &mut TestAppContext) {
    saved_keys_win_over_the_default_ones_of("Start a video call in this chat", cx);
}

#[gpui_kit::test]
fn saved_keys_win_over_the_new_ones_of_an_audio_call(cx: &mut TestAppContext) {
    saved_keys_win_over_the_default_ones_of("Start an audio call in this chat", cx);
}

/// On a Mac, Option+Q types a character.
#[gpui_kit::test]
fn collapse_all_leaves_typing_alone_on_a_mac(cx: &mut TestAppContext) {
    registered(cx);
    let collapse = Some(action_for("Collapse all sections"));
    let typing = bound_action(cx, "alt-q", &["AppShell", "Composer", "Input"]);
    assert_eq!(bound_action(cx, "alt-q", &["AppShell"]), collapse);
    assert_eq!(typing.is_none(), cfg!(target_os = "macos"));
    assert!(typing.is_none() || typing == collapse);
}

#[gpui_kit::test]
fn composer_link_shortcut_still_beats_the_switcher_while_typing(cx: &mut TestAppContext) {
    registered(cx);
    let typing = ["AppShell", "Composer", "Input"];
    assert_eq!(
        bound_action(cx, "ctrl-k", &typing),
        Some(action_for("Insert link"))
    );
    assert_eq!(
        bound_action(cx, "ctrl-k", &["AppShell"]),
        Some(action_for("Search and switch chats"))
    );
}

/// Linux sends Alt+Shift+= as Alt++, with Shift folded into the symbol (US layout).
#[cfg(target_os = "linux")]
#[gpui_kit::test]
fn share_zoom_keys_resolve_as_linux_sends_them(cx: &mut TestAppContext) {
    registered(cx);
    for (keys, label) in [
        ("alt-+", "Zoom in on shared content"),
        ("alt-_", "Zoom out on shared content"),
        ("alt-)", "Reset zoom on shared content"),
    ] {
        assert_eq!(
            bound_action(cx, keys, &["AppShell"]),
            Some(action_for(label)),
            "{keys}"
        );
    }
}

/// Linux and macOS send Ctrl+Shift+7 as Ctrl+&, and a French keyboard sends Ctrl+1 like that.
#[gpui_kit::test]
fn shifted_digits_resolve_as_they_arrive(cx: &mut TestAppContext) {
    registered(cx);
    let composer = &["AppShell", "Composer", "Input"][..];
    let calendar = &["AppShell", "Calendar"][..];
    let keys = [
        ("ctrl-$", "Open Saved", &["AppShell"][..]),
        ("ctrl-&", "Numbered list", composer),
        ("ctrl-*", "Bulleted list", composer),
        ("ctrl-+", "Superscript", composer),
        ("alt-!", "Open Day view", calendar),
        ("alt-$", "Open Month view", calendar),
    ];
    let mac_keys = [
        ("cmd-&", "Numbered list", composer),
        ("cmd-*", "Bulleted list", composer),
    ];
    cx.update(|cx| set_english_keyboard(true, cx));
    let mac_keys = mac_keys.iter().filter(|_| cfg!(target_os = "macos"));
    for (keys, label, contexts) in keys.iter().chain(mac_keys) {
        let action = Some(action_for(label));
        assert_eq!(bound_action(cx, keys, contexts), action, "{keys}");
    }
    // Keys the user gave to another shortcut stay there.
    let bold = SHORTCUTS.iter().find(|shortcut| shortcut.label == "Bold");
    cx.update(|cx| custom_keys::assign(bold.unwrap(), Some("ctrl-*"), None, cx));
    let own = bound_action(cx, "ctrl-*", composer);
    cx.update(|cx| custom_keys::reset_all(None, cx));
    assert_eq!(own, Some(action_for("Bold")));

    cx.update(|cx| set_english_keyboard(false, cx));
    assert_eq!(bound_action(cx, "ctrl-&", composer), None);
}

/// On a Mac both `keys` and `mac_keys` are bound, so neither may clash.
#[test]
fn no_two_shortcuts_share_keys_in_the_same_scope() {
    let mut seen: HashMap<_, &Shortcut> = HashMap::new();
    for shortcut in SHORTCUTS {
        let scope = match shortcut.scope {
            Scope::Composer => 1,
            Scope::Calendar => 2,
            Scope::MeetingForm => 3,
            Scope::EventDialog => 4,
            _ => 0,
        };
        for keys in std::iter::once(shortcut.keys).chain(shortcut.mac_keys) {
            let other = seen.insert((keys, scope), shortcut);
            assert!(
                other.is_none_or(|other| may_share_keys(shortcut, other)),
                "{keys}"
            );
        }
    }
}

#[test]
fn every_mac_key_parses() {
    for keys in SHORTCUTS.iter().filter_map(|shortcut| shortcut.mac_keys) {
        for keystroke in keys.split(' ') {
            assert!(Keystroke::parse(keystroke).is_ok(), "{keys}");
        }
    }
}

#[gpui_kit::test]
fn teams_message_presence_and_call_keys_resolve(cx: &mut TestAppContext) {
    registered(cx);
    let typing = ["AppShell", "Composer", "Input"];
    for (keys, label) in [
        ("ctrl-r", "Go to compose box"),
        ("alt-shift-r", "Reply to the last message"),
        ("ctrl-up", "Edit last message"),
        ("ctrl-alt-up", "Go to previous unread conversation"),
        ("ctrl-alt-down", "Go to next unread conversation"),
        ("ctrl-g", "Go to a specific chat or channel"),
        ("alt-shift-q", "Set presence status to Available"),
        ("alt-shift-y", "Set presence status to Busy"),
        ("alt-shift-u", "Set presence status to Do Not Disturb"),
        ("alt-shift-w", "Set presence status to Away"),
        ("ctrl-shift-a", "Accept video call"),
        ("ctrl-shift-s", "Accept audio call"),
        ("ctrl-shift-p", "Toggle background blur"),
        ("ctrl-shift-n", "Start a chat in a new window"),
    ] {
        assert_eq!(
            bound_action(cx, keys, &typing),
            Some(action_for(label)),
            "{keys}"
        );
    }
}

#[test]
fn every_group_lists_shortcuts_and_keys_read_like_teams() {
    for group in Group::ALL {
        assert!(shortcuts_in(group).next().is_some(), "{group:?}");
    }
    assert_eq!(display_keys("ctrl-shift-a"), "Ctrl+Shift+A");
    assert_eq!(display_keys("alt-up"), "Alt+Up");
    assert_eq!(display_keys("ctrl-."), "Ctrl+.");
    assert_eq!(display_keys("ctrl-space"), "Ctrl+Space");
    assert_eq!(display_keys("alt-shift-="), "Alt+Shift+Plus");
    assert_eq!(display_keys("alt-shift--"), "Alt+Shift+Minus");
    assert_eq!(display_keys("alt-shift-0"), "Alt+Shift+0");
    assert_eq!(display_keys("ctrl-alt--"), "Ctrl+Alt+Minus");
    assert_eq!(display_keys("pageup"), "Page Up");
    assert_eq!(display_keys("pagedown"), "Page Down");
    assert_eq!(display_keys("home"), "Home");
    assert_eq!(display_keys("end"), "End");
}

#[gpui_kit::test]
fn page_keys_scroll_messages_but_stay_with_text_fields(cx: &mut TestAppContext) {
    registered(cx);
    cx.update(crate::views::composer::bind_keys);
    for (keys, scroll, edit) in [
        ("pageup", "ScrollMessagesPageUp", "MovePageUp"),
        ("pagedown", "ScrollMessagesPageDown", "MovePageDown"),
        ("home", "ScrollMessagesToTop", "MoveHome"),
        ("end", "ScrollMessagesToBottom", "MoveEnd"),
    ] {
        for contexts in [&["AppShell"][..], &["AppShell", "Composer", "Input"][..]] {
            let bound = bound_action(cx, keys, contexts).unwrap();
            assert!(bound.ends_with(scroll), "{keys} in {contexts:?}: {bound}");
        }
        let other_field = bound_action(cx, keys, &["AppShell", "Input"]).unwrap();
        assert!(other_field.ends_with(edit), "{keys}: {other_field}");
    }
}

#[gpui_kit::test]
fn ctrl_tab_switches_chats_also_while_typing(cx: &mut TestAppContext) {
    registered(cx);
    for contexts in [&["AppShell"][..], &["AppShell", "Composer", "Input"][..]] {
        assert_eq!(
            bound_action(cx, "ctrl-tab", contexts),
            Some(action_for("Next chat or channel")),
            "{contexts:?}"
        );
        assert_eq!(
            bound_action(cx, "ctrl-shift-tab", contexts),
            Some(action_for("Previous chat or channel")),
            "{contexts:?}"
        );
    }
}

#[gpui_kit::test]
fn zoom_keys_match_teams_and_leave_the_composer_subscript_alone(cx: &mut TestAppContext) {
    registered(cx);
    for (keys, label) in [
        ("ctrl-=", "Zoom in"),
        ("ctrl-+", "Zoom in"),
        ("ctrl-shift-=", "Zoom in"),
        ("ctrl--", "Zoom out"),
        ("ctrl-_", "Zoom out"),
        ("ctrl-0", "Reset zoom level"),
    ] {
        assert_eq!(
            bound_action(cx, keys, &["AppShell"]),
            Some(action_for(label)),
            "{keys}"
        );
    }
    let typing = ["AppShell", "Composer", "Input"];
    assert_eq!(
        bound_action(cx, "ctrl-=", &typing),
        Some(action_for("Subscript"))
    );
    assert_eq!(
        bound_action(cx, "ctrl--", &typing),
        Some(action_for("Zoom out"))
    );
    assert_eq!(display_keys("ctrl-="), "Ctrl+Plus");
}

#[gpui_kit::test]
fn composer_format_and_table_keys_match_teams(cx: &mut TestAppContext) {
    registered(cx);
    let typing = ["AppShell", "Composer", "Input"];
    for (keys, label) in [
        ("ctrl-shift-x", "Expand compose box"),
        ("ctrl-enter", "Send (expanded compose box)"),
        ("ctrl-alt-x", "Strikethrough"),
        ("ctrl-alt-=", "Insert column or row"),
        ("ctrl-alt-+", "Insert column or row"),
        ("ctrl-alt--", "Delete column, row, or table"),
        ("ctrl-shift-b", "Code block"),
        ("ctrl-alt-4", "Quote"),
        ("ctrl-alt-1", "Heading 1"),
        ("ctrl-alt-3", "Heading 3"),
        ("ctrl-alt-p", "Paragraph"),
    ] {
        assert_eq!(
            bound_action(cx, keys, &typing),
            Some(action_for(label)),
            "{keys}"
        );
    }
}

#[gpui_kit::test]
fn calendar_shortcuts_apply_only_while_calendar_is_focused_and_outside_inputs(
    cx: &mut TestAppContext,
) {
    registered(cx);
    let calendar = ["AppShell", "Calendar"];
    let calendar_input = ["AppShell", "Calendar", "Input"];
    let shell = ["AppShell"];

    for (keys, label) in [
        ("alt-shift-y", "Go to today"),
        ("ctrl-alt-left", "Go to previous time period"),
        ("ctrl-alt-right", "Go to next time period"),
        ("alt-up", "Go to the previous week"),
        ("alt-down", "Go to the next week"),
        ("alt-pageup", "Go to the previous month"),
        ("alt-pagedown", "Go to the next month"),
        ("alt-shift-1", "Open Day view"),
        ("alt-shift-2", "Open Work week view"),
        ("alt-shift-3", "Open Week view"),
        ("alt-shift-4", "Open Month view"),
        ("alt-n", "Create a new event"),
    ] {
        let expected = Some(action_for(label));
        assert_eq!(bound_action(cx, keys, &calendar), expected, "{keys}");
        assert_ne!(
            bound_action(cx, keys, &calendar_input),
            expected,
            "{keys} in Input"
        );
        assert_ne!(
            bound_action(cx, keys, &shell),
            expected,
            "{keys} outside Calendar"
        );
    }

    // Global shortcuts overridden inside Calendar still work outside Calendar.
    assert_eq!(
        bound_action(cx, "alt-shift-y", &shell),
        Some(action_for("Set presence status to Busy"))
    );
    assert_eq!(
        bound_action(cx, "alt-up", &shell),
        Some(action_for("Previous chat or channel"))
    );
    assert_eq!(
        bound_action(cx, "alt-down", &shell),
        Some(action_for("Next chat or channel"))
    );
}

#[gpui_kit::test]
fn the_number_keys_follow_the_places_in_the_bar(cx: &mut TestAppContext) {
    registered(cx);
    let action = |cx: &mut TestAppContext, keys| bound_action(cx, keys, &["AppShell"]);
    assert_eq!(action(cx, "ctrl-4").as_deref(), Some("teams::OpenCalendar"));
    cx.update(|cx| {
        number_tabs(
            &[
                Some("Show Calls"),
                Some("Open Activity"),
                Some("Show Chats"),
            ],
            cx,
        )
    });
    cx.run_until_parked();
    assert_eq!(action(cx, "ctrl-1").as_deref(), Some("teams::OpenCallsTab"));
    assert_eq!(action(cx, "ctrl-2").as_deref(), Some("teams::OpenActivity"));
    assert_eq!(
        action(cx, "ctrl-4").as_deref(),
        Some("teams::OpenChannelsTab")
    );
    // An app of the bar has the number of its place too.
    cx.update(|cx| number_tabs(&[Some("Open Activity"), None, Some("Show Chats")], cx));
    cx.run_until_parked();
    assert_eq!(action(cx, "ctrl-2").as_deref(), Some("teams::OpenAppAt"));
    assert_eq!(action(cx, "ctrl-3").as_deref(), Some("teams::OpenChatsTab"));
    assert_eq!(action(cx, "ctrl-7").as_deref(), Some("teams::OpenAgents"));
    cx.update(|cx| number_tabs(&[], cx));
}
