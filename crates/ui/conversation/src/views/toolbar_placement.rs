use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::*;

pub type HoverChange = Rc<dyn Fn(bool, &mut App)>;
pub type TimelineBounds = Rc<Cell<Option<Bounds<Pixels>>>>;
/// Where the messages inside a post were last painted, by message key.
pub type PostMessageBounds = Rc<RefCell<HashMap<String, Bounds<Pixels>>>>;

pub const TOOLBAR_HEIGHT: f32 = 36.;
const TOOLBAR_GAP: f32 = 4.;
const SLOT_HEIGHT: f32 = TOOLBAR_HEIGHT + 2. * TOOLBAR_GAP;

pub fn toolbar_slot(id: ElementId, hover: HoverChange, bar: impl IntoElement) -> Stateful<Div> {
    div()
        .id(id)
        .py(px(TOOLBAR_GAP))
        .block_mouse_except_scroll()
        .on_hover(move |hovered, _, cx| hover(*hovered, cx))
        .child(bar)
}

pub fn record_bounds(timeline: &TimelineBounds, top_inset: Pixels) -> impl IntoElement {
    let timeline = timeline.clone();
    canvas(
        move |bounds, _, _| timeline.set(Some(bounds)),
        |_, _, _, _| {},
    )
    .absolute()
    .top(top_inset)
    .left_0()
    .right_0()
    .bottom_0()
}

pub fn record_message_bounds(messages: &PostMessageBounds, key: &str) -> impl IntoElement {
    let (messages, key) = (messages.clone(), key.to_owned());
    canvas(
        move |bounds, _, _| {
            messages.borrow_mut().insert(key, bounds);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ToolbarSide {
    Above,
    Below,
    ViewportTop,
}

/// Which way a toolbar wider than its message sticks out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ToolbarOverflow {
    /// Right edges stay flush: messages on the right.
    Left,
    /// Left edges stay flush, so the avatar stays free: messages on the left.
    Right,
}

pub fn toolbar_side(anchor: Bounds<Pixels>, viewport: Bounds<Pixels>) -> ToolbarSide {
    let above_top = anchor.top() - px(SLOT_HEIGHT - TOOLBAR_GAP);
    let below_bottom = anchor.bottom() + px(SLOT_HEIGHT - TOOLBAR_GAP);
    if above_top >= viewport.top() {
        ToolbarSide::Above
    } else if below_bottom <= viewport.bottom() {
        ToolbarSide::Below
    } else {
        ToolbarSide::ViewportTop
    }
}

fn toolbar_offset(anchor: Bounds<Pixels>, viewport: Option<Bounds<Pixels>>) -> Pixels {
    let Some(viewport) = viewport else {
        return px(0.);
    };
    match toolbar_side(anchor, viewport) {
        ToolbarSide::Above => px(0.),
        ToolbarSide::Below => anchor.size.height + px(SLOT_HEIGHT),
        ToolbarSide::ViewportTop => viewport.top() - anchor.top() + px(SLOT_HEIGHT),
    }
}

fn toolbar_horizontal_offset(
    anchor: Bounds<Pixels>,
    bar_width: Pixels,
    viewport: Option<Bounds<Pixels>>,
    right_inset: Pixels,
    overflow: ToolbarOverflow,
) -> Pixels {
    let flush_right = anchor.right() - right_inset - bar_width;
    let default_left = match overflow {
        ToolbarOverflow::Left => flush_right,
        ToolbarOverflow::Right => flush_right.max(anchor.left()),
    };
    let clamped_left = match viewport {
        Some(viewport) => default_left
            .max(viewport.left())
            .min((viewport.right() - bar_width).max(viewport.left())),
        None => default_left,
    };
    clamped_left - anchor.left()
}

/// The bounds as seen in a mirror at the left edge of the window.
fn turned_around(bounds: Bounds<Pixels>) -> Bounds<Pixels> {
    Bounds::new(point(-bounds.right(), bounds.top()), bounds.size)
}

pub fn placed_toolbar(
    toolbar: impl IntoElement,
    timeline: TimelineBounds,
    right_inset: f32,
    overflow: ToolbarOverflow,
) -> impl IntoElement {
    PlacedToolbar {
        timeline,
        right_inset,
        overflow,
        bar: div()
            .flex_none()
            .top(px(-SLOT_HEIGHT))
            .child(deferred(toolbar).with_priority(1))
            .into_any_element(),
    }
}

struct PlacedToolbar {
    timeline: TimelineBounds,
    right_inset: f32,
    overflow: ToolbarOverflow,
    bar: AnyElement,
}

impl Element for PlacedToolbar {
    type RequestLayoutState = LayoutId;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let bar_layout = self.bar.request_layout(window, cx);
        let mut style = Style::default();
        // As a flex item the bar keeps its own width. In a block it would take the message's width.
        style.display = Display::Flex;
        style.position = Position::Absolute;
        style.inset = Edges::all(px(0.).into());
        style.align_items = Some(AlignItems::FlexStart);
        (window.request_layout(style, [bar_layout], cx), bar_layout)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        bar_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let bar_width = window.layout_bounds(*bar_layout).size.width;
        let viewport = self.timeline.get();
        let shift = |anchor, viewport| {
            let inset = px(self.right_inset);
            toolbar_horizontal_offset(anchor, bar_width, viewport, inset, self.overflow)
        };
        let dx = if mirrored() {
            -shift(turned_around(bounds), viewport.map(turned_around))
        } else {
            shift(bounds, viewport)
        };
        let dy = toolbar_offset(bounds, viewport);
        window.with_element_offset(point(dx, dy), |window| self.bar.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.bar.paint(window, cx);
    }
}

impl IntoElement for PlacedToolbar {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SLOT_HEIGHT, TOOLBAR_GAP, ToolbarOverflow, ToolbarSide, toolbar_horizontal_offset,
        toolbar_offset, toolbar_side,
    };
    use gpui_kit::{
        AppContext as _, Bounds, Context, InteractiveElement as _, IntoElement, ParentElement as _,
        Render, Styled as _, TestAppContext, VisualTestContext, Window, div, point, px,
        set_mirrored_on_this_thread, size,
    };

    struct Message;

    impl Render for Message {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let bar = div().debug_selector(|| "bar".into()).w(px(80.)).h(px(20.));
            let overflow = ToolbarOverflow::Right;
            div().size_full().pl(px(50.)).pt(px(100.)).child(
                div()
                    .debug_selector(|| "message".into())
                    .relative()
                    .w(px(200.))
                    .h(px(40.))
                    .child(super::placed_toolbar(
                        bar,
                        Default::default(),
                        10.,
                        overflow,
                    )),
            )
        }
    }

    #[gpui_kit::test]
    fn the_bar_ends_with_its_message_in_both_directions(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        for from_right in [false, true] {
            set_mirrored_on_this_thread(Some(from_right));
            let window = cx.open_window(size(px(400.), px(300.)), |_, _| Message);
            let mut visual = VisualTestContext::from_window(window.into(), cx);
            visual.run_until_parked();
            let [bar, message] =
                ["bar", "message"].map(|name| visual.debug_bounds(name).expect(name));
            set_mirrored_on_this_thread(None);
            let gap = if from_right {
                bar.left() - message.left()
            } else {
                message.right() - bar.right()
            };
            assert_eq!(gap, px(10.), "from the right: {from_right}");
        }
    }

    fn span(top: f32, bottom: f32) -> Bounds<gpui_kit::Pixels> {
        Bounds::new(point(px(0.), px(top)), size(px(400.), px(bottom - top)))
    }

    const VIEWPORT: (f32, f32) = (100., 600.);
    const BAR_ROOM: f32 = SLOT_HEIGHT - TOOLBAR_GAP;

    #[test]
    fn stays_above_with_room_below_the_viewport_top() {
        let viewport = span(VIEWPORT.0, VIEWPORT.1);
        let message = span(VIEWPORT.0 + BAR_ROOM, 300.);
        assert_eq!(toolbar_side(message, viewport), ToolbarSide::Above);
        assert_eq!(toolbar_offset(message, Some(viewport)), px(0.));
    }

    #[test]
    fn flips_below_when_the_bar_would_cross_the_viewport_top() {
        let viewport = span(VIEWPORT.0, VIEWPORT.1);
        let message = span(VIEWPORT.0 + BAR_ROOM - 1., 300.);
        assert_eq!(toolbar_side(message, viewport), ToolbarSide::Below);
        assert_eq!(
            toolbar_offset(message, Some(viewport)),
            message.size.height + px(SLOT_HEIGHT)
        );
    }

    #[test]
    fn sticks_to_the_viewport_top_when_neither_side_fits() {
        let viewport = span(VIEWPORT.0, VIEWPORT.1);
        let message = span(VIEWPORT.0 - 50., VIEWPORT.1 - BAR_ROOM + 1.);
        assert_eq!(toolbar_side(message, viewport), ToolbarSide::ViewportTop);
        let bar_top = message.top() - px(SLOT_HEIGHT) + toolbar_offset(message, Some(viewport));
        assert_eq!(bar_top, viewport.top());
    }

    #[test]
    fn stays_above_without_measured_viewport() {
        assert_eq!(toolbar_offset(span(0., 100.), None), px(0.));
    }

    fn bar_left(bubble_left: f32, bubble_width: f32, overflow: ToolbarOverflow) -> f32 {
        let viewport = Bounds::new(point(px(300.), px(100.)), size(px(800.), px(500.)));
        let bubble = Bounds::new(
            point(px(bubble_left), px(200.)),
            size(px(bubble_width), px(36.)),
        );
        let dx = toolbar_horizontal_offset(bubble, px(260.), Some(viewport), px(0.), overflow);
        f32::from(bubble.left() + dx)
    }

    #[test]
    fn short_message_on_the_right_keeps_the_right_edges_flush() {
        assert_eq!(bar_left(1000., 64., ToolbarOverflow::Left), 1064. - 260.);
    }

    #[test]
    fn short_message_on_the_left_keeps_the_left_edges_flush() {
        assert_eq!(bar_left(356., 64., ToolbarOverflow::Right), 356.);
    }

    #[test]
    fn wide_message_keeps_the_right_edges_flush_on_both_sides() {
        assert_eq!(bar_left(356., 500., ToolbarOverflow::Right), 856. - 260.);
        assert_eq!(bar_left(356., 500., ToolbarOverflow::Left), 856. - 260.);
    }

    #[test]
    fn bar_never_leaves_the_timeline() {
        assert_eq!(bar_left(356., 64., ToolbarOverflow::Left), 300.);
        assert_eq!(bar_left(1000., 64., ToolbarOverflow::Right), 1100. - 260.);
    }
}
