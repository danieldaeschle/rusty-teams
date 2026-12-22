//! Layout of the vendored `overflow_y_scrollbar` wrapper inside the app's
//! containers. The vendored crate's own tests do not build in this workspace.

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Context, Div, InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollDelta,
    ScrollWheelEvent, Styled as _, TestAppContext, VisualTestContext, Window, div, point, px,
};

const ROW_HEIGHT: f32 = 50.;
const LAST_ROW: &str = "scrollable-last-row";
const FOOTER: &str = "scrollable-footer";

fn row(selector: Option<&'static str>) -> Div {
    div()
        .h(px(ROW_HEIGHT))
        .flex_none()
        .when_some(selector, |row, selector| {
            row.debug_selector(move || selector.to_string())
        })
}

/// A list capped by its own `max_h` in an auto-height column, like the direct
/// reports on a profile card.
struct CappedList {
    rows: usize,
}

impl Render for CappedList {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let rows = (0..self.rows).map(|index| row((index + 1 == self.rows).then_some(LAST_ROW)));
        div().size_full().child(
            v_flex()
                .w(px(200.))
                .child(
                    v_flex()
                        .max_h(px(100.))
                        .overflow_y_scrollbar()
                        .children(rows),
                )
                .child(row(Some(FOOTER)).h(px(10.))),
        )
    }
}

fn open(cx: &mut TestAppContext, rows: usize) -> &mut VisualTestContext {
    cx.update(gpui_kit::init);
    let (_, window_cx) = cx.add_window_view(move |_, _| CappedList { rows });
    draw(window_cx);
    window_cx
}

fn draw(window_cx: &mut VisualTestContext) {
    window_cx.update(|window, cx| window.draw(cx).clear(cx));
}

fn top(window_cx: &mut VisualTestContext, selector: &'static str) -> f32 {
    f32::from(window_cx.debug_bounds(selector).unwrap().top())
}

#[gpui_kit::test]
fn a_list_capped_by_its_max_height_scrolls_with_the_wheel(cx: &mut TestAppContext) {
    let window_cx = open(cx, 4);
    assert_eq!(top(window_cx, FOOTER), 100.);
    assert_eq!(top(window_cx, LAST_ROW), 150.);

    window_cx.simulate_event(ScrollWheelEvent {
        position: point(px(50.), px(50.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(-100.))),
        ..Default::default()
    });
    draw(window_cx);
    assert_eq!(top(window_cx, LAST_ROW), 50.);
    assert_eq!(top(window_cx, FOOTER), 100.);
}

#[gpui_kit::test]
fn a_short_list_under_its_max_height_takes_its_content_height(cx: &mut TestAppContext) {
    let window_cx = open(cx, 1);
    assert_eq!(top(window_cx, FOOTER), 50.);
}
