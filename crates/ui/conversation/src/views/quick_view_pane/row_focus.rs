//! The keyboard in a quick view: a row holds the focus itself, and so does the button in it.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::*;

#[derive(Clone)]
pub(super) struct RowHandles {
    id: SharedString,
    pub row: FocusHandle,
    pub button: FocusHandle,
    has_button: bool,
    /// Its button has the keyboard, so it is drawn.
    pub button_shown: bool,
}

impl RowHandles {
    fn new(id: SharedString, cx: &mut App) -> Self {
        RowHandles {
            id,
            row: cx.focus_handle(),
            button: cx.focus_handle(),
            has_button: false,
            button_shown: false,
        }
    }

    fn hold_focus(&self, window: &Window) -> bool {
        self.row.is_focused(window) || self.button.is_focused(window)
    }
}

#[derive(Default)]
pub(super) struct RowFocus {
    rows: Vec<RowHandles>,
    /// The row that has the focus, or had it last.
    current: Option<SharedString>,
    /// The row or button that had the focus in the last frame.
    shown_focus: Option<FocusHandle>,
    /// A key went to a row, also to the one that has the focus already.
    asked: bool,
    /// In this frame, the row with the focus has to be scrolled into view.
    unseen: Rc<Cell<bool>>,
    focused_at: Option<usize>,
}

impl RowFocus {
    /// Rows come and go, so a handle belongs to the id of its row. When the row or the button with
    /// the focus goes, this returns the row that took its place: it should get the focus.
    pub fn follow(
        &mut self,
        rows: &[(SharedString, bool)],
        window: &Window,
        cx: &mut App,
    ) -> Option<FocusHandle> {
        let left = self.focused_row(window).filter(|at| {
            let had = &self.rows[*at];
            let needs_button = had.button.is_focused(window);
            !(rows.iter()).any(|(id, has_button)| id == &had.id && (*has_button || !needs_button))
        });
        let current_at = self.current_row();
        let mut before = std::mem::take(&mut self.rows);
        let same_list = before
            .iter()
            .any(|row| rows.iter().any(|(id, _)| id == &row.id));
        self.rows = (rows.iter())
            .map(|(id, has_button)| {
                let known = before.iter().position(|row| &row.id == id);
                let handles = known.map(|at| before.swap_remove(at));
                RowHandles {
                    has_button: *has_button,
                    ..handles.unwrap_or_else(|| RowHandles::new(id.clone(), cx))
                }
            })
            .collect();
        let current_went = !(rows.iter()).any(|(id, _)| Some(id) == self.current.as_ref());
        if same_list && current_went {
            let at = current_at.min(rows.len() - 1);
            self.current = Some(rows[at].0.clone());
        }
        let next = left.and_then(|at| self.rows.get(at).or(self.rows.last()));
        next.map(|row| row.row.clone())
    }

    /// Only the keyboard scrolls: a list that moves under a click would get it on another row.
    pub fn note_focused(&mut self, window: &Window, cx: &App) {
        self.focused_at = self.focused_row(window);
        let focused = self.focused_at.and_then(|_| window.focused(cx));
        let moved = focused != self.shown_focus;
        let went_to_row = focused.is_some() && window.last_input_was_keyboard();
        let asked = std::mem::take(&mut self.asked);
        self.unseen.set(went_to_row && (moved || asked));
        self.shown_focus = focused;
        if let Some(at) = self.focused_at {
            self.current = Some(self.rows[at].id.clone());
        }
    }

    pub fn reveal_soon(&mut self) {
        self.asked = true;
    }

    /// Tab stops at one row and its button, and the arrow keys go to the others.
    pub fn handles(&self, window: &Window) -> Vec<RowHandles> {
        let current = self.current_row();
        let stops = |(at, row): (usize, &RowHandles)| RowHandles {
            row: row.row.clone().tab_stop(at == current),
            button: row.button.clone().tab_stop(at == current),
            button_shown: window.last_input_was_keyboard() && row.button.is_focused(window),
            ..row.clone()
        };
        self.rows.iter().enumerate().map(stops).collect()
    }

    pub fn current(&self) -> Option<&FocusHandle> {
        self.rows.get(self.current_row()).map(|row| &row.row)
    }

    /// Where a key goes from here. From a filter, down goes into the list.
    pub fn target(&self, key: &str, window: &Window) -> Option<&FocusHandle> {
        let Some(at) = self.focused_row(window) else {
            return self.current().filter(|_| key == "down");
        };
        let row = match reading_key(key) {
            "up" => at.saturating_sub(1),
            "down" => (at + 1).min(self.rows.len() - 1),
            "home" => 0,
            "end" => self.rows.len() - 1,
            "right" if self.rows[at].has_button => return Some(&self.rows[at].button),
            "left" | "right" => at,
            _ => return None,
        };
        self.rows.get(row).map(|row| &row.row)
    }

    pub fn has_focus(&self, window: &Window) -> bool {
        self.focused_row(window).is_some()
    }

    fn focused_row(&self, window: &Window) -> Option<usize> {
        self.rows.iter().position(|row| row.hold_focus(window))
    }

    fn current_row(&self) -> usize {
        let current = self.current.as_ref();
        let at = self.rows.iter().position(|row| Some(&row.id) == current);
        at.unwrap_or(0)
    }

    /// Scrolls to the row the keyboard went to. For the element whose children are the rows.
    pub fn reveal(
        &self,
        margin: f32,
        scroll: &ScrollHandle,
        view: EntityId,
    ) -> impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static {
        let (unseen, scroll, at) = (self.unseen.clone(), scroll.clone(), self.focused_at);
        move |rows, _, cx| {
            let Some(row) = at.and_then(|at| rows.get(at)).filter(|_| unseen.take()) else {
                return;
            };
            let hidden = hidden_part(row.dilate(px(margin)), scroll.bounds());
            if hidden == px(0.) {
                return;
            }
            let offset = scroll.offset();
            scroll.set_offset(point(offset.x, offset.y - hidden));
            cx.defer(move |cx| cx.notify(view));
        }
    }
}

/// How far to scroll down to see the whole row, or up when it is negative.
fn hidden_part(row: Bounds<Pixels>, shown: Bounds<Pixels>) -> Pixels {
    if row.top() < shown.top() {
        row.top() - shown.top()
    } else if row.bottom() > shown.bottom() {
        (row.bottom() - shown.bottom()).min(row.top() - shown.top())
    } else {
        px(0.)
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Bounds, Pixels, point, px, size};

    use super::hidden_part;

    fn lines(top: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(top)), size(px(100.), px(height)))
    }

    #[test]
    fn a_row_is_scrolled_only_as_far_as_needed() {
        let shown = lines(100., 200.);
        assert_eq!(hidden_part(lines(120., 50.), shown), px(0.));
        assert_eq!(hidden_part(lines(80., 50.), shown), px(-20.));
        assert_eq!(hidden_part(lines(280., 50.), shown), px(30.));
        // A row higher than the list shows its start.
        assert_eq!(hidden_part(lines(150., 400.), shown), px(50.));
    }
}
