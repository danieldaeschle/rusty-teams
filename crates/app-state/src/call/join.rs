use calling::MeetingTarget;
use gpui_kit::*;
use teams_core::{
    MeetingCode, MeetingLink, ThreadMeeting, find_meeting_link, meeting_code_from_id,
    opened_meeting_link, parse_meeting_link,
};

use super::launcher::not_ready;
use super::prejoin::{DemoMeeting, MeetingJoin};
use crate::app_state::{AppState, selection_for, selection_title};
use crate::runtime;

const DEMO_GUEST_COUNT: usize = 4;
const DEMO_CODE_THREAD: &str = "19:meeting_demo@thread.v2";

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
        if self.call.is_some() {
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
                self.start_meeting(join, Some(&options), cx)
            }
        }
    }

    fn join_meeting_code(&mut self, code: MeetingCode, mode: JoinMode, cx: &mut Context<Self>) {
        if self.call.is_some() {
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
        if self.call.is_some() || self.running_meeting(chat_id).is_some() || self.mode.demo {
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
        let receiver = runtime::spawn(async move { engine.meeting_join_url(&chat_id).await });
        cx.spawn(async move |this, cx| {
            let url = receiver.await.ok().and_then(Result::ok).flatten();
            this.update(cx, |state, cx| match url {
                Some(url) => state.join_link(&url, JoinMode::Prejoin, cx),
                None => state.raise_notice(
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
    /// calls are ready (the app is still starting or signing in) the latest link waits. Other
    /// Teams links only bring the window forward.
    pub fn open_teams_link(&mut self, link: &str, cx: &mut Context<Self>) {
        let Some(link) = opened_meeting_link(link) else {
            return;
        };
        if self.call_launcher.is_none() && !self.mode.demo {
            self.link_waiting_for_calls = Some(link);
            return;
        }
        self.join_link(&link, JoinMode::Prejoin, cx);
    }

    pub(crate) fn open_link_waiting_for_calls(&mut self, cx: &mut Context<Self>) {
        if let Some(link) = self.link_waiting_for_calls.take() {
            self.join_link(&link, JoinMode::Prejoin, cx);
        }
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
        if self.call.is_some() {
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
            let created = receiver.await.ok().and_then(Result::ok);
            this.update(cx, |state, cx| {
                state.meet_now_pending = false;
                match created {
                    Some(url) => state.join_link(&url, JoinMode::Prejoin, cx),
                    None => state.raise_notice(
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
