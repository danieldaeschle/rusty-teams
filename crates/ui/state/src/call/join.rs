use std::time::{Duration, Instant};

use calling::MeetingTarget;
use gpui_kit::*;
use teams_core::{
    ChatMeeting, MeetingCode, MeetingLink, ThreadMeeting, find_meeting_link, meeting_code_from_id,
    opened_meeting_link, parse_meeting_link,
};

use super::launcher::{not_ready, sign_in_needed};
use super::prejoin::{DemoMeeting, MeetingJoin};
use crate::app_state::{AppState, selection_for, selection_title};
use crate::runtime;

const DEMO_GUEST_COUNT: usize = 4;
const DEMO_CODE_THREAD: &str = "19:meeting_demo@thread.v2";
/// How long a meeting link opened before sign-in finished still opens once calls are ready.
const LINK_WAIT: Duration = Duration::from_secs(5 * 60);

pub fn meeting_target(meeting: &ThreadMeeting) -> MeetingTarget {
    MeetingTarget {
        thread_id: meeting.thread_id.clone(),
        message_id: meeting.message_id.clone(),
        tenant_id: meeting.tenant_id.clone(),
        organizer_id: meeting.organizer_id.clone(),
        meeting_data: None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum JoinMode {
    Prejoin,
    Direct,
}

impl AppState {
    fn join_resolved_meeting(
        &mut self,
        target: MeetingTarget,
        mode: JoinMode,
        cx: &mut Context<Self>,
    ) {
        if mode == JoinMode::Direct && self.call.is_some() {
            self.show_call(true, cx);
            return;
        }
        let title = selection_for(&self.sidebar, &target.thread_id)
            .map(|selection| selection_title(&self.sidebar, &selection))
            .unwrap_or_else(|| app_base::ui_locale::tr("calls.model.meeting"));
        let organizer = self
            .directory
            .me
            .as_ref()
            .is_some_and(|me| me.user_id.eq_ignore_ascii_case(&target.organizer_id));
        let join = MeetingJoin {
            conversation_id: Some(target.thread_id.clone()),
            target,
            title,
            organizer,
            demo: DemoMeeting {
                guests: DEMO_GUEST_COUNT,
                lobby: false,
                organizer: false,
            },
        };
        match mode {
            JoinMode::Prejoin => self.stage_meeting_join(join, cx),
            JoinMode::Direct => {
                let options = self.join_options.clone();
                let camera = if options.camera_on {
                    calling::camera::CameraStart::Saved
                } else {
                    calling::camera::CameraStart::Off
                };
                self.connect_meeting(join, &options, None, camera, cx)
            }
        }
    }

    fn join_meeting_code(&mut self, code: MeetingCode, mode: JoinMode, cx: &mut Context<Self>) {
        if mode == JoinMode::Direct && self.call.is_some() {
            self.show_call(true, cx);
            return;
        }
        let meeting_data = code.meeting_data();
        if self.mode.demo {
            let target = MeetingTarget {
                thread_id: DEMO_CODE_THREAD.to_owned(),
                message_id: None,
                tenant_id: "demo-tenant".to_owned(),
                organizer_id: "demo-organizer".to_owned(),
                meeting_data: Some(meeting_data),
            };
            self.join_resolved_meeting(target, mode, cx);
            return;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            self.raise_notice(
                app_base::ui_locale::tr("calls.notice.not_connected"),
                None,
                cx,
            );
            return;
        };
        let receiver = runtime::spawn(async move { launcher.resolve_meeting(&meeting_data).await });
        cx.spawn(async move |this, cx| {
            let resolved = receiver.await.ok().unwrap_or_else(|| Err(String::new()));
            this.update(cx, |state, cx| match resolved {
                Ok(target) => state.join_resolved_meeting(target, mode, cx),
                Err(message) if message == sign_in_needed() => state.raise_sign_in_notice(cx),
                Err(message) if message == not_ready() => state.raise_notice(message, None, cx),
                Err(_) => {
                    state.raise_notice(app_base::ui_locale::tr("calls.notice.not_found"), None, cx)
                }
            })
            .ok();
        })
        .detach();
    }

    /// Teams offers Join in every meeting chat; without a running call the meeting starts from its join link.
    pub fn join_chat_meeting(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        if self.running_meeting(chat_id).is_some() || self.mode.demo {
            self.join_meeting_call(chat_id, cx);
            return;
        }
        let Some(engine) = self.engine.clone() else {
            self.raise_notice(
                app_base::ui_locale::tr("calls.notice.not_connected"),
                None,
                cx,
            );
            return;
        };
        let chat_id = chat_id.to_owned();
        let receiver = runtime::spawn(async move { engine.meeting_join(&chat_id).await });
        cx.spawn(async move |this, cx| {
            let join = receiver.await.ok().and_then(Result::ok).flatten();
            this.update(cx, |state, cx| match join {
                Some(ChatMeeting { url: Some(url), .. }) => {
                    state.join_link(&url, JoinMode::Prejoin, cx)
                }
                Some(ChatMeeting {
                    target: Some(target),
                    ..
                }) => state.join_resolved_meeting(meeting_target(&target), JoinMode::Prejoin, cx),
                _ => state.raise_notice(
                    app_base::ui_locale::tr("calls.notice.meeting_unavailable"),
                    None,
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    pub fn join_meeting_link(&mut self, text: &str, cx: &mut Context<Self>) {
        self.join_link(text, JoinMode::Prejoin, cx);
    }

    /// A meeting link another app opened with this one shows the meeting's pre-join screen. Until
    /// calls are ready (the app is still starting or signing in) the latest link waits, for
    /// [`LINK_WAIT`] at most. Other Teams links only bring the window forward, and a pre-join
    /// screen already open stays: a link from a web page never swaps the meeting under the user.
    pub fn open_teams_link(&mut self, link: &str, cx: &mut Context<Self>) {
        let Some(link) = opened_meeting_link(link) else {
            return;
        };
        if self.prejoin.is_some() {
            return;
        }
        if self.call_launcher.is_none() && !self.mode.demo {
            self.link_waiting_for_calls = Some((link, Instant::now()));
            return;
        }
        self.join_link(&link, JoinMode::Prejoin, cx);
    }

    pub(crate) fn open_link_waiting_for_calls(&mut self, cx: &mut Context<Self>) {
        if let Some(link) = self.waiting_link().map(str::to_owned) {
            self.link_waiting_for_calls = None;
            self.open_teams_link(&link, cx);
        }
    }

    /// The meeting link that waits for calls, unless it waited too long.
    pub(crate) fn waiting_link(&self) -> Option<&str> {
        let (link, since) = self.link_waiting_for_calls.as_ref()?;
        (since.elapsed() < LINK_WAIT).then_some(link.as_str())
    }

    pub(crate) fn join_link(&mut self, text: &str, mode: JoinMode, cx: &mut Context<Self>) {
        match parse_meeting_link(text) {
            Some(MeetingLink::Thread(meeting)) => {
                self.join_resolved_meeting(meeting_target(&meeting), mode, cx)
            }
            Some(MeetingLink::Code(code)) => self.join_meeting_code(code, mode, cx),
            None => self.raise_notice(
                app_base::ui_locale::tr("calls.notice.meeting_unavailable"),
                None,
                cx,
            ),
        }
    }

    pub fn start_meet_now(&mut self, cx: &mut Context<Self>) {
        if self.call.is_some() && !self.can_join_another_meeting() {
            self.show_call(true, cx);
            return;
        }
        if self.meet_now_pending {
            return;
        }
        if self.mode.demo {
            let target = MeetingTarget {
                thread_id: DEMO_CODE_THREAD.to_owned(),
                message_id: None,
                tenant_id: "demo-tenant".to_owned(),
                organizer_id: "demo-organizer".to_owned(),
                meeting_data: None,
            };
            self.join_resolved_meeting(target, JoinMode::Prejoin, cx);
            return;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            self.raise_notice(
                app_base::ui_locale::tr("calls.notice.not_connected"),
                None,
                cx,
            );
            return;
        };
        self.meet_now_pending = true;
        cx.notify();
        let meet_now_subject = app_base::ui_locale::tr("calls.chrome.meet_now");
        let receiver =
            runtime::spawn(async move { launcher.create_meet_now(&meet_now_subject).await });
        cx.spawn(async move |this, cx| {
            let created = receiver.await.unwrap_or_else(|_| Err(String::new()));
            this.update(cx, |state, cx| {
                state.meet_now_pending = false;
                match created {
                    Ok(url) => state.join_link(&url, JoinMode::Prejoin, cx),
                    Err(message) if message == sign_in_needed() => state.raise_sign_in_notice(cx),
                    Err(_) => state.raise_notice(
                        app_base::ui_locale::tr("calls.notice.meet_now_failed"),
                        None,
                        cx,
                    ),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn join_meeting_by_id(
        &mut self,
        meeting_id: &str,
        passcode: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if let Some((url, _)) = find_meeting_link(meeting_id) {
            self.join_meeting_link(&url, cx);
            return Ok(());
        }
        let code = meeting_code_from_id(meeting_id, passcode)
            .ok_or_else(|| app_base::ui_locale::tr("calls.notice.bad_meeting_id"))?;
        self.join_meeting_code(code, JoinMode::Prejoin, cx);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};
    use store::Store;

    use crate::app_state::{AppState, Mode};

    #[gpui_kit::test]
    fn meet_now_opens_the_prejoin_like_teams(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, mode)));
        app.update(cx, |state, cx| state.start_meet_now(cx));
        app.read_with(cx, |state, _| {
            assert!(state.prejoin.is_some());
            assert!(state.call.is_none());
        });
    }

    #[gpui_kit::test]
    fn a_call_in_another_org_keeps_a_second_one_from_starting(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, mode)));
        app.update(cx, |state, cx| {
            state.call_elsewhere = true;
            state.start_meet_now(cx);
        });
        app.read_with(cx, |state, _| {
            assert!(state.prejoin.is_none());
            assert!(state.call.is_none());
        });
    }
}

#[cfg(test)]
mod opened_link_tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gpui_kit::{AppContext, Entity, TestAppContext};
    use store::Store;

    use crate::app_state::{AppState, Mode};

    const LINK: &str = "msteams:/l/meetup-join/19%3ameeting_one%40thread.v2/0?context=%7b%22Tid%22%3a%22t%22%2c%22Oid%22%3a%22o%22%7d";

    fn state(demo: bool, cx: &mut TestAppContext) -> Entity<AppState> {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo,
            ..Mode::default()
        };
        cx.update(|cx| cx.new(|_| AppState::new(store, mode)))
    }

    fn staged_thread(app: &Entity<AppState>, cx: &mut TestAppContext) -> Option<String> {
        cx.update(|cx| {
            app.read(cx)
                .prejoin
                .as_ref()
                .map(|pending| pending.join.target.thread_id.clone())
        })
    }

    #[gpui_kit::test]
    fn an_opened_meeting_link_shows_its_pre_join_screen(cx: &mut TestAppContext) {
        let app = state(true, cx);
        cx.update(|cx| app.update(cx, |state, cx| state.open_teams_link(LINK, cx)));
        assert_eq!(
            staged_thread(&app, cx).as_deref(),
            Some("19:meeting_one@thread.v2")
        );
    }

    #[gpui_kit::test]
    fn an_opened_link_never_replaces_an_open_pre_join_screen(cx: &mut TestAppContext) {
        let app = state(true, cx);
        let other = LINK.replace("meeting_one", "meeting_two");
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.open_teams_link(LINK, cx);
                state.open_teams_link(&other, cx);
            })
        });
        assert_eq!(
            staged_thread(&app, cx).as_deref(),
            Some("19:meeting_one@thread.v2")
        );
    }

    #[gpui_kit::test]
    fn a_link_before_calls_are_ready_waits_and_expires(cx: &mut TestAppContext) {
        let app = state(false, cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.open_teams_link(LINK, cx);
                state.open_teams_link("msteams:/l/chat/0/0", cx);
            })
        });
        cx.update(|cx| {
            let state = app.read(cx);
            assert!(state.prejoin.is_none());
            let waiting = state.waiting_link().unwrap();
            assert!(waiting.starts_with("https://teams.microsoft.com/l/meetup-join/"));
        });
        cx.update(|cx| {
            app.update(cx, |state, _| {
                let old = Instant::now()
                    .checked_sub(Duration::from_secs(6 * 60))
                    .unwrap();
                state.link_waiting_for_calls.as_mut().unwrap().1 = old;
                assert_eq!(state.waiting_link(), None);
            })
        });
    }
}
