use std::time::{Duration, Instant};

use calling::MeetingTarget;
use gpui_kit::*;
use teams_core::{
    ChatMeeting, MeetingCode, MeetingLink, ThreadMeeting, find_meeting_link, meeting_code_from_id,
    opened_meeting_link, parse_meeting_link,
};
use tokio::sync::oneshot;

use super::launcher::{not_ready, sign_in_needed};
use super::prejoin::{DemoMeeting, MeetingJoin};
use crate::app_state::{AppState, selection_for, selection_title};
use crate::runtime;

const DEMO_GUEST_COUNT: usize = 4;
const DEMO_CODE_THREAD: &str = "19:meeting_demo@thread.v2";
/// How long a meeting link opened before sign-in finished still opens once calls are ready.
const LINK_WAIT: Duration = Duration::from_secs(5 * 60);

/// The pending answer of the calling service to a meeting code.
pub(crate) type MeetingLookup = oneshot::Receiver<Result<MeetingTarget, String>>;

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
    /// A link another app opened: the pre-join screen, unless one is open already. A meeting ID is
    /// looked up first, and another one can open meanwhile.
    OpenedLink,
    Direct,
}

impl AppState {
    fn join_resolved_meeting(
        &mut self,
        target: MeetingTarget,
        title: Option<String>,
        join_url: Option<String>,
        mode: JoinMode,
        cx: &mut Context<Self>,
    ) {
        if mode == JoinMode::Direct && self.call.is_some() {
            self.keep_call_instead_of(&target, cx);
            return;
        }
        if mode == JoinMode::OpenedLink && self.prejoin.is_some() {
            return;
        }
        let title = title
            .or_else(|| {
                selection_for(&self.sidebar, &target.thread_id)
                    .map(|selection| selection_title(&self.sidebar, &selection))
            })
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
            join_url,
            demo: DemoMeeting {
                guests: DEMO_GUEST_COUNT,
                lobby: false,
                organizer: false,
            },
        };
        match mode {
            JoinMode::Prejoin | JoinMode::OpenedLink => self.stage_meeting_join(join, cx),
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

    /// The preview is called like the chat of the meeting.
    fn preview_untitled_meeting(&mut self, target: MeetingTarget, cx: &mut Context<Self>) {
        self.join_resolved_meeting(target, None, None, JoinMode::Prejoin, cx);
    }

    fn join_meeting_code(
        &mut self,
        code: MeetingCode,
        title: Option<String>,
        mode: JoinMode,
        cx: &mut Context<Self>,
    ) {
        if mode == JoinMode::Direct && self.call.is_some() {
            self.refuse_second_call(cx);
            return;
        }
        // Demo mode answers at once; GPUI tests send the answer when they want it.
        #[cfg(test)]
        if let Some(lookup) = self.next_meeting_lookup.take() {
            self.join_looked_up_meeting(lookup, title, Some(code.url), mode, cx);
            return;
        }
        let meeting_data = code.meeting_data();
        let join_url = Some(code.url);
        if self.mode.demo {
            let target = MeetingTarget {
                thread_id: DEMO_CODE_THREAD.to_owned(),
                message_id: None,
                tenant_id: "demo-tenant".to_owned(),
                organizer_id: "demo-organizer".to_owned(),
                meeting_data: Some(meeting_data),
            };
            self.join_resolved_meeting(target, title, join_url, mode, cx);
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
        let lookup = runtime::spawn(async move { launcher.resolve_meeting(&meeting_data).await });
        self.join_looked_up_meeting(lookup, title, join_url, mode, cx);
    }

    fn join_looked_up_meeting(
        &mut self,
        lookup: MeetingLookup,
        title: Option<String>,
        join_url: Option<String>,
        mode: JoinMode,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let resolved = lookup.await.ok().unwrap_or_else(|| Err(String::new()));
            this.update(cx, |state, cx| match resolved {
                Ok(target) => state.join_resolved_meeting(target, title, join_url, mode, cx),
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
                Some(ChatMeeting { url: Some(url), .. }) => state.join_meeting_link(&url, cx),
                Some(ChatMeeting {
                    target: Some(target),
                    ..
                }) => state.preview_untitled_meeting(meeting_target(&target), cx),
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
        self.join_link(text, None, JoinMode::Prejoin, cx);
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
        self.join_link(&link, None, JoinMode::OpenedLink, cx);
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

    /// Without a subject the meeting is called like its chat.
    pub(super) fn join_event_meeting(
        &mut self,
        join_url: &str,
        subject: &str,
        cx: &mut Context<Self>,
    ) {
        let title = Some(subject.to_owned()).filter(|subject| !subject.trim().is_empty());
        self.join_link(join_url, title, JoinMode::Prejoin, cx);
    }

    pub(crate) fn join_link(
        &mut self,
        text: &str,
        title: Option<String>,
        mode: JoinMode,
        cx: &mut Context<Self>,
    ) {
        match parse_meeting_link(text) {
            Some(MeetingLink::Thread(meeting)) => self.join_resolved_meeting(
                meeting_target(&meeting),
                title,
                Some(text.trim().to_owned()),
                mode,
                cx,
            ),
            Some(MeetingLink::Code(code)) => self.join_meeting_code(code, title, mode, cx),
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
            self.preview_untitled_meeting(target, cx);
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
            Some(target) => self.preview_untitled_meeting(target, cx),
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
            self.preview_untitled_meeting(target, cx);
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
                    Ok(url) => state.join_meeting_link(&url, cx),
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
        self.join_meeting_code(code, None, JoinMode::Prejoin, cx);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use calling::{CallState, CallUpdate, MeetingTarget, call_channel};
    use chatsvc::{CalendarEvent, ResponseType};
    use gpui_kit::{AppContext as _, Context, Entity, TestAppContext};
    use store::Store;
    use tokio::sync::oneshot;

    use crate::app_state::{AppState, Mode, selection_for, selection_title};
    use crate::call::prejoin::{JoinOptions, PrejoinMic};

    const SHORT_LINK: &str = "https://teams.microsoft.com/meet/234567890123?p=demo";
    const PLANNING: &str = "19:meeting_planning@thread.v2";
    const REVIEW: &str = "19:meeting_review@thread.v2";

    fn demo_app(cx: &mut TestAppContext) -> Entity<AppState> {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        cx.update(|cx| cx.new(|_| AppState::new(store, mode)))
    }

    fn thread_link(thread_id: &str) -> String {
        format!(
            "https://teams.microsoft.com/l/meetup-join/{}/0?context=%7b%22Tid%22%3a%22demo-tenant%22%2c%22Oid%22%3a%22demo-organizer%22%7d",
            thread_id.replace(':', "%3a").replace('@', "%40")
        )
    }

    fn meeting_on(thread_id: &str) -> MeetingTarget {
        MeetingTarget {
            thread_id: thread_id.to_owned(),
            message_id: None,
            tenant_id: "demo-tenant".to_owned(),
            organizer_id: "demo-organizer".to_owned(),
            meeting_data: None,
        }
    }

    type LookupAnswer = oneshot::Sender<Result<MeetingTarget, String>>;

    /// The click on Join; the calling service has not answered yet.
    fn click_short_link(
        app: &Entity<AppState>,
        join: JoinEvent,
        title: &str,
        cx: &mut TestAppContext,
    ) -> LookupAnswer {
        let (answer, lookup) = oneshot::channel();
        app.update(cx, |state, cx| {
            state.next_meeting_lookup = Some(lookup);
            join(state, SHORT_LINK, title, cx);
        });
        answer
    }

    fn join_by_short_link(
        app: &Entity<AppState>,
        join: JoinEvent,
        title: &str,
        answer: Result<MeetingTarget, String>,
        cx: &mut TestAppContext,
    ) {
        click_short_link(app, join, title, cx).send(answer).unwrap();
        cx.run_until_parked();
    }

    /// Thread and title of the open preview.
    fn preview(app: &Entity<AppState>, cx: &TestAppContext) -> Option<(String, String)> {
        app.read_with(cx, |state, _| {
            let join = &state.prejoin.as_ref()?.join;
            Some((join.target.thread_id.clone(), join.title.clone()))
        })
    }

    fn named(thread_id: &str, title: &str) -> Option<(String, String)> {
        Some((thread_id.to_owned(), title.to_owned()))
    }

    fn join_from_calendar(
        state: &mut AppState,
        url: &str,
        title: &str,
        cx: &mut Context<AppState>,
    ) {
        state.join_calendar_meeting(Some(url), title, cx);
    }

    fn join_from_reminder(
        state: &mut AppState,
        url: &str,
        title: &str,
        cx: &mut Context<AppState>,
    ) {
        let now = chrono::Utc::now();
        let event = CalendarEvent {
            object_id: format!("{title} {url}"),
            subject: title.into(),
            start: now + chrono::Duration::minutes(2),
            end: now + chrono::Duration::minutes(32),
            online: true,
            join_url: Some(url.into()),
            response: ResponseType::Accepted,
            ..Default::default()
        };
        state
            .meeting_toasts
            .update(&[&event], &Default::default(), now, true);
        assert!(state.meeting_toasts.latest().is_some());
        state.join_latest_meeting_toast(cx);
    }

    type JoinEvent = fn(&mut AppState, &str, &str, &mut Context<AppState>);
    const JOIN_BUTTONS: [(&str, JoinEvent); 2] = [
        ("calendar", join_from_calendar),
        ("reminder", join_from_reminder),
    ];

    /// The app in the meeting of `thread_id`.
    fn in_meeting(thread_id: &str, cx: &mut TestAppContext) -> Entity<AppState> {
        let app = demo_app(cx);
        let (handle, _control) = call_channel();
        app.update(cx, |state, cx| {
            state.next_demo_call = Some(handle);
            state.join_meeting_link(&thread_link(thread_id), cx);
            let id = state.prejoin.as_ref().unwrap().id;
            state.confirm_prejoin(id, JoinOptions::default(), PrejoinMic::Saved, None, cx);
            let connected = CallState::Connected {
                since: std::time::Instant::now(),
            };
            state.apply_call_update(1, CallUpdate::State(connected), cx);
        });
        app
    }

    #[gpui_kit::test]
    fn an_event_meeting_keeps_its_title_for_every_link(cx: &mut TestAppContext) {
        for (button, join) in JOIN_BUTTONS {
            for other_preview_open in [false, true] {
                let start = |cx: &mut TestAppContext| {
                    let app = demo_app(cx);
                    if other_preview_open {
                        app.update(cx, |state, cx| {
                            join_from_calendar(state, &thread_link(REVIEW), "Review", cx)
                        });
                    }
                    app
                };
                let name = format!("{button}, other preview open: {other_preview_open}");
                let expected = named(PLANNING, "Planning");

                let app = start(cx);
                join_by_short_link(&app, join, "Planning", Ok(meeting_on(PLANNING)), cx);
                assert_eq!(preview(&app, cx), expected, "{name}, short link");

                let app = start(cx);
                app.update(cx, |state, cx| {
                    join(state, &thread_link(PLANNING), "Planning", cx)
                });
                assert_eq!(preview(&app, cx), expected, "{name}, thread link");
            }
        }
    }

    #[gpui_kit::test]
    fn a_waiting_join_does_not_lend_its_title_to_the_next_one(cx: &mut TestAppContext) {
        for (button, join) in JOIN_BUTTONS {
            let app = demo_app(cx);
            let _unanswered = click_short_link(&app, join, "Planning", cx);
            join_by_short_link(&app, join, "Review", Ok(meeting_on(REVIEW)), cx);
            assert_eq!(preview(&app, cx), named(REVIEW, "Review"), "{button}");
        }
    }

    #[gpui_kit::test]
    fn an_event_without_a_title_is_called_like_its_chat(cx: &mut TestAppContext) {
        const RETRO: &str = "demo-chat-meeting-retro";
        for (button, join) in JOIN_BUTTONS {
            for title in ["", "  "] {
                let name = format!("{button}, title {title:?}");
                let app = demo_app(cx);
                join_by_short_link(&app, join, title, Ok(meeting_on(PLANNING)), cx);
                assert_eq!(preview(&app, cx), named(PLANNING, "Meeting"), "{name}");

                let app = demo_app(cx);
                join_by_short_link(&app, join, title, Ok(meeting_on(RETRO)), cx);
                let chat_title = app.read_with(cx, |state, _| {
                    let chat = selection_for(&state.sidebar, RETRO).unwrap();
                    selection_title(&state.sidebar, &chat)
                });
                assert_eq!(preview(&app, cx), named(RETRO, &chat_title), "{name}");

                let app = demo_app(cx);
                app.update(cx, |state, cx| {
                    join(state, &thread_link(PLANNING), title, cx)
                });
                assert_eq!(preview(&app, cx), named(PLANNING, "Meeting"), "{name}");
            }
        }
    }

    #[gpui_kit::test]
    fn a_join_that_opens_no_preview_leaves_the_open_one_alone(cx: &mut TestAppContext) {
        for (button, join) in JOIN_BUTTONS {
            let app = in_meeting(PLANNING, cx);
            let open = named(REVIEW, "Review");
            app.update(cx, |state, cx| {
                join_from_calendar(state, &thread_link(REVIEW), "Review", cx);
                join(state, "https://example.invalid/meeting", "Elsewhere", cx);
                assert!(state.notice.take().is_some(), "{button}, unknown link");
            });
            assert_eq!(preview(&app, cx), open, "{button}, unknown link");

            join_by_short_link(&app, join, "Unknown", Err("no such meeting".into()), cx);
            assert_eq!(preview(&app, cx), open, "{button}, unknown code");
            app.update(cx, |state, _| {
                assert!(state.notice.take().is_some(), "{button}, unknown code")
            });

            // The meeting I am in comes back to the front instead of opening a preview.
            app.update(cx, |state, cx| {
                join(state, &thread_link(PLANNING), "Planning", cx);
                assert!(state.raise_call_window && state.notice.is_none());
                state.raise_call_window = false;
            });
            assert_eq!(preview(&app, cx), open, "{button}, running, thread link");
            join_by_short_link(&app, join, "Planning", Ok(meeting_on(PLANNING)), cx);
            assert_eq!(preview(&app, cx), open, "{button}, running, short link");
            app.read_with(cx, |state, _| {
                assert!(state.raise_call_window && state.notice.is_none());
            });
        }
    }

    #[gpui_kit::test]
    fn a_second_meeting_by_short_link_keeps_its_title_into_the_call(cx: &mut TestAppContext) {
        for (button, join) in JOIN_BUTTONS {
            let app = in_meeting(REVIEW, cx);
            join_by_short_link(&app, join, "Planning", Ok(meeting_on(PLANNING)), cx);
            assert_eq!(preview(&app, cx), named(PLANNING, "Planning"), "{button}");
            app.update(cx, |state, cx| {
                assert!(state.prejoin.as_ref().unwrap().separate_window);
                // The first call ends before the click on Join.
                state.call = None;
                let (handle, _control) = call_channel();
                state.next_demo_call = Some(handle);
                let id = state.prejoin.as_ref().unwrap().id;
                state.confirm_prejoin(id, JoinOptions::default(), PrejoinMic::Saved, None, cx);
                let title = &state.call.as_ref().unwrap().model.title;
                assert_eq!(title, "Planning", "{button}");
            });
        }
    }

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
