//! Marks an Activity entry read once its message is on screen.

use gpui_kit::*;

use super::ConversationView;
use super::open::user_active;
use crate::rows::Row;
use crate::views::app_hooks;

/// Rows end on fractions of a pixel.
const ROUNDING: Pixels = px(0.5);

impl ConversationView {
    /// Runs once this frame has placed the rows, so a new row, a scroll, an activated window and
    /// a changed feed need no check of their own: each of them paints.
    pub(super) fn mark_activity_after_paint(&self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            this.update(cx, |this, cx| this.mark_activity_on_screen(cx))
                .ok();
        });
    }

    fn mark_activity_on_screen(&self, cx: &mut Context<Self>) {
        if !self.window_active || self.covered || !self.shows_messages() {
            return;
        }
        let (Some(conversation_id), Some(activity)) = (
            self.conversation_id(),
            app_hooks::activity_for(&self.app, cx),
        ) else {
            return;
        };
        let on_screen: Vec<String> = activity
            .read(cx)
            .feed()
            .unread_entries()
            .filter(|entry| entry.conversation_id == conversation_id)
            .filter(|entry| self.is_on_screen(entry.source_message_id(), cx))
            .map(|entry| entry.id.clone())
            .collect();
        if on_screen.is_empty() || !user_active(cx) {
            return;
        }
        activity.update(cx, |activity, cx| {
            activity.mark_read_on_screen(&on_screen, cx)
        });
    }

    fn is_on_screen(&self, message_id: &str, cx: &App) -> bool {
        let rows = self.rows.borrow();
        let Some(index) = rows
            .iter()
            .position(|row| row.messages().any(|message| message.key == message_id))
        else {
            return false;
        };
        let scroller = self.scroller.read(cx);
        let (Some(row), Some(timeline)) = (scroller.item_bounds(index), self.timeline_bounds.get())
        else {
            return false;
        };
        // A post is one row with its replies, and which of them shows is not known.
        let whole = matches!(rows[index], Row::Post(_)) && scroller.is_scrolled_from_top();
        row_shows(row, timeline, whole)
    }
}

/// The end of a row has to be in view, because the reactions sit there; with `whole` also its
/// top, if it fits.
fn row_shows(row: Bounds<Pixels>, timeline: Bounds<Pixels>, whole: bool) -> bool {
    let end_shows = row.bottom() > timeline.top() && row.bottom() <= timeline.bottom() + ROUNDING;
    let too_tall = row.size.height > timeline.size.height;
    end_shows && (!whole || too_tall || row.top() >= timeline.top() - ROUNDING)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    use gpui_kit::{
        AnyWindowHandle, AppContext as _, Bounds, Entity, Global, TestAppContext,
        VisualTestContext, WindowOptions, point, px, size,
    };
    use store::{MessageRecord, Store};
    use teams_core::{ActivityItem, ActivitySnapshot};

    use super::{ConversationView, row_shows};
    use crate::activity_center::ActivityCenter;
    use crate::app_state::{AppEvent, AppState, CalendarRequest, Mode, Selection, test_engine};
    use crate::views::app_hooks::AppHooks;

    const CHAT: &str = "19:release@thread.v2";
    const OTHER_CHAT: &str = "19:other@thread.v2";
    const OLDEST: &str = "m-00";
    const NEWEST: &str = "m-49";

    struct TestActivity(Entity<AppState>, Entity<ActivityCenter>);

    impl Global for TestActivity {}

    struct Fixture {
        app: Entity<AppState>,
        view: Entity<ConversationView>,
        activity: Entity<ActivityCenter>,
        window: AnyWindowHandle,
        /// How often the entry turned read. The test engine refuses every mark, so the entry may
        /// be unread again by the time a test looks.
        marks: Rc<Cell<usize>>,
    }

    /// An inactive window with a chat too long for it, scrolled to the newest message.
    fn open_chat(popped_out: bool, cx: &mut TestAppContext) -> Fixture {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let start = chrono::Utc::now() - chrono::Duration::hours(2);
        let messages: Vec<_> = (0..50)
            .map(|minute| MessageRecord {
                conversation_id: CHAT.into(),
                message_id: format!("m-{minute:02}"),
                sender_id: Some("user-anna".into()),
                sender_name: Some("Anna Example".into()),
                created_at: start + chrono::Duration::minutes(minute),
                body_html: "<p>one</p><p>two</p><p>three</p>".into(),
                links_json: "[]".into(),
                attachments_json: "[]".into(),
                reactions_json: "[]".into(),
                mentions_json: "[]".into(),
                ..Default::default()
            })
            .collect();
        store.upsert_messages(&messages).unwrap();
        let app = cx.new(|_| {
            let mut state = AppState::new(store.clone(), Mode::default());
            let selected = if popped_out { OTHER_CHAT } else { CHAT };
            state.selection = Some(Selection::Chat(selected.into()));
            state
        });
        let (window, view, activity) = cx.update(|cx| {
            let mut activity = None;
            let (window, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    activity = Some(cx.new(|cx| ActivityCenter::new(app.clone(), window, cx)));
                    cx.new(|cx| {
                        if popped_out {
                            let chat = Selection::Chat(CHAT.into());
                            ConversationView::popped_out(app.clone(), chat, window, cx)
                        } else {
                            ConversationView::new(app.clone(), window, cx)
                        }
                    })
                })
                .unwrap();
            (window, view, activity.unwrap())
        });
        let marks = Rc::new(Cell::new(0));
        cx.update(|cx| {
            cx.set_global(TestActivity(app.clone(), activity.clone()));
            cx.set_global(AppHooks {
                pop_out_chat: |_, _, _| {},
                main_window: |_| None,
                loaded_orgs: |_| Vec::new(),
                activity_for: |state, cx| {
                    let TestActivity(owner, activity) = cx.global::<TestActivity>();
                    (owner == state).then(|| activity.clone())
                },
                confirm_sign_out: |_, _, _| {},
                quit_would_ask: |_| false,
                request_quit: |_| {},
            });
            let marks = marks.clone();
            cx.observe(&activity, move |activity, cx| {
                let feed = activity.read(cx).feed();
                if !feed.entries().is_empty() && feed.unread_count() == 0 {
                    marks.set(marks.get() + 1);
                }
            })
            .detach();
        });
        cx.run_until_parked();
        // Only now, so that opening does not fetch.
        app.update(cx, |state, _| state.engine = Some(test_engine(store)));
        Fixture {
            app,
            view,
            activity,
            window,
            marks,
        }
    }

    impl Fixture {
        fn activate_window(&self, cx: &mut TestAppContext) {
            self.window
                .update(cx, |_, window, _| window.activate_window())
                .unwrap();
            cx.run_until_parked();
        }

        /// The feed arrives with one unread reaction.
        fn react(
            &self,
            conversation_id: &str,
            message_id: &str,
            version_ms: i64,
            cx: &mut TestAppContext,
        ) {
            let snapshot = ActivitySnapshot {
                items: vec![ActivityItem {
                    message_id: "activity-1".into(),
                    activity_type: "reactionInChat".into(),
                    activity_subtype: "like".into(),
                    source_thread_id: conversation_id.into(),
                    source_message_id: Some(message_id.into()),
                    thread_type: Some("chat".into()),
                    count: 1,
                    timestamp_ms: version_ms,
                    version_ms,
                    ..Default::default()
                }],
                ..Default::default()
            };
            let feed = serde_json::to_string(&snapshot).unwrap();
            self.app.update(cx, |state, cx| {
                state.store.set_meta("activity_feed", &feed).unwrap();
                cx.emit(AppEvent::Activity);
            });
        }

        fn emit(&self, event: AppEvent, cx: &mut TestAppContext) {
            self.app.update(cx, |_, cx| cx.emit(event));
        }

        fn unread(&self, cx: &mut TestAppContext) -> usize {
            cx.update(|cx| self.activity.read(cx).feed().unread_count())
        }
    }

    #[gpui_kit::test]
    fn a_reaction_to_a_message_on_screen_is_read_when_it_arrives(cx: &mut TestAppContext) {
        let chat = open_chat(false, cx);
        chat.activate_window(cx);
        chat.react(CHAT, NEWEST, 1, cx);
        assert_eq!((chat.marks.get(), chat.unread(cx)), (1, 0));
    }

    #[gpui_kit::test]
    fn a_reaction_out_of_view_stays_unread_until_the_message_is_scrolled_in(
        cx: &mut TestAppContext,
    ) {
        let chat = open_chat(false, cx);
        chat.activate_window(cx);
        chat.react(CHAT, OLDEST, 1, cx);
        chat.emit(AppEvent::Messages(CHAT.into()), cx);
        cx.run_until_parked();
        assert_eq!((chat.marks.get(), chat.unread(cx)), (0, 1));

        chat.view.update(cx, |view, cx| {
            let index = view
                .rows
                .borrow()
                .iter()
                .position(|row| row.key() == OLDEST);
            view.scroller.update(cx, |scroller, cx| {
                assert!(scroller.scroll_to_item(index.unwrap(), cx))
            });
        });
        assert_eq!((chat.marks.get(), chat.unread(cx)), (1, 0));
    }

    #[gpui_kit::test]
    fn a_reaction_in_another_chat_stays_unread(cx: &mut TestAppContext) {
        let chat = open_chat(false, cx);
        chat.activate_window(cx);
        chat.react(OTHER_CHAT, NEWEST, 1, cx);
        cx.run_until_parked();
        assert_eq!((chat.marks.get(), chat.unread(cx)), (0, 1));
    }

    #[gpui_kit::test]
    fn a_reaction_in_an_inactive_window_is_read_when_the_window_activates(cx: &mut TestAppContext) {
        let chat = open_chat(false, cx);
        chat.activate_window(cx);
        VisualTestContext::from_window(chat.window, cx).deactivate_window();
        chat.react(CHAT, NEWEST, 1, cx);
        cx.run_until_parked();
        assert_eq!((chat.marks.get(), chat.unread(cx)), (0, 1));

        chat.activate_window(cx);
        assert_eq!(chat.marks.get(), 1);
    }

    #[gpui_kit::test]
    fn a_reaction_behind_another_page_is_read_when_the_chat_shows_again(cx: &mut TestAppContext) {
        let chat = open_chat(false, cx);
        chat.activate_window(cx);
        chat.view.update(cx, |view, cx| view.set_covered(true, cx));
        chat.react(CHAT, NEWEST, 1, cx);
        cx.run_until_parked();
        assert_eq!((chat.marks.get(), chat.unread(cx)), (0, 1));

        chat.view.update(cx, |view, cx| view.set_covered(false, cx));
        assert_eq!(chat.marks.get(), 1);
    }

    #[gpui_kit::test]
    fn a_popped_out_chat_reads_its_reactions_while_the_main_window_shows_another(
        cx: &mut TestAppContext,
    ) {
        let chat = open_chat(true, cx);
        chat.activate_window(cx);
        chat.react(CHAT, NEWEST, 1, cx);
        assert_eq!((chat.marks.get(), chat.unread(cx)), (1, 0));
    }

    #[gpui_kit::test]
    fn a_refused_mark_waits_for_a_new_reaction_or_the_connection(cx: &mut TestAppContext) {
        let chat = open_chat(false, cx);
        chat.activate_window(cx);
        chat.react(CHAT, NEWEST, 1, cx);
        assert_eq!(chat.marks.get(), 1);
        // What a refused mark does: the stored feed still has the entry unread.
        for _ in 0..3 {
            chat.emit(AppEvent::Activity, cx);
            cx.run_until_parked();
        }
        assert_eq!((chat.marks.get(), chat.unread(cx)), (1, 1));

        chat.react(CHAT, NEWEST, 2, cx);
        assert_eq!(chat.marks.get(), 2);
        chat.emit(AppEvent::Activity, cx);
        assert_eq!((chat.marks.get(), chat.unread(cx)), (2, 1));

        chat.emit(AppEvent::Calendar(CalendarRequest::CameOnline), cx);
        assert_eq!(chat.marks.get(), 3);
    }

    #[test]
    fn a_message_needs_its_end_in_view_and_a_post_all_of_it() {
        let area = |top: f32, bottom: f32| {
            Bounds::new(point(px(0.), px(top)), size(px(400.), px(bottom - top)))
        };
        let timeline = area(100., 500.);
        // Row top and bottom, then whether a message and a post show.
        let cases = [
            (200., 300., true, true),
            (100., 500., true, true),
            (460., 500.3, true, true),
            (460., 540., false, false),
            (0., 300., true, false),
            // Too tall to ever show as a whole.
            (-100., 500., true, true),
            (0., 600., false, false),
            (20., 100., false, false),
            (500., 560., false, false),
        ];
        for (top, bottom, message, post) in cases {
            let row = area(top, bottom);
            assert_eq!(row_shows(row, timeline, false), message, "{top}..{bottom}");
            assert_eq!(row_shows(row, timeline, true), post, "{top}..{bottom}");
        }
    }
}
