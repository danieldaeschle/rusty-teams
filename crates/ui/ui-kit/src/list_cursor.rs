//! The keyboard's place in a list that draws only the rows near the window. The list holds the
//! focus, and a ring marks the row the keys work on.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::component::ElementExt;
use gpui_kit::*;

use crate::key_stops::key_stop;
use crate::long_press::right_click_at;
use crate::theme;

const RING_INSET: f32 = 6.;
pub const RING_WIDTH: f32 = 2.;
const RING_RADIUS: f32 = 8.;

/// Where a row lies in its list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowSpot {
    pub top: f32,
    pub height: f32,
}

pub struct RowRing {
    tag: &'static str,
    unseen: Cell<bool>,
    /// The menu of the row opens once the row is drawn where it stays.
    menu_wanted: Rc<Cell<bool>>,
}

impl RowRing {
    pub fn new(tag: &'static str) -> Self {
        RowRing {
            tag,
            unseen: Cell::new(false),
            menu_wanted: Rc::default(),
        }
    }

    /// Whether the next frame scrolls to the row.
    pub fn reveal(&self, reveal: bool) {
        self.unseen.set(reveal);
    }

    /// Opens the menu that a right click opens on the row.
    pub fn open_menu(&self) {
        self.unseen.set(true);
        self.menu_wanted.set(true);
    }

    /// For a key that comes before the menu is drawn: it goes first.
    pub fn cancel_menu(&self) {
        self.menu_wanted.set(false);
    }

    /// Whether the list moved to show the row.
    fn scroll(&self, spot: RowSpot, scroll: &ScrollHandle) -> bool {
        self.unseen.take() && scroll_to(spot, scroll)
    }

    /// Lies over the row, so that no row has to know about it.
    pub fn mark(
        &self,
        list: Div,
        spot: Option<RowSpot>,
        scroll: &ScrollHandle,
        view: EntityId,
        cx: &mut App,
    ) -> Div {
        let list = list.relative();
        let Some(spot) = spot else {
            self.menu_wanted.set(false);
            return list;
        };
        let moves = self.scroll(spot, scroll);
        if moves {
            cx.defer(move |cx| cx.notify(view));
        }
        let ring = self.ring(spot);
        list.child(match moves {
            true => ring.into_any_element(),
            false => with_wanted_menu(ring, &self.menu_wanted),
        })
    }

    fn ring(&self, spot: RowSpot) -> Div {
        row_ring(self.tag).top(px(spot.top)).h(px(spot.height))
    }
}

fn row_ring(tag: &'static str) -> Div {
    div()
        .debug_selector(move || tag.into())
        .absolute()
        .left(px(RING_INSET))
        .right(px(RING_INSET))
        .rounded(px(RING_RADIUS))
        .border(px(RING_WIDTH))
        .border_color(theme::accent())
}

/// The next frame has the row in view, and opens its menu if that is wanted.
fn revealed(ring: Div, scroll: ScrollHandle) -> AnyElement {
    ring.on_prepaint(move |row, window, cx| {
        // The bounds lie inside the border of the ring.
        let row = row.dilate(px(RING_WIDTH));
        let top = row.top() - scroll.bounds().top() - scroll.offset().y;
        let spot = RowSpot {
            top: top.into(),
            height: row.size.height.into(),
        };
        scroll_to(spot, &scroll);
        window.defer(cx, |window, _| window.refresh());
    })
    .into_any_element()
}

/// Opens the menu of the row below the ring, once it is known where the row is.
fn with_wanted_menu(ring: Div, wanted: &Rc<Cell<bool>>) -> AnyElement {
    if !wanted.get() {
        return ring.into_any_element();
    }
    let wanted = wanted.clone();
    ring.on_prepaint(move |row, window, cx| {
        window.defer(cx, move |window, cx| {
            if wanted.take() {
                open_menu_in(row, window, cx);
            }
        });
    })
    .into_any_element()
}

/// Whether the list has to move to show the whole row.
fn scroll_to(spot: RowSpot, scroll: &ScrollHandle) -> bool {
    let shown = -f32::from(scroll.offset().y);
    let room = f32::from(scroll.bounds().size.height);
    let bottom = spot.top + spot.height;
    let wanted = if spot.top < shown {
        spot.top
    } else if room > 1. && bottom > shown + room {
        bottom - room
    } else {
        return false;
    };
    scroll.set_offset(point(px(0.), px(-wanted)));
    true
}

/// The row that `scroll_to` shows, with what lies before the first row or after the last one.
fn spot_with_edges(
    rows: &[(SharedString, RowSpot)],
    place: usize,
    scroll: &ScrollHandle,
) -> Option<RowSpot> {
    let spot = rows.get(place)?.1;
    let room = f32::from(scroll.bounds().size.height);
    let end_of_list = room + f32::from(scroll.max_offset().y);
    let top = if place == 0 { 0. } else { spot.top };
    let mut bottom = spot.top + spot.height;
    if place + 1 == rows.len() {
        bottom = bottom.max(end_of_list);
    }
    let height = bottom - top;
    Some(if height <= room {
        RowSpot { top, height }
    } else {
        spot
    })
}

fn open_menu_in(row: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    window.send_mouse_events_for_a_key(|window| right_click_at(row.center(), window, cx));
}

/// Shift+F10, or the key that keyboards for Windows and Linux have for this.
pub fn opens_a_menu(keys: &Keystroke) -> bool {
    match keys.key.as_str() {
        "f10" => keys.modifiers == Modifiers::shift(),
        "menu" => !keys.modifiers.modified(),
        _ => false,
    }
}

/// What a key does in a plain list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListKey {
    /// The ring moved, or the menu of its row opens.
    Taken,
    Press(SharedString),
}

/// For a plain list, whose rows have a key each.
pub struct ListCursor {
    focus: FocusHandle,
    had_focus: bool,
    ring: RowRing,
    /// None until the keyboard or a click chose one: the first row then.
    row: Option<SharedString>,
    /// Where the row was, for when it goes.
    place: usize,
}

impl ListCursor {
    pub fn new(tag: &'static str, cx: &App) -> Self {
        ListCursor {
            focus: cx.focus_handle(),
            had_focus: false,
            ring: RowRing::new(tag),
            row: None,
            place: 0,
        }
    }

    pub fn has_focus(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    /// The row that the keyboard or a click chose.
    pub fn chosen_row(&self) -> Option<&SharedString> {
        self.row.as_ref()
    }

    /// For a list that isn't drawn by `hold`.
    pub fn tab_stop(&self, has_rows: bool) -> FocusHandle {
        self.focus.clone().tab_stop(has_rows)
    }

    /// Whether the keyboard or a click chose a row.
    pub fn has_row(&self) -> bool {
        self.row.is_some()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.ring.reveal(true);
        window.focus(&self.focus, cx);
    }

    /// For a row that was clicked, with either button: the keys go on from there.
    pub fn go_to(&mut self, row: SharedString) {
        self.row = Some(row);
    }

    /// Up for a negative number, and never past an end of the list.
    pub fn move_by<T>(&mut self, rows: &[(SharedString, T)], by: isize) {
        if rows.is_empty() {
            return;
        }
        self.settle(rows);
        let to = self.place.saturating_add_signed(by).min(rows.len() - 1);
        self.row = Some(rows[to].0.clone());
        self.ring.reveal(true);
    }

    /// For a list that shows other rows now: it starts at the first one again.
    pub fn reset(&mut self) {
        self.row = None;
        self.place = 0;
        self.had_focus = false;
    }

    /// While the rows load again: the cursor stays at its row, which is shown when it is back.
    pub fn wait_for_rows(&mut self) {
        self.had_focus = false;
    }

    /// For a row that is in view already: the list doesn't scroll to it.
    pub fn stay_in_place(&mut self) {
        self.had_focus = true;
        self.ring.reveal(false);
    }

    /// Call it with the rows of each frame, before the rows in view are chosen.
    pub fn follow(
        &mut self,
        rows: &[(SharedString, RowSpot)],
        scroll: &ScrollHandle,
        window: &Window,
    ) {
        let has_focus = self.follow_focus(rows, window);
        if has_focus && let Some(spot) = spot_with_edges(rows, self.place, scroll) {
            self.ring.scroll(spot, scroll);
        }
    }

    /// Like `follow`, for a list that scrolls to a row by itself. Gives the row it has to show.
    pub fn follow_row<'a, T>(
        &mut self,
        rows: &'a [(SharedString, T)],
        window: &Window,
    ) -> Option<&'a T> {
        let has_focus = self.follow_focus(rows, window);
        let row = rows.get(self.place).filter(|_| has_focus)?;
        self.ring.unseen.take().then_some(&row.1)
    }

    /// What the rows of this frame have to know, for a list that draws them later.
    pub fn marks<T>(&self, rows: &[(SharedString, T)], window: &Window) -> ListMarks {
        let first = || rows.first().map(|(row, _)| row.clone());
        ListMarks {
            row: self.row.clone().or_else(first),
            focus: self.focus.clone(),
            has_focus: self.has_focus(window),
            tag: self.ring.tag,
            menu_wanted: self.ring.menu_wanted.clone(),
            reveal_in: None,
        }
    }

    fn follow_focus<T>(&mut self, rows: &[(SharedString, T)], window: &Window) -> bool {
        let has_focus = self.has_focus(window);
        if has_focus && !self.had_focus {
            self.ring.reveal(true);
        }
        self.had_focus = has_focus;
        if has_focus || self.row.is_some() {
            self.settle(rows);
        }
        has_focus
    }

    /// When the row goes, the one in its place takes over.
    fn settle<T>(&mut self, rows: &[(SharedString, T)]) {
        let at = rows
            .iter()
            .position(|(id, _)| Some(id) == self.row.as_ref());
        self.place = at.unwrap_or(self.place.min(rows.len().saturating_sub(1)));
        self.row = rows.get(self.place).map(|(id, _)| id.clone());
    }

    /// The row that the keys work on now.
    pub fn row_with_the_keys(&self, window: &Window) -> Option<&SharedString> {
        self.row.as_ref().filter(|_| self.has_focus(window))
    }

    /// The row with the keys when it lies outside the drawn part of the list. It has to be drawn
    /// too, a screen reader is on it.
    pub fn undrawn_row<'a>(
        &self,
        rows: &'a [(SharedString, RowSpot)],
        drawn: Range<f32>,
        window: &Window,
    ) -> Option<&'a (SharedString, RowSpot)> {
        rows.iter().find(|(row, spot)| {
            let is_outside = spot.top + spot.height <= drawn.start || spot.top >= drawn.end;
            is_outside && self.is_on(row, window)
        })
    }

    /// Where the row with the keys starts in the window, for what opens below it.
    pub fn corner(&self, rows: &[(SharedString, RowSpot)], scroll: &ScrollHandle) -> Point<Pixels> {
        let bottom = rows
            .get(self.place)
            .map_or(0., |(_, spot)| spot.top + spot.height);
        let list = scroll.bounds();
        let start = match mirrored() {
            true => list.right() - px(RING_INSET),
            false => list.left() + px(RING_INSET),
        };
        point(start, list.top() + scroll.offset().y + px(bottom))
    }

    pub fn is_on(&self, row: &str, window: &Window) -> bool {
        self.row_with_the_keys(window).is_some_and(|on| on == row)
    }

    pub fn key<T>(
        &mut self,
        event: &KeyDownEvent,
        rows: &[(SharedString, T)],
        window: &Window,
    ) -> Option<ListKey> {
        if !self.has_focus(window) || rows.is_empty() {
            return None;
        }
        self.settle(rows);
        if opens_a_menu(&event.keystroke) {
            self.ring.open_menu();
            return Some(ListKey::Taken);
        }
        self.ring.cancel_menu();
        if event.keystroke.modifiers.modified() {
            return None;
        }
        let by = match event.keystroke.key.as_str() {
            "up" => -1,
            "down" => 1,
            "home" => isize::MIN,
            "end" => isize::MAX,
            // A held key presses once.
            "enter" | "space" if event.is_held => return Some(ListKey::Taken),
            "enter" | "space" => {
                self.ring.reveal(true);
                return self.row.clone().map(ListKey::Press);
            }
            _ => return None,
        };
        self.move_by(rows, by);
        Some(ListKey::Taken)
    }

    /// The list as one stop of the Tab key, none while it is empty. A click leaves the keyboard
    /// where it is.
    pub fn hold<V: 'static>(
        &self,
        list: Div,
        (id, name): (&'static str, String),
        rows: &[(SharedString, RowSpot)],
        scroll: &ScrollHandle,
        window: &Window,
        cx: &mut Context<V>,
    ) -> Stateful<Div> {
        let view = cx.entity_id();
        let on = (rows.iter()).find(|(row, _)| self.is_on(row, window));
        let marked = self
            .ring
            .mark(list, on.map(|(_, spot)| *spot), scroll, view, cx);
        hold(marked, (id, name), &self.focus, !rows.is_empty())
    }
}

/// Keeps a click from taking the keyboard to the list.
fn hold(
    list: Div,
    (id, name): (&'static str, String),
    focus: &FocusHandle,
    has_rows: bool,
) -> Stateful<Div> {
    list.id(id)
        .role(Role::List)
        .aria_label(name)
        .track_focus(&focus.clone().tab_stop(has_rows))
        .on_any_mouse_down(|_, window, _| window.prevent_default())
}

/// The cursor in one frame of a list that scrolls its rows by itself: each row has its own ring.
#[derive(Clone)]
pub struct ListMarks {
    row: Option<SharedString>,
    focus: FocusHandle,
    has_focus: bool,
    tag: &'static str,
    menu_wanted: Rc<Cell<bool>>,
    reveal_in: Option<ScrollHandle>,
}

impl ListMarks {
    /// For a plain list that draws all its rows: it moves once it is known where the row is.
    pub fn reveal_in(mut self, scroll: &ScrollHandle) -> Self {
        self.reveal_in = Some(scroll.clone());
        self
    }

    pub fn has_focus(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    /// Whether the keys work on this row now.
    pub fn is_on(&self, row: &str) -> bool {
        self.has_focus && self.is_chosen(row)
    }

    /// Only the controls of this row are Tab stops, so that Tab doesn't go through the whole list.
    pub fn is_chosen(&self, row: &str) -> bool {
        self.row.as_ref().is_some_and(|chosen| chosen == row)
    }

    /// The ring alone, for a row that draws it in itself.
    pub fn ring(&self, row: &str) -> Option<Div> {
        (self.is_on(row)).then(|| row_ring(self.tag).top_0().bottom_0())
    }

    /// For a row that opens its menu itself.
    pub fn menu_wanted(&self) -> Rc<Cell<bool>> {
        self.menu_wanted.clone()
    }

    pub fn mark(&self, row: &str, drawn: AnyElement) -> Div {
        let ring = self.ring(row).map(|ring| match &self.reveal_in {
            Some(scroll) => revealed(ring, scroll.clone()),
            None => with_wanted_menu(ring, &self.menu_wanted),
        });
        div()
            .relative()
            .w_full()
            .flex_none()
            .child(drawn)
            .children(ring)
    }

    /// The same as `ListCursor::hold`. It goes around the list, so that the keyboard stays while
    /// the rows load.
    pub fn hold(&self, list: Div, name: (&'static str, String), has_rows: bool) -> Stateful<Div> {
        hold(list, name, &self.focus, has_rows)
    }
}

/// The part of a scrolling list that the next frame shows. The scroll area is still as large as in
/// the last frame, so this counts with the window, which can have grown.
pub fn part_in_view(scroll: &ScrollHandle, list_height: f32, window: &Window) -> Range<f32> {
    let room = f32::from(window.viewport_size().height - scroll.bounds().top());
    let end = (list_height - room).max(0.);
    let top = (-f32::from(scroll.offset().y)).clamp(0., end);
    top..top + room
}

/// A row on its own, away from the drawn part of its list.
pub fn at_spot(spot: RowSpot, side_padding: f32, row: AnyElement) -> Div {
    div()
        .absolute()
        .top(px(spot.top))
        .left(px(side_padding))
        .right(px(side_padding))
        .child(row)
}

/// The keys go on from a row that was pressed with any mouse button. The menu of a right click
/// gives the keyboard back to the list.
pub fn with_mouse_press(
    row: AnyElement,
    go_to: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .flex_none()
        .capture_any_mouse_down(go_to)
        .child(row)
        .into_any_element()
}

/// For a control that Tab stops at.
pub trait TabStop: StatefulInteractiveElement + Styled + ParentElement {
    /// A click leaves the keyboard where it is. The ring takes its room from the padding.
    fn tab_stop_with_ring(self) -> Self {
        self.tab_stop_that_takes_clicks()
            .on_any_mouse_down(|_, window, _| window.prevent_default())
    }

    /// For a control that can replace the field with the keyboard: a click gives it the keyboard.
    fn tab_stop_that_takes_clicks(self) -> Self {
        self.tab_index(0)
            .border(px(RING_WIDTH))
            .focus_visible(|control| control.border_color(theme::text()))
    }

    /// A click leaves the keyboard where it is. For a control without room for a ring of its own.
    fn tab_stop_with_ring_inside(self) -> Self {
        key_stop(self)
            .on_any_mouse_down(|_, window, _| window.prevent_default())
            .ring_inside()
    }

    /// A ring over the edge of the control while the keyboard is on it. It moves nothing and has the
    /// colour of the control's text, which shows on its fill. For a control without a border, after
    /// its corners are set.
    fn ring_inside(mut self) -> Self {
        let corners = self.style().corner_radii.clone();
        let ring = canvas(
            |bounds, window, _| window.last_input_was_keyboard() && is_drawn_around(bounds, window),
            move |bounds, shown, window, _| {
                if shown {
                    paint_ring_inside(bounds, &corners, window);
                }
            },
        );
        self.child(ring.absolute().inset_0())
    }

    /// The ring of a chosen control, which is filled with the accent colour.
    fn ring_on_accent(self) -> Self {
        self.focus_visible(|control| control.border_color(theme::on_accent()))
    }

    /// For a control with a menu of its own.
    fn menu_key_as_right_click(self) -> Self {
        let place = Rc::new(Cell::new(Bounds::default()));
        let shown_at = place.clone();
        // `on_prepaint` gives a place below the content here, for example below a picture.
        let place_of_control = canvas(
            move |bounds, window, _| {
                shown_at.set(bounds.intersect(&window.content_mask().bounds));
            },
            |_, _, _, _| {},
        );
        self.child(place_of_control.absolute().inset_0())
            // Enter in the menu gives the keyboard back, and would press the control if it is held.
            .capture_key_down(|_, window, _| {
                if window.key_is_held() {
                    window.prevent_default();
                }
            })
            .on_key_down(move |event, window, cx| {
                let place = place.get();
                let is_shown = !place.is_empty();
                if opens_a_menu(&event.keystroke) && !window.key_is_held() && is_shown {
                    cx.stop_propagation();
                    window.defer(cx, move |window, cx| open_menu_in(place, window, cx));
                }
            })
    }
}

impl TabStop for Stateful<Div> {}

fn is_drawn_around(control: Bounds<Pixels>, window: &Window) -> bool {
    let is_near = |a: Pixels, b: Pixels| (a - b).abs() < px(1.);
    window.focused_bounds().is_some_and(|focused| {
        is_near(focused.left(), control.left())
            && is_near(focused.top(), control.top())
            && is_near(focused.right(), control.right())
            && is_near(focused.bottom(), control.bottom())
    })
}

fn paint_ring_inside(
    control: Bounds<Pixels>,
    corners: &CornersRefinement<AbsoluteLength>,
    window: &mut Window,
) {
    let roundest = control.size.width.min(control.size.height) / 2.;
    let radius = |corner: Option<AbsoluteLength>| {
        corner.map_or(px(0.), |corner| {
            corner.to_pixels(window.rem_size()).min(roundest)
        })
    };
    let corners = Corners {
        top_left: radius(corners.top_left),
        top_right: radius(corners.top_right),
        bottom_right: radius(corners.bottom_right),
        bottom_left: radius(corners.bottom_left),
    };
    let ring = outline(control, window.text_style().color, BorderStyle::Solid)
        .border_widths(px(RING_WIDTH))
        .corner_radii(corners);
    window.paint_quad(ring);
}

#[cfg(test)]
mod tests {
    use gpui_kit::{SharedString, TestAppContext};

    use super::ListCursor;

    #[gpui_kit::test]
    fn the_cursor_waits_at_its_row_while_the_rows_load(cx: &mut TestAppContext) {
        let rows = |names: &[&'static str]| -> Vec<_> {
            let keyed = names.iter().map(|name| (SharedString::from(*name), *name));
            keyed.collect()
        };
        let files = rows(&["a", "b", "c"]);
        cx.add_empty_window().update(|window, cx| {
            let mut cursor = ListCursor::new("cursor", cx);
            cursor.focus(window, cx);
            assert_eq!(cursor.follow_row(&files, window), Some(&"a"));
            cursor.move_by(&files, 1);
            assert_eq!(cursor.follow_row(&files, window), Some(&"b"));
            assert_eq!(cursor.follow_row(&files, window), None, "it is shown");
            cursor.wait_for_rows();
            assert_eq!(cursor.follow_row(&files, window), Some(&"b"));
            assert_eq!(cursor.follow_row(&rows(&["a", "c"]), window), None);
            assert!(cursor.is_on("c", window), "the next one takes over");
        });
    }
}
