use crate::input::InputModeKind;
use gpui::{Context, Pixels, Point, Window};
use sum_tree::Bias;

use crate::input::{
    InlineTokenSpan, InputBaseState, MoveDown, MoveEnd, MoveHome, MoveLeft, MovePageDown,
    MovePageUp, MoveRight, MoveToEnd, MoveToNextWord, MoveToPreviousWord, MoveToStart, MoveUp,
    RopeExt as _, cursor::CursorSelection, display_map::LineLayout,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MoveDirection {
    Up,
    Down,
}

/// A side of the caret as it is drawn.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    Left,
    Right,
}

impl<M: InputModeKind> InputBaseState<M> {
    /// Whether the caret is at the last place that the left or right arrow key reaches in the
    /// direction of reading.
    pub fn arrow_key_ends_the_text(&self, to_left: bool) -> bool {
        let side = if to_left { Side::Left } else { Side::Right };
        let sel = self.active_selection();
        self.is_forward(sel.cursor_offset(), side)
            && self.character_beside(sel, side) == sel.cursor_offset()
    }

    /// The direction of a line. One without letters goes on like the line above it, or else
    /// the one below. The name in a mention says nothing about the text around it.
    pub(super) fn reads_from_right_at(&self, offset: usize) -> bool {
        if self.masked {
            return false;
        }
        let row = self.text.offset_to_point(offset).row;
        (0..=row)
            .rev()
            .chain(row + 1..self.text.lines_len())
            .find_map(|row| self.row_reads_from_right(row))
            .unwrap_or_else(gpui::mirrored)
    }

    /// The direction of a line by its own letters, `None` without any.
    pub(super) fn row_reads_from_right(&self, row: usize) -> Option<bool> {
        if self.masked {
            return None;
        }
        let mut offset = self.text.line_start_offset(row);
        let typed = self.text.slice_line(row).chars().filter(|character| {
            let start = offset;
            offset += character.len_utf8();
            let is_inside = |token: &InlineTokenSpan| {
                !token.token().is_displayed_as_text() && token.range().contains(&start)
            };
            !self.token_spans().iter().any(is_inside)
        });
        gpui::reads_from_right(typed)
    }

    /// Whether a step to `side` leads on through the lines of the text.
    fn is_forward(&self, offset: usize, side: Side) -> bool {
        self.reads_from_right_at(offset) == (side == Side::Left)
    }

    /// The laid out line at the offset, when its text does not simply run from left to right.
    /// An empty input lays out its placeholder, whose places are not in the text.
    fn reordered_line_at(&self, offset: usize) -> Option<&LineLayout> {
        let row = self.text.offset_to_point(offset).row;
        let layout = self.last_layout.as_ref()?;
        if layout.document_revision != self.document_revision {
            return None;
        }
        let line = layout.line(row)?;
        let shows_text = line.len() == self.text.slice_line(row).len();
        (shows_text && (line.is_reordered() || self.reads_from_right_at(offset))).then_some(line)
    }

    pub(super) fn character_beside(&self, sel: &CursorSelection, side: Side) -> usize {
        self.offset_beside(sel.cursor_offset(), self.line_end_affinity_for(sel), side)
    }

    fn offset_beside(&self, offset: usize, line_end_affinity: bool, side: Side) -> usize {
        let caret = self.text.offset_to_point(offset);
        let line_start = offset - caret.column;
        let forward = self.is_forward(offset, side);
        let step = |offset| {
            if forward {
                self.next_boundary(offset)
            } else {
                self.previous_boundary(offset)
            }
        };
        let to_right = side == Side::Right;
        let next = if let Some(line) = self.reordered_line_at(offset) {
            let reads_from_right = self.reads_from_right_at(offset);
            let beside =
                line.caret_beside(caret.column, line_end_affinity, to_right, reads_from_right);
            if let Some(column) = beside {
                let next = line_start + column;
                // The end of a wrapped row is drawn again at the start of the next one, and
                // there is no place between the two characters of a Windows line end.
                let is_same_place = next == offset && line_end_affinity;
                if is_same_place || self.cursor_boundary(next, Bias::Left) != next {
                    return self.offset_beside(next, false, side);
                }
                return next;
            }
            let line_edge = if forward {
                line_start + line.len()
            } else {
                line_start
            };
            let next = step(line_edge);
            if next == line_edge {
                return offset;
            }
            next
        } else {
            step(offset)
        };

        // Into a line of the same direction the caret goes on from the edge it comes to. One
        // of the other direction starts or ends on the far side.
        let next_caret = self.text.offset_to_point(next);
        if next_caret.row == caret.row || self.is_forward(next, side) != forward {
            return next;
        }
        self.reordered_line_at(next)
            .and_then(|line| {
                let row = if forward {
                    0
                } else {
                    line.wrapped_lines.len().checked_sub(1)?
                };
                line.caret_at_edge(row, !to_right)
            })
            .map_or(next, |column| next - next_caret.column + column)
    }

    pub(super) fn word_beside(&self, sel: &CursorSelection, side: Side) -> usize {
        let start = sel.cursor_offset();
        if self.reordered_line_at(start).is_none() {
            return if self.is_forward(start, side) {
                self.next_end_of_word_at(start)
            } else {
                self.previous_start_of_word_at(start)
            };
        }
        // The far end of a word in the direction the caret takes through it.
        let row = self.text.offset_to_point(start).row;
        let mut offset = start;
        let mut line_end_affinity = self.line_end_affinity_for(sel);
        loop {
            let next = self.offset_beside(offset, line_end_affinity, side);
            let is_word_edge = if next > offset {
                self.next_end_of_word_at(offset) == next
            } else {
                self.previous_start_of_word_at(offset) == next
            };
            if next == offset || is_word_edge || self.text.offset_to_point(next).row != row {
                return next;
            }
            offset = next;
            line_end_affinity = false;
        }
    }

    /// The end of a selection on the given side, as it is drawn.
    fn selection_edge(&self, sel: &CursorSelection, side: Side) -> usize {
        let drawn = |offset, line_end_affinity| {
            let line = self.reordered_line_at(offset)?;
            let layout = self.last_layout.as_ref()?;
            let caret = self.text.offset_to_point(offset);
            let position = line.position_for_index(caret.column, layout, line_end_affinity)?;
            Some((caret.row, position))
        };
        let end_is_right = match (drawn(sel.start, false), drawn(sel.end, true)) {
            (Some((start_row, start)), Some((end_row, end)))
                if start_row == end_row && start.y == end.y =>
            {
                start.x <= end.x
            }
            _ => self.is_forward(sel.end, Side::Right),
        };
        if end_is_right == (side == Side::Right) {
            sel.end
        } else {
            sel.start
        }
    }

    /// Compute the column anchor for the given `offset`. Wrap/fold-aware.
    pub(super) fn preferred_column_for(&self, offset: usize) -> Option<(Pixels, usize)> {
        self.preferred_column_for_with_affinity(offset, false)
    }

    /// Like [`Self::preferred_column_for`], but resolves an offset on a soft wrap
    /// boundary to the row the caret is drawn on.
    pub(super) fn preferred_column_for_with_affinity(
        &self,
        offset: usize,
        line_end_affinity: bool,
    ) -> Option<(Pixels, usize)> {
        let last_layout = self.last_layout.as_ref()?;
        let point = self.text.offset_to_point(offset);
        let line = last_layout.line(point.row)?;
        let pos = line.position_for_index(point.column, last_layout, line_end_affinity)?;
        Some((pos.x, point.column))
    }

    /// The line-end affinity that applies to `sel`. Only the active cursor
    /// carries one; every other cursor sits at the start of its row.
    pub(super) fn line_end_affinity_for(&self, sel: &CursorSelection) -> bool {
        sel.id == self.active_selection().id && self.cursor_line_end_affinity
    }

    /// The line-end affinity for a cursor known only by its offset. Cursors never share an
    /// offset, so this is the active cursor's affinity when `offset` is where it sits.
    pub(super) fn line_end_affinity_at(&self, offset: usize) -> bool {
        offset == self.cursor() && self.cursor_line_end_affinity
    }

    /// Called after moving the cursor. Updates the active selection's
    /// `column_anchor` if we know where the cursor now is.
    pub(super) fn update_preferred_column(&mut self) {
        let anchor =
            self.preferred_column_for_with_affinity(self.cursor(), self.cursor_line_end_affinity);
        self.active_selection_mut().column_anchor = anchor;
    }

    /// Move the cursor to the given offset.
    ///
    /// The offset is the UTF-8 offset.
    ///
    /// Ensure the offset use self.next_boundary or self.previous_boundary to get the correct offset.
    pub(crate) fn move_to(
        &mut self,
        offset: usize,
        direction: Option<MoveDirection>,
        cx: &mut Context<Self>,
    ) {
        self.move_to_with_affinity(offset, direction, false, cx);
    }

    /// Like [`Self::move_to`], but also carries the caret's line-end affinity.
    ///
    /// A soft wrap boundary is one offset shared by the end of one visual line and the start of
    /// the next, so the offset alone cannot say where to draw the caret. Callers that resolved
    /// the offset from a visual position -- a click, a drag, a vertical move -- already know
    /// which of the two rows the user meant, and pass it here. Taking it in the same call as the
    /// move is what keeps the two from drifting apart.
    pub(crate) fn move_to_with_affinity(
        &mut self,
        offset: usize,
        direction: Option<MoveDirection>,
        line_end_affinity: bool,
        cx: &mut Context<Self>,
    ) {
        self.undo_manager.break_transaction_coalescing();
        self.selections.remove_all_but_active();
        let offset = self.cursor_boundary(offset, Bias::Left);
        self.cursor_line_end_affinity = line_end_affinity;
        self.set_cursor_to(offset);
        self.scroll_to(offset, direction, cx);
        self.pause_blink_cursor(cx);
        self.update_preferred_column();
        M::hide_context_menu(self, cx);
        M::clear_inline_completion(self, cx);
        cx.notify()
    }

    /// Compute the target offset when moving a cursor at `offset` vertically by
    /// `move_lines`, honoring the remembered `column_anchor`. Wrap/fold-aware.
    ///
    /// Returns the new offset together with the line-end affinity the caret
    /// should carry there.
    pub(super) fn vertical_target(
        &self,
        offset: usize,
        column_anchor: Option<(Pixels, usize)>,
        line_end_affinity: bool,
        move_lines: isize,
    ) -> (usize, bool) {
        let Some(last_layout) = &self.last_layout else {
            return (offset, line_end_affinity);
        };

        // Start from the row the caret is drawn on, not the row the raw offset falls in: on a
        // soft wrap boundary those are two different rows.
        let mut display_point = self
            .display_map
            .offset_to_wrap_display_point_with_affinity(offset, line_end_affinity);

        // Convert wrap row → display row (skips folded rows), move, then convert back
        let current_display_row = self
            .display_map
            .wrap_row_to_display_row(display_point.row)
            .unwrap_or_else(|| {
                self.display_map
                    .nearest_visible_display_row(display_point.row)
            });
        let max_display_row = self.display_map.display_row_count().saturating_sub(1);
        let target_display_row = current_display_row
            .saturating_add_signed(move_lines)
            .min(max_display_row);
        let target_wrap_row = self
            .display_map
            .display_row_to_wrap_row(target_display_row)
            .unwrap_or(display_point.row);

        display_point.row = target_wrap_row;
        display_point.column = 0;
        let mut new_offset = self.display_map.wrap_display_point_to_offset(display_point);

        let column_anchor = column_anchor
            .or_else(|| self.preferred_column_for_with_affinity(offset, line_end_affinity));
        let mut new_affinity = false;
        if let Some((preferred_x, column)) = column_anchor {
            // Get display point again to update local_row.
            let mut next_display_point = self.display_map.offset_to_wrap_display_point(new_offset);
            next_display_point.column = 0;
            let next_point = self
                .display_map
                .wrap_display_point_to_point(next_display_point);
            let line_start_offset = self.text.line_start_offset(next_point.row);

            // If in visible range, prefer to use position to get column.
            if let Some(line) = last_layout.line(next_point.row) {
                if let Some((x, line_end_affinity)) = line.closest_index_for_position(
                    Point {
                        x: preferred_x,
                        y: line.row_top(next_display_point.local_row, last_layout.line_height),
                    },
                    last_layout,
                ) {
                    new_offset = line_start_offset + x;
                    // Landing on a wrap boundary means the preferred column pointed past the
                    // last glyph of the target row, so the caret stays on that row.
                    new_affinity = line_end_affinity;
                }
            } else {
                // Not in visible range, use column directly.
                let max_line_len = self.text.slice_line(next_point.row).len();
                new_offset = line_start_offset + column.min(max_line_len);
            }
        }

        (new_offset, new_affinity)
    }

    /// Extend to the document edge when there is no further visual row. Plain
    /// movement retains its column there, but selection must still reach the
    /// remaining text on the first or last row.
    pub(super) fn vertical_selection_target(
        &self,
        offset: usize,
        column_anchor: Option<(Pixels, usize)>,
        line_end_affinity: bool,
        move_lines: isize,
    ) -> (usize, bool) {
        let target = self.vertical_target(offset, column_anchor, line_end_affinity, move_lines);
        if self.last_layout.is_some() {
            let row = |offset, affinity| {
                self.display_map
                    .offset_to_wrap_display_point_with_affinity(offset, affinity)
                    .row
            };
            if row(offset, line_end_affinity) == row(target.0, target.1) {
                return (if move_lines < 0 { 0 } else { self.text.len() }, false);
            }
        }
        target
    }

    /// Move every cursor through `f`, which maps each selection to a
    /// `(new_offset, column_anchor, line_end_affinity)`, collapsing each to a
    /// cursor. Overlapping cursors are merged, then the standard post-move
    /// sequence runs. Only the active cursor's affinity is kept, see
    /// [`Self::move_to_with_affinity`].
    pub(super) fn move_all_cursors(
        &mut self,
        f: impl Fn(&Self, &CursorSelection) -> (usize, Option<(Pixels, usize)>, bool),
        direction: Option<MoveDirection>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.undo_manager.break_transaction_coalescing();
        let mut active_affinity = false;
        let new_selections: Vec<CursorSelection> = self
            .selections
            .iter()
            .map(|sel| {
                let (offset, anchor, line_end_affinity) = f(self, sel);
                if sel.id == self.active_selection().id {
                    active_affinity = line_end_affinity;
                }
                let mut new_sel = *sel;
                new_sel.place_at(self.cursor_boundary(offset, Bias::Left), anchor);
                new_sel
            })
            .collect();
        self.selections.replace_all(new_selections);
        self.selections.merge_overlapping();

        self.cursor_line_end_affinity = active_affinity;
        self.scroll_to(self.cursor(), direction, cx);
        self.pause_blink_cursor(cx);
        M::hide_context_menu(self, cx);
        M::clear_inline_completion(self, cx);
        cx.notify();
    }

    /// Move every cursor vertically by `move_lines`.
    ///
    /// When `collapse` is set, a non-empty selection first collapses to just
    /// outside its start (up) or end (down) before moving, otherwise the cursor
    /// offset is used.
    fn move_vertical(
        &mut self,
        move_lines: isize,
        collapse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_single_line() {
            return;
        }
        self.pause_blink_cursor(cx);

        let direction = if move_lines < 0 {
            MoveDirection::Up
        } else {
            MoveDirection::Down
        };

        self.move_all_cursors(
            move |s, sel| {
                let (effective, anchor, affinity) = if sel.is_empty() || !collapse {
                    (
                        sel.cursor_offset(),
                        sel.column_anchor,
                        s.line_end_affinity_for(sel),
                    )
                } else if move_lines < 0 {
                    let e = s.previous_boundary(sel.start.saturating_sub(1));
                    (e, s.preferred_column_for(e), false)
                } else {
                    let e = s.next_boundary(sel.end.saturating_sub(1));
                    let affinity = s.line_end_affinity_at(e);
                    (
                        e,
                        s.preferred_column_for_with_affinity(e, affinity),
                        affinity,
                    )
                };
                let anchor =
                    anchor.or_else(|| s.preferred_column_for_with_affinity(effective, affinity));
                let (offset, affinity) = s.vertical_target(effective, anchor, affinity, move_lines);
                (offset, anchor, affinity)
            },
            Some(direction),
            window,
            cx,
        );
    }

    pub(super) fn left(&mut self, _: &MoveLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.move_sideways(Side::Left, window, cx);
    }

    pub(super) fn right(&mut self, _: &MoveRight, window: &mut Window, cx: &mut Context<Self>) {
        self.move_sideways(Side::Right, window, cx);
    }

    fn move_sideways(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        // With a lone cursor at the edge of the text there is nowhere to move.
        // Propagate the keystroke so an ancestor (e.g. a navigable command
        // palette) can act on it. This is harmless when nothing is bound there.
        // With multiple cursors the others can still move, so only the
        // single-cursor case propagates.
        if self.selections.is_single()
            && self.active_selection().is_empty()
            && self.character_beside(self.active_selection(), side) == self.cursor()
        {
            cx.propagate();
            return;
        }

        self.move_all_cursors(
            |s, sel| {
                let offset = if sel.is_empty() {
                    s.character_beside(sel, side)
                } else {
                    s.selection_edge(sel, side)
                };
                (offset, s.preferred_column_for(offset), false)
            },
            None,
            window,
            cx,
        );
    }

    pub(super) fn up(&mut self, action: &MoveUp, window: &mut Window, cx: &mut Context<Self>) {
        if M::handle_context_menu_action(self, Box::new(action.clone()), window, cx) {
            return;
        }

        self.move_vertical(-1, true, window, cx);
    }

    pub(super) fn down(&mut self, action: &MoveDown, window: &mut Window, cx: &mut Context<Self>) {
        if M::handle_context_menu_action(self, Box::new(action.clone()), window, cx) {
            return;
        }

        self.move_vertical(1, true, window, cx);
    }

    pub(super) fn page_up(&mut self, _: &MovePageUp, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_single_line() {
            return;
        }

        let Some(last_layout) = &self.last_layout else {
            return;
        };

        let display_lines = (self.input_bounds.size.height / last_layout.line_height) as isize;
        self.move_vertical(-display_lines, false, window, cx);
    }

    pub(super) fn page_down(
        &mut self,
        _: &MovePageDown,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_single_line() {
            return;
        }

        let Some(last_layout) = &self.last_layout else {
            return;
        };

        let display_lines = (self.input_bounds.size.height / last_layout.line_height) as isize;
        self.move_vertical(display_lines, false, window, cx);
    }

    pub(super) fn home(&mut self, _: &MoveHome, window: &mut Window, cx: &mut Context<Self>) {
        self.move_all_cursors(
            |s, sel| {
                let offset = s.start_of_line_at(sel.cursor_offset(), s.line_end_affinity_for(sel));
                (offset, s.preferred_column_for(offset), false)
            },
            Some(MoveDirection::Up),
            window,
            cx,
        );
    }

    pub(super) fn end(&mut self, _: &MoveEnd, window: &mut Window, cx: &mut Context<Self>) {
        self.move_all_cursors(
            |s, sel| {
                let offset = s.end_of_line_at(sel.cursor_offset(), s.line_end_affinity_for(sel));
                // The caret belongs at the end of the visual row it is on.
                (offset, s.preferred_column_for(offset), true)
            },
            Some(MoveDirection::Down),
            window,
            cx,
        );
    }

    pub(super) fn move_to_start(
        &mut self,
        _: &MoveToStart,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_to(0, None, cx);
    }

    pub(super) fn move_to_end(&mut self, _: &MoveToEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.text.len(), None, cx);
    }

    pub(super) fn move_to_previous_word(
        &mut self,
        _: &MoveToPreviousWord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_all_cursors(
            |s, sel| {
                let offset = s.word_beside(sel, Side::Left);
                (offset, s.preferred_column_for(offset), false)
            },
            None,
            window,
            cx,
        );
    }

    pub(super) fn move_to_next_word(
        &mut self,
        _: &MoveToNextWord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_all_cursors(
            |s, sel| {
                let offset = s.word_beside(sel, Side::Right);
                (offset, s.preferred_column_for(offset), false)
            },
            None,
            window,
            cx,
        );
    }
}
