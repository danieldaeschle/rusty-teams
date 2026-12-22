use std::time::Duration;

use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
};
use gpui_kit::*;

use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;
use crate::views::{avatar::person_avatar, widgets::symbol};

/// The live meeting strip between the title bar (or the connection banner) and the islands.
pub(crate) use app_ui_kit::layout::MEETING_BANNER_HEIGHT;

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
            if !state.shown {
                this.tick = None;
            } else if this.tick.is_some() || !state.live_meetings.is_empty() || state.call.is_some()
            {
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
        let target = meeting.map(|live| (live.thread_id.clone(), live.message_id.clone()));
        let active = state.call.as_ref().map(|call| call.id);
        let empty = Default::default();
        let roster = meeting.map(|live| &live.attendance).unwrap_or(&empty);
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
        let clock = meeting.and_then(|live| live.started_at).map(|start| {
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
            .h(px(MEETING_BANNER_HEIGHT))
            .px(px(12.))
            .gap(px(12.))
            .bg(theme::bubble_own())
            .text_color(theme::text())
            .text_size(px(14.))
            .child(
                h_flex()
                    .size(px(24.))
                    .flex_none()
                    .rounded(px(4.))
                    .justify_center()
                    .bg(theme::accent())
                    .child(symbol("meeting_live", 16., theme::on_accent())),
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
                    .primary()
                    .rounded(px(4.))
                    .h(px(25.))
                    .label(tr(if active.is_some() {
                        "tray.back_to_meeting"
                    } else {
                        "common.join"
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let state = this.state.read(cx);
                        let Some((current, _)) = state.meeting_banner() else {
                            return;
                        };
                        if state.call.as_ref().map(|call| call.id) != active {
                            return;
                        }
                        if active.is_some() {
                            if let Some(windows) = super::call_windows(cx)
                                && windows.read(cx).app() == &this.state
                            {
                                windows.update(cx, |windows, cx| windows.return_to_call(cx));
                            }
                        } else if let (Some((thread, post)), Some(live)) = (&target, current)
                            && live.thread_id == *thread
                            && live.message_id == *post
                        {
                            this.state
                                .update(cx, |state, cx| state.join_meeting_call(thread, cx));
                        }
                    })),
            )
            .into_any_element()
    }
}
