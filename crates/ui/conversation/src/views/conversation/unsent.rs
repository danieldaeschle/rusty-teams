use gpui_kit::*;

use super::ConversationView;

/// Every conversation of the app: the main one of each org, Saved, calls and pop-outs.
#[derive(Default)]
struct OpenConversations(Vec<WeakEntity<ConversationView>>);

impl Global for OpenConversations {}

pub(super) fn remember_conversation(view: WeakEntity<ConversationView>, cx: &mut App) {
    let open = &mut cx.default_global::<OpenConversations>().0;
    open.retain(|view| view.is_upgradable());
    open.push(view);
}

/// Whether restarting now would lose or interrupt a message in any conversation.
pub fn any_unsent_message(cx: &App) -> bool {
    let open = cx.try_global::<OpenConversations>();
    let mut views = open
        .into_iter()
        .flat_map(|open| &open.0)
        .filter_map(WeakEntity::upgrade);
    views.any(|view| view.read(cx).has_unsent_message(cx))
}

impl ConversationView {
    /// Out of sight, a stored draft is no reason to wait: it comes back after the restart.
    fn has_unsent_message(&self, cx: &App) -> bool {
        let composer = self.composer.read(cx);
        let unsent = if self.is_out_of_sight(cx) {
            composer.has_unstored_content(cx)
        } else {
            !composer.is_empty(cx)
        };
        unsent || self.has_unsent_reply(cx) || self.send_in_flight() || self.has_draft_pending()
    }

    fn is_out_of_sight(&self, cx: &App) -> bool {
        self.covered || !(self.popped_out || self.app.read(cx).shown)
    }

    /// Replies under a channel post are kept only in memory, also after their editor closes.
    fn has_unsent_reply(&self, cx: &App) -> bool {
        let editor = self.reply_root.as_ref().and(self.reply_composer.as_ref());
        editor.is_some_and(|composer| !composer.read(cx).is_empty(cx))
            || !self.reply_drafts.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Utc;
    use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext, WindowOptions};
    use store::Store;

    use super::any_unsent_message;
    use crate::app_state::{AppState, Mode, Selection};
    use crate::views::conversation::{ConversationView, Delivery};

    const CHANNEL: &str = "demo-channel-1-1";

    fn open_channel(
        cx: &mut TestAppContext,
    ) -> (Entity<AppState>, AnyWindowHandle, Entity<ConversationView>) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        cx.update(|cx| {
            let app = cx.new(|_| {
                let mode = Mode {
                    demo: true,
                    ..Default::default()
                };
                let mut state = AppState::new(store, mode);
                state.shown = true;
                state.selection = Some(Selection::Channel(CHANNEL.into()));
                state
            });
            let shown = app.clone();
            let (window, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::new(shown, window, cx))
                })
                .unwrap();
            (app, window, view)
        })
    }

    #[gpui_kit::test]
    fn a_file_counts_also_out_of_sight(cx: &mut TestAppContext) {
        let (_, window, view) = open_channel(cx);
        let file = vec![concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml").into()];
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.set_covered(true, cx);
                assert!(!view.has_unsent_message(cx));
                view.composer
                    .update(cx, |composer, cx| composer.add_paths(file, window, cx));
                assert!(view.has_unsent_message(cx));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_failed_first_message_of_a_new_chat_counts(cx: &mut TestAppContext) {
        let (_, window, view) = open_channel(cx);
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.enter_draft(window, cx);
                view.set_composer_text("Hello", window, cx);
                let message = view.composer.read(cx).unsent(cx).unwrap();
                view.set_composer_text("", window, cx);
                assert!(!view.has_unsent_message(cx));
                let key = view.next_pending_key();
                view.push_pending(key.clone(), Utc::now(), &message, None, cx);
                view.pending[0].delivery = Delivery::Failed("no network".into());
                assert!(view.has_unsent_message(cx));
                view.delete_pending(&key, cx);
                assert!(!view.has_unsent_message(cx));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_restart_waits_for_messages_in_every_window(cx: &mut TestAppContext) {
        let (app, window, main) = open_channel(cx);
        let (pop_out_window, pop_out) = cx.update(|cx| {
            let app = app.clone();
            let channel = Selection::Channel(CHANNEL.into());
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::popped_out(app, channel, None, window, cx))
            })
            .unwrap()
        });
        assert!(!cx.update(|cx| any_unsent_message(cx)));

        let write = |cx: &mut TestAppContext, text: &str| {
            cx.update_window(pop_out_window, |_, window, cx| {
                pop_out.update(cx, |view, cx| view.set_composer_text(text, window, cx));
            })
            .unwrap();
        };
        write(cx, "still writing");
        assert!(cx.update(|cx| any_unsent_message(cx)));
        app.update(cx, |state, _| state.shown = false);
        assert!(
            cx.update(|cx| any_unsent_message(cx)),
            "the pop-out stays in sight when the main window shows another org"
        );
        app.update(cx, |state, _| state.shown = true);
        write(cx, "");
        assert!(!cx.update(|cx| any_unsent_message(cx)));

        cx.update_window(window, |_, window, cx| {
            main.update(cx, |view, cx| {
                view.set_composer_text("a stored draft", window, cx);
                assert!(view.has_unsent_message(cx));
                view.set_covered(true, cx);
                assert!(!view.has_unsent_message(cx), "covering it stores the draft");

                view.set_covered(false, cx);
                view.set_composer_text("", window, cx);
                view.open_reply_editor("t1".into(), None, window, cx);
                assert!(!view.has_unsent_message(cx));
                let reply = view.reply_composer.clone().unwrap();
                reply.update(cx, |reply, cx| reply.set_text("a reply", window, cx));
                view.set_covered(true, cx);
                assert!(view.has_unsent_message(cx), "a reply is stored nowhere");
                view.close_reply_editor(cx);
                assert!(view.has_unsent_message(cx), "closed, but kept");
            });
        })
        .unwrap();
        assert!(cx.update(|cx| any_unsent_message(cx)));
        drop((main, pop_out));
        for window in [window, pop_out_window] {
            cx.update_window(window, |_, window, _| window.remove_window())
                .unwrap();
        }
        cx.run_until_parked();
        assert!(!cx.update(|cx| any_unsent_message(cx)));
    }
}
