//! Controls that the Tab key stops at only for a while: those of a message while the user is in it.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::*;

use crate::list_cursor::RING_WIDTH;
use crate::theme;

const RING_RADIUS: f32 = 6.;

thread_local! {
    static WANTED: Cell<bool> = const { Cell::new(false) };
}

/// The Tab key stops at the controls that `draw` builds with `on_press`, and at its links.
pub fn with_key_stops<T>(wanted: bool, draw: impl FnOnce() -> T) -> T {
    let outer = WANTED.replace(wanted);
    let drawn = draw();
    WANTED.set(outer);
    drawn
}

pub fn key_stops_wanted() -> bool {
    WANTED.get()
}

/// Makes the control a stop. The Enter that gave it the keyboard doesn't press it while it is held.
pub fn key_stop<E: StatefulInteractiveElement>(control: E) -> E {
    control.tab_index(0).capture_key_down(|_, window, _| {
        if window.key_is_held() {
            window.prevent_default();
        }
    })
}

/// The Tab key goes past a control that does nothing now. If it has the keyboard it keeps it, for
/// example while its download runs.
pub fn passed_by_tab<E: InteractiveElement>(control: E, does_nothing: bool) -> E {
    match does_nothing && key_stops_wanted() {
        true => control.tab_stop(false),
        false => control,
    }
}

/// Where the controls of a message or panel were drawn. A menu that opens over it lies elsewhere.
#[derive(Clone, Default)]
pub struct StopArea {
    place: Rc<Cell<Bounds<Pixels>>>,
    /// The stop with the keyboard when the area was last drawn. A frame that takes the area from a
    /// cached view doesn't draw it, and the window knows no stop then.
    drawn_stop: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl StopArea {
    /// Where the control with the keyboard is, if it is one of this area.
    pub fn stop_with_keyboard(&self, window: &Window) -> Option<Bounds<Pixels>> {
        let (area, stop) = (self.place.get(), window.focused_bounds()?);
        let is_inside = area.contains(&stop.origin) && area.contains(&stop.bottom_right());
        is_inside.then_some(stop)
    }

    /// The same for a key, which can come after a frame that didn't draw the area.
    pub fn drawn_stop(&self) -> Option<Bounds<Pixels>> {
        self.drawn_stop.get()
    }

    /// The ring of that control, for the last child of the area. It is no border of the control,
    /// so that nothing moves and a picture doesn't cover it.
    pub fn ring(self) -> impl IntoElement {
        let place = self.place.clone();
        canvas(
            move |bounds, _, _| place.set(bounds.dilate(px(1.))),
            move |_, _, window, _| {
                let stop = self.stop_with_keyboard(window);
                self.drawn_stop.set(stop);
                if window.last_input_was_keyboard()
                    && let Some(stop) = stop
                {
                    let place = stop.dilate(px(RING_WIDTH));
                    let ring = outline(place, theme::text(), BorderStyle::Solid)
                        .border_widths(px(RING_WIDTH))
                        .corner_radii(px(RING_RADIUS));
                    window.paint_quad(ring);
                }
            },
        )
        .absolute()
        .inset_0()
    }
}

/// What a scroll area leaves free around its stop, for a ring outside the stop.
pub const RING_ROOM: f32 = 3.;

/// For a scroll area: it shows the stop that the Tab key went to. Keep it from frame to frame.
#[derive(Clone, Default)]
pub struct StopScroll {
    pub handle: ScrollHandle,
    shown: Rc<RefCell<Option<FocusHandle>>>,
}

impl StopScroll {
    /// What an area that scrolls down holds.
    pub fn content(&self, content: impl IntoElement) -> Div {
        let (before, after) = self.around(Axis::Vertical);
        div()
            .relative()
            .w_full()
            .child(before)
            .child(content)
            .child(after)
    }

    /// The first and the last child of the area, for an area that must hold its content itself.
    pub fn around(&self, axis: Axis) -> (impl IntoElement + use<>, impl IntoElement + use<>) {
        let scroll = self.clone();
        let drawn_before = Rc::new(Cell::new(false));
        let is_outside = drawn_before.clone();
        // The window knows the stop with the keyboard once it is drawn: here, or before the content.
        let before = canvas(
            move |_, window, _| drawn_before.set(window.focused_bounds().is_some()),
            |_, _, _, _| {},
        );
        let after = canvas(
            move |_, window, _| window.focused_bounds().filter(|_| !is_outside.get()),
            move |_, stop, window, cx| scroll.follow_keyboard(stop, axis, window, cx),
        );
        (before.absolute().size_0(), after.absolute().size_0())
    }

    fn follow_keyboard(
        &self,
        stop: Option<Bounds<Pixels>>,
        axis: Axis,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focused = window.focused(cx).filter(|_| stop.is_some());
        let is_new = *self.shown.borrow() != focused;
        self.shown.replace(focused);
        if let Some(stop) = stop
            && is_new
            && window.last_input_was_keyboard()
        {
            self.scroll_to(stop.dilate(px(RING_ROOM)), axis, window, cx);
        }
    }

    fn scroll_to(&self, place: Bounds<Pixels>, axis: Axis, window: &mut Window, cx: &mut App) {
        let view = self.handle.bounds();
        let by = distance_into(axis_part(view, axis), axis_part(place, axis));
        if by == px(0.) {
            return;
        }
        let offset = self.handle.offset().apply_along(axis, |offset| offset + by);
        self.handle.set_offset(offset);
        window.defer(cx, |window, _| window.refresh());
    }
}

/// The content of an area that scrolls down and keeps its own handle: it shows the stop that the
/// Tab key went to.
pub fn with_stops_in_view(
    id: impl Into<ElementId>,
    handle: &ScrollHandle,
    content: impl IntoElement,
) -> impl IntoElement {
    StopsInView {
        id: id.into(),
        handle: handle.clone(),
        content: content.into_any_element(),
    }
}

#[derive(IntoElement)]
struct StopsInView {
    id: ElementId,
    handle: ScrollHandle,
    content: AnyElement,
}

impl RenderOnce for StopsInView {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let kept = window.use_keyed_state(self.id, cx, |_, _| StopScroll::default());
        let scroll = StopScroll {
            handle: self.handle,
            ..kept.read(cx).clone()
        };
        scroll.content(self.content).flex_none()
    }
}

/// In the direction that the scroll offset counts: from the right in a mirrored interface.
fn axis_part(bounds: Bounds<Pixels>, axis: Axis) -> Range<Pixels> {
    let start = bounds.origin.along(axis);
    let end = start + bounds.size.along(axis);
    match axis == Axis::Horizontal && mirrored() {
        true => -end..-start,
        false => start..end,
    }
}

/// How far a place has to move into view. If it is larger than the view, its start shows.
fn distance_into(view: Range<Pixels>, place: Range<Pixels>) -> Pixels {
    let to_start = view.start - place.start;
    if place.start < view.start {
        to_start
    } else if place.end > view.end {
        (view.end - place.end).max(to_start)
    } else {
        px(0.)
    }
}
