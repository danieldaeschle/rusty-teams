//! What the accessibility tree says about the cards on which an agent asks for something.

use gpui_kit::{AccessibleAction, Entity, TestAppContext, VisualTestContext, px, size};
use mcp::{FreeWritingAsk, NewProposal, ReviewedChange};
use store::{GifRecord, MessageImportance};

use super::chat_list_speech_tests::{change, node, nodes, offers, press, spoken_texts, tree};
use crate::agent_api;
use crate::app_state::{AppState, Selection};
use crate::demo::RELEASE_CHAT;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, mount_with};

const ONE_REACTION: &str = "demo-chat-mara";
const QUIET_CHAT: &str = "demo-chat-meeting-standup";
const CHANNEL: &str = "demo-channel-1-3";
const QUIET_CHANNEL: &str = "demo-channel-1-1";

/// The demo in front with this chat or channel open, and what its agents ask there.
fn opened(cx: &mut TestAppContext, selection: Selection) -> (VisualTestContext, Entity<AppState>) {
    let (handle, app) = mount_with(cx, true);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(3000.)));
    visual.update(|window, _| {
        window.activate_a11y_for_test();
        window.activate_window();
    });
    open(&mut visual, &app, selection);
    (visual, app)
}

fn open(visual: &mut VisualTestContext, app: &Entity<AppState>, selection: Selection) {
    change(visual, app, |state, cx| state.select(selection, cx));
    collect(visual, None);
}

fn chat(id: &str) -> Selection {
    Selection::Chat(id.into())
}

fn click(visual: &mut VisualTestContext, name: &str) {
    assert!(offers(&node(visual, "Button", name), "Click"), "{name}");
    press(visual, name, AccessibleAction::Click);
    collect(visual, None);
}

fn open_tab(visual: &mut VisualTestContext, name: &str) {
    assert_eq!(nodes(visual, "Tab", name).len(), 1, "{name}");
    press(visual, name, AccessibleAction::Click);
    collect(visual, None);
}

fn propose(visual: &mut VisualTestContext, new: NewProposal) {
    let hub = visual.update(|_, cx| agent_api::hub(cx).unwrap());
    let agent = Some("claude".to_owned());
    hub.add_proposal(NewProposal { agent, ..new }).unwrap();
    collect(visual, None);
}

fn propose_change(visual: &mut VisualTestContext, conversation: &str, change: ReviewedChange) {
    let hub = visual.update(|_, cx| agent_api::hub(cx).unwrap());
    let agent = Some("claude".to_owned());
    hub.propose_change(conversation.into(), change, agent)
        .unwrap();
    collect(visual, None);
}

pub(super) fn live_texts(visual: &mut VisualTestContext) -> impl Iterator<Item = String> {
    tree(visual)
        .into_values()
        .filter(|node| node["aria"]["live"] == "Polite")
        .filter_map(|node| node["aria"]["value"].as_str().map(str::to_owned))
}

/// What is said by itself about an agent, but for the notice of the demo's meeting.
fn said(visual: &mut VisualTestContext) -> Vec<String> {
    let live = live_texts(visual);
    let is_meeting = |words: &String| words.starts_with("Claude proposes a meeting");
    live.filter(|words| words.contains("Claude") && !is_meeting(words))
        .collect()
}

fn assert_reads(visual: &mut VisualTestContext, wanted: &[&str]) {
    let texts = spoken_texts(visual);
    for text in wanted {
        assert!(texts.iter().any(|it| it == text), "{text}: {texts:#?}");
    }
}

#[gpui_kit::test]
fn the_card_of_a_reply_is_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = opened(cx, chat(RELEASE_CHAT));
    let title = "Claude proposes a reply - 1 min ago";
    assert_eq!(nodes(&mut visual, "Heading", title).len(), 1);
    assert_eq!(said(&mut visual), ["Claude proposes a reply"]);
    assert_reads(
        &mut visual,
        &[
            "I ran the regression suite on staging: 412 passed, 0 failed. The release candidate is good to ship, @Mara Lindqvist.",
            "Mentions: Mara Lindqvist",
            r"C:\Projects\Release 43\Release notes.md, 51 B",
            r"C:\Projects\Release 43\Regression summary.png, 169 KB",
        ],
    );
}

#[gpui_kit::test]
fn the_card_of_a_post_says_its_subject_and_list(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = opened(cx, Selection::Channel(CHANNEL.into()));
    let subject = "Release 43 checklist";
    assert_eq!(nodes(&mut visual, "Heading", subject).len(), 1);
    let list = "Changelog reviewed\nStaging smoke test green\nRollback plan in the runbook";
    assert_reads(&mut visual, &[list]);
    let discard = nodes(&mut visual, "Button", "Discard");
    assert_eq!(discard.len(), 2, "the button and the cross");
}

#[gpui_kit::test]
fn a_draft_that_arrives_is_said_once(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, chat(QUIET_CHAT));
    assert_eq!(said(&mut visual), Vec::<String>::new());
    let draft = |text: &str| NewProposal {
        conversation_id: QUIET_CHAT.into(),
        text: text.into(),
        free_writing_ask: Some(FreeWritingAsk {
            minutes: 15,
            reason: "to post the results".into(),
        }),
        ..NewProposal::default()
    };
    propose(&mut visual, draft("First"));
    assert_eq!(said(&mut visual), ["Claude proposes a reply"]);
    assert_reads(
        &mut visual,
        &[
            "First",
            "Claude asks to keep writing here without review for 15 min: to post the results",
        ],
    );
    assert!(offers(
        &node(&mut visual, "Button", "Send and allow for 15 min"),
        "Click"
    ));
    collect(&mut visual, None);
    assert_eq!(said(&mut visual).len(), 1);

    open(&mut visual, &app, chat(ONE_REACTION));
    open(&mut visual, &app, chat(QUIET_CHAT));
    assert_eq!(said(&mut visual), ["Claude proposes a reply"]);
}

#[gpui_kit::test]
fn what_goes_with_a_draft_is_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = opened(cx, chat(QUIET_CHAT));
    let gif = |title: &str| GifRecord {
        url: "https://example.com/party.gif".into(),
        title: title.into(),
        width: 100,
        height: 100,
    };
    let draft = NewProposal {
        conversation_id: QUIET_CHAT.into(),
        text: "Done".into(),
        importance: MessageImportance::High,
        gif: Some(gif("Party")),
        ..NewProposal::default()
    };
    propose(&mut visual, draft.clone());
    assert_eq!(nodes(&mut visual, "Image", "Party").len(), 1);
    assert_reads(&mut visual, &["IMPORTANT!", "Done"]);

    let gif = Some(gif(""));
    propose(&mut visual, NewProposal { gif, ..draft });
    assert_eq!(nodes(&mut visual, "Image", "Image").len(), 1);
}

#[gpui_kit::test]
fn the_address_behind_other_words_is_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = opened(cx, chat(QUIET_CHAT));
    let draft = NewProposal {
        conversation_id: QUIET_CHAT.into(),
        text: "See [https://bank.test](https://other.test)".into(),
        ..NewProposal::default()
    };
    propose(&mut visual, draft);
    let words = "See https://bank.test\nhttps://bank.test: https://other.test";
    assert_reads(&mut visual, &[words]);
}

#[gpui_kit::test]
fn a_draft_that_fails_again_says_so_again(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = opened(cx, chat(QUIET_CHAT));
    let draft = NewProposal {
        conversation_id: QUIET_CHAT.into(),
        text: "First".into(),
        send_at: Some(chrono::Utc::now() + chrono::Duration::days(1)),
        ..NewProposal::default()
    };
    propose(&mut visual, draft);
    click(&mut visual, "Schedule message");
    let failure = "Could not send - read-only mode";
    let times = |visual: &mut VisualTestContext| {
        live_texts(visual).filter(|words| *words == failure).count()
    };
    assert_eq!(times(&mut visual), 1);
    click(&mut visual, "Retry");
    assert_eq!(times(&mut visual), 2);
}

#[gpui_kit::test]
fn a_draft_waits_to_be_said_while_another_tab_hides_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = opened(cx, Selection::Channel(QUIET_CHANNEL.into()));
    open_tab(&mut visual, "Shared");
    let draft = NewProposal {
        conversation_id: QUIET_CHANNEL.into(),
        text: "First".into(),
        ..NewProposal::default()
    };
    propose(&mut visual, draft);
    assert_eq!(said(&mut visual), Vec::<String>::new());
    open_tab(&mut visual, "Posts");
    assert_eq!(said(&mut visual), ["Claude proposes a reply"]);
}

#[gpui_kit::test]
fn a_draft_waits_to_be_said_until_the_window_is_in_front(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = opened(cx, chat(QUIET_CHAT));
    visual.deactivate_window();
    let draft = NewProposal {
        conversation_id: QUIET_CHAT.into(),
        text: "First".into(),
        ..NewProposal::default()
    };
    propose(&mut visual, draft);
    assert_eq!(said(&mut visual), Vec::<String>::new());
    visual.update(|window, _| window.activate_window());
    collect(&mut visual, None);
    assert_eq!(said(&mut visual), ["Claude proposes a reply"]);
}

#[gpui_kit::test]
fn changes_asked_of_an_agent_are_said_and_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = opened(cx, chat(QUIET_CHAT));
    let draft = NewProposal {
        conversation_id: QUIET_CHAT.into(),
        text: "First".into(),
        ..NewProposal::default()
    };
    propose(&mut visual, draft);
    click(&mut visual, "Request changes");
    let field = nodes(&mut visual, "TextInput", "Request changes");
    assert_eq!(field.len(), 1);
    visual.simulate_input("Shorter");
    click(&mut visual, "Send to Claude");
    let status = "Claude is not connected: Shorter";
    assert!(said(&mut visual).contains(&status.to_owned()));
    assert_reads(&mut visual, &["First"]);
    click(&mut visual, "Dismiss");
    assert!(nodes(&mut visual, "Button", "Write it myself").is_empty());
}

#[gpui_kit::test]
fn the_card_of_a_change_is_said_and_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = opened(cx, chat(QUIET_CHAT));
    let rename = ReviewedChange::Rename("Standup crew".into());
    propose_change(&mut visual, QUIET_CHAT, rename);
    let title = said(&mut visual).pop().expect("a change");
    assert!(title.starts_with("Claude proposes: "), "{title}");
    assert_eq!(nodes(&mut visual, "Group", &title).len(), 1);
    let heading = format!("{title} - just now");
    assert_eq!(nodes(&mut visual, "Heading", &heading).len(), 1);
    assert_reads(&mut visual, &["Standup crew"]);
    click(&mut visual, "Discard");
    assert!(nodes(&mut visual, "Group", &title).is_empty());
}

#[gpui_kit::test]
fn what_an_agent_asks_of_a_message_is_said_and_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = opened(cx, chat(ONE_REACTION));
    let news = said(&mut visual);
    assert_eq!(news.len(), 1, "{news:?}");
    assert!(
        news[0].starts_with("Claude proposes a reaction, "),
        "{news:?}"
    );
    assert_reads(&mut visual, &["Claude: 👍"]);
    let message = "Let's sync live, here is the meeting: Join the Teams meeting";
    for button in ["Accept", "Discard"] {
        let name = format!("{button}, Claude: 👍, {message}");
        assert!(offers(&node(&mut visual, "Button", &name), "Click"));
    }
    click(&mut visual, &format!("Discard, Claude: 👍, {message}"));
    let accept = format!("Accept, Claude: 👍, {message}");
    assert!(nodes(&mut visual, "Button", &accept).is_empty());
}
