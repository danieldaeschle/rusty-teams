//! Cache the message rows separately so typing and caret blinks only redraw the composer.

use gpui_kit::component::message_scroller::MessageScroller;
use gpui_kit::*;

use super::ConversationView;
use crate::views::toolbar_placement::PostMessageBounds;

/// The parent supplies a fresh scroller before the child can render.
pub(super) struct Transcript {
    rows: Option<MessageScroller>,
    post_message_bounds: PostMessageBounds,
    #[cfg(test)]
    pub(super) draws: usize,
}

/// Inputs that can change without a notification from the conversation.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct TranscriptLook {
    pub scroller: EntityId,
    pub room_below: f32,
    pub top_inset: Pixels,
    pub comfy: bool,
    pub drafting: bool,
    pub detached: bool,
    pub newest_on_top: bool,
    pub playing: bool,
    /// Reminder labels switch between today, a weekday and a date at local midnight.
    pub today: chrono::NaiveDate,
}

impl Transcript {
    pub(super) fn new(post_message_bounds: PostMessageBounds) -> Self {
        Self {
            rows: None,
            post_message_bounds,
            #[cfg(test)]
            draws: 0,
        }
    }
}

impl Render for Transcript {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.draws += 1;
        }
        // A cached frame keeps the previous bounds. A redraw records them again.
        self.post_message_bounds.borrow_mut().clear();
        div().size_full().children(self.rows.take())
    }
}

impl ConversationView {
    pub(super) fn discard_unused_rows(&self, cx: &mut App) {
        // A cache hit skips Transcript::render, which would have consumed the scroller.
        if self.transcript.read(cx).rows.is_some() {
            self.transcript
                .update(cx, |transcript, _| transcript.rows = None);
        }
    }

    pub(super) fn hide_transcript(&mut self, cx: &mut App) {
        self.discard_unused_rows(cx);
        self.post_message_bounds.borrow_mut().clear();
        self.transcript_look = None;
    }

    pub(super) fn place_transcript(
        &mut self,
        rows: MessageScroller,
        look: TranscriptLook,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let previous = self.transcript_look.replace(look);
        // The native player needs its slot painted every frame, including the transition to stopped.
        let changed =
            std::mem::take(&mut self.transcript_changed) || previous != Some(look) || look.playing;
        self.transcript
            .update(cx, |transcript, _| transcript.rows = Some(rows));
        self.transcript
            .clone()
            .cached_apart(StyleRefinement::default().size_full(), changed)
            .into_any_element()
    }

    /// Invalidate the rows without scheduling a redraw of the conversation.
    pub(super) fn watch_transcript(
        app: &Entity<crate::app_state::AppState>,
        recent: &Entity<crate::emoji::Recent>,
        cx: &mut Context<Self>,
    ) -> [Subscription; 3] {
        [
            cx.observe_self(|this, _| this.transcript_changed = true),
            cx.observe(app, |this, _, _| this.transcript_changed = true),
            cx.observe(recent, |this, _, _| this.transcript_changed = true),
        ]
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use chrono::Utc;
    use gpui_kit::{
        AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
        TestAppContext, Window, WindowOptions, div,
    };
    use store::Store;

    use super::super::{ConversationView, hosted_conversation};
    use crate::app_state::{AppEvent, AppState, Mode, Selection};

    /// The conversation in a cached view, as the main window shows it.
    struct Host {
        conversation: Entity<ConversationView>,
        lines_before: usize,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .flex()
                .size_full()
                .children((0..self.lines_before).map(|line| div().w_0().child(line.to_string())))
                .child(hosted_conversation(self.conversation.clone(), cx))
        }
    }

    struct Fixture {
        app: Entity<AppState>,
        view: Entity<ConversationView>,
        host: Entity<Host>,
        chat_id: String,
    }

    impl Fixture {
        fn draws(&self, cx: &mut TestAppContext) -> usize {
            cx.run_until_parked();
            cx.update(|cx| self.view.read(cx).transcript.read(cx).draws)
        }

        fn someone_types_in(&self, chat_id: &str, cx: &mut TestAppContext) {
            self.app.update(cx, |state, cx| {
                state
                    .typing
                    .start(chat_id, "user-lea", "Lea", Instant::now(), Utc::now());
                cx.emit(AppEvent::Typing);
            });
        }
    }

    fn open_demo_chat(cx: &mut TestAppContext) -> Fixture {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let selection = crate::demo::first_selection();
        let Selection::Chat(chat_id) = selection.clone() else {
            unreachable!("the demo opens a chat");
        };
        let (app, view, host) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store, Mode::default());
                state.selection = Some(selection);
                state
            });
            let mut view = None;
            let (_, host) = gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let conversation = cx.new(|cx| ConversationView::new(app.clone(), window, cx));
                view = Some(conversation.clone());
                cx.new(|_| Host {
                    conversation,
                    lines_before: 12,
                })
            })
            .unwrap();
            (app, view.unwrap(), host)
        });
        cx.run_until_parked();
        Fixture {
            app,
            view,
            host,
            chat_id,
        }
    }

    #[gpui_kit::test]
    fn hiding_the_transcript_discards_post_bounds(cx: &mut TestAppContext) {
        let chat = open_demo_chat(cx);
        chat.view.update(cx, |view, cx| {
            view.post_message_bounds
                .borrow_mut()
                .insert("post".into(), Default::default());
            view.hide_transcript(cx);
            assert!(view.post_message_bounds.borrow().is_empty());
            assert!(view.transcript_look.is_none());
        });
    }

    #[gpui_kit::test]
    fn stopping_video_invalidates_the_cached_player_slot(cx: &mut TestAppContext) {
        let chat = open_demo_chat(cx);
        let before = chat.draws(cx);
        let composer = chat.view.update(cx, |view, _| {
            view.transcript_look.as_mut().unwrap().playing = true;
            view.composer.clone()
        });
        composer.update(cx, |_, cx| cx.notify());
        assert_eq!(chat.draws(cx), before + 1);
        composer.update(cx, |_, cx| cx.notify());
        assert_eq!(chat.draws(cx), before + 1);
    }

    #[gpui_kit::test]
    fn a_change_of_the_message_box_alone_keeps_the_drawn_rows(cx: &mut TestAppContext) {
        let chat = open_demo_chat(cx);
        let composer = cx.update(|cx| chat.view.read(cx).composer.clone());
        let before = chat.draws(cx);
        assert!(before > 0);

        for _ in 0..5 {
            composer.update(cx, |_, cx| cx.notify());
            assert_eq!(chat.draws(cx), before);
        }

        cx.update(|cx| assert!(chat.view.read(cx).transcript.read(cx).rows.is_none()));
        chat.view.update(cx, |_, cx| cx.notify());
        assert_eq!(chat.draws(cx), before + 1);
    }

    /// Reusing the parent moves the child’s paint ranges without updating its cache.
    #[gpui_kit::test]
    fn a_frame_that_kept_the_whole_conversation_draws_the_rows_once_more(cx: &mut TestAppContext) {
        let chat = open_demo_chat(cx);
        let composer = cx.update(|cx| chat.view.read(cx).composer.clone());
        let before = chat.draws(cx);

        chat.host.update(cx, |host, cx| {
            host.lines_before = 0;
            cx.notify();
        });
        assert_eq!(chat.draws(cx), before);
        for _ in 0..3 {
            composer.update(cx, |_, cx| cx.notify());
            assert_eq!(chat.draws(cx), before + 1);
        }
    }

    #[gpui_kit::test]
    fn state_that_changed_without_a_notify_shows_with_the_next_frame(cx: &mut TestAppContext) {
        let chat = open_demo_chat(cx);
        let composer = cx.update(|cx| chat.view.read(cx).composer.clone());
        let before = chat.draws(cx);

        chat.app.update(cx, |_, cx| cx.notify());
        assert_eq!(chat.draws(cx), before);
        composer.update(cx, |_, cx| cx.notify());
        assert_eq!(chat.draws(cx), before + 1);

        chat.app
            .update(cx, |_, cx| cx.emit(AppEvent::PersonalSessionChanged));
        assert_eq!(chat.draws(cx), before + 1);
        composer.update(cx, |_, cx| cx.notify());
        assert_eq!(chat.draws(cx), before + 2);
    }

    #[gpui_kit::test]
    fn typing_in_another_chat_does_not_draw_this_one(cx: &mut TestAppContext) {
        let chat = open_demo_chat(cx);
        let before = chat.draws(cx);

        chat.someone_types_in("19:other@thread.v2", cx);
        assert_eq!(chat.draws(cx), before);

        chat.someone_types_in(&chat.chat_id, cx);
        assert_eq!(chat.draws(cx), before + 1);
        // Another typing event from the same user.
        chat.someone_types_in(&chat.chat_id, cx);
        assert_eq!(chat.draws(cx), before + 1);

        chat.app.update(cx, |state, cx| {
            state.typing.clear(&chat.chat_id, "user-lea");
            cx.emit(AppEvent::Typing);
        });
        assert_eq!(chat.draws(cx), before + 2);
    }
}
