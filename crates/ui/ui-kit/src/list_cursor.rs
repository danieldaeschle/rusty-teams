//! The keyboard's place in a list that draws only the rows near the window. The list holds the
//! focus, and a ring marks the row the keys work on.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::component::ElementExt;
use gpui_kit::*;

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
        list.child(if !moves && self.menu_wanted.get() {
            let wanted = self.menu_wanted.clone();
            ring.on_prepaint(move |row, window, cx| {
                window.defer(cx, move |window, cx| {
                    if wanted.take() {
                        open_menu_in(row, window, cx);
                    }
                });
            })
            .into_any_element()
        } else {
            ring.into_any_element()
        })
    }

    fn ring(&self, spot: RowSpot) -> Div {
        let tag = self.tag;
        div()
            .debug_selector(move || tag.into())
            .absolute()
            .top(px(spot.top))
            .left(px(RING_INSET))
            .right(px(RING_INSET))
            .h(px(spot.height))
            .rounded(px(RING_RADIUS))
            .border(px(RING_WIDTH))
            .border_color(theme::accent())
    }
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

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.ring.reveal(true);
        window.focus(&self.focus, cx);
    }

    /// For a row that was clicked, with either button: the keys go on from there.
    pub fn go_to(&mut self, row: SharedString) {
        self.row = Some(row);
    }

    /// For a list that shows other rows now: it starts at the first one again.
    pub fn reset(&mut self) {
        self.row = None;
        self.place = 0;
        self.had_focus = false;
    }

    /// Call it with the rows of each frame, before the rows in view are chosen.
    pub fn follow(
        &mut self,
        rows: &[(SharedString, RowSpot)],
        scroll: &ScrollHandle,
        window: &Window,
    ) {
        let has_focus = self.has_focus(window);
        if has_focus && !self.had_focus {
            self.ring.reveal(true);
        }
        self.had_focus = has_focus;
        if has_focus || self.row.is_some() {
            self.settle(rows);
        }
        if has_focus && let Some(spot) = spot_with_edges(rows, self.place, scroll) {
            self.ring.scroll(spot, scroll);
        }
    }

    /// When the row goes, the one in its place takes over.
    fn settle(&mut self, rows: &[(SharedString, RowSpot)]) {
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

    pub fn key(
        &mut self,
        event: &KeyDownEvent,
        rows: &[(SharedString, RowSpot)],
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
        let last = rows.len() - 1;
        let to = match event.keystroke.key.as_str() {
            "up" => self.place.saturating_sub(1),
            "down" => (self.place + 1).min(last),
            "home" => 0,
            "end" => last,
            // A held key presses once.
            "enter" | "space" if event.is_held => return Some(ListKey::Taken),
            "enter" | "space" => {
                self.ring.reveal(true);
                return self.row.clone().map(ListKey::Press);
            }
            _ => return None,
        };
        self.row = Some(rows[to].0.clone());
        self.ring.reveal(true);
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
        marked
            .id(id)
            .role(Role::List)
            .aria_label(name)
            .track_focus(&self.focus.clone().tab_stop(!rows.is_empty()))
            .on_any_mouse_down(|_, window, _| window.prevent_default())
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
pub trait TabStop: StatefulInteractiveElement + Styled + ElementExt {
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

    /// The ring of a chosen control, which is filled with the accent colour.
    fn ring_on_accent(self) -> Self {
        self.focus_visible(|control| control.border_color(theme::on_accent()))
    }

    /// For a control with a menu of its own.
    fn menu_key_as_right_click(self) -> Self {
        let place = Rc::new(Cell::new(Bounds::default()));
        let shown_at = place.clone();
        self.on_prepaint(move |bounds, _, _| shown_at.set(bounds))
            // Enter in the menu gives the keyboard back, and would press the control if it is held.
            .capture_key_down(|_, window, _| {
                if window.key_is_held() {
                    window.prevent_default();
                }
            })
            .on_key_down(move |event, window, cx| {
                if opens_a_menu(&event.keystroke) {
                    cx.stop_propagation();
                    let place = place.get();
                    window.defer(cx, move |window, cx| open_menu_in(place, window, cx));
                }
            })
    }
}

impl TabStop for Stateful<Div> {}
