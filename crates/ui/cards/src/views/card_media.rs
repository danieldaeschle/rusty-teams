use crate::app_state::AppHandle;
use crate::views::image_memory::bounded;
use app_ui_kit::spoken::{SpokenControl as _, joined};
use gpui_kit::assets::IconName;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::CardMedia;

use super::widgets::icon;
use crate::i18n::tr;
use crate::theme;

const MEDIA_WIDTH: f32 = 360.;
const MEDIA_HEIGHT: f32 = 202.;
const MEDIA_RADIUS: f32 = 6.;
const PLAY_BUTTON: f32 = 52.;
const PLAY_GLYPH: f32 = 24.;
const PLAY_BACKDROP: f32 = 0.6;
const HOVER_TINT: f32 = 0.12;

pub fn media_view(media: &CardMedia, id: &str, cx: &App) -> AnyElement {
    let source_url = media.source_url.clone();
    let alt_text = media.alt_text.clone();
    let spoken = joined([tr("recap.play"), alt_text.clone().unwrap_or_default()]);
    let state = cx.global::<AppHandle>().0.read(cx);
    let poster = media
        .poster_url
        .as_ref()
        .filter(|url| url.starts_with("https://"))
        .and_then(|url| state.directory.image(url))
        .map(|entry| {
            poster_image(entry.path.clone())
                .with_fallback(placeholder)
                .into_any_element()
        })
        .unwrap_or_else(placeholder);
    div()
        .id(ElementId::Name(format!("{id}-media").into()))
        .group(SharedString::from(format!("{id}-media")))
        .relative()
        .w(px(MEDIA_WIDTH))
        .h(px(MEDIA_HEIGHT))
        .max_w(relative(1.))
        .flex_none()
        .overflow_hidden()
        .rounded(px(MEDIA_RADIUS))
        .cursor_pointer()
        .when_some(alt_text, |frame, alt_text| {
            frame.tooltip(move |window, cx| Tooltip::new(alt_text.clone()).build(window, cx))
        })
        .button_named(spoken)
        .on_press(move |_, _, cx| {
            cx.stop_propagation();
            crate::render::hooks::open_link(&source_url, cx);
        })
        .child(poster)
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .group_hover(SharedString::from(format!("{id}-media")), |tint| {
                    tint.bg(gpui_kit::white().opacity(HOVER_TINT))
                })
                .child(
                    div()
                        .size(px(PLAY_BUTTON))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(gpui_kit::black().opacity(PLAY_BACKDROP))
                        .child(icon(IconName::Play, PLAY_GLYPH, gpui_kit::white())),
                ),
        )
        .into_any_element()
}

fn poster_image(path: std::path::PathBuf) -> Img {
    img(bounded(path))
        .size_full()
        .rounded(px(MEDIA_RADIUS))
        .object_fit(ObjectFit::Cover)
        .with_loading(placeholder)
}

fn placeholder() -> AnyElement {
    div()
        .size_full()
        .bg(theme::surface_raised())
        .into_any_element()
}
