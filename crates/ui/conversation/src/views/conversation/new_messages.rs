//! What happens in the conversation in front has no notification: a screen reader says it.
use std::time::Duration;

use app_ui_kit::spoken::announcement;
use gpui_kit::*;

use super::ConversationView;
use crate::app_state::MessagesInFront;
use crate::i18n::tr;
use crate::rows::{Delivery, MessageRow};

/// A screen reader reads the text after it was told about it, so it stays for a while.
const KEPT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct NewMessages {
    pub read_aloud: bool,
    said: Vec<Said>,
    count: u64,
    /// Texts that were on screen when another page covered the conversation.
    heard: Vec<String>,
}

struct Said {
    number: u64,
    words: String,
}

impl NewMessages {
    pub(super) fn elements(&self) -> impl Iterator<Item = impl IntoElement> {
        let said = self.said.iter();
        said.map(|said| announcement(("said", said.number), said.words.clone()))
    }

    /// What leaves the screen would be said again when it comes back.
    pub(super) fn forget_all(&mut self) {
        self.said.clear();
    }

    fn add(&mut self, words: String) -> u64 {
        self.count += 1;
        let number = self.count;
        self.said.push(Said { number, words });
        number
    }

    fn forget(&mut self, number: u64) {
        self.said.retain(|said| said.number != number);
    }
}

impl ConversationView {
    /// What still shows after another page went away is not said again.
    pub(super) fn is_news(&self, text: &str) -> bool {
        !self.new_messages.heard.iter().any(|heard| heard == text)
    }

    pub(super) fn remember_heard_texts(&mut self) {
        let shown = [&self.notice, &self.draft_error].into_iter().flatten();
        self.new_messages.heard = shown.cloned().collect();
    }

    /// A text that went away is news when it comes back.
    pub(super) fn forget_texts_that_left(&mut self) {
        let shown = [&self.notice, &self.draft_error];
        let heard = &mut self.new_messages.heard;
        heard.retain(|text| shown.contains(&&Some(text.clone())));
    }

    pub(super) fn say_new_messages(&mut self, messages: &MessagesInFront, cx: &mut Context<Self>) {
        if self.says_messages_of(&messages.conversation_id) {
            self.say(messages.words.clone(), cx);
        }
    }

    pub(super) fn say(&mut self, words: String, cx: &mut Context<Self>) {
        if !self.is_heard() {
            return;
        }
        let number = self.new_messages.add(words);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(KEPT).await;
            this.update(cx, |this, cx| {
                this.new_messages.forget(number);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The chat that opens now forgets what was said in the last one.
    pub(super) fn say_after_opening(&mut self, words: String, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        cx.defer(move |cx| {
            view.update(cx, |this, cx| this.say(words, cx)).ok();
        });
    }

    /// A message that waited for the connection fails without a notice. `known` are the messages
    /// that had failed before.
    pub(super) fn say_failed_sends(&mut self, known: &[String], cx: &mut Context<Self>) {
        if self.failed_sends().iter().any(|key| !known.contains(key)) {
            self.say(tr("message_row.send_failed"), cx);
        }
    }

    /// The open pane says the failures of its own thread.
    pub(super) fn failed_sends(&self) -> Vec<String> {
        let pane = self.pane_root();
        let failed = |row: &&MessageRow| {
            let in_pane = pane.is_some() && row.reply_root.as_deref() == pane;
            matches!(row.delivery, Delivery::Failed(_)) && !in_pane
        };
        let rows = self.pending.iter().filter(failed);
        rows.map(|row| row.key.clone()).collect()
    }

    /// The same conversation can be open in a window behind this one.
    fn is_heard(&self) -> bool {
        self.new_messages.read_aloud && self.window_active && !self.covered
    }

    /// The conversation says what arrives, not the pane beside it.
    pub(super) fn says_messages_of(&self, conversation_id: &str) -> bool {
        self.is_heard()
            && !self.in_pane
            && self.conversation_id().as_deref() == Some(conversation_id)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use chrono::Utc;
    use gpui_kit::{
        AnyWindowHandle, AppContext as _, Context, Entity, TestAppContext, WindowOptions,
    };
    use store::{OutboxRecord, OutboxTarget, Store};

    use crate::app_state::{AppState, Mode, Selection};
    use crate::outbox::outbox_record;
    use crate::rows::Delivery;
    use crate::views::composer::Outgoing;
    use crate::views::conversation::ConversationView;
    use crate::views::conversation::scheduled::ScheduledAction;

    const CHAT: &str = "19:chat";

    fn waiting_message(id: &str, thread: Option<&str>) -> OutboxRecord {
        let hello = Outgoing::from_markdown("Hello");
        let target = thread.map_or(OutboxTarget::Flat, |_| OutboxTarget::Thread);
        outbox_record(id, CHAT, target, thread, &hello, Utc::now()).unwrap()
    }

    /// In front, with a screen reader in use.
    fn open_chat(
        store: Arc<Store>,
        cx: &mut TestAppContext,
    ) -> (Entity<AppState>, AnyWindowHandle, Entity<ConversationView>) {
        cx.update(gpui_kit::init);
        let app = cx.new(|_| {
            let mut state = AppState::new(store, Mode::default());
            state.selection = Some(Selection::Chat(CHAT.into()));
            state
        });
        let shown = app.clone();
        let opened = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                window.activate_a11y_for_test();
                cx.new(|cx| ConversationView::new(shown, window, cx))
            })
        });
        let (window, view) = opened.unwrap();
        cx.run_until_parked();
        view.update(cx, |view, _| {
            (view.new_messages.read_aloud, view.window_active) = (true, true);
        });
        (app, window, view)
    }

    fn take_said(view: &Entity<ConversationView>, cx: &mut TestAppContext) -> Vec<String> {
        let said = view.update(cx, |view, _| std::mem::take(&mut view.new_messages.said));
        said.into_iter().map(|said| said.words).collect()
    }

    #[gpui_kit::test]
    fn a_waiting_message_that_fails_is_said_once(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        for id in ["old", "waiting", "other"] {
            store.put_outbox(&waiting_message(id, None)).unwrap();
        }
        store.mark_outbox_failed("old", "refused").unwrap();
        let (app, _, view) = open_chat(store.clone(), cx);
        let said_after_change = |cx: &mut TestAppContext| {
            app.update(cx, |state, cx| state.outbox_changed(CHAT.into(), cx));
            take_said(&view, cx).len()
        };
        assert_eq!(said_after_change(cx), 0, "an old failure is not news");
        store.mark_outbox_failed("waiting", "refused").unwrap();
        assert_eq!(said_after_change(cx), 1);
        assert_eq!(said_after_change(cx), 0);
    }

    #[gpui_kit::test]
    fn a_failed_change_is_said_in_its_own_chat_alone(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (app, _, view) = open_chat(store, cx);
        let scheduled = |id: &str, chat: &str| teams_core::ScheduledDraft {
            id: id.into(),
            client_message_id: id.into(),
            inner_thread_id: chat.into(),
            send_at: Utc::now() + Duration::from_secs(3600),
            html: "<p>Hello</p>".into(),
            properties: serde_json::json!({}),
            delivery_state: None,
        };
        // An older failure that still shows here.
        let mut edit = Outgoing::from_markdown("new text");
        edit.edit = Some(crate::views::composer::EditPreview {
            message_id: "older".into(),
            excerpt: String::new(),
            scheduled: Some(Utc::now()),
            post: false,
            kept: Default::default(),
        });
        app.update(cx, |state, _| {
            state.failed_edits.keep(CHAT, None, edit, false)
        });
        for (chat, said) in [(CHAT, 1), ("19:other", 0)] {
            let drafts = vec![scheduled("older", CHAT), scheduled("later", chat)];
            app.update(cx, |state, _| state.scheduled = drafts);
            view.update(cx, |view, cx| {
                view.fail_scheduled_change("later".into(), ScheduledAction::Delete, cx)
            });
            assert_eq!(take_said(&view, cx).len(), said, "{chat}");
        }
    }

    #[gpui_kit::test]
    fn a_notice_is_not_said_again_when_the_calendar_closes(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_, window, view) = open_chat(store, cx);
        let mut is_news =
            |change: &dyn Fn(&mut ConversationView, &mut Context<ConversationView>)| {
                view.update(cx, |view, cx| {
                    change(view, cx);
                    cx.notify();
                });
                cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap();
                view.read_with(cx, |view, _| view.is_news("Not sent"))
            };
        assert!(is_news(&|view, _| view.notice = Some("Not sent".into())));
        assert!(!is_news(&|view, cx| {
            view.set_covered(true, cx);
            view.set_covered(false, cx);
        }));
        is_news(&|view, _| view.notice = None);
        assert!(is_news(&|view, _| view.notice = Some("Not sent".into())));
    }

    #[gpui_kit::test]
    fn the_open_pane_says_its_failed_reply_alone(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_, window, view) = open_chat(store, cx);
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                let hello = Outgoing::from_markdown("Hello");
                for root in ["open", "closed"] {
                    let root = Some(root.to_owned());
                    let key = format!("reply-{root:?}");
                    view.push_pending(key, Utc::now(), &hello, root, cx);
                }
                for row in &mut view.pending {
                    row.delivery = Delivery::Failed("refused".into());
                }
                assert_eq!(view.failed_sends().len(), 2);
                view.open_thread_pane("open".into(), true, window, cx);
                assert_eq!(view.failed_sends().len(), 1);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_first_message_of_a_new_chat_that_fails_is_said(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_, window, view) = open_chat(store, cx);
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.enter_draft(window, cx);
                view.say("said in the last chat".into(), cx);
                view.show_failed_first_message("19:new".into(), window, cx);
            });
        })
        .unwrap();
        assert_eq!(take_said(&view, cx), ["Failed to send."]);
        view.read_with(cx, |view, _| {
            assert_eq!(view.conversation_id().as_deref(), Some("19:new"))
        });
    }
}
