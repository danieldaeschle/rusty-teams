use super::*;

use super::BULLETS;
use super::html::table_line;
use super::marks::range_within;
use super::shortcuts::fence_language;

use std::ops::Range;

use crate::table::{MergedCell, TABLE_MARK, Table};

pub(super) fn overlaps(left: &Range<usize>, right: &Range<usize>) -> bool {
    left.start < right.end && right.start < left.end
}

pub(super) fn bullet_marker(depth: u8) -> String {
    format!("{} ", BULLETS[depth as usize % BULLETS.len()])
}

pub(super) fn marker_text(kind: &LineKind, number: u32) -> String {
    match kind {
        LineKind::Bullet(depth)
        | LineKind::QuotedList {
            ordered: false,
            depth,
        } => bullet_marker(*depth),
        LineKind::Numbered(_) | LineKind::QuotedList { ordered: true, .. } => {
            format!("{number}. ")
        }
        LineKind::Text
        | LineKind::Indent(_)
        | LineKind::Quote
        | LineKind::Code(_)
        | LineKind::Heading(_)
        | LineKind::Table(_)
        | LineKind::Rule
        | LineKind::ListContinuation { .. } => String::new(),
    }
}

pub(super) fn marker_len(kind: &LineKind, line: &str) -> usize {
    match kind {
        LineKind::Bullet(depth)
        | LineKind::QuotedList {
            ordered: false,
            depth,
        } => {
            let marker = bullet_marker(*depth);
            if line.starts_with(&marker) {
                marker.len()
            } else {
                0
            }
        }
        LineKind::Numbered(_) | LineKind::QuotedList { ordered: true, .. } => {
            numbered_marker(line).map_or(0, |(length, _)| length)
        }
        LineKind::Code(_) if line.starts_with(CODE_HEADER_MARK) => CODE_HEADER_MARK.len_utf8(),
        _ => 0,
    }
}

/// Byte length and number of a `1. ` marker.
pub(super) fn numbered_marker(line: &str) -> Option<(usize, u32)> {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || digits > 9 || !line[digits..].starts_with(". ") {
        return None;
    }
    Some((digits + 2, line[..digits].parse().ok()?))
}

/// New markers by line, in order, for `splice_each`: a splice per line would make changing
/// many lines quadratic.
#[derive(Default)]
struct NewMarkers {
    lines: Vec<usize>,
    edits: Vec<(Range<usize>, String)>,
}

impl NewMarkers {
    fn push(&mut self, line: usize, marker: Range<usize>, new: String) {
        debug_assert!(self.lines.last().is_none_or(|last| *last < line));
        self.lines.push(line);
        self.edits.push((marker, new));
    }
    /// The number line `at` starts with, counting its new marker.
    fn number(&self, text: &str, ranges: &[Range<usize>], at: usize) -> Option<u32> {
        let head = match self.lines.binary_search(&at) {
            Ok(found) => self.edits[found].1.as_str(),
            Err(_) => &text[ranges[at].clone()],
        };
        numbered_marker(head).map(|(_, number)| number)
    }
}

impl Draft {
    pub fn line_ranges(&self) -> Vec<Range<usize>> {
        let mut ranges = Vec::with_capacity(self.lines.len());
        let mut start = 0;
        for (index, _) in self.text.match_indices('\n') {
            ranges.push(start..index);
            start = index + 1;
        }
        ranges.push(start..self.text.len());
        ranges
    }
    pub fn line_at(&self, offset: usize) -> usize {
        let offset = offset.min(self.text.len());
        self.text.as_bytes()[..offset]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count()
    }
    pub fn marker_range(&self, index: usize) -> Range<usize> {
        let line = self.line_ranges()[index].clone();
        let length = marker_len(&self.lines[index], &self.text[line.clone()]);
        line.start..line.start + length
    }
    pub fn content_range(&self, index: usize) -> Range<usize> {
        let line = self.line_ranges()[index].clone();
        self.marker_range(index).end..line.end
    }
    /// Inside a code block line, or strictly inside inline code.
    pub fn in_code(&self, offset: usize) -> bool {
        matches!(self.lines[self.line_at(offset)], LineKind::Code(_))
            || self.marks.iter().any(|mark| {
                mark.kind == MarkKind::Code && mark.range.start < offset && offset < mark.range.end
            })
    }
    /// A line the selection only touches at its start does not count.
    pub(super) fn selected_lines(&self, range: &Range<usize>) -> std::ops::RangeInclusive<usize> {
        let first = self.line_at(range.start);
        let mut last = self.line_at(range.end);
        if last > first && self.line_ranges()[last].start == range.end {
            last -= 1;
        }
        first..=last
    }
    pub fn line_state(&self, range: Range<usize>, kind: &LineKind) -> FormatState {
        let lines = self.selected_lines(&range);
        let count = lines.clone().count();
        let matching = lines
            .filter(|index| self.lines[*index].same_format(kind))
            .count();
        match matching {
            0 => FormatState::Off,
            matching if matching == count => FormatState::On,
            _ => FormatState::Mixed,
        }
    }
    /// Enter (or Shift+Enter) inside a list, quote or code block, or after a ``` fence.
    /// `None` leaves the key to the caller: send, or a plain newline.
    pub fn break_line(&mut self, cursor: usize, shift: bool) -> Option<usize> {
        self.journal = Journal::default();
        let index = self.line_at(cursor);
        let kind = self.lines[index].clone();
        let content = self.content_range(index);
        let cursor = cursor.max(content.start);
        match kind {
            LineKind::Text => {
                let language = fence_language(&self.text[content.clone()])?;
                self.splice(content.clone(), "", &[]);
                let cursor =
                    self.set_line_kind(index, LineKind::Code(language), None, content.start);
                Some(self.repair(cursor))
            }
            LineKind::Heading(_) | LineKind::Table(_) | LineKind::Rule => None,
            LineKind::Indent(_) if !shift => None,
            LineKind::Indent(_) => {
                self.splice(cursor..cursor, "\n", &[]);
                self.lines[index] = kind.clone();
                self.lines[index + 1] = kind;
                Some(cursor + 1)
            }
            LineKind::Quote if content.is_empty() && !shift => {
                self.lines[index] = LineKind::Text;
                Some(cursor)
            }
            LineKind::Quote => {
                self.splice(cursor..cursor, "\n", &[]);
                self.lines[index] = LineKind::Quote;
                self.lines[index + 1] = LineKind::Quote;
                Some(cursor + 1)
            }
            LineKind::Code(_) => {
                // The third Enter leaves: two empty lines end the block, one stays code.
                let last_of_block = self.lines.get(index + 1) != Some(&kind);
                let empty_line_above = index >= 2
                    && self.lines[index - 1] == kind
                    && self.lines[index - 2] == kind
                    && self.content_range(index - 1).is_empty();
                if content.is_empty() && last_of_block && empty_line_above && !shift {
                    let above = self.line_ranges()[index - 1].start;
                    self.splice(above..content.start, "", &[]);
                    let cursor = self.set_line_kind(index - 1, LineKind::Text, None, above);
                    return Some(self.repair(cursor));
                }
                self.splice(cursor..cursor, "\n", &[]);
                Some(cursor + 1)
            }
            LineKind::ListContinuation { .. } if content.is_empty() && !shift => {
                let cursor = self.set_line_kind(index, kind.exit_list(), None, cursor);
                Some(self.repair(cursor))
            }
            list if list.is_list() && !shift && self.text[content.clone()].trim().is_empty() => {
                Some(self.outdent_item(index, cursor))
            }
            list => {
                let next = match (shift, &list) {
                    (true, _) => list.as_continuation(),
                    (
                        false,
                        LineKind::ListContinuation {
                            ordered,
                            depth,
                            quoted,
                        },
                    ) => Some(LineKind::list_item(*ordered, *depth, *quoted)),
                    (false, _) => Some(list.clone()),
                }?;
                self.splice(cursor..cursor, "\n", &[]);
                self.lines[index] = list;
                self.lines[index + 1] = next;
                let marker = self.expected_marker(index + 1, None);
                self.splice(cursor + 1..cursor + 1, &marker, &[]);
                Some(self.repair(cursor + 1 + marker.len()))
            }
        }
    }
    /// Forward Delete next to a marker: at a line end it joins the next line without its
    /// marker; inside a marker it deletes the first character of the content instead.
    pub fn delete_forward(&mut self, cursor: usize) -> Option<usize> {
        self.journal = Journal::default();
        let index = self.line_at(cursor);
        let line = self.line_ranges()[index].clone();
        let content = self.content_range(index);
        if cursor >= line.start && cursor < content.start {
            let next = self.text[content.start..]
                .chars()
                .next()
                .filter(|character| *character != '\n');
            match next {
                Some(character) => {
                    self.splice(content.start..content.start + character.len_utf8(), "", &[]);
                }
                // An empty item keeps a table below it, as Delete at a line end does.
                None if self.lines.get(index + 1).is_some_and(LineKind::is_table) => {
                    return Some(content.start);
                }
                None if index + 1 < self.lines.len() => {
                    let next_content = self.content_range(index + 1);
                    self.splice(content.end..next_content.start, "", &[]);
                }
                None => return Some(content.start),
            }
            return Some(self.repair(content.start));
        }
        if cursor != line.end || index + 1 >= self.lines.len() {
            return None;
        }
        if self.lines[index + 1].is_table() {
            return Some(cursor);
        }
        if self.lines[index + 1] == LineKind::Rule {
            let rule = self.line_ranges()[index + 1].clone();
            self.splice(cursor..rule.end, "", &[]);
            return Some(self.repair(cursor));
        }
        let next_marker = self.marker_range(index + 1);
        if next_marker.is_empty() {
            return None;
        }
        self.splice(cursor..next_marker.end, "", &[]);
        Some(self.repair(cursor))
    }
    /// Backspace at the start of a formatted line drops (or lifts) its format.
    pub fn backspace_at_start(&mut self, cursor: usize) -> Option<usize> {
        self.journal = Journal::default();
        let index = self.line_at(cursor);
        let kind = self.lines[index].clone();
        let line = self.line_ranges()[index].clone();
        let content = self.content_range(index);
        if cursor == line.start && index > 0 && self.lines[index - 1] == LineKind::Rule {
            let rule = self.line_ranges()[index - 1].clone();
            self.splice(rule.start..line.start, "", &[]);
            self.lines[index - 1] = kind;
            return Some(self.repair(rule.start));
        }
        match &kind {
            LineKind::Text | LineKind::Indent(_) | LineKind::Rule => None,
            LineKind::Code(_) => {
                (cursor <= content.start && self.first_of_block(index)).then(|| {
                    let cursor = self.set_line_kind(index, LineKind::Text, None, cursor);
                    self.repair(cursor)
                })
            }
            LineKind::Table(_) => None,
            LineKind::Heading(_) => (cursor == line.start).then(|| {
                self.lines[index] = LineKind::Text;
                cursor
            }),
            LineKind::Quote
                if cursor == line.start && (index == 0 || !self.lines[index - 1].is_quoted()) =>
            {
                let joins_previous =
                    index > 0 && !content.is_empty() && !self.lines[index - 1].is_table();
                if !joins_previous {
                    self.lines[index] = LineKind::Text;
                    return Some(cursor);
                }
                self.splice(line.start - 1..line.start, "", &[]);
                Some(self.repair(line.start - 1))
            }
            _ if cursor == line.start && index > 0 => {
                self.splice(line.start - 1..content.start, "", &[]);
                Some(self.repair(line.start - 1))
            }
            _ if cursor > line.start && cursor <= content.start => {
                Some(self.outdent_item(index, cursor))
            }
            _ => None,
        }
    }
    /// Tab / Shift+Tab on list lines. `false` when a selected line is not in a list. An item
    /// moves with the lines inside it.
    pub fn indent(&mut self, range: Range<usize>, outdent: bool) -> bool {
        self.journal = Journal::default();
        let lines = self.selected_items(&range);
        if !lines.clone().all(|index| self.lines[index].is_in_list()) {
            return false;
        }
        let kinds = lines
            .map(|index| {
                let target = if outdent {
                    outdent_list(&self.lines[index])
                } else {
                    indent_list(&self.lines[index])
                };
                (index, target)
            })
            .collect::<Vec<_>>();
        self.set_line_kinds(kinds);
        self.repair(0);
        true
    }
    /// Teams' Increase / Decrease indent: list items nest or lift, paragraphs move by one
    /// block indent step.
    pub fn indent_blocks(&mut self, range: Range<usize>, outdent: bool) {
        self.journal = Journal::default();
        let mut kinds = Vec::new();
        for index in self.selected_items(&range) {
            let kind = self.lines[index].clone();
            let target = match (&kind, outdent) {
                (list, true) if list.is_in_list() => outdent_list(list),
                (list, false) if list.is_in_list() => indent_list(list),
                (LineKind::Text, false) => LineKind::Indent(1),
                (LineKind::Indent(level), false) => LineKind::Indent((level + 1).min(MAX_INDENT)),
                (LineKind::Indent(1), true) => LineKind::Text,
                (LineKind::Indent(level), true) => LineKind::Indent(level - 1),
                _ => continue,
            };
            kinds.push((index, target));
        }
        self.set_line_kinds(kinds);
        self.repair(0);
    }
    /// Decrease indent has something to lift: a list item or an indented paragraph.
    pub fn can_outdent(&self, range: Range<usize>) -> bool {
        self.selected_lines(&range).any(|index| {
            self.lines[index].is_in_list() || matches!(self.lines[index], LineKind::Indent(_))
        })
    }
    /// Teams' paragraph style: `None` is Paragraph, otherwise Heading 1 to 3.
    pub fn set_heading(&mut self, range: Range<usize>, level: Option<u8>) {
        self.journal = Journal::default();
        let target = level.map_or(LineKind::Text, |level| {
            LineKind::Heading(level.clamp(1, MAX_HEADING))
        });
        let kinds = self
            .selected_lines(&range)
            .filter(|index| {
                let current = &self.lines[*index];
                current.object_mark().is_none()
                    && !matches!(current, LineKind::Code(_))
                    && *current != target
            })
            .map(|index| (index, target.clone()))
            .collect::<Vec<_>>();
        self.set_line_kinds(kinds);
        self.repair(0);
    }
    /// The paragraph style of the cursor's line: `None` for Paragraph.
    pub fn heading_at(&self, offset: usize) -> Option<u8> {
        match self.lines[self.line_at(offset)] {
            LineKind::Heading(level) => Some(level),
            _ => None,
        }
    }
    /// The rule goes in place of an empty text line, otherwise below the cursor's line; the
    /// cursor goes to the text line after it, added when the rule ends the draft.
    pub fn insert_rule(&mut self, cursor: usize) -> usize {
        self.journal = Journal::default();
        let index = self.line_at(cursor);
        let line = self.line_ranges()[index].clone();
        let mark = RULE_MARK.to_string();
        let replaces_line = self.lines[index] == LineKind::Text && line.is_empty();
        let rule_index = if replaces_line {
            self.splice(line, &mark, &[]);
            index
        } else {
            self.splice(line.end..line.end, &format!("\n{mark}"), &[]);
            index + 1
        };
        self.lines[rule_index] = LineKind::Rule;
        if rule_index + 1 == self.lines.len() {
            let end = self.text.len();
            self.splice(end..end, "\n", &[]);
            self.lines[rule_index + 1] = LineKind::Text;
        }
        self.line_ranges()[rule_index + 1].start
    }
    /// All selected lines `kind` already: back to text. Otherwise all become `kind`. Quote and
    /// list combine: a list in a quote stays a list when the quote goes, and the other way.
    pub fn toggle_lines(&mut self, range: Range<usize>, kind: LineKind) {
        self.journal = Journal::default();
        let lines = self.selected_items(&range);
        let all = lines
            .clone()
            .all(|index| self.lines[index].same_format(&kind));
        let mut kinds = Vec::new();
        for index in lines {
            let current = self.lines[index].clone();
            if current.is_table() {
                continue;
            }
            let quote = kind == LineKind::Quote;
            let target = match (current.list_ordered(), kind.list_ordered()) {
                (Some(ordered), _) if all && quote => current.with_list_style(ordered, false),
                _ if all && kind.is_list() => current.exit_list(),
                _ if all => LineKind::Text,
                _ if current.same_format(&kind) => current.clone(),
                (Some(ordered), _) if quote => current.with_list_style(ordered, true),
                (Some(_), Some(ordered)) => current.with_list_style(ordered, current.is_quoted()),
                (None, Some(ordered)) if current.is_quoted() => {
                    LineKind::list_item(ordered, 0, true)
                }
                _ => kind.clone(),
            };
            if target != current {
                kinds.push((index, target));
            }
        }
        self.set_line_kinds(kinds);
        self.repair(0);
    }
    /// The lines of the code block at `cursor`: the run of code lines with one language.
    pub fn code_block_at(&self, cursor: usize) -> Option<Range<usize>> {
        let index = self.line_at(cursor);
        let kind = self.lines.get(index)?;
        if !matches!(kind, LineKind::Code(_)) {
            return None;
        }
        let start = self.lines[..index]
            .iter()
            .rposition(|other| other != kind)
            .map_or(0, |before| before + 1);
        let end = index
            + self.lines[index..]
                .iter()
                .take_while(|other| *other == kind)
                .count();
        Some(start..end)
    }
    /// The plain code text of the code block at `cursor`, without header marks.
    pub fn code_block_text(&self, cursor: usize) -> Option<String> {
        let block = self.code_block_at(cursor)?;
        let ranges = self.line_ranges();
        let start = ranges[block.start].start;
        let end = ranges[block.end - 1].end;
        Some(self.text[start..end].replace(CODE_HEADER_MARK, ""))
    }
    /// Only the header marks change: a block that now matches the next one merges with it.
    pub fn set_code_language(&mut self, cursor: usize, language: Option<String>) {
        if let Some(block) = self.code_block_at(cursor) {
            self.journal = Journal::default();
            for kind in &mut self.lines[block] {
                *kind = LineKind::Code(language.clone());
            }
            self.repair(cursor);
        }
    }
    pub fn table(&self, index: usize) -> Option<&Table> {
        match self.lines.get(index)? {
            LineKind::Table(table) => Some(table),
            _ => None,
        }
    }
    /// Cell edits change no text, so the journal stays as it is.
    pub fn set_table(&mut self, index: usize, table: Table) {
        if let Some(kind @ LineKind::Table(_)) = self.lines.get_mut(index) {
            *kind = LineKind::Table(table);
        }
    }
    /// The table goes in place of an empty text line, otherwise below the cursor's line, and
    /// a text line follows it. Returns the table's line.
    pub fn insert_table(&mut self, cursor: usize, table: Table) -> usize {
        self.journal = Journal::default();
        let index = self.line_at(cursor);
        let line = self.line_ranges()[index].clone();
        let mark = TABLE_MARK.to_string();
        let replaces_line = self.lines[index] == LineKind::Text && line.is_empty();
        let table_index = if replaces_line {
            self.splice(line, &mark, &[]);
            index
        } else {
            self.splice(line.end..line.end, &format!("\n{mark}"), &[]);
            index + 1
        };
        self.lines[table_index] = LineKind::Table(table);
        if table_index + 1 == self.lines.len() {
            let end = self.text.len();
            self.splice(end..end, "\n", &[]);
            self.lines[table_index + 1] = LineKind::Text;
        }
        table_index
    }
    /// Returns where the cursor goes: the start of the line that took the table's place.
    pub fn remove_table(&mut self, index: usize) -> usize {
        self.journal = Journal::default();
        let ranges = self.line_ranges();
        let line = ranges[index].clone();
        if let Some(next) = ranges.get(index + 1) {
            let next_kind = self.lines[index + 1].clone();
            self.splice(line.start..next.start, "", &[]);
            self.lines[index] = next_kind;
            return self.repair(line.start);
        }
        if index > 0 {
            let start = ranges[index - 1].end;
            self.splice(start..line.end, "", &[]);
            return self.repair(start);
        }
        self.splice(line, "", &[]);
        self.lines[index] = LineKind::Text;
        0
    }
    /// Where the cursor lands when it leaves table `index` downwards or upwards; a text line
    /// is added when the table is the last or the first line.
    pub fn line_beside_table(&mut self, index: usize, below: bool) -> usize {
        self.journal = Journal::default();
        let ranges = self.line_ranges();
        if below {
            if let Some(next) = ranges.get(index + 1) {
                return next.start;
            }
            let end = self.text.len();
            self.splice(end..end, "\n", &[]);
            self.lines[index + 1] = LineKind::Text;
            return end + 1;
        }
        if index > 0 {
            return ranges[index - 1].end;
        }
        self.splice(0..0, "\n", &[]);
        self.lines[0] = LineKind::Text;
        0
    }
    pub fn table_at(&self, offset: usize) -> Option<usize> {
        let index = self.line_at(offset);
        self.lines[index].is_table().then_some(index)
    }
    /// The table right above, when `cursor` is at the start of its line.
    pub fn table_before(&self, cursor: usize) -> Option<usize> {
        let index = self.line_at(cursor);
        let at_start = self.line_ranges()[index].start == cursor;
        (at_start && index > 0 && self.lines[index - 1].is_table()).then(|| index - 1)
    }
    /// The table right below, when `cursor` is at the end of its line.
    pub fn table_after(&self, cursor: usize) -> Option<usize> {
        let index = self.line_at(cursor);
        let at_end = self.line_ranges()[index].end == cursor;
        (at_end && self.lines.get(index + 1).is_some_and(LineKind::is_table)).then_some(index + 1)
    }
    /// Down or Right (Left in right-to-left text) at the very end of a quote that ends the
    /// draft: a text line below it, like the empty paragraph Teams keeps after a quote.
    pub fn leave_quote_at_end(&mut self, cursor: usize) -> Option<usize> {
        self.journal = Journal::default();
        let end = self.text.len();
        let last = self.lines.len() - 1;
        if cursor != end || !self.lines[last].is_quoted() {
            return None;
        }
        self.splice(end..end, "\n", &[]);
        self.lines[last + 1] = LineKind::Text;
        Some(end + 1)
    }
    /// Down on the last line of a code block that ends the draft: a text line below it.
    pub fn leave_code_block_at_end(&mut self, cursor: usize) -> Option<usize> {
        self.journal = Journal::default();
        let end = self.text.len();
        let last = self.lines.len().checked_sub(1)?;
        if cursor > end
            || !matches!(self.lines[last], LineKind::Code(_))
            || self.line_at(cursor) != last
        {
            return None;
        }
        self.splice(end..end, "\n", &[]);
        self.lines[last + 1] = LineKind::Text;
        Some(end + 1)
    }
    pub fn slice(&self, range: Range<usize>) -> Vec<DraftLine> {
        let mut lines = Vec::new();
        // The part of each line taken, to give it the marks on it.
        let mut parts: Vec<Range<usize>> = Vec::new();
        for (index, line) in self.line_ranges().into_iter().enumerate() {
            if line.end < range.start || line.start > range.end {
                continue;
            }
            let marker = marker_len(&self.lines[index], &self.text[line.clone()]);
            let content = line.start + marker..line.end;
            let whole_start = range.start <= content.start;
            let start = range.start.max(content.start);
            let end = range.end.min(content.end).max(start);
            let kind = if whole_start {
                self.lines[index].clone()
            } else {
                LineKind::Text
            };
            let number = match kind.list_ordered() {
                Some(true) if kind.is_list() => {
                    numbered_marker(&self.text[line.clone()]).map(|(_, number)| number)
                }
                _ => None,
            };
            parts.push(start..end);
            lines.push(DraftLine {
                kind,
                number,
                content: self.text[start..end].to_owned(),
                marks: Vec::new(),
            });
        }
        // The parts go forward through the text: each mark looks only at those it reaches,
        // which keeps a slice of many lines linear. Marks keep their order on each line.
        for mark in &self.marks {
            let first = parts.partition_point(|part| part.end <= mark.range.start);
            for (part, line) in parts[first..].iter().zip(&mut lines[first..]) {
                if part.start >= mark.range.end {
                    break;
                }
                let clipped = mark.range.start.max(part.start)..mark.range.end.min(part.end);
                if !clipped.is_empty() {
                    line.marks.push(Mark {
                        range: clipped.start - part.start..clipped.end - part.start,
                        kind: mark.kind.clone(),
                    });
                }
            }
        }
        lines
    }
    pub fn slice_without_objects(&self, range: Range<usize>) -> Vec<DraftLine> {
        let mut copy = Draft::from_lines(&self.slice(range));
        let marks: Vec<usize> = copy
            .text
            .match_indices(OBJECT_MARK)
            .map(|(index, _)| index)
            .collect();
        for index in marks.into_iter().rev() {
            copy.replace(index..index + OBJECT_MARK.len_utf8(), "");
        }
        copy.slice(0..usize::MAX)
    }
    /// Puts `lines` in place of `range`. Returns the offset after the inserted content.
    pub fn insert_lines(&mut self, range: Range<usize>, lines: &[DraftLine]) -> usize {
        self.journal = Journal::default();
        let fitted = fitted_lines(lines);
        let lines = fitted.as_slice();
        let index = self.line_at(range.start);
        let content = self.content_range(index);
        let start = range.start.max(content.start);
        let range = start..range.end.max(start);
        let tail_end = self.line_ranges()[self.line_at(range.end)].end;
        let line_was_empty = self.lines[index] == LineKind::Text
            && range.start == content.start
            && range.end >= tail_end;
        let separated;
        let lines = if !line_was_empty && lines.first().is_some_and(|line| line.kind.is_table()) {
            separated = [&[DraftLine::text("")][..], lines].concat();
            &separated[..]
        } else {
            lines
        };
        let joined = lines
            .iter()
            .map(|line| line.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        self.splice(range.clone(), &joined, &[]);
        let mut marks = Vec::new();
        let mut offset = range.start;
        for line in lines {
            marks.extend(line.marks.iter().filter_map(|mark| {
                let range = range_within(&line.content, &mark.range)?;
                Some(Mark {
                    range: offset + range.start..offset + range.end,
                    kind: mark.kind.clone(),
                })
            }));
            offset += line.content.len() + 1;
        }
        self.add_marks(marks);
        let length_before_markers = self.text.len();
        self.set_pasted_kinds(index, lines, line_was_empty);
        let end =
            (range.start + joined.len() + self.text.len()).saturating_sub(length_before_markers);
        self.repair(end)
    }
    /// `set_line_kind` for each inserted line, in order, but the first when it keeps its kind.
    fn set_pasted_kinds(&mut self, index: usize, lines: &[DraftLine], line_was_empty: bool) {
        let ranges = self.line_ranges();
        let mut markers = NewMarkers::default();
        let mut rest = lines.len();
        for (position, line) in lines.iter().enumerate() {
            let line_index = index + position;
            let first_and_kept = position == 0 && !line_was_empty;
            if first_and_kept || line.kind == self.lines[line_index] {
                continue;
            }
            let text = &self.text[ranges[line_index].clone()];
            if marker_len(&self.lines[line_index], text) > 0 {
                // A marker to replace, only when pasted text starts like one: the rest of the
                // lines take the general way.
                rest = position;
                break;
            }
            self.lines[line_index] = line.kind.clone();
            let expected = self.expected_marker_with(line_index, line.number, &|at| {
                markers.number(&self.text, &ranges, at)
            });
            if !expected.is_empty() {
                let start = ranges[line_index].start;
                markers.push(line_index, start..start, expected);
            }
        }
        self.splice_each(&markers.edits, 0);
        for (position, line) in lines.iter().enumerate().skip(rest) {
            let first_and_kept = position == 0 && !line_was_empty;
            if !first_and_kept && line.kind != self.lines[index + position] {
                self.set_line_kind(index + position, line.kind.clone(), line.number, 0);
            }
        }
    }
    /// `insert_lines` for a paste. A table at its end keeps a line below it for the caret and
    /// the text that followed, as a table at its start gets a line above.
    pub fn paste_lines(&mut self, range: Range<usize>, lines: &[DraftLine]) -> usize {
        let last = self.line_at(range.end);
        let line_end = self.line_ranges()[last].end;
        let line_follows =
            range.end >= line_end && self.lines.get(last + 1) == Some(&LineKind::Text);
        let mut lines = fitted_lines(lines);
        if !line_follows && lines.last().is_some_and(|line| line.kind.is_table()) {
            let mut below = DraftLine::text("");
            // The rest of the line moves below the table and stays what it was.
            if range.end < line_end {
                below.kind = self.lines[last].clone();
            }
            lines.push(below);
        }
        let cursor = self.insert_lines(range, &lines);
        match self.table_at(cursor) {
            Some(index) => self
                .line_ranges()
                .get(index + 1)
                .map_or(cursor, |next| next.start),
            None => cursor,
        }
    }
    /// Puts a paste in place of `range`. Returns the offset after it and, for each of its
    /// images, the offset where it goes with its source.
    pub fn insert_pasted(
        &mut self,
        range: Range<usize>,
        pasted: &PastedHtml,
    ) -> (usize, Vec<(usize, String)>) {
        let start = range.start;
        let mut cursor = self.paste_lines(range, &pasted.draft.slice(0..usize::MAX));
        let slots: Vec<usize> = self.text[start.min(cursor)..cursor]
            .match_indices(IMAGE_SLOT)
            .map(|(offset, _)| start + offset)
            .collect();
        let length = IMAGE_SLOT.len_utf8();
        for &slot in slots.iter().rev() {
            self.splice(slot..slot + length, "", &[]);
            if slot < cursor {
                cursor -= length;
            }
        }
        let images = slots
            .iter()
            .enumerate()
            .map(|(index, slot)| slot - index * length)
            .zip(pasted.images.iter().cloned())
            .collect();
        (cursor, images)
    }
    /// Leading and trailing blank lines and spaces dropped.
    pub fn trimmed(&self) -> Draft {
        let mut lines = self.slice(0..self.text.len());
        // An empty indented line is as empty as a plain one: Shift+Enter leaves one at either end.
        let blank = |line: &DraftLine| {
            matches!(line.kind, LineKind::Text | LineKind::Indent(_))
                && line.content.trim().is_empty()
        };
        while lines.len() > 1 && lines.first().is_some_and(blank) {
            lines.remove(0);
        }
        while lines.len() > 1 && lines.last().is_some_and(blank) {
            lines.pop();
        }
        if let Some(first) = lines.first_mut().filter(|line| line.kind == LineKind::Text) {
            first.trim_start();
        }
        if let Some(last) = lines
            .last_mut()
            .filter(|line| !matches!(line.kind, LineKind::Code(_)))
        {
            last.trim_end();
        }
        Draft::from_lines(&lines)
    }
    fn previous_list_item(&self, index: usize, depth: u8, quoted: bool) -> Option<usize> {
        for previous in (0..index).rev() {
            let kind = &self.lines[previous];
            if !kind.is_in_list() || kind.is_quoted() != quoted {
                return None;
            }
            match kind.depth().cmp(&depth) {
                std::cmp::Ordering::Equal if kind.is_list() => return Some(previous),
                std::cmp::Ordering::Equal | std::cmp::Ordering::Greater => continue,
                std::cmp::Ordering::Less => return None,
            }
        }
        None
    }
    /// `number_of` gives the number a line's text starts with.
    fn previous_number_with(
        &self,
        index: usize,
        depth: u8,
        quoted: bool,
        number_of: &dyn Fn(usize) -> Option<u32>,
    ) -> Option<u32> {
        let previous = self.previous_list_item(index, depth, quoted)?;
        if self.lines[previous].list_ordered() != Some(true) {
            return None;
        }
        number_of(previous)
    }
    fn line_number(&self, index: usize) -> Option<u32> {
        let range = self.line_ranges()[index].clone();
        numbered_marker(&self.text[range]).map(|(_, number)| number)
    }
    fn list_owner(&self, index: usize) -> Option<usize> {
        let line = &self.lines[index];
        self.previous_list_item(index, line.depth(), line.is_quoted())
    }
    fn outdent_item(&mut self, index: usize, cursor: usize) -> usize {
        let owned: Vec<usize> = (index + 1..self.lines.len())
            .filter(|&line| {
                self.lines[line].is_list_continuation() && self.list_owner(line) == Some(index)
            })
            .collect();
        let mut cursor = self.set_line_kind(index, outdent_list(&self.lines[index]), None, cursor);
        for line in owned {
            let target = outdent_list(&self.lines[line]);
            cursor = self.set_line_kind(line, target, None, cursor);
        }
        self.repair(cursor)
    }
    pub(super) fn selected_items(&self, range: &Range<usize>) -> std::ops::RangeInclusive<usize> {
        let lines = self.selected_lines(range);
        let (mut first, mut last) = (*lines.start(), *lines.end());
        if self.lines[first].is_list_continuation() {
            first = self.list_owner(first).unwrap_or(first);
        }
        if self.lines[last].is_in_list() {
            let depth = self.lines[last].depth();
            let quoted = self.lines[last].is_quoted();
            while self.lines.get(last + 1).is_some_and(|next| {
                next.is_list_continuation() && next.is_quoted() == quoted && next.depth() >= depth
            }) {
                last += 1;
            }
        }
        first..=last
    }
    pub(super) fn expected_marker(&self, index: usize, own_number: Option<u32>) -> String {
        self.expected_marker_with(index, own_number, &|line| self.line_number(line))
    }
    /// `expected_marker` with `number_of` giving the number a line's text starts with.
    fn expected_marker_with(
        &self,
        index: usize,
        own_number: Option<u32>,
        number_of: &dyn Fn(usize) -> Option<u32>,
    ) -> String {
        let kind = &self.lines[index];
        let number = match kind {
            LineKind::Numbered(depth)
            | LineKind::QuotedList {
                ordered: true,
                depth,
            } => match self.previous_number_with(index, *depth, kind.is_quoted(), number_of) {
                Some(previous) => previous + 1,
                None => own_number.or_else(|| number_of(index)).unwrap_or(1),
            },
            LineKind::Code(_) if self.first_of_block(index) => {
                return CODE_HEADER_MARK.to_string();
            }
            _ => 1,
        };
        marker_text(kind, number)
    }
    pub(super) fn first_of_block(&self, index: usize) -> bool {
        index == 0 || self.lines[index - 1] != self.lines[index]
    }
    /// Only the first line of a code block holds the header mark.
    pub(super) fn repair_code_headers(&mut self, mut cursor: usize) -> usize {
        // Rebuilt only after a splice: once per line would make a paste of many lines quadratic.
        let mut ranges = self.line_ranges();
        let stray: Vec<usize> = self
            .text
            .match_indices(CODE_HEADER_MARK)
            .map(|(at, _)| at)
            .filter(|at| {
                let index = ranges.partition_point(|line| line.end < *at);
                !matches!(self.lines[index], LineKind::Code(_))
                    || !self.first_of_block(index)
                    || ranges[index].start != *at
            })
            .collect();
        if !stray.is_empty() {
            for at in stray.into_iter().rev() {
                let mark = at..at + CODE_HEADER_MARK.len_utf8();
                self.splice(mark.clone(), "", &[]);
                if cursor > at {
                    cursor -= (cursor - at).min(mark.len());
                }
            }
            ranges = self.line_ranges();
        }
        for index in 0..self.lines.len() {
            if matches!(self.lines[index], LineKind::Code(_)) {
                let line = ranges[index].clone();
                let length = marker_len(&self.lines[index], &self.text[line.clone()]);
                let marker = line.start..line.start + length;
                let expected = self.expected_marker_with(index, None, &|at| {
                    numbered_marker(&self.text[ranges[at].clone()]).map(|(_, number)| number)
                });
                if self.text[marker.clone()] != expected {
                    cursor = self.replace_marker(marker, &expected, cursor);
                    ranges = self.line_ranges();
                }
            }
        }
        cursor
    }
    pub(super) fn set_line_kind(
        &mut self,
        index: usize,
        kind: LineKind,
        number: Option<u32>,
        cursor: usize,
    ) -> usize {
        let marker = self.marker_range(index);
        self.lines[index] = kind;
        let expected = self.expected_marker(index, number);
        self.replace_marker(marker, &expected, cursor)
    }
    /// `set_line_kind` for each line in turn, in order, with no number of its own.
    fn set_line_kinds(&mut self, kinds: impl IntoIterator<Item = (usize, LineKind)>) {
        let ranges = self.line_ranges();
        let mut markers = NewMarkers::default();
        for (index, kind) in kinds {
            let line = ranges[index].clone();
            let length = marker_len(&self.lines[index], &self.text[line.clone()]);
            let nested = kind.is_in_list() && kind.depth() > self.lines[index].depth();
            self.lines[index] = kind;
            // Only an ordered item's number counts, and its new marker always holds one. An item
            // that moves in starts a list of its own, without the number of the outer one.
            let expected = self.expected_marker_with(index, None, &|at| {
                (at != index || !nested)
                    .then(|| markers.number(&self.text, &ranges, at))
                    .flatten()
            });
            markers.push(index, line.start..line.start + length, expected);
        }
        self.splice_each(&markers.edits, 0);
    }
    pub(super) fn replace_marker(
        &mut self,
        marker: Range<usize>,
        expected: &str,
        cursor: usize,
    ) -> usize {
        if self.text[marker.clone()] == *expected {
            return cursor;
        }
        self.splice(marker.clone(), expected, &[]);
        if cursor >= marker.end {
            cursor + expected.len() - marker.len()
        } else if cursor > marker.start {
            marker.start + expected.len()
        } else {
            cursor
        }
    }
    /// A table or rule line holds its mark alone: text typed next to it moves to its own
    /// line, a mark without its line kind is dropped and a line without its mark becomes text.
    pub(super) fn repair_objects(&mut self, mut cursor: usize) -> usize {
        let mut index = 0;
        // Rebuilt only after a splice: once per line would make a paste of many lines quadratic.
        let mut ranges = self.line_ranges();
        while index < self.lines.len() {
            let line = ranges[index].clone();
            let kind = self.lines[index].clone();
            let expected = kind.object_mark();
            let stray = self.text[line.clone()]
                .char_indices()
                .find(|(_, character)| {
                    [TABLE_MARK, RULE_MARK].contains(character) && Some(*character) != expected
                });
            if let Some((at, character)) = stray {
                let mark = line.start + at..line.start + at + character.len_utf8();
                self.splice(mark.clone(), "", &[]);
                cursor = map_offset(&[(mark, String::new())], cursor);
                ranges = self.line_ranges();
                continue;
            }
            let Some(object_mark) = expected else {
                index += 1;
                continue;
            };
            let mark_length = object_mark.len_utf8();
            match self.text[line.clone()].find(object_mark) {
                None => self.lines[index] = LineKind::Text,
                Some(at) if at > 0 => {
                    let split = line.start + at;
                    self.splice(split..split, "\n", &[]);
                    self.lines[index] = LineKind::Text;
                    self.lines[index + 1] = kind;
                    cursor += usize::from(cursor > split);
                    ranges = self.line_ranges();
                }
                Some(_) if line.len() > mark_length => {
                    let split = line.start + mark_length;
                    self.splice(split..split, "\n", &[]);
                    cursor += usize::from(cursor > split);
                    ranges = self.line_ranges();
                }
                Some(_) => {}
            }
            index += 1;
        }
        cursor
    }
    pub(super) fn repair(&mut self, cursor: usize) -> usize {
        let mut cursor = self.repair_objects(cursor);
        cursor = self.repair_code_headers(cursor);
        let ranges = self.line_ranges();
        let mut renumbered = NewMarkers::default();
        for index in 0..self.lines.len() {
            let kind = self.lines[index].clone();
            if kind.is_list_continuation() {
                self.lines[index] = self
                    .list_owner(index)
                    .and_then(|owner| self.lines[owner].as_continuation())
                    .unwrap_or_else(|| kind.exit_list());
                continue;
            }
            if !kind.is_list() {
                continue;
            }
            let line = ranges[index].clone();
            let expected = self.expected_marker_with(index, None, &|at| {
                renumbered.number(&self.text, &ranges, at)
            });
            let current = &self.text[line.clone()];
            if current.starts_with(&expected) {
                continue;
            }
            match numbered_marker(current) {
                Some((length, _)) if kind.list_ordered() == Some(true) => {
                    renumbered.push(index, line.start..line.start + length, expected);
                }
                _ => self.lines[index] = kind.exit_list(),
            }
        }
        self.splice_each(&renumbered.edits, cursor)
    }
}

fn indent_list(kind: &LineKind) -> LineKind {
    kind.with_depth((kind.depth() + 1).min(MAX_DEPTH))
}

fn outdent_list(kind: &LineKind) -> LineKind {
    match kind.depth() {
        0 => kind.exit_list(),
        depth => kind.with_depth(depth - 1),
    }
}

/// Tables from outside the draft (clipboard metadata, a stored message) with equal rows and
/// fitting cell formats, or as text lines when filling them would make them too large. Text
/// around the table marker stays on lines of its own. Fitting twice gives the same lines.
fn fitted_lines(lines: &[DraftLine]) -> Vec<DraftLine> {
    let mut fitted = Vec::with_capacity(lines.len());
    for line in lines {
        let LineKind::Table(table) = &line.kind else {
            fitted.push(line.clone());
            continue;
        };
        // Without its marker the line holds no table, as when a copied selection ends where the
        // table starts: it stays a text line, as repair would make it.
        let Some(start) = line.content.find(TABLE_MARK) else {
            fitted.push(DraftLine {
                kind: LineKind::Text,
                ..line.clone()
            });
            continue;
        };
        let before = 0..start;
        let after = start + TABLE_MARK.len_utf8()..line.content.len();
        fitted.extend(text_part(line, before));
        let (rows, header_rows) = table.fitted_rows();
        fitted.extend(table_lines(rows, header_rows, table.merged()));
        fitted.extend(text_part(line, after));
    }
    fitted
}

/// A text line with the part of `line` in `range` and the formats on it, or `None` when that
/// part is empty.
fn text_part(line: &DraftLine, range: Range<usize>) -> Option<DraftLine> {
    let content = line.content.get(range.clone())?;
    if content.is_empty() {
        return None;
    }
    let mut part = DraftLine::text(content);
    part.marks = line
        .marks
        .iter()
        .filter_map(|mark| {
            let start = mark.range.start.max(range.start) - range.start;
            let end = mark.range.end.min(range.end).saturating_sub(range.start);
            Some(Mark {
                range: range_within(content, &(start..end))?,
                kind: mark.kind.clone(),
            })
        })
        .collect();
    Some(part)
}

/// One table line, or, when filling its short rows would make it too large
/// (`Table::fills_within_budget`), one text line per row with the cells separated by tabs, as
/// the table's plain text has them. Every cell's text stays; the formats of such a table do not,
/// as one line with a format per cell would make every later edit of that line slow.
fn table_lines(
    rows: Vec<Vec<(String, Vec<Mark>)>>,
    header_rows: usize,
    merged: &[MergedCell],
) -> Vec<DraftLine> {
    if Table::fills_within_budget(&rows) {
        return vec![table_line(
            Table::from_rich_rows(rows)
                .with_header_rows(header_rows)
                .with_merged(merged),
        )];
    }
    rows.into_iter()
        .filter(|row| !row.is_empty())
        .map(|row| {
            let cells: Vec<String> = row
                .into_iter()
                .map(|(text, marks)| {
                    // One line first and object marks as rule marks, which `plain_text` keeps
                    // (both the same length, so the marks keep their offsets). Then custom
                    // emoji become their `:name:` as in the table's plain text. Any marker or
                    // newline left, also one from an emoji name, becomes a space.
                    let text = text
                        .replace('\n', " ")
                        .replace(OBJECT_MARK, &RULE_MARK.to_string());
                    let text = if text.contains(CUSTOM_EMOJI_MARK) {
                        Draft::inline(&text, &marks).plain_text()
                    } else {
                        text
                    };
                    text.replace(
                        [
                            '\n',
                            TABLE_MARK,
                            RULE_MARK,
                            CODE_HEADER_MARK,
                            OBJECT_MARK,
                            IMAGE_SLOT,
                            CUSTOM_EMOJI_MARK,
                        ],
                        " ",
                    )
                })
                .collect();
            DraftLine::text(&cells.join("\t"))
        })
        .collect()
}
