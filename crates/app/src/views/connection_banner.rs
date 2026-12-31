use app_ui_kit::spoken::{SpokenControl as _, announcement, joined, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::widgets::icon;
use crate::connection_banner::{BannerText, ConnectionNews};
use crate::theme;
use app_ui_kit::layout::ISLAND_GAP;

const BANNER_HEIGHT: f32 = 32.;
const BANNER_TEXT_SIZE: f32 = 12.;
const BANNER_ICON_SIZE: f32 = 14.;

/// `news` is what a screen reader says, `left` is the space the rail takes left of the islands, so the banner lines up with them.
pub fn render_connection_banner(
    banner: BannerText,
    news: ConnectionNews,
    left: f32,
    on_retry: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_leave: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let has_leave = banner.leave.is_some();
    h_flex()
        .debug_selector(|| "shell/connection-banner".into())
        .flex_none()
        .h(px(BANNER_HEIGHT))
        .ml(px(left))
        .mr(px(ISLAND_GAP))
        .mb(px(ISLAND_GAP))
        .px(px(12.))
        .gap(px(8.))
        .items_center()
        .rounded(px(8.))
        .bg(theme::amber().opacity(0.14))
        .text_size(px(BANNER_TEXT_SIZE))
        .text_color(theme::text())
        .child(icon(
            IconName::TriangleAlert,
            BANNER_ICON_SIZE,
            theme::amber(),
        ))
        .child(
            div()
                .id(("connection-banner-text", news.requested_tries))
                .text_reading(news.words)
                .aria_live_polite()
                .child(banner.text)
                .min_w_0()
                .truncate(),
        )
        .children(banner.detail.map(|detail| {
            read_text("connection-banner-detail", detail)
                .flex_none()
                .text_color(theme::text_muted())
        }))
        .when_some(banner.leave, |row, label| {
            row.child(
                banner_button("connection-banner-leave", label)
                    .ml_auto()
                    .on_press(on_leave),
            )
        })
        .when_some(banner.action, |row, label| {
            row.child(
                banner_button("connection-banner-action", label)
                    .when(!has_leave, |button| button.ml_auto())
                    .on_press(on_retry),
            )
        })
}

pub(crate) fn banner_button(id: impl Into<ElementId>, label: String) -> Stateful<Div> {
    div()
        .id(id)
        .button_named(label.clone())
        .flex_none()
        .px(px(8.))
        .py(px(2.))
        .rounded(px(6.))
        .cursor_pointer()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::accent_text())
        .hover(|button| button.bg(theme::row_hover()))
        .child(label)
}

/// A call that is ringing while all notifications are off: shown in the window, without sound.
pub fn render_pending_call_banner(
    ring_id: u64,
    left: f32,
    caller: String,
    subtitle: &'static str,
    ends_current_call: Option<String>,
    decline_label: String,
    accept_label: &'static str,
    on_decline: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_accept: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let news = joined([
        caller.clone(),
        subtitle.to_owned(),
        ends_current_call.clone().unwrap_or_default(),
    ]);
    h_flex()
        .id(("pending-call", ring_id))
        .group_named(caller.clone())
        .debug_selector(|| "shell/pending-call-banner".into())
        .flex_none()
        .h(px(BANNER_HEIGHT))
        .ml(px(left))
        .mr(px(ISLAND_GAP))
        .mb(px(ISLAND_GAP))
        .px(px(12.))
        .gap(px(8.))
        .items_center()
        .rounded(px(8.))
        .bg(theme::green().opacity(0.16))
        .text_size(px(BANNER_TEXT_SIZE))
        .text_color(theme::text())
        .child(announcement("pending-call-news", news))
        .child(icon(IconName::Phone, BANNER_ICON_SIZE, theme::green()))
        .child(
            read_text("pending-call-caller", caller)
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(
            read_text("pending-call-kind", subtitle)
                .min_w_0()
                .truncate()
                .text_color(theme::text_muted()),
        )
        .children(ends_current_call.map(|warning| {
            read_text("pending-call-warning", warning)
                .min_w_0()
                .truncate()
                .text_color(theme::amber())
        }))
        .child(
            banner_button(("pending-call-decline", ring_id), decline_label)
                .ml_auto()
                .on_press(on_decline),
        )
        .child(
            banner_button(("pending-call-accept", ring_id), accept_label.to_owned())
                .on_press(on_accept),
        )
}
