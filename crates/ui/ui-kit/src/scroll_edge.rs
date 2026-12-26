use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;

pub const EDGE_THICKNESS: f32 = 1.;
const SCROLLED_THRESHOLD: f32 = 0.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeRule {
    Always,
    WhenScrolled,
}

pub fn content_hidden_above(offset_y: Pixels) -> bool {
    f32::from(offset_y) < -SCROLLED_THRESHOLD
}

pub fn edge_visible(rule: EdgeRule, offset_y: Pixels) -> bool {
    match rule {
        EdgeRule::Always => true,
        EdgeRule::WhenScrolled => content_hidden_above(offset_y),
    }
}

pub fn edge_divider(tag: &'static str) -> Div {
    div()
        .debug_selector(move || tag.into())
        .w_full()
        .h(px(EDGE_THICKNESS))
        .flex_none()
        .bg(theme::border())
}

pub fn settled_offset(offset: Point<Pixels>, max_offset: Point<Pixels>) -> Point<Pixels> {
    let settle = |value: Pixels, max: Pixels| value.max(-max.max(px(0.))).min(px(0.));
    point(
        settle(offset.x, max_offset.x),
        settle(offset.y, max_offset.y),
    )
}

pub fn scroll_offset(handle: &ScrollHandle) -> Point<Pixels> {
    settled_offset(handle.offset(), handle.max_offset())
}

pub fn with_top_edge(
    scroll_area: impl IntoElement,
    handle: &ScrollHandle,
    tag: &'static str,
) -> Div {
    let visible = edge_visible(EdgeRule::WhenScrolled, scroll_offset(handle).y);
    div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(scroll_area)
        .when(visible, |area| {
            area.child(edge_divider(tag).absolute().top_0().left_0().right_0())
        })
}

/// The names of the lines at the start and at the end of a scroll area.
#[derive(Debug, Clone, Copy)]
pub struct EdgeTags {
    pub start: &'static str,
    pub end: &'static str,
}

/// An area that scrolls up and down, with a line at each edge that hides content.
#[derive(IntoElement)]
pub struct ScrollWithEdges {
    id: ElementId,
    tags: EdgeTags,
    content: AnyElement,
}

/// The scroll position belongs to `id`.
pub fn scroll_with_edges(
    id: impl Into<ElementId>,
    tags: EdgeTags,
    content: impl IntoElement,
) -> ScrollWithEdges {
    ScrollWithEdges {
        id: id.into(),
        tags,
        content: content.into_any_element(),
    }
}

impl RenderOnce for ScrollWithEdges {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let handle = window
            .use_keyed_state(self.id.clone(), cx, |_, _| ScrollHandle::default())
            .read(cx)
            .clone();
        // The scrollbar keeps its state under the nearest id, so each area needs its own.
        v_flex()
            .id(SharedString::from(format!("{}-area", self.id)))
            .relative()
            .w_full()
            .min_h_0()
            .child(
                div()
                    .id(self.id)
                    .w_full()
                    .min_h_0()
                    .overflow_y_scroll()
                    .restrict_scroll_to_axis()
                    .track_scroll(&handle)
                    .child(self.content),
            )
            .vertical_scrollbar(&handle)
            .child(edge_lines(&handle, Axis::Vertical, self.tags))
    }
}

/// A line at each edge behind which a scroll area hides content. Place it after the area: it is
/// laid out later, so even the first frame knows how much there is to scroll.
pub fn edge_lines(handle: &ScrollHandle, axis: Axis, tags: EdgeTags) -> impl IntoElement {
    let handle = handle.clone();
    canvas(
        move |bounds, window, cx| {
            let shown = bounds.intersect(&window.content_mask().bounds);
            let (before, after) = content_hidden(&handle, axis);
            if !(before || after) || shown.is_empty() {
                return None;
            }
            let mut lines = div()
                .relative()
                .w(shown.size.width)
                .h(shown.size.height)
                .when(before, |area| {
                    area.child(match axis {
                        Axis::Vertical => edge_divider(tags.start).absolute().top_0().left_0(),
                        Axis::Horizontal => side_divider(tags.start).left_0(),
                    })
                })
                .when(after, |area| {
                    area.child(match axis {
                        Axis::Vertical => edge_divider(tags.end).absolute().bottom_0().left_0(),
                        Axis::Horizontal => side_divider(tags.end).right_0(),
                    })
                })
                .into_any_element();
            lines.prepaint_as_root(shown.origin, shown.size.into(), window, cx);
            Some(lines)
        },
        |_, lines, window, cx| {
            if let Some(mut lines) = lines {
                lines.paint(window, cx);
            }
        },
    )
    .absolute()
    .inset_0()
}

fn side_divider(tag: &'static str) -> Div {
    div()
        .debug_selector(move || tag.into())
        .absolute()
        .top_0()
        .h_full()
        .w(px(EDGE_THICKNESS))
        .bg(theme::border())
}

/// Whether content is hidden before and after the visible part.
fn content_hidden(handle: &ScrollHandle, axis: Axis) -> (bool, bool) {
    let offset = scroll_offset(handle).along(axis);
    let rest = f32::from(handle.max_offset().along(axis) + offset);
    (content_hidden_above(offset), rest > SCROLLED_THRESHOLD)
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use gpui_kit::{
        Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
        ScrollDelta, ScrollHandle, ScrollWheelEvent, StatefulInteractiveElement as _, Styled as _,
        TestAppContext, TouchPhase, VisualTestContext, Window, div, point, px,
    };

    use super::{
        EdgeRule, content_hidden_above, edge_visible, scroll_offset, settled_offset, with_top_edge,
    };

    const EDGE_TAG: &str = "test-edge-line";
    const ROW_HEIGHT: f32 = 40.;
    const ROW_COUNT: usize = 60;

    struct EdgeList {
        handle: ScrollHandle,
        rendered_offsets: Rc<RefCell<Vec<f32>>>,
    }

    impl Render for EdgeList {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            self.rendered_offsets
                .borrow_mut()
                .push(f32::from(scroll_offset(&self.handle).y));
            let rows =
                (0..ROW_COUNT).map(|row_index| div().id(row_index).h(px(ROW_HEIGHT)).flex_none());
            let scroll_area = div()
                .id("edge-list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.handle)
                .children(rows);
            div().size_full().flex().flex_col().child(with_top_edge(
                scroll_area,
                &self.handle,
                EDGE_TAG,
            ))
        }
    }

    struct Harness<'a> {
        window_cx: &'a mut VisualTestContext,
        handle: ScrollHandle,
        notifications: Rc<Cell<usize>>,
        rendered_offsets: Rc<RefCell<Vec<f32>>>,
    }

    impl Harness<'_> {
        fn draw(&mut self) {
            self.window_cx
                .update(|window, cx| window.draw(cx).clear(cx));
        }

        fn wheel(&mut self, delta_y: f32, touch_phase: TouchPhase) {
            self.window_cx.simulate_event(ScrollWheelEvent {
                position: point(px(100.), px(200.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(delta_y))),
                touch_phase,
                ..Default::default()
            });
            self.draw();
        }

        fn touchpad_swipe(&mut self, delta_y: f32, steps: usize) {
            self.wheel(delta_y, TouchPhase::Started);
            for _ in 0..steps {
                self.wheel(delta_y, TouchPhase::Moved);
            }
            self.wheel(0., TouchPhase::Ended);
        }

        fn offset_y(&self) -> f32 {
            f32::from(self.handle.offset().y)
        }

        fn shows_line(&mut self) -> bool {
            self.window_cx.debug_bounds(EDGE_TAG).is_some()
        }
    }

    fn open(cx: &mut TestAppContext) -> Harness<'_> {
        cx.update(gpui_kit::init);
        let handle = ScrollHandle::new();
        let rendered_offsets = Rc::new(RefCell::new(Vec::new()));
        let (view, window_cx): (Entity<EdgeList>, _) = cx.add_window_view({
            let handle = handle.clone();
            let rendered_offsets = rendered_offsets.clone();
            move |_, _| EdgeList {
                handle,
                rendered_offsets,
            }
        });
        let notifications = Rc::new(Cell::new(0));
        window_cx.update({
            let notifications = notifications.clone();
            move |_, cx| {
                cx.observe(&view, move |_, _| {
                    notifications.set(notifications.get() + 1)
                })
                .detach()
            }
        });
        let mut harness = Harness {
            window_cx,
            handle,
            notifications,
            rendered_offsets,
        };
        harness.draw();
        harness
    }

    #[gpui_kit::test]
    fn touchpad_overscroll_at_the_top_changes_nothing(cx: &mut TestAppContext) {
        let mut harness = open(cx);
        harness.notifications.set(0);
        harness.touchpad_swipe(35., 12);
        assert_eq!(harness.offset_y(), 0.);
        assert_eq!(harness.notifications.get(), 0, "no re-render at the edge");
        assert!(!harness.shows_line());
    }

    #[gpui_kit::test]
    fn touchpad_overscroll_at_the_bottom_changes_nothing(cx: &mut TestAppContext) {
        let mut harness = open(cx);
        harness.wheel(-100_000., TouchPhase::Moved);
        let bottom = harness.offset_y();
        assert!(bottom < -1000.);
        harness.notifications.set(0);
        harness.touchpad_swipe(-35., 12);
        assert_eq!(harness.offset_y(), bottom);
        assert_eq!(harness.notifications.get(), 0);
        assert!(harness.shows_line());
    }

    #[gpui_kit::test]
    fn overshoot_past_the_top_is_never_rendered(cx: &mut TestAppContext) {
        let mut harness = open(cx);
        harness.wheel(-10., TouchPhase::Moved);
        assert_eq!(harness.offset_y(), -10.);
        harness.rendered_offsets.borrow_mut().clear();
        harness.touchpad_swipe(400., 2);
        assert_eq!(harness.offset_y(), 0.);
        let rendered = harness.rendered_offsets.borrow().clone();
        assert!(
            rendered.iter().all(|offset| *offset <= 0.),
            "render saw an offset past the top: {rendered:?}"
        );
        assert!(!harness.shows_line());
    }

    #[gpui_kit::test]
    fn scrolling_down_from_the_top_still_scrolls(cx: &mut TestAppContext) {
        let mut harness = open(cx);
        harness.touchpad_swipe(-30., 4);
        assert_eq!(harness.offset_y(), -150.);
        assert!(harness.shows_line());
        harness.touchpad_swipe(30., 4);
        assert_eq!(harness.offset_y(), 0.);
        assert!(!harness.shows_line());
    }

    struct NestedList {
        outer: ScrollHandle,
        inner: ScrollHandle,
    }

    impl Render for NestedList {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            // A page that fits, so it sits at both edges at once, holding a
            // short list that scrolls on its own, like a field in Settings.
            let inner = div()
                .id("nested-inner")
                .h(px(200.))
                .flex_none()
                .overflow_y_scroll()
                .track_scroll(&self.inner)
                .children((0..20).map(|row_index| div().id(row_index).h(px(ROW_HEIGHT))));
            let page = div()
                .id("nested-outer")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.outer)
                .child(inner);
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(with_top_edge(page, &self.outer, EDGE_TAG))
        }
    }

    #[gpui_kit::test]
    fn a_list_inside_a_page_at_its_edge_still_scrolls(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let outer = ScrollHandle::new();
        let inner = ScrollHandle::new();
        let (_, window_cx) = cx.add_window_view({
            let outer = outer.clone();
            let inner = inner.clone();
            move |_, _| NestedList { outer, inner }
        });
        window_cx.update(|window, cx| window.draw(cx).clear(cx));
        for delta_y in [-120., 40.] {
            window_cx.simulate_event(ScrollWheelEvent {
                position: point(px(100.), px(100.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(delta_y))),
                ..Default::default()
            });
            window_cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        assert_eq!(inner.offset().y, px(-80.));
        assert_eq!(outer.offset().y, px(0.));
    }

    #[test]
    fn settled_offset_stays_inside_the_scroll_range() {
        let max = point(px(0.), px(500.));
        assert_eq!(settled_offset(point(px(0.), px(120.)), max).y, px(0.));
        assert_eq!(settled_offset(point(px(0.), px(-900.)), max).y, px(-500.));
        assert_eq!(settled_offset(point(px(0.), px(-200.)), max).y, px(-200.));
        assert_eq!(
            settled_offset(point(px(0.), px(-40.)), point(px(0.), px(0.))).y,
            px(0.)
        );
    }

    #[test]
    fn the_list_at_its_top_shows_no_line() {
        assert!(!content_hidden_above(px(0.)));
        assert!(!edge_visible(EdgeRule::WhenScrolled, px(0.)));
    }

    #[test]
    fn subpixel_jitter_at_the_top_shows_no_line() {
        assert!(!edge_visible(EdgeRule::WhenScrolled, px(-0.3)));
    }

    #[test]
    fn a_scrolled_list_shows_the_line() {
        assert!(edge_visible(EdgeRule::WhenScrolled, px(-1.)));
        assert!(edge_visible(EdgeRule::WhenScrolled, px(-480.)));
    }

    #[test]
    fn a_fixed_header_always_shows_the_line() {
        assert!(edge_visible(EdgeRule::Always, px(0.)));
        assert!(edge_visible(EdgeRule::Always, px(-20.)));
    }
}
