//! The colored lines above the stage of a call. Where the buttons don't fit beside the text, in a
//! small window, beside a wide chat or in another language, they go on in the next line.

use gpui_kit::component::h_flex;
use gpui_kit::*;

use crate::theme;

const HEIGHT: f32 = 40.;
/// Only counts once the banner has several lines.
const PADDING_Y: f32 = 4.;
const LINE_GAP: f32 = 4.;
const BUTTON_GAP: f32 = 12.;

pub(super) fn call_banner(
    id: &'static str,
    background: impl Into<Hsla>,
    text: impl Into<Hsla>,
) -> Stateful<Div> {
    h_flex()
        .id(id)
        .w_full()
        .min_h(px(HEIGHT))
        .flex_none()
        .flex_wrap()
        .px(px(20.))
        .py(px(PADDING_Y))
        .gap_x(px(BUTTON_GAP))
        .gap_y(px(LINE_GAP))
        .items_center()
        .justify_center()
        .bg(background.into())
        .text_color(text.into())
        .text_size(theme::text_label())
        .font_weight(FontWeight::SEMIBOLD)
}

/// The sentence of a banner, on two lines at most so that the stage keeps its place.
pub(super) fn banner_text(text: impl Into<SharedString>) -> Div {
    div()
        .min_w_0()
        .text_center()
        .line_clamp(2)
        .text_ellipsis()
        .child(text.into())
}

/// Buttons that go to the next line together.
pub(super) fn banner_buttons() -> Div {
    h_flex()
        .min_w_0()
        .flex_wrap()
        .gap_x(px(BUTTON_GAP))
        .gap_y(px(LINE_GAP))
        .items_center()
        .justify_center()
}
