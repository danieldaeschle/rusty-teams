use crate::i18n::tr;
use app_ui_kit::spoken::{SpokenControl as _, announcement, joined, read_heading, read_text};
use chrono::{Local, Offset, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::center::NotificationCenter;
use super::layout::{AVATAR_GAP, TOAST_PADDING};
use super::ring_view::{RING_AVATAR, answer_button, toast_radius};
use crate::app_state::AppState;
use crate::call::ReminderPhase;
use crate::call::meeting_subtitle;
use crate::theme;
use crate::views::widgets::icon;

const MEETING_ICON: f32 = 22.;
const LIVE_DOT: f32 = 7.;
const CLOSE_BUTTON: f32 = 24.;
const CLOSE_INSET: f32 = 8.;
const CLOSE_CLEARANCE: f32 = 20.;

pub struct MeetingToastView {
    center: Entity<NotificationCenter>,
    app: Entity<AppState>,
    toast_id: u64,
    embedded: bool,
    /// What a screen reader said last: once for each phase, not for each minute.
    said: Option<(ReminderPhase, String)>,
    _subscriptions: [Subscription; 2],
}

impl MeetingToastView {
    pub fn new(center: Entity<NotificationCenter>, toast_id: u64, cx: &mut Context<Self>) -> Self {
        let app = center.read(cx).meeting_owner(toast_id, cx);
        let subscriptions = [
            cx.observe(&app, |_, _, cx| cx.notify()),
            cx.observe(&center, |_, _, cx| cx.notify()),
        ];
        MeetingToastView {
            center,
            app,
            toast_id,
            embedded: false,
            said: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn embedded(mut self) -> Self {
        self.embedded = true;
        self
    }

    fn news(&mut self, phase: ReminderPhase, words: String) -> String {
        if (self.said.as_ref()).is_none_or(|(said, _)| *said != phase) {
            self.said = Some((phase, words.clone()));
        }
        self.said.as_ref().map_or(words, |(_, said)| said.clone())
    }
}

impl Render for MeetingToastView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(toast) = self.app.read(cx).meeting_toasts.get(self.toast_id).cloned() else {
            return div().size_full().bg(theme::popup()).into_any_element();
        };
        let subject = toast.shown_subject();
        if !self.embedded {
            window.set_window_title(&subject);
        }
        let subtitle = meeting_subtitle(&toast, Utc::now(), Local::now().offset().fix());
        let news = self.news(toast.phase, joined([subject.clone(), subtitle.clone()]));
        let toast_id = self.toast_id;
        let join_center = self.center.clone();
        let snooze_app = self.app.clone();
        let dismiss_app = self.app.clone();
        let snooze = answer_button(
            "meeting-snooze",
            &tr("notify.snooze"),
            IconName::AlarmClock,
            theme::popup_hover(),
            theme::text(),
        )
        .on_press(move |_, _, cx| {
            cx.stop_propagation();
            snooze_app.update(cx, |state, cx| state.snooze_meeting_toast(toast_id, cx));
        });
        let dismiss = div()
            .id("meeting-dismiss")
            .button_named(tr("common.close"))
            .absolute()
            .top(px(CLOSE_INSET))
            .right(px(CLOSE_INSET))
            .size(px(CLOSE_BUTTON))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|button| button.bg(theme::row_hover()))
            .child(icon(IconName::Close, 14., theme::text_muted()))
            .on_press(move |_, _, cx| {
                cx.stop_propagation();
                dismiss_app.update(cx, |state, cx| state.dismiss_meeting_toast(toast_id, cx));
            });
        let join = answer_button(
            "meeting-join",
            &tr("notify.join"),
            IconName::Video,
            theme::accent(),
            theme::on_accent(),
        )
        .on_press(move |_, _, cx| {
            cx.stop_propagation();
            join_center.update(cx, |center, cx| center.join_meeting_toast(toast_id, cx));
        });
        let live = toast.phase == ReminderPhase::Live;
        let buttons = if toast.phase == ReminderPhase::Soon {
            h_flex().mt(px(8.)).gap(px(6.)).child(snooze).child(join)
        } else {
            h_flex().mt(px(8.)).gap(px(6.)).child(join)
        };
        div()
            .id(("meeting-toast", toast_id))
            .group_named(subject.clone())
            .size_full()
            .rounded(toast_radius(window))
            .bg(theme::popup())
            .overflow_hidden()
            .child(announcement("meeting-news", news))
            .child(
                div().size_full().p(px(TOAST_PADDING)).child(
                    h_flex()
                        .size_full()
                        .gap(px(AVATAR_GAP))
                        .items_start()
                        .child(
                            div()
                                .size(px(RING_AVATAR))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(theme::border_strong())
                                .child(icon(IconName::Video, MEETING_ICON, theme::text())),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .pr(px(CLOSE_CLEARANCE))
                                .gap(px(2.))
                                .child(
                                    read_heading("meeting-subject", subject)
                                        .truncate()
                                        .text_size(px(15.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme::text()),
                                )
                                .child(
                                    h_flex()
                                        .gap(px(6.))
                                        .items_center()
                                        .text_size(theme::text_small())
                                        .text_color(theme::text_muted())
                                        .when(live, |row| {
                                            row.child(
                                                div()
                                                    .size(px(LIVE_DOT))
                                                    .flex_none()
                                                    .rounded_full()
                                                    .bg(theme::green()),
                                            )
                                        })
                                        .child(read_text("meeting-when", subtitle)),
                                )
                                .child(buttons),
                        ),
                ),
            )
            .child(dismiss)
            .into_any_element()
    }
}
