//! Lays the interface out from the right, for languages that are read that way.
//!
//! Elements keep saying "left" for the side where reading starts. Taffy lays them out as ever,
//! and [`crate::taffy`] turns each box around inside its parent.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::{
    Anchor, AnyElement, App, Axis, Bounds, Corners, Edges, Element, ElementId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, TextAlign, Window,
};

static MIRRORED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static THREAD_MIRRORED: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Whether the interface is laid out from the right.
pub fn mirrored() -> bool {
    THREAD_MIRRORED.get().unwrap_or_else(|| MIRRORED.load(Ordering::Relaxed))
}

/// Windows that are open have to be refreshed afterwards.
pub fn set_mirrored(mirrored: bool) {
    MIRRORED.store(mirrored, Ordering::Relaxed);
}

/// Only for the current thread, so that tests do not turn each other around.
pub fn set_mirrored_on_this_thread(mirrored: Option<bool>) {
    THREAD_MIRRORED.set(mirrored);
}

impl Anchor {
    /// The corner on the other side when the interface is laid out from the right.
    #[must_use]
    pub fn in_reading_direction(self) -> Self {
        if mirrored() {
            self.other_side_along(Axis::Horizontal)
        } else {
            self
        }
    }
}

impl TextAlign {
    /// `Left` is the side where reading starts. This is the side it is painted at.
    #[must_use]
    pub fn in_reading_direction(self) -> Self {
        match self {
            TextAlign::Left if mirrored() => TextAlign::Right,
            TextAlign::Right if mirrored() => TextAlign::Left,
            align => align,
        }
    }
}

/// The arrow key that means the same in an interface laid out from the left.
pub fn reading_key(key: &str) -> &str {
    match key {
        "left" if mirrored() => "right",
        "right" if mirrored() => "left",
        key => key,
    }
}

impl Bounds<Pixels> {
    /// How far a window position is from the side where reading starts.
    pub fn from_start(&self, x: Pixels) -> Pixels {
        if mirrored() {
            self.right() - x
        } else {
            x - self.left()
        }
    }
}

/// Keeps what is inside the way it is written: pictures, players and code look the same in
/// every language. Its own place in the parent still turns around.
pub fn left_to_right(child: impl IntoElement) -> LeftToRight {
    LeftToRight {
        child: child.into_any_element(),
    }
}

/// See [`left_to_right`].
pub struct LeftToRight {
    child: AnyElement,
}

struct Unmirrored(Option<bool>);

impl Unmirrored {
    fn enter() -> Self {
        Unmirrored(THREAD_MIRRORED.replace(Some(false)))
    }
}

impl Drop for Unmirrored {
    fn drop(&mut self) {
        THREAD_MIRRORED.set(self.0);
    }
}

impl Element for LeftToRight {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let _scope = Unmirrored::enter();
        (self.child.request_layout(window, cx), ())
    }

    // The bounds of the child itself are known, and turned around, before this runs.
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let _scope = Unmirrored::enter();
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let _scope = Unmirrored::enter();
        self.child.paint(window, cx);
    }
}

impl IntoElement for LeftToRight {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

pub(crate) fn painted_corners<T: Clone + Default + std::fmt::Debug + PartialEq>(
    corners: Corners<T>,
) -> Corners<T> {
    if !mirrored() {
        return corners;
    }
    Corners {
        top_left: corners.top_right,
        top_right: corners.top_left,
        bottom_right: corners.bottom_left,
        bottom_left: corners.bottom_right,
    }
}

pub(crate) fn painted_edges<T: Clone + Default + std::fmt::Debug + PartialEq>(
    edges: Edges<T>,
) -> Edges<T> {
    if !mirrored() {
        return edges;
    }
    Edges {
        left: edges.right,
        right: edges.left,
        ..edges
    }
}
