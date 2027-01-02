//! What the accessibility tree says about the downloads.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::{AccessibleAction, Entity, TestAppContext, VisualTestContext};

use super::agent_cards_speech_tests::live_texts;
use super::chat_list_speech_tests::{node, nodes, press, spoken_texts};
use crate::app_state::AppState;
use crate::downloads::DownloadKey;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, mount};

fn key(name: &str) -> DownloadKey {
    DownloadKey::new("chat-1", name, "")
}

fn window(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (handle, state) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_a11y_for_test());
    collect(&mut visual, None);
    (visual, state)
}

fn begin(visual: &mut VisualTestContext, state: &Entity<AppState>, name: &str) {
    visual.update(|_, cx| {
        state.update(cx, |state, cx| {
            state.begin_download(key(name), name, "Design", cx)
        })
    });
    collect(visual, None);
}

fn finish(
    visual: &mut VisualTestContext,
    state: &Entity<AppState>,
    name: &str,
    outcome: Result<PathBuf, String>,
) {
    visual.update(|_, cx| {
        state.update(cx, |state, cx| {
            state.finish_download(&key(name), outcome, cx)
        })
    });
    collect(visual, None);
}

fn says(visual: &mut VisualTestContext, words: &str) -> bool {
    live_texts(visual).any(|text| text == words)
}

#[gpui_kit::test]
fn a_download_is_said_when_it_starts_and_ends(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, state) = window(cx);
    begin(&mut visual, &state, "a.pdf");
    assert!(says(&mut visual, "a.pdf, Saving"));
    begin(&mut visual, &state, "b.pdf");
    finish(&mut visual, &state, "a.pdf", Ok("/tmp/a.pdf".into()));
    assert!(says(&mut visual, "a.pdf, Saving"), "b.pdf still runs");
    finish(&mut visual, &state, "b.pdf", Err("HTTP 500".to_owned()));
    assert!(says(&mut visual, "Downloads, Saved: 1, Failed: 1"));
    visual.executor().advance_clock(Duration::from_secs(5));
    collect(&mut visual, None);
    assert!(!says(&mut visual, "Downloads, Saved: 1, Failed: 1"));
}

#[gpui_kit::test]
fn the_list_of_downloads_is_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, state) = window(cx);
    visual.update(|_, cx| state.update(cx, |state, cx| state.set_downloads_open(true, cx)));
    collect(&mut visual, None);
    node(&mut visual, "Heading", "Downloads");
    let empty = "Files from chats and channels that you download appear here.";
    assert!(spoken_texts(&mut visual).contains(&empty.to_owned()));

    for name in ["a.pdf", "b.pdf", "c.pdf"] {
        begin(&mut visual, &state, name);
    }
    finish(&mut visual, &state, "a.pdf", Ok("/tmp/a.pdf".into()));
    finish(&mut visual, &state, "b.pdf", Err("HTTP 500".to_owned()));
    visual.update(|_, cx| {
        state.update(cx, |state, cx| {
            state.set_download_progress(&key("c.pdf"), 40, cx)
        })
    });
    collect(&mut visual, None);
    let texts = spoken_texts(&mut visual);
    for row in [
        "a.pdf, Design, Saved",
        "b.pdf, Design, Save failed: HTTP 500",
        "c.pdf, Design, Saving: 40 %",
    ] {
        assert!(texts.contains(&row.to_owned()), "{row}: {texts:?}");
    }
    node(&mut visual, "Button", "Open: a.pdf");
    node(&mut visual, "Button", "Show in folder: a.pdf");

    press(&mut visual, "Close", AccessibleAction::Click);
    assert!(nodes(&mut visual, "Heading", "Downloads").is_empty());
}
