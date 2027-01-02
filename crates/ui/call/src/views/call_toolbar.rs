use app_ui_kit::key_stops::key_stop;
use app_ui_kit::list_cursor::TabStop as _;
use app_ui_kit::spoken::{SpokenControl as _, joined};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::call_view::DISABLED_OPACITY;
use super::widgets::icon;
use crate::i18n::tr;
use crate::theme;

pub(super) const TOOL_WIDTH: f32 = 56.;
pub(super) const TOOL_HEIGHT: f32 = 48.;
pub(super) const TOOL_GAP: f32 = 2.;
pub(super) const GROUP_GAP: f32 = 12.;
pub(super) const SPLIT_CHEVRON_WIDTH: f32 = 24.;
pub(super) const LEAVE_HEIGHT: f32 = 32.;
pub(super) const GROUP_DIVIDER_WIDTH: f32 = 1.;
const TOOL_ICON: f32 = 20.;
const TOOL_LABEL: f32 = 11.;
const TOOL_COUNT: f32 = 12.;
const TOOL_RADIUS: f32 = 6.;
const CHEVRON_ICON: f32 = 12.;
const TOOL_LABEL_PADDING: f32 = 2.;
/// Average advance of one character at [`TOOL_LABEL`] size, padding included.
const TOOL_CHAR_WIDTH: f32 = 6.;
const TOOL_WIDE_CHAR_WIDTH: f32 = 12.;
/// Hangul, kana and CJK start here.
const FIRST_WIDE_CHAR: char = '\u{1100}';

/// About how wide a tool with this label gets on one line.
pub(super) fn tool_width(label: &str) -> f32 {
    label_width(label).max(TOOL_WIDTH)
}

fn label_width(label: &str) -> f32 {
    label
        .chars()
        .map(|letter| {
            if letter >= FIRST_WIDE_CHAR {
                TOOL_WIDE_CHAR_WIDTH
            } else {
                TOOL_CHAR_WIDTH
            }
        })
        .sum()
}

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
    let label: SharedString = label.into();
    v_flex()
        .id(id)
        .min_w(px(TOOL_WIDTH))
        .px(px(TOOL_LABEL_PADDING))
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
                .when(cfg!(test), |row| row.debug_selector(|| "tool-icon".into()))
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
                .when(cfg!(test), |text| {
                    text.debug_selector(|| "tool-label".into())
                })
                .text_size(px(TOOL_LABEL))
                .line_height(px(TOOL_LABEL + 3.))
                .text_color(color)
                .whitespace_nowrap()
                .child(label),
        )
}

/// A face that the Tab key stops at, also when the tool can't be used: its description says why.
pub(super) fn reached_by_tab(face: Stateful<Div>) -> Stateful<Div> {
    key_stop(face).ring_inside()
}

/// A click focuses the tool, so Space presses it again, as in Teams.
pub(super) fn on_tool_click(
    tool: Stateful<Div>,
    label: SharedString,
    handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    tool.focusable()
        .button_named(label)
        .capture_key_down(ignore_held_space)
        .on_press(handler)
}

/// A tool that is drawn but can't be used now. The reason is its tooltip.
pub(super) fn unusable_tool(
    tool: Stateful<Div>,
    label: impl Into<SharedString>,
    reason: String,
) -> Stateful<Div> {
    dimmed_tool(tool, label)
        .aria_description(reason.clone())
        .tooltip(move |window, cx| Tooltip::new(reason.clone()).build(window, cx))
}

pub(super) fn dimmed_tool(tool: Stateful<Div>, label: impl Into<SharedString>) -> Stateful<Div> {
    tool.opacity(DISABLED_OPACITY)
        .cursor_default()
        .button_named(label)
        .aria_disabled(true)
        .on_any_mouse_down(|_, window, _| window.prevent_default())
}

/// Names the button that opens more choices for `name`.
pub(super) fn more_for(name: &str) -> String {
    joined([tr("calls.organizer.more"), name.to_owned()])
}

/// Only a fresh Space press clicks: a Ctrl+Space hold that outlives Ctrl must not flip the mic.
fn ignore_held_space(event: &KeyDownEvent, window: &mut Window, _: &mut App) {
    if event.is_held && event.keystroke.key == "space" {
        window.prevent_default();
    }
}

pub(super) fn tool_trigger(
    button_id: &'static str,
    name: impl Into<SharedString>,
    face: Stateful<Div>,
) -> Button {
    Button::new(button_id)
        .accessibility_label(name)
        .ghost()
        .p_0()
        .min_w(px(TOOL_WIDTH))
        .h(px(TOOL_HEIGHT))
        .rounded(px(TOOL_RADIUS))
        .child(face)
}

pub(super) fn split_chevron(button_id: &'static str, face_id: &'static str, name: &str) -> Button {
    Button::new(button_id)
        .accessibility_label(more_for(name))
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

#[cfg(test)]
mod tests {
    use gpui_kit::assets::IconName;
    use gpui_kit::{
        Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
        TestAppContext, Window, div,
    };

    use super::{TOOL_HEIGHT, TOOL_WIDTH, tool_face, tool_width};

    struct OneTool(&'static str);

    impl Render for OneTool {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let face = tool_face("tool", IconName::Plus, self.0, false);
            div().flex().child(face.debug_selector(|| "tool".into()))
        }
    }

    fn face_metrics(label: &'static str, cx: &mut TestAppContext) -> (f32, f32, f32) {
        let (_, window_cx) = cx.add_window_view(|_, _| OneTool(label));
        window_cx.update(|window, cx| window.draw(cx).clear(cx));
        let bounds = window_cx.debug_bounds("tool").expect("tool drawn");
        let icon = window_cx.debug_bounds("tool-icon").expect("icon drawn");
        let text = window_cx.debug_bounds("tool-label").expect("label drawn");
        assert_eq!(f32::from(bounds.size.height), TOOL_HEIGHT);
        (
            f32::from(bounds.size.width),
            f32::from(icon.top() - bounds.top()),
            f32::from(text.size.height),
        )
    }

    #[gpui_kit::test]
    fn a_long_label_widens_its_tool_and_keeps_its_icon_aligned(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (chat_width, chat_icon_top, chat_label_height) = face_metrics("Chat", cx);
        assert_eq!(chat_width, TOOL_WIDTH);
        let (pop_out_width, pop_out_icon_top, pop_out_label_height) = face_metrics("Pop out", cx);
        assert_eq!(pop_out_width, TOOL_WIDTH);
        assert_eq!(pop_out_icon_top, chat_icon_top);
        assert_eq!(pop_out_label_height, chat_label_height);
        for label in ["Conversation", "Bater papo", "Trò chuyện", "Κοινή χρήση"] {
            let (width, icon_top, label_height) = face_metrics(label, cx);
            assert!(width > TOOL_WIDTH, "{label}");
            assert_eq!(icon_top, chat_icon_top, "{label}");
            assert_eq!(label_height, chat_label_height, "{label}");
        }
    }

    #[test]
    fn the_estimate_grows_for_long_labels() {
        for label in ["Chat", "People", "Reactions", "Pop out"] {
            assert_eq!(tool_width(label), TOOL_WIDTH, "{label}");
        }
        for label in [
            "Conversation",
            "Bater papo",
            "Trò chuyện",
            "Κοινή χρήση",
            "Отдельное окно",
            "Користувачі",
            "リアクション",
        ] {
            assert!(tool_width(label) > TOOL_WIDTH, "{label}");
        }
    }
}
