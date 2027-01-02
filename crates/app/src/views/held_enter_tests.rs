//! Enter that is still held from opening a chat or from picking a name or a chat sends nothing.
//! Also what closes the forward dialog while it sends.

use gpui_kit::{
    AccessibleAction, Entity, KeyDownEvent, KeyUpEvent, Keystroke, TestAppContext,
    VisualTestContext, point, px,
};
use state::outgoing::Outgoing;
use state::stored_outgoing;

use super::chat_list_speech_tests::{
    change, combined_list, nodes, press, row_with_the_keyboard, rows_until_the_end, spoken_texts,
};
use super::forward_dialog::FORWARD_CARD_TAG;
use crate::app_state::{AppState, Selection, test_engine};
use crate::i18n::locale_test_lock;

const CHAT: &str = "demo-chat-release";
const OTHER_CHAT: &str = "demo-chat-mara";
const DRAFT: &str = "Not finished yet";
const NOTHING_SENT: &str = "nothing was sent";
const REPEATS: usize = 4;

/// The demo refuses to send and says so.
fn tried_to_send(visual: &mut VisualTestContext) -> bool {
    let texts = spoken_texts(visual);
    texts.iter().any(|text| text.contains(NOTHING_SENT))
}

fn message_box(visual: &mut VisualTestContext) -> String {
    let field = nodes(visual, "MultilineTextInput", "Type a message").remove(0);
    field["value"].as_str().unwrap_or_default().to_owned()
}

fn save_draft(store: &store::Store) {
    let draft = stored_outgoing::encode(&Outgoing::from_markdown(DRAFT)).unwrap();
    let record = store::DraftRecord {
        conversation_id: CHAT.to_owned(),
        payload: draft.payload,
        preview: DRAFT.to_owned(),
        images: draft.images,
        updated_at: chrono::Utc::now(),
    };
    store.save_draft(&record).unwrap();
}

fn open(visual: &mut VisualTestContext, app: &Entity<AppState>, chat: &str) {
    let chat = Selection::Chat(chat.to_owned());
    change(visual, app, |state, cx| state.select(chat, cx));
}

fn assert_open(visual: &VisualTestContext, app: &Entity<AppState>, chat: &str) {
    let open = app.read_with(visual, |state, _| state.selection.clone());
    assert_eq!(open, Some(Selection::Chat(chat.to_owned())));
}

fn key_down(visual: &mut VisualTestContext, is_held: bool) {
    visual.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse("enter").unwrap(),
        is_held,
        prefer_character_input: false,
    });
    visual.run_until_parked();
}

fn hold_enter(visual: &mut VisualTestContext) {
    key_down(visual, false);
    for _ in 0..REPEATS {
        key_down(visual, true);
    }
    let keystroke = Keystroke::parse("enter").unwrap();
    visual.simulate_event(KeyUpEvent { keystroke });
    visual.run_until_parked();
}

/// The ring goes to the row of the chat with the draft, while another chat is open.
fn go_to_the_row_of_the_draft(visual: &mut VisualTestContext, app: &Entity<AppState>) {
    open(visual, app, CHAT);
    visual.simulate_keystrokes("ctrl-l");
    let row = row_with_the_keyboard(visual);
    open(visual, app, OTHER_CHAT);
    app.read_with(visual, |state, _| save_draft(&state.store));
    visual.simulate_keystrokes("ctrl-l");
    rows_until_the_end(visual, "up");
    while row_with_the_keyboard(visual) != row {
        visual.simulate_keystrokes("down");
    }
}

fn search_for_the_chat(visual: &mut VisualTestContext, app: &Entity<AppState>) {
    open(visual, app, OTHER_CHAT);
    app.read_with(visual, |state, _| save_draft(&state.store));
    visual.simulate_keystrokes("ctrl-k");
    visual.simulate_input("Release pl");
    visual.run_until_parked();
}

#[gpui_kit::test]
fn a_held_enter_opens_the_chat_and_keeps_its_draft(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for find_the_chat in [go_to_the_row_of_the_draft, search_for_the_chat] {
        let (mut visual, app) = combined_list(cx);
        find_the_chat(&mut visual, &app);
        hold_enter(&mut visual);
        assert_open(&visual, &app, CHAT);
        assert!(!tried_to_send(&mut visual));
        assert_eq!(message_box(&mut visual), DRAFT);
        key_down(&mut visual, false);
        assert!(tried_to_send(&mut visual), "the next Enter sends");
    }
}

#[gpui_kit::test]
fn a_held_enter_picks_a_name_and_does_not_send_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = combined_list(cx);
    open(&mut visual, &app, OTHER_CHAT);
    open(&mut visual, &app, CHAT);
    visual.simulate_input("Thanks @Mar");
    visual.run_until_parked();
    hold_enter(&mut visual);
    let text = message_box(&mut visual);
    assert!(text.contains("Mara Lindqvist"), "{text}");
    assert!(!tried_to_send(&mut visual));
    key_down(&mut visual, false);
    assert!(tried_to_send(&mut visual), "the next Enter sends");
}

#[gpui_kit::test]
fn a_held_enter_picks_a_chat_and_does_not_forward_to_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = combined_list(cx);
    open(&mut visual, &app, OTHER_CHAT);
    change(&mut visual, &app, |state, cx| {
        state.mode.read_only = false;
        let message = state.store.messages(OTHER_CHAT, None, 1).unwrap().remove(0);
        state.request_forward(OTHER_CHAT, &message.message_id, cx);
    });
    assert!(visual.debug_bounds(FORWARD_CARD_TAG).is_some());
    visual.simulate_input("Release pl");
    visual.run_until_parked();
    hold_enter(&mut visual);
    assert!(visual.debug_bounds(FORWARD_CARD_TAG).is_some());
    key_down(&mut visual, false);
    assert!(
        visual.debug_bounds(FORWARD_CARD_TAG).is_none(),
        "the next Enter forwards"
    );
}

/// Once the dialog is gone nobody hears of a failure, and the comment is lost.
#[gpui_kit::test]
fn the_forward_dialog_waits_while_it_sends(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    // The engine of the test works on a thread of its own.
    cx.executor().allow_parking();
    let close: [(&str, fn(&mut VisualTestContext)); 4] = [
        ("escape", |visual| visual.simulate_keystrokes("escape")),
        ("cancel", |visual| {
            press(visual, "Cancel", AccessibleAction::Click)
        }),
        ("close", |visual| {
            let card = visual.debug_bounds(FORWARD_CARD_TAG).unwrap();
            let button = card.top_right() + point(px(-30.), px(34.));
            visual.simulate_click(button, Default::default());
        }),
        ("backdrop", |visual| {
            visual.simulate_click(point(px(4.), px(300.)), Default::default())
        }),
    ];
    let (mut visual, app) = combined_list(cx);
    open(&mut visual, &app, OTHER_CHAT);
    let pick_a_chat = |visual: &mut VisualTestContext| {
        change(visual, &app, |state, cx| {
            state.mode.read_only = false;
            state.engine = Some(test_engine(state.store.clone()));
            let message = state.store.messages(OTHER_CHAT, None, 1).unwrap().remove(0);
            state.request_forward(OTHER_CHAT, &message.message_id, cx);
        });
        visual.simulate_input("Release pl");
        visual.run_until_parked();
        key_down(visual, false);
    };
    let is_open = |visual: &mut VisualTestContext| {
        visual.run_until_parked();
        visual.debug_bounds(FORWARD_CARD_TAG).is_some()
    };
    for (way, close) in close {
        pick_a_chat(&mut visual);
        assert!(is_open(&mut visual));
        close(&mut visual);
        assert!(!is_open(&mut visual), "{way} closes it before it sends");
    }
    pick_a_chat(&mut visual);
    key_down(&mut visual, false);
    for (way, close) in close {
        close(&mut visual);
        assert!(is_open(&mut visual), "{way} closes it while it sends");
    }
}

#[gpui_kit::test]
fn a_file_is_not_forwarded_to_somebody_outside(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    const REFUSED: &str = "You can't forward files to people outside your org";
    for (with_file, outside) in [(true, true), (true, false), (false, true)] {
        let (mut visual, app) = combined_list(cx);
        open(&mut visual, &app, CHAT);
        change(&mut visual, &app, |state, cx| {
            state.mode.read_only = false;
            if outside {
                let organization = Some("Example Corp".to_owned());
                (state.directory.external).insert(crate::demo::MARA_ID.into(), organization);
            }
            let messages = state.store.messages(CHAT, None, 50).unwrap();
            let message = (messages.iter())
                .find(|message| state::message_actions::has_files(message) == with_file)
                .unwrap();
            state.request_forward(CHAT, &message.message_id, cx);
        });
        visual.simulate_input("Mara");
        visual.run_until_parked();
        hold_enter(&mut visual);
        let refused = with_file && outside;
        let said = spoken_texts(&mut visual).iter().any(|text| text == REFUSED);
        assert_eq!(said, refused);
        for _ in 0..2 {
            hold_enter(&mut visual);
        }
        let still_open = visual.debug_bounds(FORWARD_CARD_TAG).is_some();
        assert_eq!(still_open, refused, "file {with_file}, outside {outside}");
    }
}
