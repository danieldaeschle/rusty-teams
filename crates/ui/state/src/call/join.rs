use calling::MeetingTarget;
use gpui_kit::*;
use teams_core::{
    ChatMeeting, MeetingCode, MeetingLink, ThreadMeeting, find_meeting_link, meeting_code_from_id,
    parse_meeting_link,
};

use super::launcher::{not_ready, sign_in_needed};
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
        if mode == JoinMode::Direct && self.call.is_some() {
            self.keep_call_instead_of(&target, cx);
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
                self.connect_meeting(join, &options, None, camera, None, cx)
            }
        }
    }

    fn join_meeting_code(&mut self, code: MeetingCode, mode: JoinMode, cx: &mut Context<Self>) {
        if mode == JoinMode::Direct && self.call.is_some() {
            self.refuse_second_call(cx);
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

    /// "Meet now" in a channel header. The meeting has no post yet: the call joins the channel
    /// without one and the calling service posts the "Meeting started" root of the thread, as
    /// for the Teams web client.
    pub fn start_channel_meeting(&mut self, channel_id: &str, cx: &mut Context<Self>) {
        if self.call.is_some() {
            self.refuse_second_call(cx);
            return;
        }
        // A second click while the tenant lookup runs must not stage the prejoin twice.
        if self.meet_now_pending {
            return;
        }
        if self.mode.demo {
            let target = MeetingTarget {
                thread_id: channel_id.to_owned(),
                message_id: None,
                tenant_id: "demo-tenant".to_owned(),
                organizer_id: "demo-organizer".to_owned(),
                meeting_data: None,
            };
            self.join_resolved_meeting(target, JoinMode::Prejoin, cx);
            return;
        }
        let (Some(engine), Some(organizer_id)) = (
            self.engine.clone(),
            self.directory.me.as_ref().map(|me| me.user_id.clone()),
        ) else {
            self.raise_notice(
                app_base::ui_locale::tr("calls.notice.not_connected"),
                None,
                cx,
            );
            return;
        };
        let thread_id = channel_id.to_owned();
        let generation = (self.prejoin_count, self.call_count);
        self.meet_now_pending = true;
        let receiver = runtime::spawn(async move { engine.my_tenant_id().await });
        cx.spawn(async move |this, cx| {
            let tenant_id = receiver.await.ok().and_then(Result::ok);
            this.update(cx, |state, cx| {
                let target = tenant_id.map(|tenant_id| MeetingTarget {
                    thread_id,
                    message_id: None,
                    tenant_id,
                    organizer_id,
                    meeting_data: None,
                });
                state.finish_channel_meeting_lookup(generation, target, cx);
            })
            .ok();
        })
        .detach();
    }

    /// The tenant lookup of "Meet now" in a channel ended. A call or another prejoin that
    /// started meanwhile wins: the lookup is dropped instead of replacing it.
    fn finish_channel_meeting_lookup(
        &mut self,
        generation: (u64, u64),
        target: Option<MeetingTarget>,
        cx: &mut Context<Self>,
    ) {
        self.meet_now_pending = false;
        // A call that started and ended meanwhile counts too: its end screen stays.
        if self.call.is_some() || (self.prejoin_count, self.call_count) != generation {
            cx.notify();
            return;
        }
        match target {
            Some(target) => self.join_resolved_meeting(target, JoinMode::Prejoin, cx),
            None => self.raise_notice(
                app_base::ui_locale::tr("calls.notice.meet_now_failed"),
                None,
                cx,
            ),
        }
    }

    pub fn start_meet_now(&mut self, cx: &mut Context<Self>) {
        if self.call.is_some() && !self.can_join_another_meeting() {
            self.refuse_second_call(cx);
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
    fn meet_now_in_a_channel_joins_the_channel_without_a_post(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, mode)));
        let channel = "19:channel@thread.tacv2";
        app.update(cx, |state, cx| state.start_channel_meeting(channel, cx));
        app.read_with(cx, |state, _| {
            let join = &state.prejoin.as_ref().expect("prejoin").join;
            assert_eq!(join.target.thread_id, channel);
            assert_eq!(join.target.message_id, None);
            assert_eq!(join.conversation_id.as_deref(), Some(channel));
            assert!(state.call.is_none());
        });
    }

    #[gpui_kit::test]
    fn a_late_channel_meeting_lookup_does_not_replace_another_prejoin(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, mode)));
        let lookup_target = |thread_id: &str| calling::MeetingTarget {
            thread_id: thread_id.to_owned(),
            message_id: None,
            tenant_id: "demo-tenant".to_owned(),
            organizer_id: "demo-organizer".to_owned(),
            meeting_data: None,
        };
        let first = "19:first@thread.tacv2";
        let other = "19:other@thread.tacv2";
        app.update(cx, |state, cx| {
            // Meet now in the first channel waits for the tenant; meanwhile another prejoin opens.
            let generation = (state.prejoin_count, state.call_count);
            state.start_channel_meeting(other, cx);
            state.meet_now_pending = true;
            state.finish_channel_meeting_lookup(generation, Some(lookup_target(first)), cx);
            assert!(!state.meet_now_pending);
            let join = &state.prejoin.as_ref().expect("prejoin").join;
            assert_eq!(join.target.thread_id, other);
        });
        app.update(cx, |state, cx| {
            state.prejoin = None;
            let generation = (state.prejoin_count, state.call_count);
            state.meet_now_pending = true;
            state.finish_channel_meeting_lookup(generation, Some(lookup_target(first)), cx);
            let join = &state.prejoin.as_ref().expect("prejoin").join;
            assert_eq!(join.target.thread_id, first);
        });
        // A call that started and ended during the lookup also drops it.
        app.update(cx, |state, cx| {
            state.prejoin = None;
            let generation = (state.prejoin_count, state.call_count);
            state.call_count += 1;
            state.meet_now_pending = true;
            state.finish_channel_meeting_lookup(generation, Some(lookup_target(first)), cx);
            assert!(state.prejoin.is_none());
            assert!(!state.meet_now_pending);
        });
    }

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
