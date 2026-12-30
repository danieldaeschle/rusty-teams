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
        let kept = screen.clone();
        match (screen.kind, screen.meeting_target, screen.conversation_id) {
            (CallKind::Test, _, _) => self.start_test_call(cx),
            (CallKind::Meeting, Some(target), _)
                if real_post(target.message_id.as_deref()).is_none()
                    && target.meeting_data.is_none() =>
            {
                self.rejoin_without_post(target, screen.title, kept, cx)
            }
            (CallKind::Meeting, Some(target), _) => self.join_moved_call(
                PendingMove {
                    target,
                    title: screen.title,
                    breakout: None,
                    explicit_join_url: screen.explicit_join_url,
                },
                cx,
            ),
            (CallKind::Group, _, Some(conversation_id))
                if self.running_meeting(&conversation_id).is_some() =>
            {
                self.join_meeting_call(&conversation_id, cx)
            }
            // The room was opened without ringing anyone, so opening it again rings nobody either.
            (CallKind::Group, _, Some(conversation_id)) if screen.group_room => {
                self.start_chat_video_call(&conversation_id, cx)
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
        screen: CallEndScreen,
        cx: &mut Context<Self>,
    ) {
        if let Some(running) = self.organizer_running_meeting(&target) {
            return self.rejoin_meeting(running, title, cx);
        }
        let Some(session) = self.live_session.clone().filter(|_| !self.mode.demo) else {
            return self.rejoin_meeting(target, title, cx);
        };
        let thread_id = target.thread_id.clone();
        // A join opened (and maybe closed) or a call placed meanwhile makes this lookup stale.
        let generation = (self.prejoin_count, self.call_count);
        let receiver = crate::runtime::spawn(async move {
            calling::meeting::fetch_live_meeting(&session, &thread_id)
                .await
                .map_err(|error| error.to_string())
        });
        cx.spawn(async move |this, cx| {
            let lookup = receiver.await.unwrap_or_else(|_| Err(String::new()));
            this.update(cx, |state, cx| {
                // Another call or join started while the lookup ran: it wins.
                if state.call.is_some()
                    || state.prejoin.is_some()
                    || (state.prejoin_count, state.call_count) != generation
                {
                    return;
                }
                match lookup {
                    Ok(meeting) => {
                        // "No meeting", or a meeting still without its post, from this lookup
                        // must not drop a post that a newer refresh put there meanwhile.
                        let known = state.organizer_running_meeting(&target);
                        let known_post = known
                            .as_ref()
                            .is_some_and(|running| running.message_id.is_some());
                        let found_post = meeting
                            .as_ref()
                            .is_some_and(|found| real_post(found.message_id.as_deref()).is_some());
                        if meeting.is_some() && (found_post || !known_post) {
                            state.apply_live_meeting(target.thread_id.clone(), meeting, cx);
                        }
                        // Another organizer's meeting may have replaced ours meanwhile: the post
                        // known before still belongs to our meeting.
                        let target = state
                            .organizer_running_meeting(&target)
                            .or(known)
                            .unwrap_or(target);
                        state.rejoin_meeting(target, title, cx);
                    }
                    // Without knowing whether our meeting still runs, joining could start a
                    // second one. The end screen comes back so Retry stays at hand.
                    Err(_) => {
                        state.raise_notice(
                            app_base::ui_locale::tr("calls.notice.meeting_unavailable"),
                            None,
                            cx,
                        );
                        if state.call_end.is_none() {
                            state.call_end = Some(screen);
                            cx.emit(AppEvent::Call);
                            cx.notify();
                        }
                    }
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
        running.message_id = real_post(running.message_id.as_deref()).map(str::to_owned);
        Some(running)
    }

    fn rejoin_meeting(&mut self, target: MeetingTarget, title: String, cx: &mut Context<Self>) {
        self.join_moved_call(
            PendingMove {
                target,
                title,
                breakout: None,
                explicit_join_url: None,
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
                explicit_join_url: None,
                group_room: false,
                peer: None,
            },
            EndCause::Dropped => CallEndScreen {
                cause,
                kind: CallKind::Direct,
                title: "Mara Lindqvist".to_owned(),
                conversation_id: Some("demo-chat-mara".to_owned()),
                meeting_target: None,
                explicit_join_url: None,
                group_room: false,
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

/// A post id that names a post: empty and "0" (a join without a post) do not.
fn real_post(message_id: Option<&str>) -> Option<&str> {
    message_id
        .map(str::trim)
        .filter(|id| !id.is_empty() && *id != "0")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use calling::MeetingTarget;
    use calling::meeting::LiveMeeting;
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use store::Store;

    use crate::app_state::{AppState, Mode};

    const CHANNEL: &str = "19:channel@thread.tacv2";

    fn app(cx: &mut TestAppContext) -> Entity<AppState> {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())))
    }

    /// The meeting a channel meeting we started is joined again with, before its post arrived.
    fn left_target() -> MeetingTarget {
        MeetingTarget {
            thread_id: CHANNEL.to_owned(),
            message_id: None,
            tenant_id: "tenant".to_owned(),
            organizer_id: "me".to_owned(),
            meeting_data: None,
        }
    }

    fn running(organizer: &str) -> LiveMeeting {
        LiveMeeting {
            subject: None,
            started_at: None,
            attendance: Default::default(),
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

    /// What a rejoin joins, without starting a call: `None` when no running meeting of ours is
    /// known (the lookup or a new start follows), else the post id of the one found.
    fn rejoin_post(app: &Entity<AppState>, cx: &mut TestAppContext) -> Option<Option<String>> {
        app.read_with(cx, |state, _| {
            state
                .organizer_running_meeting(&left_target())
                .map(|target| {
                    assert_eq!(target.thread_id, CHANNEL);
                    target.message_id
                })
        })
    }

    #[gpui_kit::test]
    fn rejoining_before_the_post_arrived_joins_our_running_meeting(cx: &mut TestAppContext) {
        let app = app(cx);
        app.update(cx, |state, _| {
            state
                .live_meetings
                .insert(CHANNEL.to_owned(), running("ME"));
        });
        assert_eq!(
            rejoin_post(&app, cx),
            Some(Some("1790000000000".to_owned()))
        );
    }

    #[gpui_kit::test]
    fn rejoining_while_the_live_state_has_no_post_yet_keeps_waiting_for_it(
        cx: &mut TestAppContext,
    ) {
        let app = app(cx);
        app.update(cx, |state, _| {
            let mut meeting = running("me");
            meeting.message_id = Some("0".to_owned());
            state.live_meetings.insert(CHANNEL.to_owned(), meeting);
        });
        assert_eq!(rejoin_post(&app, cx), Some(None));
    }

    #[gpui_kit::test]
    fn rejoining_does_not_enter_a_meeting_someone_else_runs(cx: &mut TestAppContext) {
        let app = app(cx);
        app.update(cx, |state, _| {
            state
                .live_meetings
                .insert(CHANNEL.to_owned(), running("someone"));
        });
        assert_eq!(rejoin_post(&app, cx), None);
    }

    #[test]
    fn a_zero_post_id_is_no_post() {
        assert_eq!(super::real_post(Some("0")), None);
        assert_eq!(super::real_post(Some(" ")), None);
        assert_eq!(super::real_post(None), None);
        assert_eq!(
            super::real_post(Some("1790000000000")),
            Some("1790000000000")
        );
    }

    #[gpui_kit::test]
    fn rejoining_without_a_running_meeting_starts_it_again(cx: &mut TestAppContext) {
        let app = app(cx);
        assert_eq!(rejoin_post(&app, cx), None);
    }
}
