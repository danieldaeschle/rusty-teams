//! What the accessibility tree says about the cards of new messages and of agents.

use std::time::Duration;

use app_desktop::notify::platform::system_quiet;
use gpui_kit::{AccessibleAction, AppContext as _, Entity, TestAppContext, VisualTestContext};
use mcp::NewProposal;

use super::chat_list_speech_tests::{node, nodes, offers, press, spoken_texts, tree};
use super::dialog_speech_tests::focused;
use crate::activity_center::ActivityCenter;
use crate::agent_api;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, mount_with};
use crate::notify::{InAppNotifications, NotificationCenter};

const SENDER: &str = "Mara Lindqvist";
const MESSAGE: &str = "This is a test notification.";
const NEWS: &str = "Mara Lindqvist, Direct, This is a test notification.";
const NO_TIME: Duration = Duration::ZERO;
const FADE_STEP: Duration = Duration::from_millis(50);
const CHAT: &str = "demo-chat-meeting-standup";
const OTHER_CHAT: &str = "demo-chat-meeting-retro";

/// The cards inside the window, as the setting for it draws them.
fn cards(cx: &mut TestAppContext) -> (VisualTestContext, Entity<NotificationCenter>) {
    let (_, app) = mount_with(cx, true);
    let mut center = None;
    let (handle, _) = cx.update(|cx| {
        gpui_kit::open_window(Default::default(), cx, |window, cx| {
            let activity = cx.new(|cx| ActivityCenter::new(app.clone(), window, cx));
            let cards = cx.new(|cx| NotificationCenter::new(app, activity, window, cx));
            cards.update(cx, |cards, cx| {
                cards.update_settings(cx, |settings| settings.in_app_only = true)
            });
            center = Some(cards.clone());
            cx.new(|cx| InAppNotifications::new(cards, cx))
        })
        .unwrap()
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_a11y_for_test());
    collect(&mut visual, None);
    (visual, center.unwrap())
}

/// The demo's own messages come a moment after its start. Three of them leave no room for another
/// card.
fn cards_after_the_demo(
    cx: &mut TestAppContext,
) -> (VisualTestContext, Entity<NotificationCenter>) {
    let (mut visual, center) = cards(cx);
    visual.executor().advance_clock(Duration::from_secs(5));
    collect(&mut visual, None);
    visual.update(|_, cx| center.update(cx, |center, cx| center.hide_all(cx)));
    wait_until(&mut visual, FADE_STEP, |visual| {
        nodes(visual, "Heading", "Retro-Team").is_empty()
    });
    (visual, center)
}

fn message_arrives(visual: &mut VisualTestContext, center: &Entity<NotificationCenter>) {
    visual.update(|_, cx| center.update(cx, |center, cx| center.send_test_notification(cx)));
    collect(visual, None);
}

fn agent_asks(visual: &mut VisualTestContext, conversation: &str) {
    let hub = visual.update(|_, cx| agent_api::hub(cx).unwrap());
    let proposal = NewProposal {
        agent: Some("claude".to_owned()),
        conversation_id: conversation.to_owned(),
        text: "Done".to_owned(),
        ..NewProposal::default()
    };
    hub.add_proposal(proposal).unwrap();
    collect(visual, None);
}

fn click(visual: &mut VisualTestContext, name: &str) {
    assert!(offers(&node(visual, "Button", name), "Click"), "{name}");
    press(visual, name, AccessibleAction::Click);
}

/// Agents ask from another thread, and a card fades out in real time.
#[track_caller]
fn wait_until(
    visual: &mut VisualTestContext,
    clock_step: Duration,
    done: impl Fn(&mut VisualTestContext) -> bool,
) {
    for _ in 0..60 {
        if done(visual) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
        visual.executor().advance_clock(clock_step);
        collect(visual, None);
    }
    panic!("{:#?}", spoken_texts(visual));
}

/// The node of what is said now. The same words are said again only by another one.
fn node_that_says(visual: &mut VisualTestContext, words: &str) -> String {
    let live = |node: &serde_json::Value| {
        node["aria"]["live"] == "Polite" && node["aria"]["value"] == words
    };
    let found: Vec<String> = tree(visual)
        .into_values()
        .filter(live)
        .map(|node| node["accesskit_id"].to_string())
        .collect();
    assert_eq!(found.len(), 1, "{words}");
    found[0].clone()
}

#[gpui_kit::test]
fn a_new_message_is_said_and_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, center) = cards(cx);
    message_arrives(&mut visual, &center);
    assert!(offers(&node(&mut visual, "Group", SENDER), "Click"));
    node(&mut visual, "Heading", SENDER);
    assert!(spoken_texts(&mut visual).contains(&MESSAGE.to_owned()));
    let first = node_that_says(&mut visual, NEWS);

    message_arrives(&mut visual, &center);
    let several = "Mara Lindqvist, Direct, 2 new, This is a test notification.";
    let second = node_that_says(&mut visual, several);
    assert_ne!(second, first);
    assert!(spoken_texts(&mut visual).contains(&"2 new".to_owned()));

    assert!(offers(
        &node(&mut visual, "Button", "Mark as read"),
        "Click"
    ));
    click(&mut visual, "Close");
    wait_until(&mut visual, FADE_STEP, |visual| {
        nodes(visual, "Group", SENDER).is_empty()
    });
}

#[gpui_kit::test]
fn a_message_is_answered_from_its_card(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, center) = cards(cx);
    message_arrives(&mut visual, &center);
    click(&mut visual, "Reply");
    let field = "Reply, Mara Lindqvist";
    assert_eq!(focused(&mut visual)["label"], field);
    assert_eq!(node(&mut visual, "Button", "Send")["disabled"], true);
    visual.simulate_input("On my way");
    click(&mut visual, "Send");
    node_that_says(&mut visual, "Sent to Mara Lindqvist");
}

#[gpui_kit::test]
fn a_reply_that_fails_again_says_so_again(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, center) = cards(cx);
    message_arrives(&mut visual, &center);
    let app = center.read_with(&visual, |center, _| center.app().clone());
    app.update(&mut visual, |state, _| {
        state.mode.demo = false;
        state.mode.read_only = true;
    });
    click(&mut visual, "Reply");
    visual.simulate_input("On my way");
    click(&mut visual, "Send");
    let failure = "Couldn't send";
    let first = node_that_says(&mut visual, failure);
    click(&mut visual, "Retry");
    assert_ne!(node_that_says(&mut visual, failure), first);
}

#[gpui_kit::test]
fn a_reaction_needs_no_mouse_and_no_reply(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, center) = cards(cx);
    message_arrives(&mut visual, &center);
    click(&mut visual, "Choose an emoji");
    node(&mut visual, "Button", "👍");
    click(&mut visual, "Choose an emoji");
    assert!(nodes(&mut visual, "Button", "👍").is_empty());
    click(&mut visual, "Choose an emoji");
    click(&mut visual, "👍");
    node_that_says(&mut visual, "👍, Mara Lindqvist");
}

#[gpui_kit::test]
fn a_message_gets_a_reaction_from_its_card(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, center) = cards(cx);
    message_arrives(&mut visual, &center);
    click(&mut visual, "Reply");
    click(&mut visual, "Choose an emoji");
    assert!(offers(&node(&mut visual, "Button", "👍"), "Click"));
    let sending = visual.update(|window, cx| {
        window.request_a11y_action_for_test("👍", AccessibleAction::Click, cx);
        let card = center.read(cx).model(1).unwrap();
        format!("{:?}", card.reaction)
    });
    assert_eq!(sending, "Sending");
    collect(&mut visual, None);
    node_that_says(&mut visual, "👍, Mara Lindqvist");
    assert!(nodes(&mut visual, "Button", "👍").is_empty());
}

#[gpui_kit::test]
fn what_an_agent_asks_elsewhere_is_said_and_read(cx: &mut TestAppContext) {
    // A quiet system shows no card of an agent, as on the Windows machine of the CI.
    if system_quiet() {
        return;
    }
    let _english = locale_test_lock();
    let (mut visual, _) = cards_after_the_demo(cx);
    let title = "Claude proposes a reply";
    let shows = |count| {
        move |visual: &mut VisualTestContext| nodes(visual, "Heading", title).len() == count
    };
    agent_asks(&mut visual, CHAT);
    wait_until(&mut visual, NO_TIME, shows(1));
    node_that_says(&mut visual, "Claude proposes a reply, Daily standup, Done");
    let texts = spoken_texts(&mut visual);
    assert!(texts.contains(&"Daily standup".to_owned()), "{texts:?}");
    assert!(offers(&node(&mut visual, "Button", "Review"), "Click"));

    agent_asks(&mut visual, OTHER_CHAT);
    wait_until(&mut visual, NO_TIME, shows(2));
    click(&mut visual, "Hide all");
    wait_until(&mut visual, FADE_STEP, shows(0));
}

#[gpui_kit::test]
fn messages_of_groups_and_channels_say_where_they_are(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = cards(cx);
    // The demo's own messages come a moment after its start.
    visual.executor().advance_clock(Duration::from_secs(5));
    collect(&mut visual, None);
    let group = "Retro-Team, Group, 5 people, Priya: Please add topics by 5 pm.";
    node_that_says(&mut visual, group);
    let channel = "Mara Lindqvist, Platform > Releases, Mention, Mara: @Jonas can you approve the merge? The pipeline is waiting :team-party:";
    node_that_says(&mut visual, channel);
    let texts = spoken_texts(&mut visual);
    for text in ["Group, 5 people", "Mention", "Platform > Releases"] {
        assert!(texts.iter().any(|it| it == text), "{text}: {texts:?}");
    }
}
