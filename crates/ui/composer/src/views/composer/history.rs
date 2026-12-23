use super::*;

use super::HISTORY_LIMIT;
use super::HistoryStep;
use super::StepKind;

use crate::emoji;
use teams_core::{changed_span, map_offset};

pub(super) fn step_kind(previous: &str, value: &str, cursor: usize) -> StepKind {
    if let Some(typed) = emoji::typed_char(previous, value, cursor).filter(|typed| *typed != '\n') {
        return StepKind::Typing {
            at: cursor - typed.len_utf8(),
            after_space: typed.is_whitespace(),
        };
    }
    let removed = previous.len().saturating_sub(value.len());
    let one_char_removed = removed > 0
        && previous.is_char_boundary(cursor)
        && previous
            .get(cursor..cursor + removed)
            .is_some_and(|gone| gone.chars().count() == 1 && gone != "\n")
        && previous.get(..cursor) == value.get(..cursor)
        && previous.get(cursor + removed..) == value.get(cursor..);
    if one_char_removed {
        StepKind::Deleting {
            start: cursor,
            end: cursor + removed,
        }
    } else {
        StepKind::Other
    }
}

fn continues(last: &HistoryStep, kind: StepKind) -> bool {
    let caret = &last.selection;
    match (last.kind, kind) {
        (
            StepKind::Typing { after_space, .. },
            StepKind::Typing {
                at,
                after_space: space,
            },
        ) => (!after_space || space) && caret.is_empty() && caret.start == at,
        (StepKind::Deleting { .. }, StepKind::Deleting { start, end }) => {
            caret.is_empty() && (caret.start == end || caret.start == start)
        }
        (previous @ StepKind::CellTyping { .. }, next @ StepKind::CellTyping { .. }) => {
            previous == next
        }
        _ => false,
    }
}

impl Composer {
    pub(super) fn commit(
        &mut self,
        cursor: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let edits = self.draft.take_edits();
        let selection = self.input.read(cx).selected_range();
        let selection = match cursor {
            Some(cursor) => cursor..cursor,
            None if edits.is_empty() => selection,
            None => map_offset(&edits, selection.start)..map_offset(&edits, selection.end),
        };
        self.apply_to_input(edits, selection, window, cx);
        self.record(StepKind::Other, cx);
        self.schedule_draft_save(cx);
    }
    pub(super) fn shift_anchors(&mut self, start: usize, old_end: usize, new_end: usize) {
        for anchor in self.pending_anchors.values_mut() {
            *anchor = if *anchor <= start {
                *anchor
            } else if *anchor >= old_end {
                *anchor - old_end + new_end
            } else {
                new_end
            };
        }
    }
    pub(super) fn record(&mut self, kind: StepKind, cx: &App) {
        if !matches!(kind, StepKind::Typing { .. }) {
            self.pending_shortcode = None;
        }
        let state = self.input.read(cx);
        let step = HistoryStep {
            draft: self.draft.clone(),
            tokens: state
                .tokens()
                .iter()
                .map(|span| (span.range(), span.token().clone()))
                .collect(),
            selection: state.selected_range(),
            cell: self.active_cell.clone(),
            kind,
        };
        let at_end = self.history_index + 1 == self.history.len();
        let joins_paste =
            kind == StepKind::PastedImage && self.paste_step == Some(self.history_index);
        let merges = at_end
            && (joins_paste
                || self
                    .history
                    .last()
                    .is_some_and(|last| continues(last, kind)));
        if merges {
            if let Some(last) = self.history.last_mut() {
                *last = step;
            }
            return;
        }
        self.paste_step = None;
        self.history.truncate(self.history_index + 1);
        self.history.push(step);
        if self.history.len() > HISTORY_LIMIT {
            self.history.remove(0);
        }
        self.history_index = self.history.len() - 1;
    }
    pub(super) fn step_history(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let target = if back {
            self.history_index.checked_sub(1)
        } else {
            let next = Some(self.history_index + 1).filter(|index| *index < self.history.len());
            if next.is_none()
                && self.is_draft_blank(cx)
                && self.editing.is_none()
                && self.reply.is_none()
                && !self.has_attachments(cx)
                && let Some((stashed, index, mentions)) = self.stashed_history.take()
            {
                self.history = stashed;
                self.history_index = index;
                for (id, mention) in mentions {
                    self.mention_inputs.entry(id).or_insert(mention);
                }
                Some(self.history_index + 1).filter(|index| *index < self.history.len())
            } else {
                next
            }
        };
        let Some(target) = target else {
            return;
        };
        let source_selection = self.history[self.history_index].selection.clone();
        // The step undone or redone, and the cell that has the keyboard before.
        let changed = if back { self.history_index } else { target };
        let focused_cell = self.focused_cell(window, cx);
        self.history_index = target;
        self.pending_shortcode = None;
        self.paste_step = None;
        let step = &self.history[target];
        let (draft, tokens) = (step.draft.clone(), step.tokens.clone());
        let state = self.input.read(cx);
        let current = state.value();
        let (mut start, mut old_end, mut new_end) = changed_span(&current, draft.text());
        let text_changed = start != old_end || start != new_end;
        let selection = match (!text_changed, back) {
            (false, _) => new_end..new_end,
            (true, true) => source_selection,
            (true, false) => step.selection.clone(),
        };
        if text_changed {
            self.shift_anchors(start, old_end, new_end);
            // History's text diff can start or end inside a shortened mention.
            // Replay whole tokens on both sides, including their unchanged text.
            // The shared prefix can extend past the token when the text after it repeats the surname.
            if let Some((span, _)) = state
                .tokens()
                .iter()
                .zip(&tokens)
                .take_while(|(span, _)| span.range().start < start)
                .find(|(span, (range, _))| {
                    span.range().start == range.start && span.range().end != range.end
                })
            {
                start = span.range().start;
            }
            let mut shared_suffix = 0;
            for (range, end) in state
                .tokens()
                .iter()
                .map(|span| (span.range(), old_end))
                .chain(tokens.iter().map(|(range, _)| (range.clone(), new_end)))
            {
                if range.start < start && start < range.end {
                    start = range.start;
                }
                if range.start < end && end < range.end {
                    shared_suffix = shared_suffix.max(range.end - end);
                }
            }
            old_end += shared_suffix;
            new_end += shared_suffix;
        }
        self.draft = draft.clone();
        self.previous_value = draft.text().to_owned();
        self.input.update(cx, |state, cx| {
            if text_changed {
                state.apply_edits(
                    &[(start..old_end, draft.text()[start..new_end].to_owned())],
                    window,
                    cx,
                );
            }
            for (range, token) in tokens {
                let present = state.tokens().iter().any(|span| span.range() == range);
                if !present && range.start >= start && range.end <= new_end {
                    state
                        .replace_range_with_token(range, token, window, cx)
                        .ok();
                }
            }
            state.set_selected_range(selection, cx);
        });
        self.undone_value = Some(self.input.read(cx).value().to_string());
        self.pending_style = None;
        self.cell_style = None;
        self.conversion = None;
        self.paste_hint = None;
        self.refresh_style(cx);
        self.sync_tables(window, cx);
        if let Some(focused_cell) = focused_cell
            && self.focused_cell(window, cx).is_none()
        {
            self.refocus_table(self.history[changed].cell.clone(), focused_cell, window, cx);
        }
        self.update_emoji(cx);
        self.update_mention(cx);
        if self.is_draft_blank(cx) {
            let mut saved_history = std::mem::take(&mut self.history);
            let saved_index = self.history_index;
            let saved_mentions = self.mention_inputs.clone();
            let flushed = self.flush_pending_restore(window, cx);
            if !flushed {
                self.history = saved_history;
                self.history_index = saved_index;
            } else if self.editing.is_none()
                && self.reply.is_none()
                && !self.has_attachments(cx)
            {
                // Keep the restored plain-text draft as its own history step between the
                // current blank step and the preserved Redo branch so neither R nor Redo
                // is lost (and without calling `record()`, which would truncate Redo).
                for (id, mention) in saved_mentions {
                    self.mention_inputs.entry(id).or_insert(mention);
                }
                if let Some(restored_step) = self.history.pop() {
                    let insert_at = (saved_index + 1).min(saved_history.len());
                    saved_history.insert(insert_at, restored_step);
                    self.history = saved_history;
                    self.history_index = insert_at;
                } else {
                    self.history = saved_history;
                    self.history_index = saved_index;
                }
            } else if !saved_history.is_empty() {
                // Keep the prior draft's undo/redo branch isolated so it is never lost or
                // paired with the restored edit, reply target, or attachment tray.
                self.stashed_history = Some((saved_history, saved_index, saved_mentions));
            }
        }
        self.schedule_draft_save(cx);
        cx.notify();
    }

    /// A table rebuilt by undo or redo drops the cell that had the keyboard: the keyboard goes
    /// to the cell of that table the step was made in, else to the nearest one left of the cell
    /// it was in, else back to the composer.
    fn refocus_table(
        &mut self,
        step_cell: Option<(String, teams_core::Cell)>,
        (table_id, focused): (String, teams_core::Cell),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The step's cell can be from another table: it is only cleared when a table is left.
        let step_cell = step_cell
            .filter(|(id, cell)| *id == table_id && self.cell_input(id, *cell).is_some())
            .map(|(_, cell)| cell);
        let nearest = || {
            let (rows, columns) = self.tables.get(&table_id)?.shape();
            Some(teams_core::Cell::new(
                focused.row.min(rows.checked_sub(1)?),
                focused.column.min(columns.checked_sub(1)?),
            ))
        };
        let target = step_cell
            .or_else(nearest)
            .map(|cell| (table_id.clone(), cell));
        match target {
            Some((id, cell)) => self.focus_cell(&id, cell, window, cx),
            // The table itself was undone: the keyboard stays in the composer.
            None => {
                self.active_cell = None;
                self.focus(window, cx);
            }
        }
    }
    pub(super) fn undo_conversion(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let state = self.input.read(cx);
        let unchanged = self.conversion.as_ref().is_some_and(|conversion| {
            conversion.value == state.value().as_ref() && conversion.cursor == state.cursor()
        });
        let Some(conversion) = self.conversion.take().filter(|_| unchanged) else {
            return false;
        };
        let cursor = map_offset(&conversion.restore, conversion.cursor);
        self.draft = conversion.before;
        self.pending_style = None;
        self.cell_style = None;
        self.apply_to_input(conversion.restore, cursor..cursor, window, cx);
        self.record(StepKind::Other, cx);
        self.undone_value = Some(self.input.read(cx).value().to_string());
        self.update_emoji(cx);
        true
    }
}
