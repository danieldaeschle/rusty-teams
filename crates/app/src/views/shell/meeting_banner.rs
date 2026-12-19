use std::time::Duration;

use gpui_kit::component::{
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    h_flex,
};
use gpui_kit::*;

use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;
use crate::views::{avatar::person_avatar, widgets::symbol};

pub(super) struct MeetingBanner {
    state: Entity<AppState>,
    tick: Option<Task<()>>,
    _subscription: Subscription,
}

impl MeetingBanner {
    pub(super) fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        // Prejoin opens and closes with a state notification, without a call event.
        let subscription = cx.observe(&state, |this, state, cx| {
            let state = state.read(cx);
            if this.tick.is_some() || !state.live_meetings.is_empty() {
                cx.notify();
            }
        });
        Self {
            state,
            tick: None,
            _subscription: subscription,
        }
    }
}

impl Render for MeetingBanner {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.read(cx);
        let Some((meeting, title)) = state.meeting_banner() else {
            self.tick = None;
            return div().into_any_element();
        };
        let thread = meeting.thread_id.clone();
        let post = meeting.message_id.clone();
        let active = state.call.as_ref().map(|call| call.id);
        let roster = &meeting.attendance;
        let shown = roster.people.len().min(roster.count).min(2);
        let mut faces = h_flex().flex_none();
        for person in roster.people.iter().take(shown) {
            faces = faces.child(div().ml(px(-6.)).child(person_avatar(
                &state.directory,
                person.user_id.as_deref(),
                &person.name,
                24.,
            )));
        }
        if roster.count > shown {
            faces = faces.child(
                h_flex()
                    .ml(px(-6.))
                    .min_w(px(24.))
                    .h(px(24.))
                    .px(px(4.))
                    .justify_center()
                    .rounded_full()
                    .bg(theme::background())
                    .text_size(px(11.))
                    .child(format!("+{}", roster.count - shown)),
            );
        }
        let clock = meeting.started_at.map(|start| {
            let seconds = (chrono::Utc::now().timestamp() - start).max(0);
            format!(
                "{:02}:{:02}:{:02}",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60
            )
        });
        // Only repaint this strip while a meeting is live. Recheck expiry on each tick.
        if self.tick.is_none() {
            self.tick = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        }
        h_flex()
            .debug_selector(|| "shell/live-meeting".into())
            .flex_none()
            .h(px(34.))
            .px(px(12.))
            .gap(px(12.))
            .bg(theme::meeting_avatar().opacity(if theme::shade().is_dark() { 0.42 } else { 0.14 }))
            .text_color(theme::text())
            .text_size(px(14.))
            .child(
                h_flex()
                    .size(px(24.))
                    .flex_none()
                    .rounded(px(4.))
                    .justify_center()
                    .bg(theme::meeting_avatar())
                    .child(symbol("meeting_live", 16., theme::white())),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .children(clock.map(|text| div().flex_none().child(text)))
            .child(faces)
            .child(
                Button::new("live-meeting-join")
                    .custom(
                        ButtonCustomVariant::new(cx)
                            .color(theme::meeting_avatar())
                            .foreground(theme::white())
                            .hover(theme::color(0x444791))
                            .active(theme::color(0x393b78)),
                    )
                    .rounded(px(4.))
                    .h(px(25.))
                    .label(tr(if active.is_some() {
                        "tray.back_to_meeting"
                    } else {
                        "common.join"
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let state = this.state.read(cx);
                        if state.call.as_ref().map(|call| call.id) != active
                            || !state.meeting_banner().is_some_and(|(live, _)| {
                                live.thread_id == thread && live.message_id == post
                            })
                        {
                            return;
                        }
                        if active.is_some() {
                            if let Some(windows) = super::call_windows(cx)
                                && windows.read(cx).app() == &this.state
                            {
                                windows.update(cx, |windows, cx| windows.return_to_call(cx));
                            }
                        } else {
                            this.state
                                .update(cx, |state, cx| state.join_meeting_call(&thread, cx));
                        }
                    })),
            )
            .into_any_element()
    }
}
