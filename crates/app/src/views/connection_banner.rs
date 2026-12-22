use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::widgets::icon;
use crate::backend::SyncProgress;
use crate::connection_banner::BannerText;
use crate::theme;
use app_ui_kit::layout::ISLAND_GAP;

const BANNER_HEIGHT: f32 = 32.;
const BANNER_TEXT_SIZE: f32 = 12.;
const BANNER_ICON_SIZE: f32 = 14.;

/// `left` is the space the rail takes left of the islands, so the banner lines up with them.
pub fn render_connection_banner(
    banner: BannerText,
    sync_progress: Option<&SyncProgress>,
    left: f32,
    on_retry: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_leave: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let has_leave = banner.leave.is_some();
    let sync_label = sync_progress.map(|progress| {
        let percent = progress.percent();
        if progress.total > 0 {
            format!(
                "· {} {}/{} ({percent}%)",
                progress.phase, progress.done, progress.total
            )
        } else {
            format!("· {}", progress.phase)
        }
    });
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
        .child(div().min_w_0().truncate().child(banner.text))
        .children(sync_label.map(|label| {
            div()
                .min_w_0()
                .truncate()
                .text_color(theme::text_muted())
                .child(label)
        }))
        .children(banner.detail.map(|detail| {
            div()
                .flex_none()
                .text_color(theme::text_muted())
                .child(detail)
        }))
        .when_some(banner.leave, |row, label| {
            row.child(
                banner_button("connection-banner-leave", label)
                    .ml_auto()
                    .on_click(on_leave),
            )
        })
        .when_some(banner.action, |row, label| {
            row.child(
                banner_button("connection-banner-action", label)
                    .when(!has_leave, |button| button.ml_auto())
                    .on_click(on_retry),
            )
        })
}

pub(crate) fn banner_button(id: &'static str, label: String) -> Stateful<Div> {
    div()
        .id(id)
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

pub fn render_sync_progress_banner(progress: &SyncProgress, left: f32) -> impl IntoElement {
    let percent = progress.percent();
    let label = if progress.total > 0 {
        format!(
            "{} · {}/{} ({percent}%)",
            progress.phase, progress.done, progress.total
        )
    } else {
        progress.phase.clone()
    };
    h_flex()
        .debug_selector(|| "shell/sync-progress-banner".into())
        .flex_none()
        .h(px(BANNER_HEIGHT))
        .ml(px(left))
        .mr(px(ISLAND_GAP))
        .mb(px(ISLAND_GAP))
        .px(px(12.))
        .gap(px(8.))
        .items_center()
        .rounded(px(8.))
        .bg(theme::accent().opacity(0.12))
        .text_size(px(BANNER_TEXT_SIZE))
        .text_color(theme::text())
        .child(
            icon(IconName::Loader, BANNER_ICON_SIZE, theme::accent()).with_animation(
                "sync-progress-spinner",
                Animation::new(std::time::Duration::from_millis(900)).repeat(),
                |icon, delta| icon.transform(Transformation::rotate(percentage(delta))),
            ),
        )
        .child(div().min_w_0().truncate().child(label))
        .child(
            div()
                .ml_auto()
                .w(px(96.))
                .h(px(4.))
                .rounded_full()
                .bg(theme::surface_raised())
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(relative(percent as f32 / 100.))
                        .rounded_full()
                        .bg(theme::accent()),
                ),
        )
}
