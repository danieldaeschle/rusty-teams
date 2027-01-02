//! Controls that the Tab key stops at only for a while: those of a message while the user is in it.

use std::cell::Cell;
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
