use super::*;

use super::lines::overlaps;

use std::ops::Range;

/// Edits since the last `take_edits`, as disjoint ranges of the text at that point.
#[derive(Debug, Clone, Default)]
pub(super) struct Journal(Vec<Edit>);

impl PartialEq for Journal {
    fn eq(&self, _: &Journal) -> bool {
        true
    }
}

impl Eq for Journal {}

impl Journal {
    pub(super) fn record(&mut self, range: Range<usize>, inserted: usize, text: &str) {
        if range.is_empty() && inserted == 0 {
            return;
        }
        let mut delta = 0isize;
        let mut delta_before = 0isize;
        let mut position = self.0.len();
        let mut touching: Vec<(usize, usize, usize)> = Vec::new();
        for (index, (original, replacement)) in self.0.iter().enumerate() {
            let current_start = (original.start as isize + delta) as usize;
            let current_end = current_start + replacement.len();
            if current_end < range.start {
                delta += replacement.len() as isize - original.len() as isize;
                delta_before = delta;
                continue;
            }
            if current_start > range.end {
                position = position.min(index);
                break;
            }
            position = position.min(index);
            touching.push((index, current_start, current_end));
            delta += replacement.len() as isize - original.len() as isize;
        }
        let original_start = match touching.first() {
            Some(&(index, current_start, _)) if current_start <= range.start => {
                self.0[index].0.start
            }
            _ => (range.start as isize - delta_before) as usize,
        };
        let original_end = match touching.last() {
            Some(&(index, _, current_end)) if current_end >= range.end => self.0[index].0.end,
            _ => (range.end as isize - delta) as usize,
        };
        let merged_start = touching
            .first()
            .map_or(range.start, |&(_, current_start, _)| {
                current_start.min(range.start)
            });
        let merged_end = touching
            .last()
            .map_or(range.end, |&(_, _, current_end)| current_end.max(range.end));
        let merged_end_after = merged_end + inserted - range.len();
        let replacement = text[merged_start..merged_end_after].to_owned();
        if let (Some(&(first, ..)), Some(&(last, ..))) = (touching.first(), touching.last()) {
            self.0.drain(first..=last);
        }
        self.0
            .insert(position, (original_start..original_end, replacement));
    }
    /// `record` for each of `edits` in turn, in one pass over the journal. Each edit is a range
    /// of the text before any of them and the length it inserts, in order with text between
    /// them; `text` is the text after them all.
    pub(super) fn record_all(
        &mut self,
        edits: impl IntoIterator<Item = (Range<usize>, usize)>,
        text: &str,
    ) {
        let mut edits = edits
            .into_iter()
            .filter(|(range, inserted)| !range.is_empty() || *inserted > 0)
            .peekable();
        if edits.peek().is_none() {
            return;
        }
        let mut recorded = std::mem::take(&mut self.0).into_iter().peekable();
        let mut merged = Vec::with_capacity(recorded.len() + edits.size_hint().1.unwrap_or(0));
        // How far the recorded edits and the new ones moved the text after the last one seen.
        let (mut recorded_delta, mut new_delta) = (0isize, 0isize);
        let current = |(original, replacement): &Edit, delta: isize| {
            let start = (original.start as isize + delta) as usize;
            start..start + replacement.len()
        };
        loop {
            let next_recorded = recorded.peek().map(|edit| current(edit, recorded_delta));
            let next_new = edits.peek().map(|(range, _)| range.clone());
            // An edit touching others merges with them, as `record` merges it with each it
            // touches. Recorded edits never touch each other.
            let mut group = match (next_recorded, next_new) {
                (None, None) => break,
                (Some(range), Some(new)) if range.start <= new.start => range,
                (Some(range), None) => range,
                (_, Some(new)) => new,
            };
            let (original_delta, start_delta) = (recorded_delta, new_delta);
            let mut touched = Vec::new();
            let mut has_new = false;
            loop {
                if let Some(range) = recorded
                    .peek()
                    .map(|edit| current(edit, recorded_delta))
                    .filter(|range| range.start <= group.end)
                {
                    let edit = recorded.next().expect("peeked");
                    recorded_delta += edit.1.len() as isize - edit.0.len() as isize;
                    group.end = group.end.max(range.end);
                    touched.push(edit);
                    continue;
                }
                if let Some((range, inserted)) =
                    edits.next_if(|(range, _)| range.start <= group.end)
                {
                    new_delta += inserted as isize - range.len() as isize;
                    group.end = group.end.max(range.end);
                    has_new = true;
                    continue;
                }
                break;
            }
            if !has_new {
                merged.extend(touched);
                continue;
            }
            let original = (group.start as isize - original_delta) as usize
                ..(group.end as isize - recorded_delta) as usize;
            let after = (group.start as isize + start_delta) as usize
                ..(group.end as isize + new_delta) as usize;
            merged.push((original, text[after].to_owned()));
        }
        self.0 = merged;
    }
}

/// Where `offset` of the text before `edits` ends up; an insertion at it pushes it along.
pub fn map_offset(edits: &[Edit], offset: usize) -> usize {
    let mut delta = 0isize;
    for (original, replacement) in edits {
        if offset >= original.end {
            delta += replacement.len() as isize - original.len() as isize;
        } else if offset > original.start {
            return (original.start as isize + delta) as usize + replacement.len();
        } else {
            break;
        }
    }
    (offset as isize + delta) as usize
}

/// The edits that turn the text after `edits` back into `before`.
pub fn reverse_edits(edits: &[Edit], before: &str) -> Vec<Edit> {
    let mut delta = 0isize;
    edits
        .iter()
        .map(|(original, replacement)| {
            let start = (original.start as isize + delta) as usize;
            delta += replacement.len() as isize - original.len() as isize;
            (
                start..start + replacement.len(),
                before[original.clone()].to_owned(),
            )
        })
        .collect()
}

pub fn changed_span(old: &str, new: &str) -> (usize, usize, usize) {
    edit_span(old, new, new.len())
}

pub(super) fn edit_span(old: &str, new: &str, cursor: usize) -> (usize, usize, usize) {
    let prefix = old
        .char_indices()
        .zip(new.chars())
        .find(|((_, left), right)| left != right)
        .map_or(old.len().min(new.len()), |((index, _), _)| index);
    let prefix = {
        let mut prefix = prefix.min(old.len()).min(new.len());
        while !old.is_char_boundary(prefix) || !new.is_char_boundary(prefix) {
            prefix -= 1;
        }
        prefix
    };
    let suffix = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(left, right)| left == right)
        .map(|(character, _)| character.len_utf8())
        .sum::<usize>();
    let (start, old_end, new_end) = (prefix, old.len() - suffix, new.len() - suffix);
    let cursor = cursor.min(new.len());
    let pure = old_end == start || new_end == start;
    if pure && new_end > cursor && new_end - cursor <= start {
        let slide = new_end - cursor;
        let (slid_start, slid_old_end, slid_new_end) =
            (start - slide, old_end - slide, new_end - slide);
        let boundaries = [slid_start, slid_old_end]
            .iter()
            .all(|offset| old.is_char_boundary(*offset))
            && [slid_start, slid_new_end]
                .iter()
                .all(|offset| new.is_char_boundary(*offset));
        if boundaries && new[slid_new_end..] == old[slid_old_end..] {
            return (slid_start, slid_old_end, slid_new_end);
        }
    }
    (start, old_end, new_end)
}

impl Draft {
    pub fn take_edits(&mut self) -> Vec<Edit> {
        std::mem::take(&mut self.journal.0)
    }
    /// Replaces `range`, the new text taking on the format of the text it replaces.
    pub fn replace(&mut self, range: Range<usize>, text: &str) {
        self.journal = Journal::default();
        let kinds = self.style_for_insertion(range.start, range.end);
        self.splice(range, text, &kinds);
    }
    /// Takes the composer text after an edit the user made. Returns the cursor, moved when a
    /// marker had to be repaired or the typed text moved out of one.
    pub fn apply_edit(
        &mut self,
        new_text: &str,
        cursor: usize,
        typing: Option<&TypingStyle>,
    ) -> usize {
        self.journal = Journal::default();
        if new_text == self.text {
            return cursor;
        }
        let (start, old_end, new_end) = edit_span(&self.text, new_text, cursor);
        let replacement = new_text[start..new_end].to_owned();
        let mut kinds = self.style_for_insertion(start, old_end);
        if let Some(typing) = typing.filter(|typing| typing.at == start) {
            kinds = typing.apply(kinds);
        }
        // An image takes no text format, like an inline image in the Teams web editor.
        if !replacement.is_empty() && replacement.chars().all(|c| c == OBJECT_MARK) {
            kinds.clear();
        }
        let marker = self.marker_range(self.line_at(start));
        let replaces_all = self.lines.len() > 1
            && start <= self.content_range(0).start
            && old_end == self.text.len()
            && !new_text.contains('\n');
        let auto_urls = self.auto_link_urls(&(start..old_end));
        self.splice(start..old_end, &replacement, &kinds);
        self.retarget_links(&auto_urls, &(start..start + replacement.len()));
        self.journal = Journal::default();
        let mut cursor = cursor.min(self.text.len());
        let typed_into_marker = old_end == start
            && !replacement.contains('\n')
            && !marker.is_empty()
            && (marker.start..marker.end).contains(&start);
        if typed_into_marker {
            self.splice(start..start + replacement.len(), "", &[]);
            self.splice(marker.end..marker.end, &replacement, &kinds);
            cursor = marker.end + replacement.len();
        }
        if replaces_all {
            cursor = self.set_line_kind(0, LineKind::Text, None, cursor);
        }
        self.repair(cursor)
    }
    /// An edit of an inline draft (`Draft::inline`): the formats follow the text like typing in
    /// the composer, with no line rules on top.
    pub fn apply_inline_edit(
        &mut self,
        new_text: &str,
        cursor: usize,
        typing: Option<&TypingStyle>,
    ) {
        self.journal = Journal::default();
        if new_text == self.text {
            return;
        }
        let (start, old_end, new_end) = edit_span(&self.text, new_text, cursor);
        let replacement = new_text[start..new_end].to_owned();
        let mut kinds = self.style_for_insertion(start, old_end);
        if let Some(typing) = typing.filter(|typing| typing.at == start) {
            kinds = typing.apply(kinds);
        }
        let auto_urls = self.auto_link_urls(&(start..old_end));
        self.splice(start..old_end, &replacement, &kinds);
        self.retarget_links(&auto_urls, &(start..start + replacement.len()));
        self.lines = vec![LineKind::Text; self.text.matches('\n').count() + 1];
        self.journal = Journal::default();
    }

    /// `replace_marker` for each of `edits` in turn, in one pass: a splice each would make
    /// renumbering a long list quadratic. The ranges are of the text before any of them, in
    /// order with text between them, and no range or replacement holds a line break. Returns
    /// where `cursor` ends up.
    pub(super) fn splice_each(&mut self, edits: &[(Range<usize>, String)], cursor: usize) -> usize {
        // `replace_marker` leaves a marker that is already right alone.
        let edits: Vec<&(Range<usize>, String)> = edits
            .iter()
            .filter(|(range, replacement)| self.text[range.clone()] != *replacement)
            .collect();
        if edits.is_empty() {
            return cursor;
        }
        debug_assert!(edits.windows(2).all(|pair| pair[0].0.end < pair[1].0.start));
        debug_assert!(edits.iter().all(|(range, replacement)| {
            !self.text[range.clone()].contains('\n') && !replacement.contains('\n')
        }));
        // Where each replacement starts in the new text.
        let mut starts = Vec::with_capacity(edits.len());
        let mut text = String::with_capacity(
            self.text.len()
                + edits
                    .iter()
                    .map(|(_, replacement)| replacement.len())
                    .sum::<usize>(),
        );
        let mut copied = 0;
        for (range, replacement) in &edits {
            text.push_str(&self.text[copied..range.start]);
            starts.push(text.len());
            text.push_str(replacement);
            copied = range.end;
        }
        text.push_str(&self.text[copied..]);
        // Where `position` ends up: unmoved before the first of `edits` that `passes` holds
        // for, `inside` the last one it holds for, or shifted past it.
        let moved = |position: usize, passes: &dyn Fn(&Range<usize>) -> bool, inside: bool| {
            let count = edits.partition_point(|(range, _)| passes(range));
            let Some(last) = count.checked_sub(1) else {
                return position;
            };
            let (range, replacement) = &edits[last];
            let after = starts[last] + replacement.len();
            if position < range.end {
                if inside { after } else { starts[last] }
            } else {
                after + position - range.end
            }
        };
        // As `splice` maps them: a start at or in a replaced range moves past its text, an end
        // in it moves before it, and `replace_marker` moves a cursor in it past the text.
        let map_start = |position| moved(position, &|range| range.start <= position, true);
        let map_end = |position| moved(position, &|range| range.start < position, false);
        let cursor = moved(
            cursor,
            &|range| range.start < cursor || range.end <= cursor,
            true,
        );
        let mut marks = Vec::with_capacity(self.marks.len());
        for mark in std::mem::take(&mut self.marks) {
            let (start, end) = (map_start(mark.range.start), map_end(mark.range.end));
            // A mark across a replacement leaves it out, as `splice` does.
            let mut from = start;
            let first = starts.partition_point(|at| *at < start);
            for (at, (_, replacement)) in starts[first..].iter().zip(&edits[first..]) {
                if *at >= end {
                    break;
                }
                if replacement.is_empty() {
                    continue;
                }
                if from < *at {
                    marks.push(Mark {
                        range: from..*at,
                        kind: mark.kind.clone(),
                    });
                }
                from = at + replacement.len();
            }
            if from < end {
                marks.push(Mark {
                    range: from..end,
                    kind: mark.kind,
                });
            }
        }
        self.text = text;
        self.marks = marks;
        self.normalize_marks();
        let recorded = edits
            .iter()
            .map(|(range, replacement)| (range.clone(), replacement.len()));
        self.journal.record_all(recorded, &self.text);
        cursor
    }

    pub(super) fn splice(&mut self, range: Range<usize>, replacement: &str, kinds: &[MarkKind]) {
        let (start, old_end) = (range.start, range.end);
        let first_line = self.line_at(start);
        let last_line = self.line_at(old_end);
        let line_start = self.line_ranges()[first_line].start;
        let breaks = replacement.matches('\n').count();
        let kind = self.lines[first_line].clone();
        let mut new_kinds = Vec::with_capacity(breaks + 1);
        let pushes_line_down = breaks > 0
            && start == line_start
            && old_end == start
            && !matches!(kind, LineKind::Code(_))
            && self.text[start..]
                .chars()
                .next()
                .is_some_and(|next| next != '\n');
        if pushes_line_down {
            new_kinds.extend(std::iter::repeat_n(LineKind::Text, breaks));
            new_kinds.push(kind);
        } else {
            let continued = match &kind {
                LineKind::Code(language) => LineKind::Code(language.clone()),
                _ => LineKind::Text,
            };
            new_kinds.push(kind);
            new_kinds.extend(std::iter::repeat_n(continued, breaks));
        }
        self.lines.splice(first_line..=last_line, new_kinds);
        self.text.replace_range(range.clone(), replacement);

        let inserted = replacement.len();
        let delta = inserted as isize - (old_end - start) as isize;
        let shift = |position: usize| (position as isize + delta) as usize;
        let map_start = |position: usize| {
            if position < start {
                position
            } else if position >= old_end {
                shift(position)
            } else {
                start + inserted
            }
        };
        let map_end = |position: usize| {
            if position <= start {
                position
            } else if position >= old_end {
                shift(position)
            } else {
                start
            }
        };
        for mark in &mut self.marks {
            mark.range = map_start(mark.range.start)..map_end(mark.range.end);
        }
        if inserted > 0 {
            let inserted_range = start..start + inserted;
            let mut kept = Vec::with_capacity(self.marks.len() + kinds.len());
            for mark in std::mem::take(&mut self.marks) {
                if !overlaps(&mark.range, &inserted_range) || kinds.contains(&mark.kind) {
                    kept.push(mark);
                    continue;
                }
                if mark.range.start < inserted_range.start {
                    kept.push(Mark {
                        range: mark.range.start..inserted_range.start,
                        kind: mark.kind.clone(),
                    });
                }
                if mark.range.end > inserted_range.end {
                    kept.push(Mark {
                        range: inserted_range.end..mark.range.end,
                        kind: mark.kind,
                    });
                }
            }
            kept.extend(kinds.iter().map(|kind| Mark {
                range: inserted_range.clone(),
                kind: kind.clone(),
            }));
            self.marks = kept;
        }
        self.normalize_marks();
        self.journal.record(range, inserted, &self.text);
    }
}
