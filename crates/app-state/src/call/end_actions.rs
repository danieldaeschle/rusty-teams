use calling::MeetingTarget;
use gpui_kit::*;

use super::end_screen::{CallEndScreen, EndCause};
use super::model::{CallKind, PendingMove};
use super::target::organized_by;
use crate::app_state::{AppEvent, AppState};

const DEMO_MEETING_THREAD: &str = "demo-chat-meeting-standup";

impl AppState {
    pub fn dismiss_call_end(&mut self, cx: &mut Context<Self>) {
        if self.call_end.take().is_some() {
            cx.emit(AppEvent::Call);
            cx.notify();
        }
    }

    pub fn retry_call_end(&mut self, cx: &mut Context<Self>) {
        let Some(screen) = self.call_end.take() else {
            return;
        };
        cx.emit(AppEvent::Call);
        cx.notify();
        match (screen.kind, screen.meeting_target, screen.conversation_id) {
            (CallKind::Test, _, _) => self.start_test_call(cx),
            (CallKind::Meeting, Some(target), _)
                if target.message_id.is_none() && target.meeting_data.is_none() =>
            {
                self.rejoin_without_post(target, screen.title, cx)
            }
            (CallKind::Meeting, Some(target), _) => self.join_moved_call(
                PendingMove {
                    target,
                    title: screen.title,
                    breakout: None,
                },
                cx,
            ),
            (CallKind::Group, _, Some(conversation_id))
                if self.running_meeting(&conversation_id).is_some() =>
            {
                self.join_meeting_call(&conversation_id, cx)
            }
            (CallKind::Direct | CallKind::Group, _, Some(conversation_id)) => {
                self.start_chat_call(&conversation_id, cx)
            }
            _ => {}
        }
    }

    /// A meeting left before its post arrived, like a channel meeting dropped in its first
    /// seconds. Joining it again without the post would start another meeting, so the running
    /// meeting we organized in that conversation is looked up first and joined instead.
    fn rejoin_without_post(
        &mut self,
        target: MeetingTarget,
        title: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(running) = self.organizer_running_meeting(&target) {
            return self.rejoin_meeting(running, title, cx);
        }
        let Some(session) = self.live_session.clone().filter(|_| !self.mode.demo) else {
            return self.rejoin_meeting(target, title, cx);
        };
        let thread_id = target.thread_id.clone();
        let receiver =
            crate::runtime::spawn(async move {
                calling::meeting::fetch_live_meeting(&session, &thread_id)
                    .await
                    .map_err(|error| error.to_string())
            });
        cx.spawn(async move |this, cx| {
            let lookup = receiver.await.unwrap_or_else(|_| Err(String::new()));
            this.update(cx, |state, cx| {
                // Another call or join started while the lookup ran: it wins.
                if state.call.is_some() || state.prejoin.is_some() {
                    return;
                }
                match lookup {
                    Ok(meeting) => {
                        state.apply_live_meeting(target.thread_id.clone(), meeting, cx);
                        let target = state.organizer_running_meeting(&target).unwrap_or(target);
                        state.rejoin_meeting(target, title, cx);
                    }
                    // Without knowing whether our meeting still runs, joining could start a
                    // second one.
                    Err(_) => state.raise_notice(
                        app_base::ui_locale::tr("calls.notice.meeting_unavailable"),
                        None,
                        cx,
                    ),
                }
            })
            .ok();
        })
        .detach();
    }

    /// The running meeting of the target's conversation, when the target's organizer runs it.
    /// A live state without a real post id ("0") still has no post to join.
    fn organizer_running_meeting(&self, target: &MeetingTarget) -> Option<MeetingTarget> {
        let mut running = self
            .running_meeting(&target.thread_id)
            .filter(|meeting| organized_by(meeting, &target.organizer_id))
            .and_then(|meeting| meeting.target())?;
        running.message_id = running
            .message_id
            .filter(|id| !id.trim().is_empty() && id.trim() != "0");
        Some(running)
    }

    fn rejoin_meeting(&mut self, target: MeetingTarget, title: String, cx: &mut Context<Self>) {
        self.join_moved_call(
            PendingMove {
                target,
                title,
                breakout: None,
            },
            cx,
        );
    }

    pub fn demo_call_end(&mut self, cause: EndCause, cx: &mut Context<Self>) {
        let screen = match cause {
            EndCause::Removed => CallEndScreen {
                cause,
                kind: CallKind::Meeting,
                title: "Standup".to_owned(),
                conversation_id: Some(DEMO_MEETING_THREAD.to_owned()),
                meeting_target: Some(calling::MeetingTarget {
                    thread_id: DEMO_MEETING_THREAD.to_owned(),
                    message_id: None,
                    tenant_id: "demo-tenant".to_owned(),
                    organizer_id: "demo-me".to_owned(),
                    meeting_data: None,
                }),
                peer: None,
            },
            EndCause::Dropped => CallEndScreen {
                cause,
                kind: CallKind::Direct,
                title: "Mara Lindqvist".to_owned(),
                conversation_id: Some("demo-chat-mara".to_owned()),
                meeting_target: None,
                peer: Some(super::end_screen::EndPeer {
                    user_id: Some("demo-mara".to_owned()),
                    name: "Mara Lindqvist".to_owned(),
                }),
            },
        };
        self.call_end = Some(screen);
        cx.emit(AppEvent::Call);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use calling::MeetingTarget;
    use calling::meeting::LiveMeeting;
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use store::Store;

    use super::super::end_screen::{CallEndScreen, EndCause};
    use super::super::model::CallKind;
    use crate::app_state::{AppState, Mode};

    const CHANNEL: &str = "19:channel@thread.tacv2";

    fn dropped_channel_meeting(cx: &mut TestAppContext) -> Entity<AppState> {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, mode)));
        app.update(cx, |state, _| {
            state.call_end = Some(CallEndScreen {
                cause: EndCause::Dropped,
                kind: CallKind::Meeting,
                title: "General".to_owned(),
                conversation_id: Some(CHANNEL.to_owned()),
                meeting_target: Some(MeetingTarget {
                    thread_id: CHANNEL.to_owned(),
                    message_id: None,
                    tenant_id: "tenant".to_owned(),
                    organizer_id: "me".to_owned(),
                    meeting_data: None,
                }),
                peer: None,
            });
        });
        app
    }

    fn running(organizer: &str) -> LiveMeeting {
        LiveMeeting {
            thread_id: CHANNEL.to_owned(),
            message_id: Some("1790000000000".to_owned()),
            conversation_url: None,
            expiration: None,
            organizer_id: Some(organizer.to_owned()),
            tenant_id: Some("tenant".to_owned()),
            meeting_code: None,
            passcode: None,
        }
    }

    fn rejoined_post(app: &Entity<AppState>, cx: &mut TestAppContext) -> Option<String> {
        app.update(cx, |state, cx| state.retry_call_end(cx));
        app.read_with(cx, |state, _| {
            let call = state.call.as_ref().expect("rejoined");
            let target = call.meeting_target.as_ref().expect("meeting target");
            assert_eq!(target.thread_id, CHANNEL);
            target.message_id.clone()
        })
    }

    #[gpui_kit::test]
    fn rejoining_before_the_post_arrived_joins_our_running_meeting(cx: &mut TestAppContext) {
        let app = dropped_channel_meeting(cx);
        app.update(cx, |state, _| {
            state
                .live_meetings
                .insert(CHANNEL.to_owned(), running("ME"));
        });
        assert_eq!(rejoined_post(&app, cx).as_deref(), Some("1790000000000"));
    }

    #[gpui_kit::test]
    fn rejoining_while_the_live_state_has_no_post_yet_keeps_waiting_for_it(
        cx: &mut TestAppContext,
    ) {
        let app = dropped_channel_meeting(cx);
        app.update(cx, |state, _| {
            let mut meeting = running("me");
            meeting.message_id = Some("0".to_owned());
            state.live_meetings.insert(CHANNEL.to_owned(), meeting);
        });
        assert_eq!(rejoined_post(&app, cx), None);
    }

    #[gpui_kit::test]
    fn rejoining_does_not_enter_a_meeting_someone_else_runs(cx: &mut TestAppContext) {
        let app = dropped_channel_meeting(cx);
        app.update(cx, |state, _| {
            state
                .live_meetings
                .insert(CHANNEL.to_owned(), running("someone"));
        });
        assert_eq!(rejoined_post(&app, cx), None);
    }

    #[gpui_kit::test]
    fn rejoining_without_a_running_meeting_starts_it_again(cx: &mut TestAppContext) {
        let app = dropped_channel_meeting(cx);
        assert_eq!(rejoined_post(&app, cx), None);
    }
}
