use super::inline_line::InputLine;
use super::scaled_text::{scale_pieces, scaled_row};
use gpui::Half;
use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, Font, Pixels, Point, ShapedLine, Size, TextAlign, TextRun, Window, point, px, size,
};
use ropey::Rope;
use smallvec::SmallVec;
use sum_tree::{Bias, Dimensions, SumTree};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::input::{
    Point as TreeSitterPoint, RopeExt,
    decorations::FontOverride,
    layout::{LastLayout, WhitespaceIndicators},
};

/// Controls how soft-wrapped continuation lines are indented.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WrappingIndent {
    /// Continuation lines start flush-left at the full editor width.
    None,
    /// Continuation lines keep the same indentation as the first line.
    #[default]
    Same,
}

/// Choose Unicode line-break opportunities using the same shaped widths as
/// painting. Oversized words fall back to complete graphemes, never UTF-8 bytes.
/// `hanging_indent` is a byte offset continuation rows align under; it wins over `wrapping_indent`.
/// `atomic` ranges (inline tokens) are never split. `forced` offsets (sorted) always end a row.
fn measured_wrap_boundaries(
    text: &str,
    width: Pixels,
    wrapping_indent: WrappingIndent,
    hanging_indent: Option<usize>,
    atomic: &[Range<usize>],
    forced: &[usize],
    mut measure: impl FnMut(Range<usize>) -> Pixels,
) -> Vec<gpui::Boundary> {
    let mut indent = match hanging_indent {
        Some(hanging_indent) => hanging_indent,
        None if wrapping_indent == WrappingIndent::Same => text
            .chars()
            .take_while(|&c| c == ' ')
            .count()
            .min(gpui::LineWrapper::MAX_INDENT as usize),
        None => 0,
    };
    let mut indent_width = measure(0..indent);
    if hanging_indent.is_some() && indent_width >= width {
        indent = 0;
        indent_width = px(0.);
    }
    let ends: Vec<usize> = text
        .grapheme_indices(true)
        .map(|(ix, grapheme)| ix + grapheme.len())
        .filter(|&ix| {
            !atomic
                .iter()
                .any(|range| range.start < ix && ix < range.end)
        })
        .collect();
    let opportunities: Vec<usize> = unicode_linebreak::linebreaks(text)
        .map(|(ix, _)| ix)
        .filter(|ix| ends.binary_search(ix).is_ok())
        .collect();
    let mut result = Vec::new();
    let mut first = 0;
    let mut start = 0;
    while first < ends.len() {
        let available = if start == 0 {
            width
        } else {
            width - indent_width
        };
        let forced_end = forced
            .get(forced.partition_point(|&ix| ix <= start))
            .copied();
        let row_ends = forced_end.map_or(ends.len(), |forced_end| {
            ends.partition_point(|&ix| ix <= forced_end)
        });
        // Find the fitting prefix locally. Exponential probing avoids shaping
        // the entire remaining logical line for every visual row of a long paste.
        let remaining = row_ends - first;
        let mut low = 0;
        let mut high = 1;
        while measure(start..ends[first + high - 1]) <= available {
            low = high;
            if high == remaining {
                break;
            }
            high = (high * 2).min(remaining);
        }
        while low + 1 < high {
            let mid = (low + high) / 2;
            if measure(start..ends[first + mid - 1]) <= available {
                low = mid;
            } else {
                high = mid;
            }
        }
        // An indivisible grapheme wider than the viewport still consumes a row.
        let fitting_end = ends[first + low.max(1) - 1];
        if fitting_end == text.len() {
            break;
        }
        let candidate = opportunities.partition_point(|&ix| ix <= fitting_end);
        let end = if Some(fitting_end) == forced_end {
            fitting_end
        } else {
            candidate
                .checked_sub(1)
                .map(|ix| opportunities[ix])
                .filter(|&ix| ix > start && (start != 0 || ix > indent))
                .unwrap_or(fitting_end)
        };
        result.push(gpui::Boundary {
            ix: end,
            next_indent: text[..indent].chars().count() as u32,
        });
        first = ends.partition_point(|&ix| ix <= end);
        start = end;
    }
    result
}

/// Split `run`, covering the document bytes `range`, where `font_overrides` change its font.
pub(crate) fn split_run_by_font_overrides(
    run: TextRun,
    range: Range<usize>,
    font_overrides: &[(Range<usize>, FontOverride)],
) -> SmallVec<[TextRun; 1]> {
    let first = font_overrides.partition_point(|(span, _)| span.end <= range.start);
    let mut runs = SmallVec::new();
    let mut offset = range.start;
    for (span, font_override) in &font_overrides[first..] {
        if span.start >= range.end {
            break;
        }
        let start = span.start.max(range.start);
        let end = span.end.min(range.end);
        if offset < start {
            runs.push(TextRun {
                len: start - offset,
                ..run.clone()
            });
        }
        let mut font = run.font.clone();
        font_override.apply(&mut font);
        runs.push(TextRun {
            len: end - start,
            font,
            ..run.clone()
        });
        offset = end;
    }
    if offset < range.end || runs.is_empty() {
        runs.push(TextRun {
            len: range.end - offset,
            ..run
        });
    }
    runs
}

/// `span` after replacing `edit` with `new_len` bytes, or `None` when the edit touches its inside.
fn shift_span(span: &Range<usize>, edit: &Range<usize>, new_len: usize) -> Option<Range<usize>> {
    if span.start < edit.end && edit.start < span.end {
        return None;
    }
    if span.start < edit.end {
        return Some(span.clone());
    }
    let shift = new_len as isize - edit.len() as isize;
    Some(span.start.checked_add_signed(shift)?..span.end.checked_add_signed(shift)?)
}

/// Byte offset within the line at `line_start` that its continuation rows hang under.
fn hanging_indent_at(
    hanging_indents: &[Range<usize>],
    line_start: usize,
    line_len: usize,
) -> Option<usize> {
    let first = hanging_indents.partition_point(|marker| marker.start < line_start);
    let marker = hanging_indents.get(first)?;
    (marker.start <= line_start + line_len)
        .then(|| marker.end.min(line_start + line_len) - line_start)
}

/// The indent of every row of the line starting at `line_start`.
fn line_indent_at(line_indents: &[(usize, Pixels)], line_start: usize) -> Pixels {
    line_indents
        .binary_search_by_key(&line_start, |(start, _)| *start)
        .map_or(px(0.), |found| line_indents[found].1)
}

/// An inline token's measured size. `height` is `Some` for a block token: the full height of its own row.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InlineMetric {
    pub(crate) range: Range<usize>,
    pub(crate) width: Pixels,
    pub(crate) height: Option<Pixels>,
    /// A header token: what follows it on its line starts a row, even when nothing does.
    pub(crate) opens_row: bool,
}

fn block_rows_of(
    metrics: &[InlineMetric],
    line_start: usize,
    line_len: usize,
    rows: &[Range<usize>],
) -> Vec<(usize, Pixels)> {
    let first = metrics.partition_point(|metric| metric.range.end <= line_start);
    metrics[first..]
        .iter()
        .take_while(|metric| metric.range.start < line_start + line_len)
        .filter_map(|metric| {
            let height = metric.height?;
            let range = metric.range.start.checked_sub(line_start)?
                ..metric.range.end.checked_sub(line_start)?;
            let row = rows
                .binary_search_by_key(&range.start, |row| row.start)
                .ok()?;
            (rows[row].end == range.end).then_some((row, height))
        })
        .collect()
}

/// Ranges whose entry differs between two sorted span lists.
fn changed_ranges<T: PartialEq>(
    old: &[(Range<usize>, T)],
    new: &[(Range<usize>, T)],
) -> Vec<Range<usize>> {
    let mut affected = Vec::new();
    let (mut old, mut new) = (old.iter().peekable(), new.iter().peekable());
    while old.peek().is_some() || new.peek().is_some() {
        match (old.peek(), new.peek()) {
            (Some(a), Some(b)) if a == b => {
                old.next();
                new.next();
            }
            (Some(a), Some(b)) if a.0.start <= b.0.start => {
                affected.push(a.0.clone());
                old.next();
            }
            (Some(_), Some(b)) | (None, Some(b)) => {
                affected.push(b.0.clone());
                new.next();
            }
            (Some(a), None) => {
                affected.push(a.0.clone());
                old.next();
            }
            (None, None) => break,
        }
    }
    affected
}

/// A line with soft wrapped lines info.
#[derive(Debug, Clone)]
pub(crate) struct LineItem {
    /// The byte length of the line, without the end `\n`.
    len: usize,
    /// Number of leading characters of the line reserved as indentation for continuation wrapped
    /// lines, when [`WrappingIndent::Same`] is used.
    ///
    /// Zero when [`WrappingIndent::None`] is used or the line is not wrapped.
    pub(crate) indent: u32,
    /// The soft wrapped lines relative byte range (0..len) of this line (Include first line).
    ///
    /// Not contains the line end `\n`.
    pub(crate) wrapped_lines: SmallVec<[Range<usize>; 1]>,
    pub(crate) blocks: Vec<(usize, Pixels)>,
    pub(crate) scaled_extra: Pixels,
}

impl LineItem {
    /// Get the bytes length of this line.
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Get number of soft wrapped lines of this line (include the first line).
    #[inline]
    pub(crate) fn lines_len(&self) -> usize {
        self.wrapped_lines.len()
    }
}

/// Summary of a subtree of [`LineItem`]s, maintained incrementally by the [`SumTree`].
#[derive(Debug, Clone)]
pub(crate) struct LineSummary {
    /// Number of buffer lines.
    buffer_rows: usize,
    /// Number of wrap rows (sum of each line's `lines_len()`).
    wrap_rows: usize,
    /// Sum of byte lengths of the buffer lines (without the trailing `\n`).
    bytes: usize,
    /// Byte length of the longest line in this subtree.
    max_line_len: usize,
    /// Buffer row (relative to this subtree) of the first line achieving `max_line_len`.
    longest_row: usize,
    block_rows: usize,
    block_height: Pixels,
    scaled_extra: Pixels,
}

impl sum_tree::Summary for LineSummary {
    type Context<'a> = &'a ();

    fn zero(_: &()) -> Self {
        LineSummary {
            buffer_rows: 0,
            wrap_rows: 0,
            bytes: 0,
            max_line_len: 0,
            longest_row: 0,
            block_rows: 0,
            block_height: px(0.),
            scaled_extra: px(0.),
        }
    }

    fn add_summary(&mut self, other: &Self, _: &()) {
        // Keep the leftmost row that achieves a strictly greater length
        if other.max_line_len > self.max_line_len {
            self.longest_row = self.buffer_rows + other.longest_row;
            self.max_line_len = other.max_line_len;
        }
        self.buffer_rows += other.buffer_rows;
        self.wrap_rows += other.wrap_rows;
        self.bytes += other.bytes;
        self.block_rows += other.block_rows;
        self.block_height += other.block_height;
        self.scaled_extra += other.scaled_extra;
    }
}

impl sum_tree::Item for LineItem {
    type Summary = LineSummary;

    fn summary(&self, _: &()) -> LineSummary {
        LineSummary {
            buffer_rows: 1,
            wrap_rows: self.lines_len(),
            bytes: self.len(),
            max_line_len: self.len(),
            longest_row: 0,
            block_rows: self.blocks.len(),
            block_height: self
                .blocks
                .iter()
                .fold(px(0.), |height, (_, block_height)| height + *block_height),
            scaled_extra: self.scaled_extra,
        }
    }
}

/// Cursor dimension counting buffer rows.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct BufferRows(pub usize);

impl<'a> sum_tree::Dimension<'a, LineSummary> for BufferRows {
    fn zero(_: &()) -> Self {
        BufferRows(0)
    }

    fn add_summary(&mut self, summary: &'a LineSummary, _: &()) {
        self.0 += summary.buffer_rows;
    }
}

/// Cursor dimension counting wrap rows.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct WrapRows(pub usize);

impl<'a> sum_tree::Dimension<'a, LineSummary> for WrapRows {
    fn zero(_: &()) -> Self {
        WrapRows(0)
    }

    fn add_summary(&mut self, summary: &'a LineSummary, _: &()) {
        self.0 += summary.wrap_rows;
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct BlockExtent {
    rows: usize,
    height: Pixels,
}

impl BlockExtent {
    fn extra(&self, line_height: Pixels) -> Pixels {
        self.height - line_height * self.rows as f32
    }
}

impl<'a> sum_tree::Dimension<'a, LineSummary> for BlockExtent {
    fn zero(_: &()) -> Self {
        BlockExtent::default()
    }

    fn add_summary(&mut self, summary: &'a LineSummary, _: &()) {
        self.rows += summary.block_rows;
        self.height += summary.block_height;
    }
}

/// Used to prepare the text with soft wrap to be get lines to displayed in the Editor.
///
/// After use lines to calculate the scroll size of the Editor.
pub(crate) struct TextWrapper {
    text: Rope,
    font: Font,
    font_size: Pixels,
    line_height: Pixels,
    /// If is none, it means the text is not wrapped
    wrap_width: Option<Pixels>,
    wrapping_indent: WrappingIndent,
    /// The lines by split \n
    pub(crate) lines: SumTree<LineItem>,

    inline_metrics: Rc<[InlineMetric]>,
    /// Sorted, non-overlapping document byte ranges measured in another font.
    font_overrides: Rc<[(Range<usize>, FontOverride)]>,
    /// Sorted list marker ranges, at most one per line; continuation rows start under their end.
    hanging_indents: Rc<[Range<usize>]>,
    /// Sorted `(line start, indent)`: every row of that line starts `indent` further right.
    line_indents: Rc<[(usize, Pixels)]>,
    _initialized: bool,
}

#[allow(unused)]
impl TextWrapper {
    pub(crate) fn new(font: Font, font_size: Pixels, wrap_width: Option<Pixels>) -> Self {
        Self {
            text: Rope::new(),
            font,
            font_size,
            line_height: px(0.),
            wrap_width,
            wrapping_indent: WrappingIndent::default(),
            lines: SumTree::new(&()),
            inline_metrics: Rc::from([]),
            font_overrides: Rc::from([]),
            hanging_indents: Rc::from([]),
            line_indents: Rc::from([]),
            _initialized: false,
        }
    }

    #[inline]
    pub(crate) fn set_default_text(&mut self, text: &Rope) {
        self.text = text.clone();
    }

    /// Get reference to the rope text.
    #[inline]
    pub(crate) fn text(&self) -> &Rope {
        &self.text
    }

    /// Get the total number of lines including wrapped lines.
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.lines.summary().wrap_rows
    }

    /// Get the total number of buffer lines.
    #[inline]
    pub(crate) fn lines_count(&self) -> usize {
        self.lines.summary().buffer_rows
    }

    /// Get the 0-based row index of the longest line (by byte length).
    #[inline]
    pub(crate) fn longest_row(&self) -> usize {
        self.lines.summary().longest_row
    }

    /// Get the line item by buffer row index.
    #[inline]
    pub(crate) fn line(&self, row: usize) -> Option<&LineItem> {
        let mut cursor = self.lines.cursor::<BufferRows>(&());
        cursor.seek(&BufferRows(row), Bias::Right);
        cursor.item()
    }

    /// Iterate buffer lines in order.
    #[inline]
    pub(crate) fn iter_lines(&self) -> impl Iterator<Item = &LineItem> {
        self.lines.iter()
    }

    /// First wrap row of buffer line `row`. Returns the total wrap row count if `row` is
    /// out of range.
    pub(crate) fn buffer_line_to_first_wrap_row(&self, row: usize) -> usize {
        let mut cursor = self.lines.cursor::<Dimensions<BufferRows, WrapRows>>(&());
        cursor.seek(&BufferRows(row), Bias::Right);
        cursor.start().1.0
    }

    /// Wrap row range of buffer line `row`.
    pub(crate) fn buffer_line_to_wrap_row_range(&self, row: usize) -> Range<usize> {
        let mut cursor = self.lines.cursor::<Dimensions<BufferRows, WrapRows>>(&());
        cursor.seek(&BufferRows(row), Bias::Right);
        let start = cursor.start().1.0;
        let len = cursor.item().map(|l| l.lines_len()).unwrap_or(0);
        start..start + len
    }

    /// Buffer line containing wrap row `wrap_row`, clamped to the last line.
    pub(crate) fn wrap_row_to_buffer_line(&self, wrap_row: usize) -> usize {
        let mut cursor = self.lines.cursor::<Dimensions<WrapRows, BufferRows>>(&());
        cursor.seek(&WrapRows(wrap_row), Bias::Right);
        match cursor.item() {
            Some(_) => cursor.start().1.0,
            None => self.lines_count().saturating_sub(1),
        }
    }

    fn row_span(&self, wrap_row: usize, line_height: Pixels) -> (Pixels, Pixels) {
        let mut cursor = self.lines.cursor::<Dimensions<WrapRows, BlockExtent>>(&());
        cursor.seek(&WrapRows(wrap_row), Bias::Right);
        let first_row = cursor.start().0.0;
        let mut extra = cursor.start().1.extra(line_height);
        let mut height = line_height;
        if let Some(line) = cursor.item() {
            for (local_row, block_height) in &line.blocks {
                match (first_row + local_row).cmp(&wrap_row) {
                    std::cmp::Ordering::Less => extra += *block_height - line_height,
                    std::cmp::Ordering::Equal => height = *block_height,
                    std::cmp::Ordering::Greater => {}
                }
            }
        }
        (line_height * wrap_row as f32 + extra, height)
    }

    pub(crate) fn row_top(&self, wrap_row: usize, line_height: Pixels) -> Pixels {
        self.row_span(wrap_row, line_height).0
    }

    pub(crate) fn row_height(&self, wrap_row: usize, line_height: Pixels) -> Pixels {
        self.row_span(wrap_row, line_height).1
    }

    pub(crate) fn row_at_y(&self, y: Pixels, line_height: Pixels) -> usize {
        let rows = self.len();
        if self.lines.summary().block_rows == 0 {
            return ((y / line_height).floor().max(0.) as usize).min(rows.saturating_sub(1));
        }
        let (mut low, mut high) = (0, rows.max(1));
        while low + 1 < high {
            let mid = (low + high) / 2;
            if self.row_top(mid, line_height) <= y {
                low = mid;
            } else {
                high = mid;
            }
        }
        low
    }

    pub(crate) fn scaled_extra(&self) -> Pixels {
        self.lines.summary().scaled_extra
    }

    pub(crate) fn content_height(&self, line_height: Pixels) -> Pixels {
        let summary = self.lines.summary();
        line_height * summary.wrap_rows as f32
            + (summary.block_height - line_height * summary.block_rows as f32)
    }

    pub(crate) fn set_wrap_width(&mut self, wrap_width: Option<Pixels>, cx: &mut App) {
        if wrap_width == self.wrap_width {
            return;
        }

        self.wrap_width = wrap_width;
        self.update_all(&self.text.clone(), cx);
    }

    pub(crate) fn set_wrapping_indent(&mut self, wrapping_indent: WrappingIndent, cx: &mut App) {
        if wrapping_indent == self.wrapping_indent {
            return;
        }

        self.wrapping_indent = wrapping_indent;
        self.update_all(&self.text.clone(), cx);
    }

    pub(crate) fn set_font(&mut self, font: Font, font_size: Pixels, cx: &mut App) {
        if self.font.eq(&font) && self.font_size == font_size {
            return;
        }

        self.font = font;
        self.font_size = font_size;
        self.update_all(&self.text.clone(), cx);
    }

    pub(crate) fn set_line_height(&mut self, line_height: Pixels, cx: &mut App) {
        if self.line_height == line_height {
            return;
        }
        self.line_height = line_height;
        let affected: Vec<Range<usize>> = self
            .font_overrides
            .iter()
            .filter(|(_, font_override)| {
                font_override.scale.is_some() || font_override.raise.is_some()
            })
            .map(|(span, _)| span.clone())
            .collect();
        self.rewrap_rows_of(&affected, cx);
    }

    pub(crate) fn prepare_if_need(&mut self, text: &Rope, cx: &mut App) -> bool {
        if self._initialized {
            return false;
        }
        self._initialized = true;
        self.update_all(text, cx);
        true
    }

    /// Update the text wrapper and recalculate the wrapped lines.
    ///
    /// If the `text` is the same as the current text, do nothing.
    ///
    /// - `changed_text`: The text [`Rope`] that has changed.
    /// - `range`: The `selected_range` before change.
    /// - `new_text`: The inserted text.
    /// - `force`: Whether to force the update, if false, the update will be skipped if the text is the same.
    /// - `cx`: The application context.
    pub(crate) fn update(
        &mut self,
        changed_text: &Rope,
        range: &Range<usize>,
        new_text: &Rope,
        cx: &mut App,
    ) {
        let metrics = self.inline_metrics.clone();
        let font_overrides = self.font_overrides.clone();
        let hanging_indents = self.hanging_indents.clone();
        let line_indents = self.line_indents.clone();
        let text_system = gpui::WindowTextSystem::new(cx.text_system().clone());
        let font = self.font.clone();
        let font_size = self.font_size;
        let line_height = self.line_height;
        let wrapping_indent = self.wrapping_indent;
        let has_scaled = font_overrides.iter().any(|(_, font_override)| {
            font_override.scale.is_some() || font_override.raise.is_some()
        });
        self._update(
            changed_text,
            range,
            new_text,
            &mut |line_str, wrap_width, line_start| {
                let mut tokens = Vec::new();
                let first = metrics.partition_point(|metric| metric.range.end <= line_start);
                for metric in &metrics[first..] {
                    let range = &metric.range;
                    if range.start >= line_start + line_str.len() {
                        break;
                    }
                    if range.start < line_start || range.end > line_start + line_str.len() {
                        continue;
                    }
                    let range = range.start - line_start..range.end - line_start;
                    if !line_str.is_char_boundary(range.start)
                        || !line_str.is_char_boundary(range.end)
                    {
                        continue;
                    }
                    tokens.push(InlineMetric {
                        range,
                        ..metric.clone()
                    });
                }
                let shape = |range: Range<usize>| {
                    if range.is_empty() {
                        return px(0.);
                    }
                    let measure = |range: Range<usize>, font_size: Pixels| {
                        let runs = split_run_by_font_overrides(
                            TextRun {
                                len: range.len(),
                                font: font.clone(),
                                color: gpui::black(),
                                background_color: None,
                                underline: None,
                                strikethrough: None,
                            },
                            line_start + range.start..line_start + range.end,
                            &font_overrides,
                        );
                        text_system
                            .layout_line(&line_str[range], font_size, &runs, None)
                            .width
                    };
                    let pieces = has_scaled
                        .then(|| {
                            scale_pieces(
                                line_start + range.start..line_start + range.end,
                                &font_overrides,
                            )
                        })
                        .flatten();
                    match pieces {
                        None => measure(range, font_size),
                        Some(pieces) => pieces
                            .iter()
                            .map(|piece| {
                                measure(
                                    piece.range.start - line_start..piece.range.end - line_start,
                                    font_size * piece.scale,
                                )
                            })
                            .fold(px(0.), |width, piece_width| width + piece_width),
                    }
                };
                let token_ranges: Vec<_> = tokens.iter().map(|token| token.range.clone()).collect();
                let mut forced: Vec<usize> = tokens
                    .iter()
                    .filter(|token| token.height.is_some())
                    .flat_map(|token| [token.range.start, token.range.end])
                    .collect();
                forced.dedup();
                let wrap_width =
                    (wrap_width - line_indent_at(&line_indents, line_start)).max(px(1.));
                let line_indented = line_indent_at(&line_indents, line_start) > px(0.);
                let header_ends_line = tokens
                    .iter()
                    .any(|token| token.opens_row && token.range.end == line_str.len());
                let mut boundaries = measured_wrap_boundaries(
                    line_str,
                    wrap_width,
                    wrapping_indent,
                    hanging_indent_at(&hanging_indents, line_start, line_str.len())
                        .or(line_indented.then_some(0)),
                    &token_ranges,
                    &forced,
                    |range| {
                        let mut width = px(0.);
                        let mut offset = range.start;
                        for token in &tokens {
                            if token.range.start >= offset && token.range.end <= range.end {
                                width += shape(offset..token.range.start) + token.width;
                                offset = token.range.end;
                            }
                        }
                        width + shape(offset..range.end)
                    },
                );
                if header_ends_line
                    && boundaries
                        .last()
                        .is_none_or(|last| last.ix < line_str.len())
                {
                    boundaries.push(gpui::Boundary {
                        ix: line_str.len(),
                        next_indent: 0,
                    });
                }
                boundaries
            },
            &mut |line_start, rows| {
                if !has_scaled {
                    return Vec::new();
                }
                rows.iter()
                    .enumerate()
                    .filter_map(|(row, range)| {
                        let scaled = scaled_row(
                            &text_system,
                            &font,
                            font_size,
                            line_height,
                            line_start + range.start..line_start + range.end,
                            &font_overrides,
                        )?;
                        Some((row, scaled.row_box.custom_height(line_height)?))
                    })
                    .collect()
            },
        );
    }

    pub(crate) fn adjust_font_overrides(&mut self, range: &Range<usize>, new_len: usize) {
        if self.font_overrides.is_empty() {
            return;
        }
        // Spans must stay disjoint, or runs outgrow the text and layout panics.
        let mut covered = 0;
        self.font_overrides = self
            .font_overrides
            .iter()
            .filter_map(|(span, font_override)| {
                let mut span =
                    crate::input::decorations::adjust_range_for_edit(span, range, new_len);
                span.start = span.start.max(covered);
                if span.is_empty() {
                    return None;
                }
                covered = span.end;
                Some((span, font_override.clone()))
            })
            .collect();
    }

    pub(crate) fn set_font_overrides(
        &mut self,
        font_overrides: Rc<[(Range<usize>, FontOverride)]>,
        cx: &mut App,
    ) {
        if self.font_overrides == font_overrides {
            return;
        }
        let affected = changed_ranges(&self.font_overrides, &font_overrides);
        self.font_overrides = font_overrides;
        self.rewrap_rows_of(&affected, cx);
    }

    pub(crate) fn adjust_inline_metrics(&mut self, range: &Range<usize>, new_len: usize) {
        if self.inline_metrics.is_empty() {
            return;
        }
        self.inline_metrics = self
            .inline_metrics
            .iter()
            .filter_map(|metric| {
                Some(InlineMetric {
                    range: shift_span(&metric.range, range, new_len)?,
                    ..metric.clone()
                })
            })
            .collect();
    }

    pub(crate) fn adjust_hanging_indents(&mut self, range: &Range<usize>, new_len: usize) {
        if self.hanging_indents.is_empty() {
            return;
        }
        self.hanging_indents = self
            .hanging_indents
            .iter()
            .filter_map(|marker| shift_span(marker, range, new_len))
            .collect();
    }

    pub(crate) fn set_hanging_indents(
        &mut self,
        hanging_indents: Rc<[Range<usize>]>,
        cx: &mut App,
    ) {
        if self.hanging_indents == hanging_indents {
            return;
        }
        let as_spans = |markers: &[Range<usize>]| -> Vec<(Range<usize>, ())> {
            markers.iter().map(|marker| (marker.clone(), ())).collect()
        };
        let affected = changed_ranges(
            &as_spans(&self.hanging_indents),
            &as_spans(&hanging_indents),
        );
        self.hanging_indents = hanging_indents;
        self.rewrap_rows_of(&affected, cx);
    }

    pub(crate) fn adjust_line_indents(&mut self, range: &Range<usize>, new_len: usize) {
        if self.line_indents.is_empty() {
            return;
        }
        let shift = new_len as isize - range.len() as isize;
        self.line_indents = self
            .line_indents
            .iter()
            .filter_map(|(start, indent)| {
                if *start <= range.start {
                    Some((*start, *indent))
                } else if *start >= range.end {
                    Some((start.checked_add_signed(shift)?, *indent))
                } else {
                    None
                }
            })
            .collect();
    }

    pub(crate) fn set_line_indents(&mut self, line_indents: Rc<[(usize, Pixels)]>, cx: &mut App) {
        if self.line_indents == line_indents {
            return;
        }
        let as_spans = |indents: &[(usize, Pixels)]| -> Vec<(Range<usize>, Pixels)> {
            indents
                .iter()
                .map(|(start, indent)| (*start..*start, *indent))
                .collect()
        };
        let affected = changed_ranges(&as_spans(&self.line_indents), &as_spans(&line_indents));
        self.line_indents = line_indents;
        self.rewrap_rows_of(&affected, cx);
    }

    pub(crate) fn line_indent(&self, line_start: usize) -> Pixels {
        line_indent_at(&self.line_indents, line_start)
    }

    pub(crate) fn set_inline_metrics(&mut self, metrics: Rc<[InlineMetric]>, cx: &mut App) {
        if self.inline_metrics == metrics {
            return;
        }
        let as_spans = |metrics: &[InlineMetric]| -> Vec<(Range<usize>, (Pixels, Option<Pixels>))> {
            metrics
                .iter()
                .map(|metric| (metric.range.clone(), (metric.width, metric.height)))
                .collect()
        };
        // Only rows whose element geometry changed need another wrap pass.
        let affected = changed_ranges(&as_spans(&self.inline_metrics), &as_spans(&metrics));
        self.inline_metrics = metrics;
        self.rewrap_rows_of(&affected, cx);
    }

    fn rewrap_rows_of(&mut self, affected: &[Range<usize>], cx: &mut App) {
        let text = self.text.clone();
        let mut rows: Vec<usize> = affected
            .iter()
            .flat_map(|r| {
                let start_row = text.offset_to_point(r.start.min(text.len())).row;
                let end_row = text.offset_to_point(r.end.min(text.len())).row;
                start_row..=end_row
            })
            .collect();
        rows.sort_unstable();
        rows.dedup();
        for row in rows {
            let start = text.line_start_offset(row);
            let end = text.line_end_offset(row);
            self.update(
                &text,
                &(start..end),
                &Rope::from(text.slice(start..end).to_string()),
                cx,
            );
        }
    }

    fn _update<F, H>(
        &mut self,
        changed_text: &Rope,
        range: &Range<usize>,
        new_text: &Rope,
        wrap_line: &mut F,
        row_heights: &mut H,
    ) where
        F: FnMut(&str, Pixels, usize) -> Vec<gpui::Boundary>,
        H: FnMut(usize, &[Range<usize>]) -> Vec<(usize, Pixels)>,
    {
        // Remove the old changed lines.
        let buffer_line_count = self.lines_count();
        let start_row = self.text.offset_to_point(range.start).row;
        let start_row = start_row.min(buffer_line_count.saturating_sub(1));
        let end_row = self.text.offset_to_point(range.end).row;
        let end_row = end_row.min(buffer_line_count.saturating_sub(1));

        // To add the new lines.
        let new_start_row = changed_text.offset_to_point(range.start).row;
        let new_end_row = changed_text
            .offset_to_point(range.start + new_text.len())
            .row;

        let mut new_lines = Vec::with_capacity(new_end_row.saturating_sub(new_start_row) + 1);
        let wrap_width = self.wrap_width;

        // line not contains `\n`.
        for row in new_start_row..=new_end_row {
            let line = changed_text.slice_line(row);
            let line_start = changed_text.line_start_offset(row);
            let wrapping_indent =
                if hanging_indent_at(&self.hanging_indents, line_start, line.len()).is_some()
                    || line_indent_at(&self.line_indents, line_start) > px(0.)
                {
                    WrappingIndent::Same
                } else {
                    self.wrapping_indent
                };
            let mut wrapped_lines = SmallVec::<[Range<usize>; 1]>::new();
            let mut prev_boundary_ix = 0;
            let mut indent_chars = 0;

            // If wrap_width is Pixels::MAX, skip wrapping to disable word wrap
            if let Some(wrap_width) = wrap_width {
                // Borrowed for lines within a single rope chunk.
                let line_str: Cow<str> = line.into();
                match wrapping_indent {
                    WrappingIndent::Same => {
                        // Here only have wrapped line, if there is no wrap meet, the `line_wraps`
                        // result will empty.
                        for boundary in
                            wrap_line(&line_str, wrap_width, changed_text.line_start_offset(row))
                        {
                            wrapped_lines.push(prev_boundary_ix..boundary.ix);
                            prev_boundary_ix = boundary.ix;
                            indent_chars = boundary.next_indent;
                        }
                    }
                    WrappingIndent::None => {
                        // The first visual line keeps the line's leading indentation, so it is
                        // wrapped as is.
                        let boundaries =
                            wrap_line(&line_str, wrap_width, changed_text.line_start_offset(row));
                        if let Some(first_ix) = boundaries.first().map(|b| b.ix) {
                            wrapped_lines.push(prev_boundary_ix..first_ix);
                            prev_boundary_ix = first_ix;

                            for boundary in wrap_line(
                                &line_str[first_ix..],
                                wrap_width,
                                changed_text.line_start_offset(row) + first_ix,
                            ) {
                                let ix = first_ix + boundary.ix;
                                wrapped_lines.push(prev_boundary_ix..ix);
                                prev_boundary_ix = ix;
                            }
                        }
                    }
                }
            }

            // Reset of the line; a boundary at the end (after a header token) opens an empty row.
            wrapped_lines.push(prev_boundary_ix..line.len());

            let mut blocks =
                block_rows_of(&self.inline_metrics, line_start, line.len(), &wrapped_lines);
            let mut scaled_extra = px(0.);
            let scaled_rows = row_heights(line_start, &wrapped_lines);
            if !scaled_rows.is_empty() {
                let scaled_rows: Vec<_> = scaled_rows
                    .into_iter()
                    .filter(|(row, _)| blocks.iter().all(|(block_row, _)| block_row != row))
                    .collect();
                scaled_extra = scaled_rows.iter().fold(px(0.), |extra, (_, height)| {
                    extra + (*height - self.line_height)
                });
                blocks.extend(scaled_rows);
                blocks.sort_by_key(|(row, _)| *row);
            }
            new_lines.push(LineItem {
                len: line.len(),
                indent: indent_chars,
                wrapped_lines,
                blocks,
                scaled_extra,
            });
        }

        if self.lines.is_empty() {
            self.lines = SumTree::from_iter(new_lines, &());
        } else {
            let mut cursor = self.lines.cursor::<BufferRows>(&());
            let mut new_tree = cursor.slice(&BufferRows(start_row), Bias::Right);
            // Skip the replaced rows
            cursor.seek_forward(&BufferRows(end_row + 1), Bias::Right);
            new_tree.extend(new_lines, &());
            // Untouched rows after the edit
            new_tree.append(cursor.suffix(), &());
            drop(cursor);
            self.lines = new_tree;
        }

        self.text = changed_text.clone();
    }

    /// Update the text wrapper and recalculate the wrapped lines.
    ///
    /// If the `text` is the same as the current text, do nothing.
    fn update_all(&mut self, text: &Rope, cx: &mut App) {
        self.update(text, &(0..text.len()), &text, cx);
    }

    /// Return display point (with soft wrap) from the given byte offset in the text.
    ///
    /// Panics if the `offset` is out of bounds.
    pub(crate) fn offset_to_display_point(&self, offset: usize) -> WrapDisplayPoint {
        self.offset_to_display_point_with_affinity(offset, false)
    }

    /// Like [`Self::offset_to_display_point`], but honours the caret's line-end affinity.
    ///
    /// A soft wrap boundary is one offset shared by two visual rows. Without affinity it always
    /// resolves to the start of the second row, which is wrong for a caret that is being drawn at
    /// the end of the first one -- vertical movement would then step from the row below the one
    /// the user can see.
    pub(crate) fn offset_to_display_point_with_affinity(
        &self,
        offset: usize,
        line_end_affinity: bool,
    ) -> WrapDisplayPoint {
        let row = self.text.offset_to_point(offset).row;
        let start = self.text.line_start_offset(row);

        // Seek to buffer row
        let mut cursor = self.lines.cursor::<Dimensions<BufferRows, WrapRows>>(&());
        cursor.seek(&BufferRows(row), Bias::Right);
        let wrapped_row = cursor.start().1.0;
        let Some(line) = cursor.item() else {
            return WrapDisplayPoint::new(wrapped_row, 0, 0);
        };

        let local_offset = offset.saturating_sub(start);
        for (ix, range) in line.wrapped_lines.iter().enumerate() {
            // With affinity the boundary offset closes the current row instead of opening the
            // next one, so the range is matched inclusively.
            let matches =
                range.contains(&local_offset) || (line_end_affinity && local_offset == range.end);
            if matches {
                return WrapDisplayPoint::new(
                    wrapped_row + ix,
                    ix,
                    local_offset.saturating_sub(range.start),
                );
            }
        }

        // Otherwise return the eof of the line.
        let last_range = line.wrapped_lines.last().unwrap_or(&(0..0));
        let ix = line.lines_len().saturating_sub(1);
        return WrapDisplayPoint::new(wrapped_row + ix, ix, last_range.len());
    }

    /// Return byte offset in the text from the given display point (with soft wrap).
    ///
    /// Panics if the `point.row` is out of bounds.
    pub(crate) fn display_point_to_offset(&self, point: WrapDisplayPoint) -> usize {
        // Seek to wrap row `point.row`
        let mut cursor = self.lines.cursor::<Dimensions<WrapRows, BufferRows>>(&());
        cursor.seek(&WrapRows(point.row), Bias::Right);
        let Some(line) = cursor.item() else {
            return self.text.len();
        };
        let wrapped_row = cursor.start().0.0;
        let row = cursor.start().1.0;

        let line_start = self.text.line_start_offset(row);
        let local_row = point.row.saturating_sub(wrapped_row);
        if let Some(range) = line.wrapped_lines.get(local_row) {
            line_start + (range.start + point.column).min(range.end)
        } else {
            // If not found, return the end of the line.
            line_start + line.len()
        }
    }

    pub(crate) fn display_point_to_point(&self, point: WrapDisplayPoint) -> TreeSitterPoint {
        let offset = self.display_point_to_offset(point);
        self.text.offset_to_point(offset)
    }

    pub(crate) fn point_to_display_point(&self, point: TreeSitterPoint) -> WrapDisplayPoint {
        let offset = self.text.point_to_offset(point);
        self.offset_to_display_point(offset)
    }
}

/// A display point within the soft-wrapped text.
///
/// This represents a position in the text after soft-wrapping,
/// with an additional `local_row` field tracking the wrap line
/// within the original buffer line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WrapDisplayPoint {
    /// The 0-based soft wrapped row index in the text.
    pub row: usize,
    /// The 0-based row index in local line (include first line).
    ///
    /// This value only valid when return from [`TextWrapper::offset_to_display_point`], otherwise it will be ignored.
    pub local_row: usize,
    /// The 0-based column byte index in the display line (with soft wrap).
    pub column: usize,
}

impl WrapDisplayPoint {
    pub(crate) fn new(row: usize, local_row: usize, column: usize) -> Self {
        Self {
            row,
            local_row,
            column,
        }
    }
}

/// The layout info of a line with soft wrapped lines.
pub(crate) struct LineLayout {
    /// Total bytes length of this line.
    len: usize,
    /// The soft wrapped lines of this line (Include the first line).
    pub(crate) wrapped_lines: SmallVec<[InputLine; 1]>,
    /// Extra left offset applied to continuation wrapped lines, used to reserve the first line's
    /// indentation when [`WrappingIndent::Same`] is used. Negative when the first line starts on
    /// the right.
    pub(crate) wrap_indent: Pixels,
    /// Left offset of every visual line, from a whole-line indent.
    pub(crate) first_indent: Pixels,
    /// Where the rows of a line that is read from the right start. `None` starts them on the left.
    pub(crate) right_edge: Option<Pixels>,
    pub(crate) longest_width: Pixels,
    pub(crate) whitespace_indicators: Option<WhitespaceIndicators>,
    /// Whitespace indicators: (line_index, x_position, is_tab)
    pub(crate) whitespace_chars: Vec<(usize, Pixels, bool)>,
    /// Whether any run of this line carries a background color, so [`Self::paint_background`]
    /// can skip the glyph walk for the common case of a line without highlights.
    has_background: bool,
}

impl LineLayout {
    pub(crate) fn new() -> Self {
        Self {
            len: 0,
            longest_width: px(0.),
            wrapped_lines: SmallVec::new(),
            wrap_indent: px(0.),
            first_indent: px(0.),
            right_edge: None,
            whitespace_chars: Vec::new(),
            whitespace_indicators: None,
            has_background: false,
        }
    }

    /// Record whether any run of this line carries a background color.
    pub(crate) fn with_background(mut self, has_background: bool) -> Self {
        self.has_background = has_background;
        self
    }

    /// Set the left offset reserved for continuation wrapped lines.
    pub(crate) fn wrap_indent(mut self, wrap_indent: Pixels) -> Self {
        self.wrap_indent = wrap_indent;
        self
    }

    /// Set the left offset of every visual line.
    pub(crate) fn first_indent(mut self, first_indent: Pixels) -> Self {
        self.first_indent = first_indent;
        self
    }

    /// The pixel indent applied to the given visual line: the whole-line indent, plus the
    /// continuation indent for lines after the first.
    #[inline]
    pub(crate) fn line_indent(&self, line_index: usize) -> Pixels {
        if line_index == 0 {
            self.first_indent
        } else {
            self.first_indent + self.wrap_indent.max(px(0.))
        }
    }

    /// The left edge of a row that starts at `right_edge`. Its indent is on that side too.
    fn right_aligned_left(&self, row: usize) -> Option<Pixels> {
        let hanging = if row == 0 {
            px(0.)
        } else {
            self.wrap_indent.abs()
        };
        let width = self.wrapped_lines.get(row)?.width;
        Some((self.right_edge? - hanging - width).max(px(0.)))
    }

    /// The left edge of a row in the content of the input.
    pub(crate) fn row_left(&self, row: usize, last_layout: &LastLayout) -> Pixels {
        self.right_aligned_left(row).unwrap_or_else(|| {
            last_layout.alignment_offset(self.longest_width) + self.line_indent(row)
        })
    }

    #[inline]
    pub(crate) fn row_height(&self, ix: usize, line_height: Pixels) -> Pixels {
        self.wrapped_lines
            .get(ix)
            .and_then(|line| line.height)
            .unwrap_or(line_height)
    }

    pub(crate) fn row_top(&self, ix: usize, line_height: Pixels) -> Pixels {
        (0..ix).fold(px(0.), |top, row| top + self.row_height(row, line_height))
    }

    pub(crate) fn row_at_y(&self, y: Pixels, line_height: Pixels) -> Option<usize> {
        let mut top = px(0.);
        for ix in 0..self.wrapped_lines.len() {
            let bottom = top + self.row_height(ix, line_height);
            if y >= top && y < bottom {
                return Some(ix);
            }
            top = bottom;
        }
        None
    }

    pub(crate) fn inline_offset_at(&self, y: Pixels, line_height: Pixels) -> Pixels {
        self.row_at_y(y, line_height)
            .and_then(|ix| self.wrapped_lines.get(ix))
            .map_or(px(0.), |line| line.inline_offset)
    }

    pub(crate) fn lines(mut self, wrapped_lines: SmallVec<[ShapedLine; 1]>) -> Self {
        self.set_wrapped_lines(wrapped_lines);
        self
    }

    pub(crate) fn set_wrapped_lines(&mut self, wrapped_lines: SmallVec<[ShapedLine; 1]>) {
        self.len = wrapped_lines.iter().map(|l| l.len).sum();
        let width = wrapped_lines
            .iter()
            .map(|l| l.width)
            .max()
            .unwrap_or_default();
        self.longest_width = width;
        self.wrapped_lines = wrapped_lines.into_iter().map(InputLine::from).collect();
    }

    pub(crate) fn inline_lines(mut self, lines: SmallVec<[InputLine; 1]>) -> Self {
        self.len = lines.iter().map(|line| line.len).sum();
        self.longest_width = lines
            .iter()
            .map(|line| line.width)
            .max()
            .unwrap_or_default();
        self.wrapped_lines = lines;
        self
    }

    pub(crate) fn with_whitespaces(mut self, indicators: Option<WhitespaceIndicators>) -> Self {
        self.whitespace_indicators = indicators;
        let Some(indicators) = self.whitespace_indicators.as_ref() else {
            return self;
        };

        let space_indicator_offset = indicators.space.width.half();

        for (line_index, wrapped_line) in self.wrapped_lines.iter().enumerate() {
            for (relative_offset, c) in wrapped_line.text.char_indices() {
                if matches!(c, ' ' | '\t') {
                    let is_tab = c == '\t';
                    let start_x = wrapped_line.x_for_index(relative_offset);
                    let end_x = wrapped_line.x_for_index(relative_offset + c.len_utf8());
                    // Center the indicator in the actual character's space
                    let x_position = if c == ' ' {
                        (start_x + end_x).half() - space_indicator_offset
                    } else {
                        start_x
                    };

                    self.whitespace_chars.push((line_index, x_position, is_tab));
                }
            }
        }
        self
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Get the position (x, y) for the given index in this line layout.
    ///
    /// - The `offset` is a local byte index in this line layout.
    /// - When `line_end_affinity` is true, an offset at a soft wrap boundary is placed at
    ///   the end of the current visual line rather than the start of the next one.
    /// - The return value is relative to the top-left corner of this line layout, start from (0, 0)
    pub(crate) fn position_for_index(
        &self,
        offset: usize,
        last_layout: &LastLayout,
        line_end_affinity: bool,
    ) -> Option<Point<Pixels>> {
        let mut acc_len = 0;
        let mut offset_y = px(0.);

        for (i, line) in self.wrapped_lines.iter().enumerate() {
            let is_last = i + 1 == self.wrapped_lines.len();

            let matches = if line.len == 0 {
                // Empty visual lines still own their boundary offset.
                offset == acc_len
            } else if is_last || line_end_affinity {
                // Inclusive: cursor can sit at end of this visual line.
                offset >= acc_len && offset <= acc_len + line.len
            } else {
                // Exclusive: boundary offset belongs to the next visual line.
                offset >= acc_len && offset < acc_len + line.len
            };

            if matches {
                let x = line.x_for_index(offset.saturating_sub(acc_len))
                    + self.row_left(i, last_layout);
                return Some(point(x, offset_y));
            }

            // Always advance by actual line length. The last line gets +1 so the
            // cursor can be placed after the final character.
            acc_len += if is_last { line.len + 1 } else { line.len };
            offset_y += self.row_height(i, last_layout.line_height);
        }

        None
    }

    /// Get the closest index for the given x in this line layout.
    ///
    /// This ignores y, so it only makes sense for a layout that is known to occupy a single
    /// visual line. Wrapped layouts must use [`Self::closest_index_for_position`], which also
    /// reports the caret affinity that a wrap boundary needs.
    pub(crate) fn closest_index_for_x(&self, x: Pixels, last_layout: &LastLayout) -> usize {
        let mut acc_len = 0;
        let x_offset = last_layout.alignment_offset(self.longest_width);
        let x = x - x_offset;

        for (i, line) in self.wrapped_lines.iter().enumerate() {
            let line_indent = self.line_indent(i);
            // Right of the last row is the start of a right-to-left text, not its end.
            let is_last = i + 1 == self.wrapped_lines.len();
            if x <= line_indent + line.width || is_last && line.starts_right() {
                return acc_len + line.closest_index_for_x(x - line_indent);
            }
            acc_len += line.len;
        }

        acc_len
    }

    /// Whether one of the visual rows holds right-to-left text.
    pub(crate) fn is_reordered(&self) -> bool {
        self.wrapped_lines.iter().any(InputLine::is_reordered)
    }

    /// The next caret place to the right or left of `offset`, as the line is drawn. Past the
    /// edge of a visual row it is the near end of the row that comes next on that side.
    pub(crate) fn caret_beside(
        &self,
        offset: usize,
        line_end_affinity: bool,
        to_right: bool,
        reads_from_right: bool,
    ) -> Option<usize> {
        let mut row_start = 0;
        let row = self.wrapped_lines.iter().position(|line| {
            let row_end = row_start + line.len;
            let is_here = offset < row_end || line_end_affinity && offset == row_end;
            if !is_here {
                row_start = row_end;
            }
            is_here
        });
        let (row, row_start) = match row {
            Some(row) => (row, row_start),
            None => {
                let last = self.wrapped_lines.last()?;
                (self.wrapped_lines.len() - 1, row_start - last.len)
            }
        };
        let index = offset - row_start;
        let from = (self.wrapped_lines[row].x_for_index(index), index);
        let stops = self.caret_stops(row)?;
        let beside = if to_right {
            stops.iter().find(|stop| **stop > from)
        } else {
            stops.iter().rev().find(|stop| **stop < from)
        };
        if let Some((_, index)) = beside {
            return Some(row_start + index);
        }
        let next_row = if to_right == reads_from_right {
            row.checked_sub(1)?
        } else {
            row + 1
        };
        self.caret_at_edge(next_row, !to_right)
    }

    /// The outermost caret place of a visual row.
    pub(crate) fn caret_at_edge(&self, row: usize, right: bool) -> Option<usize> {
        let stops = self.caret_stops(row)?;
        let (_, index) = if right { stops.last() } else { stops.first() }?;
        let row_start: usize = self.wrapped_lines[..row].iter().map(|line| line.len).sum();
        Some(row_start + index)
    }

    /// The end of a wrapped row is the start of the next one, so only the last row has it.
    fn caret_stops(&self, row: usize) -> Option<Vec<(Pixels, usize)>> {
        let is_last = row + 1 == self.wrapped_lines.len();
        Some(self.wrapped_lines.get(row)?.caret_stops(is_last))
    }

    /// Resolve `pos` to the wrapped sub-line under it.
    ///
    /// Returns the sub-line index, the byte offset that sub-line starts at within this line
    /// layout, and `pos.x` translated into that sub-line's own coordinate space.
    fn wrapped_line_at(
        &self,
        pos: Point<Pixels>,
        last_layout: &LastLayout,
    ) -> Option<(usize, usize, Pixels)> {
        let i = self.row_at_y(pos.y, last_layout.line_height)?;
        let offset = self.wrapped_lines.iter().take(i).map(|line| line.len).sum();

        Some((i, offset, pos.x - self.row_left(i, last_layout)))
    }

    /// Get the index for the given position (x, y) in this line layout.
    ///
    /// The `pos` is relative to the top-left corner of this line layout, start from (0, 0).
    ///
    /// Returns a local byte index in this line layout (start from 0) together with the caret
    /// affinity to use for it: `true` when the index landed on the wrap boundary of a non-final
    /// sub-line. That boundary offset is shared by the end of one visual line and the start of
    /// the next, so the affinity is what tells [`Self::position_for_index`] which of the two the
    /// caret belongs to. Without it a click past the last glyph of a wrapped line would put a
    /// visible caret on the following line.
    pub(crate) fn closest_index_for_position(
        &self,
        pos: Point<Pixels>,
        last_layout: &LastLayout,
    ) -> Option<(usize, bool)> {
        let (i, offset, x) = self.wrapped_line_at(pos, last_layout)?;
        let line = &self.wrapped_lines[i];
        let ix = line.closest_index_for_x(x);
        let line_end_affinity = i + 1 < self.wrapped_lines.len() && ix == line.len;

        Some((offset + ix, line_end_affinity))
    }

    /// How many columns the given position sits past the end of the line under it.
    ///
    /// Past the end of a line there is no glyph to hit-test against, so a position out
    /// there resolves to the line end and loses how far right it really was. The extra
    /// distance is reported here in whole spaces, letting a columnar selection keep its
    /// width over a short row. Only the final visual line of a wrapped layout has that
    /// trailing space; a continuation line ends at a wrap boundary, where the next glyph
    /// merely lives on the following row.
    ///
    /// The `pos` is relative to the top-left corner of this line layout, start from (0, 0).
    pub(crate) fn columns_past_line_end(
        &self,
        pos: Point<Pixels>,
        last_layout: &LastLayout,
    ) -> usize {
        let Some((i, _, x)) = self.wrapped_line_at(pos, last_layout) else {
            return 0;
        };

        if i + 1 < self.wrapped_lines.len() || last_layout.space_width <= px(0.) {
            return 0;
        }

        let past_end = x - self.wrapped_lines[i].width;
        if past_end <= px(0.) {
            return 0;
        }

        (past_end / last_layout.space_width).round() as usize
    }

    pub(crate) fn index_for_position(
        &self,
        pos: Point<Pixels>,
        last_layout: &LastLayout,
    ) -> Option<usize> {
        let (i, offset, x) = self.wrapped_line_at(pos, last_layout)?;

        Some(offset + self.wrapped_lines[i].index_for_x(x)?)
    }

    pub(crate) fn size(&self, line_height: Pixels) -> Size<Pixels> {
        let width = self
            .wrapped_lines
            .iter()
            .enumerate()
            .map(|(ix, line)| line.width + self.line_indent(ix))
            .max()
            .unwrap_or(self.longest_width);
        size(width, self.row_top(self.wrapped_lines.len(), line_height))
    }

    /// Paint only the glyph background quads of this line.
    ///
    /// gpui's [`ShapedLine::paint`] does not draw backgrounds, so every line painted with
    /// [`Self::paint`] needs this called first, with the same origin and align width.
    pub(crate) fn paint_background(
        &self,
        pos: Point<Pixels>,
        line_height: Pixels,
        text_align: TextAlign,
        align_width: Option<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        // Painting a background walks every glyph and pushes a scene layer, so skip the
        // whole pass for lines that have no background color to paint.
        if !self.has_background {
            return;
        }

        let mut top = px(0.);
        for (ix, line) in self.wrapped_lines.iter().enumerate() {
            _ = line.paint_background(
                pos + point(self.right_aligned_left(ix).unwrap_or(self.line_indent(ix)), top),
                line_height,
                text_align,
                align_width,
                window,
                cx,
            );
            top += self.row_height(ix, line_height);
        }
    }

    pub(crate) fn paint(
        &self,
        pos: Point<Pixels>,
        line_height: Pixels,
        text_align: TextAlign,
        align_width: Option<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut top = px(0.);
        for (ix, line) in self.wrapped_lines.iter().enumerate() {
            _ = line.paint(
                pos + point(self.right_aligned_left(ix).unwrap_or(self.line_indent(ix)), top),
                line_height,
                text_align,
                align_width,
                window,
                cx,
            );
            top += self.row_height(ix, line_height);
        }

        // Paint whitespace indicators
        if let Some(indicators) = self.whitespace_indicators.as_ref() {
            for (line_index, x_position, is_tab) in &self.whitespace_chars {
                let invisible = if *is_tab {
                    indicators.tab.clone()
                } else {
                    indicators.space.clone()
                };

                let origin = point(
                    pos.x
                        + *x_position
                        + self
                            .right_aligned_left(*line_index)
                            .unwrap_or(self.line_indent(*line_index)),
                    pos.y + self.row_top(*line_index, line_height),
                );

                _ = invisible.paint(origin, line_height, text_align, align_width, window, cx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[cfg(target_os = "linux")]
    use gpui::TestAppContext;
    use gpui::{Boundary, FontFeatures, FontStyle, FontWeight, px};

    #[cfg(target_os = "linux")]
    fn shaped_width(text: &str, font: &Font, font_size: Pixels, cx: &App) -> Pixels {
        gpui::WindowTextSystem::new(cx.text_system().clone())
            .layout_line(
                text,
                font_size,
                &[gpui::TextRun {
                    len: text.len(),
                    font: font.clone(),
                    color: gpui::black(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }],
                None,
            )
            .width
    }

    // Linux exposes its native text engine without creating a desktop window.
    // macOS platform creation requires the main thread, and Windows headless
    // mode uses NoopTextSystem rather than native shaping.
    #[cfg(target_os = "linux")]
    fn shaping_test_context() -> TestAppContext {
        let platform = gpui_platform::current_platform(true);
        TestAppContext::build_with_text_system(
            gpui::TestDispatcher::new(0),
            None,
            platform.text_system(),
        )
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn production_wrap_keeps_shaped_cjk_latin_boundary_during_edits() {
        let cx = shaping_test_context();
        cx.update(|cx| {
            let font = test_font();
            let font_size = px(14.);
            let prefix = "abcd的";
            let width = shaped_width(prefix, &font, font_size, cx);
            assert!(shaped_width("abcd的s", &font, font_size, cx) > width);
            let mut wrapper = TextWrapper::new(font.clone(), font_size, Some(width));
            let mut previous = Rope::new();

            for value in ["abcd的", "abcd的s", "abcd的ss", "abcd的s", "abcd的"] {
                let text = Rope::from(value);
                let start = previous.len().min(text.len());
                let inserted = Rope::from(text.slice(start..).to_string());
                wrapper.update(&text, &(start..previous.len()), &inserted, cx);
                let expected = if value.ends_with('s') {
                    vec![0..prefix.len(), prefix.len()..value.len()]
                } else {
                    vec![0..prefix.len()]
                };
                assert_eq!(wrapper.line(0).unwrap().wrapped_lines.as_slice(), expected);
                for range in &wrapper.line(0).unwrap().wrapped_lines {
                    assert!(shaped_width(&value[range.clone()], &font, font_size, cx) <= width);
                }
                assert_eq!(
                    wrapper.offset_to_display_point(value.len()).row,
                    usize::from(value.ends_with('s'))
                );
                previous = text;
            }
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn production_wrap_preserves_words_and_complete_graphemes() {
        let cx = shaping_test_context();
        cx.update(|cx| {
            let font = test_font();
            let font_size = px(14.);
            for (value, prefix) in [("hello world", "hello "), ("a👩‍💻b", "a👩‍💻")] {
                // Either complete row must fit even when the native font makes
                // the second word wider than the first word and its space.
                let width = shaped_width(prefix, &font, font_size, cx).max(shaped_width(
                    &value[prefix.len()..],
                    &font,
                    font_size,
                    cx,
                ));
                assert!(shaped_width(value, &font, font_size, cx) > width);
                let text = Rope::from(value);
                let mut wrapper = TextWrapper::new(font.clone(), font_size, Some(width));
                wrapper.update(&text, &(0..0), &text, cx);
                assert_eq!(
                    wrapper.line(0).unwrap().wrapped_lines.as_slice(),
                    [0..prefix.len(), prefix.len()..value.len()]
                );
                for range in &wrapper.line(0).unwrap().wrapped_lines {
                    assert!(shaped_width(&value[range.clone()], &font, font_size, cx) <= width);
                }
            }
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn production_wrap_measures_font_override_ranges_in_their_own_font() {
        let cx = shaping_test_context();
        cx.update(|cx| {
            let font = gpui::font("DejaVu Sans");
            let mono = gpui::font("DejaVu Sans Mono");
            let bold = gpui::Font {
                weight: FontWeight::BOLD,
                ..font.clone()
            };
            let font_size = px(14.);
            let value = "iiiiiiii iiiiiiii iiiiiiii";
            let width = shaped_width("iiiiiiii iiiiiiii ", &font, font_size, cx) + px(1.);
            for wider in [&mono, &bold] {
                assert!(
                    shaped_width("iiiiiiii", wider, font_size, cx)
                        > shaped_width("iiiiiiii", &font, font_size, cx) + px(1.)
                );
            }
            let text = Rope::from(value);
            let wrap = |font_override: Option<FontOverride>, cx: &mut App| {
                let mut wrapper = TextWrapper::new(font.clone(), font_size, Some(width));
                wrapper.update(&text, &(0..0), &text, cx);
                let font_overrides: Vec<_> =
                    font_override.into_iter().map(|o| (9..17, o)).collect();
                wrapper.set_font_overrides(font_overrides.into(), cx);
                wrapper.line(0).unwrap().wrapped_lines.to_vec()
            };
            assert_eq!(wrap(None, cx), [0..18, 18..26]);
            let mono_override = FontOverride {
                family: Some(mono.family.clone()),
                ..Default::default()
            };
            assert_eq!(wrap(Some(mono_override), cx), [0..9, 9..18, 18..26]);
            let bold_override = FontOverride {
                weight: Some(FontWeight::BOLD),
                ..Default::default()
            };
            assert_eq!(wrap(Some(bold_override), cx), [0..9, 9..18, 18..26]);
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn production_wrap_keeps_tokens_whole_and_applies_overrides_and_hanging_indent_on_token_lines()
    {
        let cx = shaping_test_context();
        cx.update(|cx| {
            let font = gpui::font("DejaVu Sans");
            let font_size = px(14.);
            let value = "• iiii @tok iiii iiii iiii iiii";
            let token = 9..13;
            let width = shaped_width("• iiii ", &font, font_size, cx) + px(30.);
            let text = Rope::from(value);
            let mut wrapper = TextWrapper::new(font.clone(), font_size, Some(width));
            wrapper.wrapping_indent = WrappingIndent::None;
            wrapper.update(&text, &(0..0), &text, cx);
            wrapper.set_inline_metrics(
                Rc::from([InlineMetric {
                    range: token.clone(),
                    width: px(32.),
                    height: None,
                    opens_row: false,
                }]),
                cx,
            );
            let rows = wrapper.line(0).unwrap().wrapped_lines.to_vec();
            assert!(
                rows.iter()
                    .all(|row| !token.contains(&row.start) || row.start == token.start)
            );
            assert!(rows.iter().any(|row| row.start == token.start), "{rows:?}");
            assert_eq!(wrapper.line(0).unwrap().indent, 0);

            wrapper.set_hanging_indents(Rc::from([0..4]), cx);
            assert_eq!(wrapper.line(0).unwrap().indent, 2);

            let plain = wrapper.line(0).unwrap().wrapped_lines.to_vec();
            let mono = FontOverride {
                family: Some("DejaVu Sans Mono".into()),
                ..Default::default()
            };
            wrapper.set_font_overrides(Rc::from([(14..value.len(), mono)]), cx);
            assert_ne!(wrapper.line(0).unwrap().wrapped_lines.to_vec(), plain);
        });
    }

    #[test]
    fn font_override_runs_split_at_span_edges_and_follow_edits() {
        let run = TextRun {
            len: 10,
            font: gpui::font("Sans"),
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let mono = FontOverride {
            family: Some("Mono".into()),
            weight: Some(FontWeight::BOLD),
            style: None,
            ..Default::default()
        };
        let font_overrides = [(2..4, mono.clone()), (8..20, mono.clone())];
        let runs = split_run_by_font_overrides(run.clone(), 0..10, &font_overrides);
        let runs: Vec<_> = runs
            .iter()
            .map(|run| (run.len, run.font.family.to_string(), run.font.weight))
            .collect();
        let (regular, bold) = (FontWeight::NORMAL, FontWeight::BOLD);
        assert_eq!(
            runs,
            [
                (2, "Sans", regular),
                (2, "Mono", bold),
                (4, "Sans", regular),
                (2, "Mono", bold)
            ]
            .map(|(len, family, weight)| (len, family.to_string(), weight))
        );
        let runs = split_run_by_font_overrides(TextRun { len: 3, ..run }, 4..7, &font_overrides);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].font.family, "Sans");

        let mut wrapper = TextWrapper::new(test_font(), px(14.), None);
        wrapper.font_overrides = Rc::from(font_overrides);
        wrapper.adjust_font_overrides(&(0..0), 1);
        wrapper.adjust_font_overrides(&(9..21), 0);
        assert_eq!(&*wrapper.font_overrides, [(3..5, mono)]);
    }

    #[test]
    fn replacing_text_across_font_overrides_keeps_them_disjoint() {
        let weight = |weight| FontOverride {
            weight: Some(weight),
            ..Default::default()
        };
        let (bold, light) = (weight(FontWeight::BOLD), weight(FontWeight::LIGHT));
        let after_edit = |edit: Range<usize>, new_len: usize, text_len: usize| {
            let mut wrapper = TextWrapper::new(test_font(), px(14.), None);
            wrapper.font_overrides = Rc::from([(0..3, bold.clone()), (4..7, light.clone())]);
            wrapper.adjust_font_overrides(&edit, new_len);
            let run = TextRun {
                len: text_len,
                font: test_font(),
                color: gpui::black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let runs = split_run_by_font_overrides(run, 0..text_len, &wrapper.font_overrides);
            assert_eq!(runs.iter().map(|run| run.len).sum::<usize>(), text_len);
            wrapper.font_overrides.to_vec()
        };
        assert_eq!(after_edit(0..7, 8, 9), [(0..8, bold.clone())]);
        assert_eq!(
            after_edit(2..5, 4, 9),
            [(0..6, bold.clone()), (6..8, light.clone())]
        );
        assert_eq!(after_edit(0..7, 0, 1), []);
    }

    #[test]
    fn measured_wrap_keeps_cjk_latin_boundary_stable_during_edits() {
        let measure = |text: &str| {
            px(text
                .chars()
                .map(|c| if c.is_ascii() { 1. } else { 2. })
                .sum())
        };
        let mut wrapper = TextWrapper::new(gpui::font("Arial"), px(14.), Some(px(6.)));
        let mut previous = Rope::new();
        for value in ["abcd的", "abcd的s", "abcd的ss", "abcd的s", "abcd的"] {
            let text = Rope::from(value);
            let start = previous.len().min(text.len());
            let inserted = Rope::from(text.slice(start..).to_string());
            wrapper._update(
                &text,
                &(start..previous.len()),
                &inserted,
                &mut |line, width, _| {
                    measured_wrap_boundaries(
                        line,
                        width,
                        WrappingIndent::None,
                        None,
                        &[],
                        &[],
                        |range| measure(&line[range]),
                    )
                },
                &mut |_, _| Vec::new(),
            );
            let expected = if value.ends_with('s') {
                vec![0..7, 7..value.len()]
            } else {
                vec![0..7]
            };
            assert_eq!(wrapper.line(0).unwrap().wrapped_lines.as_slice(), expected);
            let cursor = wrapper.offset_to_display_point(value.len());
            assert_eq!(cursor.row, usize::from(value.ends_with('s')));
            previous = text;
        }
    }

    #[test]
    fn measured_wrap_preserves_words_graphemes_and_indentation() {
        let wrap = |text: &str, width, indent| {
            measured_wrap_boundaries(text, px(width), indent, None, &[], &[], |range| {
                px(text[range].graphemes(true).count() as f32)
            })
            .into_iter()
            .map(|b| b.ix)
            .collect::<Vec<_>>()
        };
        assert_eq!(wrap("hello world", 8., WrappingIndent::None), vec![6]);
        assert_eq!(wrap("a👩‍💻b", 2., WrappingIndent::None), vec!["a👩‍💻".len()]);
        assert_eq!(wrap("  abcdefgh", 5., WrappingIndent::Same), vec![5, 8]);
        assert_eq!(wrap("  abcdefgh", 5., WrappingIndent::None), vec![2, 7]);
        assert!(wrap("", 0., WrappingIndent::None).is_empty());
        assert_eq!(wrap("abc", 0., WrappingIndent::None), vec![1, 2]);
        // Closing punctuation stays with the preceding Chinese character.
        assert_eq!(wrap("你好，世界", 2., WrappingIndent::None), vec![3, 9]);
    }

    #[test]
    fn measured_wrap_gives_forced_ranges_their_own_row() {
        let wrap = |text: &str, atomic: &[Range<usize>], forced: &[usize]| {
            measured_wrap_boundaries(
                text,
                px(100.),
                WrappingIndent::None,
                None,
                atomic,
                forced,
                |range| px(text[range].graphemes(true).count() as f32),
            )
            .into_iter()
            .map(|boundary| boundary.ix)
            .collect::<Vec<_>>()
        };
        assert_eq!(wrap("ab[img]cd", &[2..7], &[2, 7]), vec![2, 7]);
        assert_eq!(wrap("[img]cd", &[0..5], &[0, 5]), vec![5]);
        assert_eq!(wrap("ab[img]", &[2..7], &[2, 7]), vec![2]);
        assert!(wrap("[img]", &[0..5], &[0, 5]).is_empty());
        assert_eq!(wrap("[a][b]", &[0..3, 3..6], &[0, 3, 6]), vec![3]);
    }

    #[test]
    fn block_rows_add_their_height_over_line_height() {
        let line_height = px(20.);
        let mut wrapper = TextWrapper::new(test_font(), px(14.), None);
        let line = |len, wrapped_lines: SmallVec<[Range<usize>; 1]>, blocks| LineItem {
            len,
            indent: 0,
            wrapped_lines,
            blocks,
            scaled_extra: px(0.),
        };
        wrapper.lines = SumTree::from_iter(
            [
                line(2, smallvec::smallvec![0..2], Vec::new()),
                line(
                    9,
                    smallvec::smallvec![0..2, 2..7, 7..9],
                    vec![(1, px(120.))],
                ),
                line(1, smallvec::smallvec![0..1], Vec::new()),
                line(5, smallvec::smallvec![0..5], vec![(0, px(60.))]),
            ],
            &(),
        );

        let tops: Vec<_> = (0..6)
            .map(|row| wrapper.row_top(row, line_height))
            .collect();
        assert_eq!(
            tops,
            [0., 20., 40., 160., 180., 200.].map(px).to_vec(),
            "block rows push every later row down"
        );
        let heights: Vec<_> = (0..6)
            .map(|row| wrapper.row_height(row, line_height))
            .collect();
        assert_eq!(heights, [20., 20., 120., 20., 20., 60.].map(px).to_vec());
        assert_eq!(wrapper.content_height(line_height), px(260.));
        for (y, row) in [
            (0., 0),
            (39., 1),
            (40., 2),
            (159., 2),
            (160., 3),
            (259., 5),
            (999., 5),
        ] {
            assert_eq!(wrapper.row_at_y(px(y), line_height), row, "y {y}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn block_token_wraps_onto_its_own_row_and_tracks_edits() {
        let cx = shaping_test_context();
        cx.update(|cx| {
            let line_height = px(20.);
            let block = |range: Range<usize>| InlineMetric {
                range,
                width: px(200.),
                height: Some(px(120.)),
                opens_row: false,
            };
            for (value, range, rows) in [
                ("ab[img]cd", 2..7, vec![0..2, 2..7, 7..9]),
                ("[img]cd", 0..5, vec![0..5, 5..7]),
                ("ab[img]", 2..7, vec![0..2, 2..7]),
                ("[img]", 0..5, vec![0..5]),
            ] {
                let text = Rope::from(value);
                let mut wrapper = TextWrapper::new(test_font(), px(14.), Some(px(1000.)));
                wrapper.update(&text, &(0..0), &text, cx);
                assert_eq!(wrapper.len(), 1);
                wrapper.set_inline_metrics(Rc::from([block(range.clone())]), cx);
                assert_eq!(wrapper.line(0).unwrap().wrapped_lines.as_slice(), rows);
                assert_eq!(wrapper.len(), rows.len());
                assert_eq!(
                    wrapper.content_height(line_height),
                    line_height * (rows.len() - 1) as f32 + px(120.)
                );
            }

            let text = Rope::from("ab[img]cd");
            let mut wrapper = TextWrapper::new(test_font(), px(14.), Some(px(1000.)));
            wrapper.update(&text, &(0..0), &text, cx);
            wrapper.set_inline_metrics(Rc::from([block(2..7)]), cx);
            assert_eq!(wrapper.row_top(2, line_height), line_height + px(120.));
            let removed = Rope::from("abcd");
            wrapper.adjust_inline_metrics(&(2..7), 0);
            wrapper.update(&removed, &(2..7), &Rope::new(), cx);
            assert_eq!(wrapper.line(0).unwrap().wrapped_lines.as_slice(), [0..4]);
            assert!(wrapper.line(0).unwrap().blocks.is_empty());
            assert_eq!(wrapper.content_height(line_height), line_height);
        });
    }

    #[test]
    fn measured_wrap_hangs_continuation_rows_under_the_marker() {
        let wrap = |text: &str, hanging_indent| {
            measured_wrap_boundaries(
                text,
                px(8.),
                WrappingIndent::None,
                hanging_indent,
                &[],
                &[],
                |range| px(text[range].graphemes(true).count() as f32),
            )
            .into_iter()
            .map(|boundary| (boundary.ix, boundary.next_indent))
            .collect::<Vec<_>>()
        };
        assert_eq!(wrap("• aaa bbb ccc", None), [(8, 0)]);
        assert_eq!(wrap("• aaa bbb ccc", Some(4)), [(8, 2), (12, 2)]);
        assert_eq!(wrap("• aaa bbb ccc", Some(10)), [(8, 0)]);
        assert_eq!(hanging_indent_at(&[0..4, 10..13], 0, 8), Some(4));
        assert_eq!(hanging_indent_at(&[0..4, 10..13], 9, 8), Some(4));

        let mut wrapper = TextWrapper::new(test_font(), px(14.), None);
        wrapper.hanging_indents = Rc::from([0..4, 10..13]);
        wrapper.adjust_hanging_indents(&(0..0), 1);
        wrapper.adjust_hanging_indents(&(12..12), 1);
        assert_eq!(&*wrapper.hanging_indents, [1..5]);
        assert_eq!(hanging_indent_at(&[0..4], 5, 8), None);
    }

    #[test]
    fn test_update() {
        let font = gpui::Font {
            family: "Arial".into(),
            weight: FontWeight::default(),
            style: FontStyle::Normal,
            features: FontFeatures::default(),
            fallbacks: None,
        };

        let mut wrapper = TextWrapper::new(font, px(14.), None);
        let mut text = Rope::from(
            "Hello, 世界!\r\nThis is second line.\nThis is third line.\n这里是第 4 行。",
        );

        fn fake_wrap_line(_line: &str, _wrap_width: Pixels, _: usize) -> Vec<Boundary> {
            vec![]
        }

        #[track_caller]
        fn assert_wrapper_lines(text: &Rope, wrapper: &TextWrapper, expected_lines: &[&[&str]]) {
            let mut actual_lines = vec![];
            let mut offset = 0;
            for line in wrapper.iter_lines() {
                actual_lines.push(
                    line.wrapped_lines
                        .iter()
                        .map(|range| text.slice(offset + range.start..offset + range.end))
                        .collect::<Vec<_>>(),
                );
                // +1 \n
                offset += line.len() + 1;
            }
            assert_eq!(actual_lines, expected_lines);
        }

        wrapper._update(
            &text,
            &(0..text.len()),
            &text,
            &mut fake_wrap_line,
            &mut |_, _| Vec::new(),
        );
        assert_eq!(wrapper.lines_count(), 4);
        assert_wrapper_lines(
            &text,
            &wrapper,
            &[
                &["Hello, 世界!\r"],
                &["This is second line."],
                &["This is third line."],
                &["这里是第 4 行。"],
            ],
        );

        // Add a new text to end
        let range = text.len()..text.len();
        let new_text = "New text";
        text.replace(range.clone(), new_text);
        wrapper._update(
            &text,
            &range,
            &Rope::from(new_text),
            &mut fake_wrap_line,
            &mut |_, _| Vec::new(),
        );
        assert_eq!(
            text.to_string(),
            "Hello, 世界!\r\nThis is second line.\nThis is third line.\n这里是第 4 行。New text"
        );
        assert_eq!(wrapper.lines_count(), 4);
        assert_eq!(wrapper.lines_count(), 4);
        assert_wrapper_lines(
            &text,
            &wrapper,
            &[
                &["Hello, 世界!\r"],
                &["This is second line."],
                &["This is third line."],
                &["这里是第 4 行。New text"],
            ],
        );

        // Replace first line `Hello` to `AAA`
        let range = 0..5;
        let new_text = "AAA";
        text.replace(range.clone(), new_text);
        wrapper._update(
            &text,
            &range,
            &Rope::from(new_text),
            &mut fake_wrap_line,
            &mut |_, _| Vec::new(),
        );
        assert_eq!(
            text.to_string(),
            "AAA, 世界!\r\nThis is second line.\nThis is third line.\n这里是第 4 行。New text"
        );
        assert_eq!(wrapper.lines_count(), 4);
        assert_wrapper_lines(
            &text,
            &wrapper,
            &[
                &["AAA, 世界!\r"],
                &["This is second line."],
                &["This is third line."],
                &["这里是第 4 行。New text"],
            ],
        );

        // Remove the second line
        let start_offset = text.line_start_offset(1);
        let end_offset = text.line_end_offset(1);
        let range = start_offset..end_offset + 1;
        text.replace(range.clone(), "");
        wrapper._update(
            &text,
            &range,
            &Rope::from(""),
            &mut fake_wrap_line,
            &mut |_, _| Vec::new(),
        );
        assert_eq!(
            text.to_string(),
            "AAA, 世界!\r\nThis is third line.\n这里是第 4 行。New text"
        );
        assert_eq!(wrapper.lines_count(), 3);
        assert_wrapper_lines(
            &text,
            &wrapper,
            &[
                &["AAA, 世界!\r"],
                &["This is third line."],
                &["这里是第 4 行。New text"],
            ],
        );

        // Replace the first 2 lines to "This is a new line."
        let range = text.line_start_offset(0)..text.line_end_offset(1) + 1;
        let new_text = "This is a new line.\nThis is new line 2.\n";
        text.replace(range.clone(), new_text);
        wrapper._update(
            &text,
            &range,
            &Rope::from(new_text),
            &mut fake_wrap_line,
            &mut |_, _| Vec::new(),
        );
        assert_eq!(
            text.to_string(),
            "This is a new line.\nThis is new line 2.\n这里是第 4 行。New text"
        );
        assert_eq!(wrapper.lines_count(), 3);
        assert_wrapper_lines(
            &text,
            &wrapper,
            &[
                &["This is a new line."],
                &["This is new line 2."],
                &["这里是第 4 行。New text"],
            ],
        );

        // Add a new line at the end
        let range = text.len()..text.len();
        let new_text = "\nThis is a new line at the end.";
        text.replace(range.clone(), new_text);
        wrapper._update(
            &text,
            &range,
            &Rope::from(new_text),
            &mut fake_wrap_line,
            &mut |_, _| Vec::new(),
        );
        assert_eq!(
            text.to_string(),
            "This is a new line.\nThis is new line 2.\n这里是第 4 行。New text\nThis is a new line at the end."
        );
        assert_eq!(wrapper.lines_count(), 4);
        assert_wrapper_lines(
            &text,
            &wrapper,
            &[
                &["This is a new line."],
                &["This is new line 2."],
                &["这里是第 4 行。New text"],
                &["This is a new line at the end."],
            ],
        );

        // Add a new line at the beginning
        let range = 0..0;
        let new_text = "This is a new line at the beginning.\n";
        text.replace(range.clone(), new_text);
        wrapper._update(
            &text,
            &range,
            &Rope::from(new_text),
            &mut fake_wrap_line,
            &mut |_, _| Vec::new(),
        );
        assert_eq!(
            text.to_string(),
            "This is a new line at the beginning.\nThis is a new line.\nThis is new line 2.\n这里是第 4 行。New text\nThis is a new line at the end."
        );
        assert_eq!(wrapper.lines_count(), 5);
        assert_wrapper_lines(
            &text,
            &wrapper,
            &[
                &["This is a new line at the beginning."],
                &["This is a new line."],
                &["This is new line 2."],
                &["这里是第 4 行。New text"],
                &["This is a new line at the end."],
            ],
        );

        // Remove all to at least one line in `lines`.
        let range = 0..text.len();
        let new_text = "";
        text.replace(range.clone(), new_text);
        wrapper._update(
            &text,
            &range,
            &Rope::from(new_text),
            &mut fake_wrap_line,
            &mut |_, _| Vec::new(),
        );
        assert_eq!(text.to_string(), "");
        assert_eq!(wrapper.lines_count(), 1);
        assert_eq!(wrapper.line(0).unwrap().wrapped_lines.as_slice(), [0..0]);

        // Test update_all
        let range = 0..text.len();
        let new_text = "This is a full text.\nThis is a second line.";
        text.replace(range.clone(), new_text);
        wrapper._update(&text, &range, &text, &mut fake_wrap_line, &mut |_, _| {
            Vec::new()
        });
        assert_eq!(
            text.to_string(),
            "This is a full text.\nThis is a second line."
        );
        assert_eq!(wrapper.lines_count(), 2);
    }

    fn test_font() -> gpui::Font {
        gpui::Font {
            family: "Arial".into(),
            weight: FontWeight::default(),
            style: FontStyle::Normal,
            features: FontFeatures::default(),
            fallbacks: None,
        }
    }

    /// The longest-row summary stays exact when the previously-longest line is shrunk.
    #[test]
    fn test_longest_row_after_shrink() {
        let mut wrapper = TextWrapper::new(test_font(), px(14.), None);
        let mut text = Rope::from("aa\nthis is the longest line\nbb");
        wrapper._update(
            &text,
            &(0..text.len()),
            &text,
            &mut |_, _, _| vec![],
            &mut |_, _| Vec::new(),
        );
        assert_eq!(wrapper.longest_row(), 1);

        // Shrink line 1 so line 2-equivalent isn't longest.
        // Make line 0 the longest now.
        let start = text.line_start_offset(0);
        let end = text.line_end_offset(0);
        let range = start..end;
        let new_text = "a very very long first line now";
        text.replace(range.clone(), new_text);
        wrapper._update(
            &text,
            &range,
            &Rope::from(new_text),
            &mut |_, _, _| vec![],
            &mut |_, _| Vec::new(),
        );
        assert_eq!(wrapper.longest_row(), 0);
    }

    /// Editing the last line and deleting everything must keep the tree consistent.
    #[test]
    fn test_edit_last_line_and_full_delete() {
        let mut wrapper = TextWrapper::new(test_font(), px(14.), None);
        let mut text = Rope::from("one\ntwo\nthree");
        wrapper._update(
            &text,
            &(0..text.len()),
            &text,
            &mut |_, _, _| vec![],
            &mut |_, _| Vec::new(),
        );
        assert_eq!(wrapper.lines_count(), 3);

        // Replace the last line only.
        let start = text.line_start_offset(2);
        let range = start..text.len();
        let new_text = "THREE EDITED";
        text.replace(range.clone(), new_text);
        wrapper._update(
            &text,
            &range,
            &Rope::from(new_text),
            &mut |_, _, _| vec![],
            &mut |_, _| Vec::new(),
        );
        assert_eq!(wrapper.lines_count(), 3);
        assert_eq!(wrapper.line(2).unwrap().len(), "THREE EDITED".len());

        // Delete everything.
        let range = 0..text.len();
        text.replace(range.clone(), "");
        wrapper._update(
            &text,
            &range,
            &Rope::from(""),
            &mut |_, _, _| vec![],
            &mut |_, _| Vec::new(),
        );
        assert_eq!(wrapper.lines_count(), 1);
        assert_eq!(wrapper.len(), 1);
        assert_eq!(wrapper.line(0).unwrap().wrapped_lines.as_slice(), [0..0]);
    }

    #[test]
    fn test_wrap_row_buffer_line_boundaries() {
        let mut wrapper = TextWrapper::new(test_font(), px(14.), None);
        wrapper.text = Rope::from("aa\nbbbb\nc");
        wrapper.lines = SumTree::from_iter(
            vec![
                LineItem {
                    len: 2,
                    indent: 0,
                    wrapped_lines: smallvec::smallvec![0..2],
                    blocks: Vec::new(),
                    scaled_extra: px(0.),
                },
                LineItem {
                    len: 4,
                    indent: 0,
                    wrapped_lines: smallvec::smallvec![0..2, 2..4],
                    blocks: Vec::new(),
                    scaled_extra: px(0.),
                },
                LineItem {
                    len: 1,
                    indent: 0,
                    wrapped_lines: smallvec::smallvec![0..1],
                    blocks: Vec::new(),
                    scaled_extra: px(0.),
                },
            ],
            &(),
        );

        assert_eq!(wrapper.lines_count(), 3);
        assert_eq!(wrapper.len(), 4);

        assert_eq!(wrapper.buffer_line_to_first_wrap_row(0), 0);
        assert_eq!(wrapper.buffer_line_to_first_wrap_row(1), 1);
        assert_eq!(wrapper.buffer_line_to_first_wrap_row(2), 3);
        assert_eq!(wrapper.buffer_line_to_first_wrap_row(3), 4);

        assert_eq!(wrapper.buffer_line_to_wrap_row_range(0), 0..1);
        assert_eq!(wrapper.buffer_line_to_wrap_row_range(1), 1..3);
        assert_eq!(wrapper.buffer_line_to_wrap_row_range(2), 3..4);
        assert_eq!(wrapper.buffer_line_to_wrap_row_range(3), 4..4);

        assert_eq!(wrapper.wrap_row_to_buffer_line(0), 0);
        assert_eq!(wrapper.wrap_row_to_buffer_line(1), 1);
        assert_eq!(wrapper.wrap_row_to_buffer_line(2), 1);
        assert_eq!(wrapper.wrap_row_to_buffer_line(3), 2);
        assert_eq!(wrapper.wrap_row_to_buffer_line(4), 2);
    }

    #[test]
    fn test_wrap_row_queries_after_incremental_splice() {
        let mut wrapper = TextWrapper::new(test_font(), px(14.), Some(px(10.)));
        let mut text = Rope::from("aa\nbbbb\nc");
        let mut fake_wrap_line = |line: &str, _wrap_width: Pixels, _: usize| {
            if line.len() > 2 {
                vec![Boundary {
                    ix: 2,
                    next_indent: 0,
                }]
            } else {
                vec![]
            }
        };

        wrapper._update(
            &text,
            &(0..text.len()),
            &text,
            &mut fake_wrap_line,
            &mut |_, _| Vec::new(),
        );
        assert_eq!(wrapper.buffer_line_to_wrap_row_range(0), 0..1);
        assert_eq!(wrapper.buffer_line_to_wrap_row_range(1), 1..3);
        assert_eq!(wrapper.buffer_line_to_wrap_row_range(2), 3..4);

        let range = text.line_start_offset(1)..text.line_end_offset(1);
        let new_text = "dd\neeee";
        text.replace(range.clone(), new_text);
        wrapper._update(
            &text,
            &range,
            &Rope::from(new_text),
            &mut fake_wrap_line,
            &mut |_, _| Vec::new(),
        );

        assert_eq!(wrapper.lines_count(), 4);
        assert_eq!(wrapper.len(), 5);
        assert_eq!(wrapper.buffer_line_to_wrap_row_range(0), 0..1);
        assert_eq!(wrapper.buffer_line_to_wrap_row_range(1), 1..2);
        assert_eq!(wrapper.buffer_line_to_wrap_row_range(2), 2..4);
        assert_eq!(wrapper.buffer_line_to_wrap_row_range(3), 4..5);
        assert_eq!(wrapper.wrap_row_to_buffer_line(0), 0);
        assert_eq!(wrapper.wrap_row_to_buffer_line(1), 1);
        assert_eq!(wrapper.wrap_row_to_buffer_line(2), 2);
        assert_eq!(wrapper.wrap_row_to_buffer_line(3), 2);
        assert_eq!(wrapper.wrap_row_to_buffer_line(4), 3);
    }

    #[test]
    fn test_line_layout() {
        let mut line_layout = LineLayout::new();

        let line1 = ShapedLine::default().with_len(100);
        let line2 = ShapedLine::default().with_len(50);
        let wrapped_lines = smallvec::smallvec![line1, line2];
        line_layout.set_wrapped_lines(wrapped_lines);
        assert_eq!(line_layout.len(), 150);
        assert_eq!(line_layout.wrapped_lines.len(), 2);
    }

    /// A layout context whose only load-bearing field is the line height.
    fn test_last_layout(line_height: Pixels) -> LastLayout {
        LastLayout {
            document_revision: 0,
            visible_range: 0..1,
            visible_buffer_lines: vec![0],
            visible_line_byte_offsets: vec![0],
            visible_top: px(0.),
            visible_range_offset: 0..0,
            lines: Rc::new(vec![]),
            line_height,
            wrap_width: None,
            wrapping_indent: WrappingIndent::default(),
            line_number_width: px(0.),
            space_width: px(0.),
            cursor_bounds: None,
            text_align: TextAlign::Left,
            content_width: px(0.),
        }
    }

    #[test]
    fn test_position_for_index_prefers_first_leading_empty_visual_line() {
        let mut line_layout = LineLayout::new();
        line_layout.set_wrapped_lines(smallvec::smallvec![
            ShapedLine::default(),
            ShapedLine::default(),
            ShapedLine::default().with_len(3),
        ]);

        assert_eq!(
            line_layout.position_for_index(0, &test_last_layout(px(20.)), false),
            Some(point(px(0.), px(0.)))
        );
    }

    #[test]
    fn clicking_past_a_wrapped_row_keeps_the_caret_on_that_row() {
        // One buffer line wrapped into two visual rows, splitting at byte 10.
        let mut line_layout = LineLayout::new();
        line_layout.set_wrapped_lines(smallvec::smallvec![
            ShapedLine::default().with_len(10),
            ShapedLine::default().with_len(5),
        ]);
        let last_layout = test_last_layout(px(20.));

        // Clicking past the last glyph of the first row resolves to the wrap boundary, which is
        // also the first offset of the second row -- hence the affinity.
        let (ix, line_end_affinity) = line_layout
            .closest_index_for_position(point(px(999.), px(5.)), &last_layout)
            .unwrap();
        assert_eq!(ix, 10);
        assert!(line_end_affinity);

        // Carrying that affinity is what keeps the caret on the row that was clicked; dropping it
        // is the bug -- the caret shows up one row below the pointer.
        assert_eq!(
            line_layout
                .position_for_index(ix, &last_layout, line_end_affinity)
                .map(|pos| pos.y),
            Some(px(0.))
        );
        assert_eq!(
            line_layout
                .position_for_index(ix, &last_layout, false)
                .map(|pos| pos.y),
            Some(px(20.))
        );

        // The final row owns the end of the line outright, so there is nothing to disambiguate.
        let (ix, line_end_affinity) = line_layout
            .closest_index_for_position(point(px(999.), px(25.)), &last_layout)
            .unwrap();
        assert_eq!(ix, 15);
        assert!(!line_end_affinity);
    }

    #[test]
    fn a_wrap_boundary_offset_resolves_to_the_row_the_caret_is_drawn_on() {
        let mut wrapper = TextWrapper::new(test_font(), px(14.), None);
        wrapper.text = Rope::from("first line\nthis one wraps");
        wrapper.lines = SumTree::from_iter(
            vec![
                LineItem {
                    len: Rope::from("first line").len(),
                    indent: 0,
                    wrapped_lines: smallvec::smallvec![0..10],
                    blocks: Vec::new(),
                    scaled_extra: px(0.),
                },
                LineItem {
                    len: Rope::from("this one wraps").len(),
                    indent: 0,
                    wrapped_lines: smallvec::smallvec![0..9, 9..14],
                    blocks: Vec::new(),
                    scaled_extra: px(0.),
                },
            ],
            &(),
        );

        // Offset 20 is the wrap boundary of the second buffer line: 11 (line start) + 9.
        // It is the last offset of wrap row 1 and the first of wrap row 2 at the same time, so
        // only the affinity can say which row a vertical move should step away from.
        assert_eq!(
            wrapper.offset_to_display_point_with_affinity(20, true),
            WrapDisplayPoint::new(1, 0, 9)
        );
        assert_eq!(
            wrapper.offset_to_display_point_with_affinity(20, false),
            WrapDisplayPoint::new(2, 1, 0)
        );
        assert_eq!(
            wrapper.offset_to_display_point(20),
            wrapper.offset_to_display_point_with_affinity(20, false)
        );

        // An offset that is not on a boundary is unaffected either way.
        for line_end_affinity in [false, true] {
            assert_eq!(
                wrapper.offset_to_display_point_with_affinity(23, line_end_affinity),
                WrapDisplayPoint::new(2, 1, 3)
            );
        }
    }

    #[test]
    fn test_offset_to_display_point() {
        let font = gpui::Font {
            family: "Arial".into(),
            weight: FontWeight::default(),
            style: FontStyle::Normal,
            features: FontFeatures::default(),
            fallbacks: None,
        };

        let mut wrapper = TextWrapper::new(font, px(14.), None);
        wrapper.text = Rope::from(
            "Hello, 世界!\r\nThis is second line.\nThis is third line.\n这里是第 4 行。",
        );
        wrapper.lines = SumTree::from_iter(
            vec![
                // range: 0..15
                LineItem {
                    len: Rope::from("Hello, 世界!\r").len(),
                    indent: 0,
                    wrapped_lines: smallvec::smallvec![0..15],
                    blocks: Vec::new(),
                    scaled_extra: px(0.),
                },
                // range: 16..36
                LineItem {
                    len: Rope::from("This is second line.\n").len(),
                    indent: 0,
                    wrapped_lines: smallvec::smallvec![0..10, 10..20],
                    blocks: Vec::new(),
                    scaled_extra: px(0.),
                },
                // range: 37..56
                LineItem {
                    len: Rope::from("This is third line.\n").len(),
                    indent: 0,
                    wrapped_lines: smallvec::smallvec![0..9, 9..15, 15..20],
                    blocks: Vec::new(),
                    scaled_extra: px(0.),
                },
                // range: 57..79
                LineItem {
                    len: Rope::from("这里是第 4 行。").len(),
                    indent: 0,
                    wrapped_lines: smallvec::smallvec![0..22],
                    blocks: Vec::new(),
                    scaled_extra: px(0.),
                },
            ],
            &(),
        );

        assert_eq!(
            wrapper.offset_to_display_point(12),
            WrapDisplayPoint::new(0, 0, 12)
        );
        assert_eq!(
            wrapper.offset_to_display_point(15),
            WrapDisplayPoint::new(0, 0, 15)
        );

        assert_eq!(
            wrapper.offset_to_display_point(16),
            WrapDisplayPoint::new(1, 0, 0)
        );
        assert_eq!(
            wrapper.offset_to_display_point(21),
            WrapDisplayPoint::new(1, 0, 5)
        );
        assert_eq!(
            wrapper.offset_to_display_point(27),
            WrapDisplayPoint::new(2, 1, 1)
        );
        assert_eq!(
            wrapper.offset_to_display_point(37),
            WrapDisplayPoint::new(3, 0, 0)
        );
        assert_eq!(
            wrapper.offset_to_display_point(54),
            WrapDisplayPoint::new(5, 2, 2)
        );
        assert_eq!(
            wrapper.offset_to_display_point(59),
            WrapDisplayPoint::new(6, 0, 2)
        );

        assert_eq!(
            wrapper.display_point_to_offset(WrapDisplayPoint::new(6, 0, 2)),
            59
        );
        assert_eq!(
            wrapper.display_point_to_offset(WrapDisplayPoint::new(5, 2, 2)),
            54
        );
        assert_eq!(
            wrapper.display_point_to_offset(WrapDisplayPoint::new(3, 0, 0)),
            37
        );
        assert_eq!(
            wrapper.display_point_to_offset(WrapDisplayPoint::new(2, 1, 1)),
            27
        );
        assert_eq!(
            wrapper.display_point_to_offset(WrapDisplayPoint::new(1, 0, 5)),
            21
        );
        assert_eq!(
            wrapper.display_point_to_offset(WrapDisplayPoint::new(1, 0, 0)),
            16
        );
        assert_eq!(
            wrapper.display_point_to_offset(WrapDisplayPoint::new(0, 0, 15)),
            15
        );
    }

    #[test]
    fn test_wrapping_indent_same_keeps_indent_reserved() {
        let mut wrapper = TextWrapper::new(test_font(), px(14.0), Some(px(10.)));
        wrapper.wrapping_indent = WrappingIndent::Same;
        let text = Rope::from("  abcdefghijklmnopqrstuv");
        let mut fake_wrap_line = |line: &str, _wrap_width: Pixels, _: usize| {
            if line.starts_with(' ') {
                vec![Boundary {
                    ix: 5,
                    next_indent: 2,
                }]
            } else {
                let mut boundaries = vec![];
                let mut i = 8;
                while i < line.len() {
                    boundaries.push(Boundary {
                        ix: i,
                        next_indent: 0,
                    });
                    i += 8;
                }
                boundaries
            }
        };

        wrapper._update(
            &text,
            &(0..text.len()),
            &text,
            &mut fake_wrap_line,
            &mut |_, _| Vec::new(),
        );

        let line = wrapper.line(0).unwrap();
        assert_eq!(line.indent, 2);
        assert_eq!(line.wrapped_lines.as_slice(), [0..5, 5..24]);
    }

    #[test]
    fn test_wrapping_indent_none_continuation_lines_wrapped_at_full_width() {
        let mut wrapper = TextWrapper::new(test_font(), px(14.0), Some(px(10.)));
        wrapper.wrapping_indent = WrappingIndent::None;
        let text = Rope::from("  abcdefghijklmnopqrstuv");
        let mut fake_wrap_line = |line: &str, _wrap_width: Pixels, _: usize| {
            if line.starts_with(' ') {
                vec![Boundary {
                    ix: 5,
                    next_indent: 2,
                }]
            } else {
                let mut boundaries = vec![];
                let mut i = 8;
                while i < line.len() {
                    boundaries.push(Boundary {
                        ix: i,
                        next_indent: 0,
                    });
                    i += 8;
                }
                boundaries
            }
        };

        wrapper._update(
            &text,
            &(0..text.len()),
            &text,
            &mut fake_wrap_line,
            &mut |_, _| Vec::new(),
        );

        let line = wrapper.line(0).unwrap();
        assert_eq!(line.indent, 0);
        assert_eq!(line.wrapped_lines.as_slice(), [0..5, 5..13, 13..21, 21..24]);
    }

    #[test]
    fn test_wrap_indent_offsets_continuation_lines() {
        let mut line_layout = LineLayout::new();
        line_layout.set_wrapped_lines(smallvec::smallvec![
            ShapedLine::default().with_len(5),
            ShapedLine::default().with_len(10),
        ]);

        line_layout = line_layout.wrap_indent(px(20.0));

        let last_layout = LastLayout {
            document_revision: 0,
            visible_range: 0..1,
            visible_buffer_lines: vec![0],
            visible_line_byte_offsets: vec![0],
            visible_top: px(0.),
            visible_range_offset: 0..0,
            lines: Rc::new(vec![]),
            line_height: px(20.0),
            wrap_width: Some(px(10.)),
            wrapping_indent: WrappingIndent::Same,
            line_number_width: px(0.),
            space_width: px(0.),
            cursor_bounds: None,
            text_align: TextAlign::Left,
            content_width: px(0.),
        };

        assert_eq!(
            line_layout.position_for_index(0, &last_layout, false),
            Some(point(px(0.), px(0.))),
        );

        assert_eq!(
            line_layout.position_for_index(6, &last_layout, false),
            Some(point(px(20.), px(20.))),
        )
    }
}
