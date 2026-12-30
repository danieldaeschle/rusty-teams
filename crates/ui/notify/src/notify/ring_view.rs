use app_ui_kit::spoken::{SpokenControl as _, announcement, joined, read_heading, read_text};
use calling::AcceptMode;
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::center::NotificationCenter;
use super::layout::{AVATAR_GAP, TOAST_PADDING};
use super::platform;
use crate::app_state::AppState;
use crate::call::RingEntry;
use crate::i18n::tr;
use crate::theme;
use crate::views::avatar::person_avatar;
use crate::views::pulsing::pulsing;
use crate::views::widgets::icon;

pub const RING_AVATAR: f32 = 56.;
const RING_WIDTH: f32 = 3.;
const RING_GAP: f32 = 3.;
const TOAST_RADIUS: f32 = 10.;
const BUTTON_HEIGHT: f32 = 32.;

pub(super) fn toast_radius(window: &Window) -> Pixels {
    px(card_radius(platform::window_transparency_available(window)))
}

fn card_radius(window_transparent: bool) -> f32 {
    if window_transparent { TOAST_RADIUS } else { 0. }
}

pub struct RingView {
    app: Entity<AppState>,
    center: Entity<NotificationCenter>,
    ring_id: u64,
    embedded: bool,
    _subscription: Subscription,
}

impl RingView {
    pub fn new(center: Entity<NotificationCenter>, ring_id: u64, cx: &mut Context<Self>) -> Self {
        let app = center.read(cx).ring_owner(ring_id, cx);
        let subscription = cx.observe(&app, |_, _, cx| cx.notify());
        RingView {
            app,
            center,
            ring_id,
            embedded: false,
            _subscription: subscription,
        }
    }

    pub fn embedded(mut self) -> Self {
        self.embedded = true;
        self
    }
}

pub(super) fn answer_button(
    id: &'static str,
    label: &str,
    glyph: IconName,
    fill: Hsla,
    ink: Hsla,
) -> Stateful<gpui_kit::Div> {
    h_flex()
        .id(id)
        .button_named(label.to_owned())
        .h(px(BUTTON_HEIGHT))
        .px(px(10.))
        .gap(px(5.))
        .flex_none()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(fill)
        .text_color(ink)
        .text_size(theme::text_label())
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(|button| button.opacity(0.85))
        .child(icon(glyph, 16., ink))
        .child(label.to_owned())
}

/// With a second button for video, the drawn word alone does not say that it answers.
fn accept_words(entry: &RingEntry) -> String {
    if entry.ring.video {
        tr("shortcuts.label.accept_audio_call")
    } else {
        entry.accept_label().to_owned()
    }
}

fn caller_avatar(state: &AppState, entry: &RingEntry) -> AnyElement {
    let avatar = person_avatar(
        &state.directory,
        entry.caller_user_id().as_deref(),
        entry.caller_name(),
        RING_AVATAR,
    );
    let ringed = div()
        .p(px(RING_GAP))
        .rounded_full()
        .border(px(RING_WIDTH))
        .border_color(theme::green())
        .child(avatar);
    pulsing(ringed, "ring-avatar-pulse")
}

impl Render for RingView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.app.read(cx);
        let Some(entry) = state.rings.get(self.ring_id).cloned() else {
            return div().size_full().bg(theme::popup()).into_any_element();
        };
        if !self.embedded {
            window.set_window_title(&format!("{}: {}", entry.caller_name(), entry.subtitle()));
        }
        let ends_current = state.call.is_some();
        let avatar = caller_avatar(state, &entry);
        let ring_id = self.ring_id;
        let decline_center = self.center.clone();
        let accept_center = self.center.clone();
        let decline = answer_button(
            "ring-decline",
            &tr("notify.decline"),
            IconName::PhoneOff,
            theme::red(),
            theme::white(),
        )
        .on_press(move |_, _, cx| {
            cx.stop_propagation();
            decline_center.update(cx, |center, cx| center.decline_ring(ring_id, cx));
        });
        let accept = answer_button(
            "ring-accept",
            entry.accept_label(),
            IconName::Phone,
            theme::green(),
            theme::white(),
        )
        .aria_label(accept_words(&entry))
        .on_press(move |_, _, cx| {
            cx.stop_propagation();
            accept_center.update(cx, |center, cx| {
                center.accept_ring(ring_id, AcceptMode::Audio, cx)
            });
        });
        let video_center = self.center.clone();
        let accept_video = entry.ring.video.then(|| {
            answer_button(
                "ring-accept-video",
                &tr("notify.video"),
                IconName::Video,
                theme::green(),
                theme::white(),
            )
            .aria_label(tr("shortcuts.label.accept_video_call"))
            .on_press(move |_, _, cx| {
                cx.stop_propagation();
                video_center.update(cx, |center, cx| {
                    center.accept_ring(ring_id, AcceptMode::Video, cx)
                });
            })
        });
        div()
            .id(("ring", ring_id))
            .group_named(entry.caller_name().to_owned())
            .size_full()
            .rounded(toast_radius(window))
            .bg(theme::popup())
            .overflow_hidden()
            .child(announcement(
                "ring-news",
                joined([
                    entry.caller_name().to_owned(),
                    entry.subtitle().to_owned(),
                    if ends_current {
                        tr("notify.ends_current_call")
                    } else {
                        String::new()
                    },
                ]),
            ))
            .child(
                div().size_full().p(px(TOAST_PADDING)).child(
                    h_flex()
                        .size_full()
                        .gap(px(AVATAR_GAP))
                        .items_start()
                        .child(avatar)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    read_heading("ring-caller", entry.caller_name().to_owned())
                                        .truncate()
                                        .text_size(px(15.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme::text()),
                                )
                                .child(
                                    read_text("ring-kind", entry.subtitle())
                                        .text_size(theme::text_small())
                                        .text_color(theme::text_muted()),
                                )
                                .when(ends_current, |column| {
                                    column.child(
                                        read_text("ring-ends-call", tr("notify.ends_current_call"))
                                            .text_size(theme::text_small())
                                            .text_color(theme::amber()),
                                    )
                                })
                                .child(
                                    h_flex()
                                        .mt(px(8.))
                                        .gap(px(6.))
                                        .child(decline)
                                        .child(accept)
                                        .children(accept_video),
                                ),
                        ),
                ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{TOAST_RADIUS, card_radius};

    #[test]
    fn toast_cards_turn_square_without_window_transparency() {
        assert_eq!(card_radius(true), TOAST_RADIUS);
        assert_eq!(card_radius(false), 0.);
    }
}
