use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::widgets::icon;
use crate::theme;

pub(super) const TOOL_WIDTH: f32 = 56.;
pub(super) const TOOL_HEIGHT: f32 = 48.;
pub(super) const TOOL_GAP: f32 = 2.;
pub(super) const GROUP_GAP: f32 = 12.;
pub(super) const SPLIT_CHEVRON_WIDTH: f32 = 20.;
pub(super) const LEAVE_HEIGHT: f32 = 32.;
pub(super) const GROUP_DIVIDER_WIDTH: f32 = 1.;
const TOOL_ICON: f32 = 20.;
const TOOL_LABEL: f32 = 11.;
const TOOL_COUNT: f32 = 12.;
const TOOL_RADIUS: f32 = 6.;
const CHEVRON_ICON: f32 = 12.;

pub(super) fn tool_face(
    id: impl Into<ElementId>,
    glyph: IconName,
    label: impl Into<SharedString>,
    active: bool,
) -> Stateful<Div> {
    counted_tool_face(id, glyph, label, active, None)
}

/// A toolbar face with a number beside its icon, like the head count on
/// Teams' People button.
pub(super) fn counted_tool_face(
    id: impl Into<ElementId>,
    glyph: IconName,
    label: impl Into<SharedString>,
    active: bool,
    count: Option<usize>,
) -> Stateful<Div> {
    let color = if active {
        theme::accent_text()
    } else {
        theme::text()
    };
    v_flex()
        .id(id)
        .w(px(TOOL_WIDTH))
        .h(px(TOOL_HEIGHT))
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(3.))
        .rounded(px(TOOL_RADIUS))
        .cursor_pointer()
        .hover(|face| face.bg(theme::row_hover()))
        .child(
            h_flex()
                .items_center()
                .gap(px(3.))
                .child(icon(glyph, TOOL_ICON, color))
                .when_some(count, |row, count| {
                    row.child(
                        div()
                            .text_size(px(TOOL_COUNT))
                            .line_height(px(TOOL_ICON))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color)
                            .child(count.to_string()),
                    )
                }),
        )
        .child(
            div()
                .text_size(px(TOOL_LABEL))
                .line_height(px(TOOL_LABEL + 3.))
                .text_color(color)
                .child(label.into()),
        )
}

/// A click focuses the tool, so Space presses it again, as in Teams.
pub(super) fn on_tool_click(
    tool: Stateful<Div>,
    label: SharedString,
    handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    tool.focusable()
        .role(Role::Button)
        .aria_label(label)
        .capture_key_down(ignore_held_space)
        .on_click(handler)
}

/// Only a fresh Space press clicks: a Ctrl+Space hold that outlives Ctrl must not flip the mic.
fn ignore_held_space(event: &KeyDownEvent, window: &mut Window, _: &mut App) {
    if event.is_held && event.keystroke.key == "space" {
        window.prevent_default();
    }
}

pub(super) fn tool_trigger(button_id: &'static str, face: Stateful<Div>) -> Button {
    Button::new(button_id)
        .ghost()
        .p_0()
        .w(px(TOOL_WIDTH))
        .h(px(TOOL_HEIGHT))
        .rounded(px(TOOL_RADIUS))
        .child(face)
}

pub(super) fn split_chevron(button_id: &'static str, face_id: &'static str) -> Button {
    Button::new(button_id)
        .ghost()
        .p_0()
        .w(px(SPLIT_CHEVRON_WIDTH))
        .h(px(TOOL_HEIGHT))
        .rounded(px(TOOL_RADIUS))
        .child(
            div()
                .id(face_id)
                .w(px(SPLIT_CHEVRON_WIDTH))
                .h(px(TOOL_HEIGHT))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(TOOL_RADIUS))
                .hover(|face| face.bg(theme::row_hover()))
                .child(icon(IconName::ChevronDown, CHEVRON_ICON, theme::text())),
        )
}

pub(super) fn group_divider() -> Div {
    div()
        .flex_none()
        .w(px(GROUP_DIVIDER_WIDTH))
        .h(px(TOOL_HEIGHT - 16.))
        .bg(theme::border())
}
