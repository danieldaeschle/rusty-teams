use std::rc::Rc;
use std::sync::Arc;

use calling::call::prejoin::Attendance;
use gpui_kit::{Context, Task};

use super::has_group_room;
use super::prejoin::{BANNER_RETRY, BannerRoster};
use crate::app_state::{AppEvent, AppState};

/// The banner of a meeting and the header of a group chat show no more pictures at once.
const MOST_CALL_FACES: usize = 3;

/// Follows who is in the running call of an open group chat, for as long as its header holds this.
pub struct ChatCallRoster {
    roster: Rc<BannerRoster>,
    _changes: Task<()>,
}

impl AppState {
    /// Teams web subscribes to the call of a group chat while the chat is open, and stops when it
    /// is left. `current` is what the header holds already, kept while it is the same call.
    pub fn follow_chat_call(
        &mut self,
        chat_id: &str,
        current: Option<ChatCallRoster>,
        cx: &mut Context<Self>,
    ) -> Option<ChatCallRoster> {
        let mut chats = self.sidebar.chats.iter();
        let group = chats.any(|chat| chat.id == chat_id && has_group_room(chat));
        if !group || self.call_elsewhere || self.is_in_meeting_of(chat_id) {
            return None;
        }
        let roster = self.observe_running_call(chat_id)?;
        if let Some(current) = current.filter(|current| Rc::ptr_eq(&current.roster, &roster)) {
            return Some(current);
        }
        let mut changes = roster.changes();
        let chat_id = chat_id.to_owned();
        let follow = cx.spawn(async move |this, cx| {
            let mut shown = Arc::<Attendance>::default();
            while changes.changed().await.is_ok() {
                // A mute or a raised hand is an update too, with the same people.
                let attendance = changes.borrow_and_update().clone();
                if attendance == shown {
                    continue;
                }
                shown = attendance.clone();
                let updated = this.update(cx, |state, cx| {
                    state.request_call_faces(&attendance, cx);
                    cx.emit(AppEvent::LiveMeeting);
                });
                if updated.is_err() {
                    return;
                }
            }
            // The header falls back to the live state now. An ended call has to leave it, or the
            // header would subscribe to that call again and again.
            this.update(cx, |state, cx| {
                state.fetch_live_meeting(&chat_id, cx);
                cx.emit(AppEvent::LiveMeeting);
            })
            .ok();
            cx.background_executor().timer(BANNER_RETRY).await;
            this.update(cx, |_, cx| cx.emit(AppEvent::LiveMeeting)).ok();
        });
        Some(ChatCallRoster {
            roster,
            _changes: follow,
        })
    }

    /// The pictures the header shows. The list asks for everyone when it opens.
    pub(super) fn request_call_faces(&mut self, attendance: &Attendance, cx: &mut Context<Self>) {
        let faces = attendance.people.iter().take(MOST_CALL_FACES);
        let user_ids = faces.filter_map(|person| person.user_id.clone()).collect();
        self.request_avatars(user_ids, cx);
    }

    /// Pictures and presence of everyone in the call. What is known already is not asked again.
    pub fn request_call_people(&mut self, attendance: &Attendance, cx: &mut Context<Self>) {
        let people = attendance.people.iter();
        let user_ids: Vec<_> = people.filter_map(|person| person.user_id.clone()).collect();
        self.request_avatars(user_ids.clone(), cx);
        self.request_presence(user_ids, cx);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use calling::call::prejoin::Attendee;
    use gpui_kit::{AppContext as _, Entity, TestAppContext};

    use super::*;
    use crate::app_state::Mode;

    const GROUP: &str = "demo-chat-muted-lunch";
    const MEETING_CHAT: &str = "demo-chat-meeting-standup";

    fn app_with_running_calls(cx: &mut TestAppContext) -> Entity<AppState> {
        cx.update(gpui_kit::init);
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, mode)));
        app.update(cx, |state, _| {
            state.sidebar = state.store.sidebar().unwrap();
            state.demo_live_meetings();
            state.mode.demo = false;
            for (id, live) in &mut state.live_meetings {
                live.conversation_url = Some(format!("https://api.conv.skype.com/conv/{id}"));
            }
        });
        app
    }

    fn people(names: &[&str]) -> Arc<Attendance> {
        let people = names.iter().map(|name| Attendee {
            user_id: None,
            name: (*name).to_owned(),
        });
        Arc::new(Attendance {
            count: names.len(),
            people: people.collect(),
            ..Default::default()
        })
    }

    #[gpui_kit::test]
    fn the_header_of_a_group_chat_follows_its_running_call(cx: &mut TestAppContext) {
        let app = app_with_running_calls(cx);
        let redraws = std::rc::Rc::new(Cell::new(0));
        let seen = redraws.clone();
        cx.update(|cx| {
            cx.subscribe(&app, move |_, event: &AppEvent, _| {
                if matches!(event, AppEvent::LiveMeeting) {
                    seen.set(seen.get() + 1);
                }
            })
            .detach();
        });
        let (followed, updates) = app.update(cx, |state, cx| {
            let (_roster, updates) = BannerRoster::fed_by_test(state, GROUP);
            (state.follow_chat_call(GROUP, None, cx), updates)
        });
        assert!(followed.is_some());
        let shown = |cx: &mut TestAppContext| {
            app.read_with(cx, |state, _| state.running_call_attendance(GROUP).unwrap())
        };
        assert_eq!(
            shown(cx).count,
            11,
            "the live state, until the call answers"
        );

        updates.send_replace(people(&["Ana", "Bo"]));
        cx.run_until_parked();
        assert_eq!(shown(cx), people(&["Ana", "Bo"]));
        assert_eq!(redraws.get(), 1);
        updates.send_replace(people(&["Ana", "Bo"]));
        cx.run_until_parked();
        assert_eq!(redraws.get(), 1, "the same people are not drawn again");

        let kept = app.update(cx, |state, cx| state.follow_chat_call(GROUP, followed, cx));
        assert!(kept.is_some());
        assert_eq!(updates.receiver_count(), 2, "one roster and its follower");
        updates.send_replace(people(&[]));
        cx.run_until_parked();
        assert_eq!(shown(cx).count, 11, "an empty roster hides nobody");
        drop(kept);
        cx.run_until_parked();
        assert_eq!(updates.receiver_count(), 0, "leaving the chat unsubscribes");
        assert_eq!(shown(cx).count, 11);
    }

    #[gpui_kit::test]
    fn only_a_group_chat_with_a_running_call_is_followed(cx: &mut TestAppContext) {
        let app = app_with_running_calls(cx);
        app.update(cx, |state, cx| {
            let _group = BannerRoster::fed_by_test(state, GROUP);
            let _meeting = BannerRoster::fed_by_test(state, MEETING_CHAT);
            assert!(state.follow_chat_call(GROUP, None, cx).is_some());
            assert!(state.follow_chat_call(MEETING_CHAT, None, cx).is_none());
            state.call_elsewhere = true;
            assert!(state.follow_chat_call(GROUP, None, cx).is_none());
            state.call_elsewhere = false;
            state.mode.read_only = true;
            assert!(state.follow_chat_call(GROUP, None, cx).is_none());
            state.mode.read_only = false;
            state.live_meetings.remove(GROUP);
            assert!(state.follow_chat_call(GROUP, None, cx).is_none());
        });
    }
}
