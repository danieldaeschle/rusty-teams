//! What the accessibility tree says about messages that appear on their own.

use std::time::Instant;

use gpui_kit::{
    AccessibleAction, AnyElement, Context, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, TestAppContext, VisualTestContext, Window, div,
};
use serde_json::Value;

use super::button_speech_tests::mute_controls;
use super::chat_list_speech_tests::{change, node, offers, press, spoken_texts, tree};
use super::connection_banner::render_pending_call_banner;
use super::message_speech_tests::opened;
use crate::app_state::Selection;
use crate::connection_banner::BannerKind;
use crate::demo::RELEASE_CHAT;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::collect;
use crate::notice::NoticeAction;

/// The elements that a screen reader says when they appear with this text.
fn news(visual: &mut VisualTestContext, text: &str) -> Vec<Value> {
    let nodes = tree(visual).into_values();
    let said = nodes.filter(|node| {
        node["aria"]["live"] == "Polite"
            && (node["aria"]["value"].as_str()).is_some_and(|value| value.contains(text))
    });
    said.map(|node| node["accesskit_id"].clone()).collect()
}

#[gpui_kit::test]
fn a_result_is_said_each_time(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, Selection::Chat(RELEASE_CHAT.into()), 1280.);
    let raise = |visual: &mut VisualTestContext| {
        change(visual, &app, |state, cx| {
            let undo = NoticeAction::new("Undo", |_, _| {});
            state.raise_notice("Chat hidden".into(), Some(undo), cx)
        });
        collect(visual, None);
        let said = news(visual, "Chat hidden");
        assert_eq!(said.len(), 1);
        said
    };
    let first = raise(&mut visual);
    assert!(offers(&node(&mut visual, "Button", "Undo"), "Click"));
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());

    change(&mut visual, &app, |state, cx| state.dismiss_notice(cx));
    let closing = news(&mut visual, "Chat hidden");
    assert_eq!(closing, Vec::<Value>::new(), "said again while it closes");
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(1));
    collect(&mut visual, None);
    assert_eq!(news(&mut visual, "Chat hidden"), Vec::<Value>::new());
    assert_ne!(first, raise(&mut visual));
}

#[gpui_kit::test]
fn a_lost_sign_in_is_said_with_its_button(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, Selection::Chat(RELEASE_CHAT.into()), 1280.);
    change(&mut visual, &app, |state, cx| {
        let banner = &mut state.connection_banner;
        banner.update(Some(BannerKind::SignIn), Instant::now());
        cx.notify();
    });
    let banner = app.read_with(&visual, |state, _| state.connection_banner_text().unwrap());
    assert_eq!(news(&mut visual, &banner.text).len(), 1);
    if let Some(action) = banner.action {
        assert!(offers(&node(&mut visual, "Button", &action), "Click"));
    }
}

struct PendingCalls {
    answers: Vec<&'static str>,
}

const KIND: &str = "Incoming audio call";
const WARNING: &str = "Answering ends your current call";

impl PendingCalls {
    fn banner(
        &self,
        ring_id: u64,
        caller: &str,
        [decline, accept]: [&'static str; 2],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        render_pending_call_banner(
            ring_id,
            0.,
            caller.into(),
            KIND,
            Some(WARNING.into()),
            decline.into(),
            accept,
            cx.listener(move |this, _, _, _| this.answers.push(decline)),
            cx.listener(move |this, _, _, _| this.answers.push(accept)),
        )
        .into_any_element()
    }
}

impl Render for PendingCalls {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mara = self.banner(1, "Mara Lindqvist", ["Decline Mara", "Accept Mara"], cx);
        let jonas = self.banner(2, "Jonas Weber", ["Decline Jonas", "Accept Jonas"], cx);
        div().id("calls").child(mara).child(jonas)
    }
}

#[gpui_kit::test]
fn two_quiet_calls_say_who_calls_and_can_be_answered(cx: &mut TestAppContext) {
    let (calls, visual) = cx.add_window_view(|_, _| PendingCalls { answers: vec![] });
    visual.update(|window, _| window.activate_a11y_for_test());
    collect(visual, None);
    for caller in ["Mara Lindqvist", "Jonas Weber"] {
        node(visual, "Group", caller);
        assert!(spoken_texts(visual).iter().any(|text| text == caller));
        let words = format!("{caller}, {KIND}, {WARNING}");
        assert_eq!(news(visual, &words).len(), 1);
    }
    press(visual, "Decline Jonas", AccessibleAction::Click);
    press(visual, "Accept Mara", AccessibleAction::Click);
    calls.read_with(visual, |calls, _| {
        assert_eq!(calls.answers, ["Decline Jonas", "Accept Mara"])
    });
}
