use std::ops::Range;

use smallvec::SmallVec;
use unicode_bidi::BidiInfo;
use unicode_segmentation::UnicodeSegmentation;

use super::line_layout::{LineLayout, ShapedGlyph, ShapedRun, WrapBoundary, wrap_points};
use crate::{FontId, Pixels, point, px};

/// `gpui-pre-wgpu`, the shaper on Linux, puts the marks of a letter after it. A mark further left
/// than its letter then does not move the edge of the letter. Other shapers can put it before.
const LETTER_BEFORE_MARKS: bool = cfg!(any(target_os = "linux", target_os = "freebsd"));

struct ReadingGlyph<'a> {
    font_id: FontId,
    glyph: &'a ShapedGlyph,
    visual_position: usize,
    advance: Pixels,
}

pub(super) struct ReorderedRows {
    pub(super) layout: LineLayout,
    pub(super) wrap_boundaries: SmallVec<[WrapBoundary; 1]>,
    pub(super) glyph_boxes: GlyphBoxes,
}

#[derive(Debug, Clone)]
struct GlyphBox {
    index: usize,
    row: usize,
    left: Pixels,
    right: Pixels,
    rtl: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct GlyphBoxes {
    visual: Vec<GlyphBox>,
    row_starts: SmallVec<[usize; 1]>,
    line_end: usize,
    starts_right: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RowSpan {
    pub(crate) row: usize,
    pub(crate) left: Pixels,
    pub(crate) right: Pixels,
}

impl GlyphBoxes {
    pub(super) fn row_start(&self, row: usize) -> Option<usize> {
        self.row_starts.get(row).copied()
    }

    /// Gives each letter of a ligature, like the two of لا, an equal part of its box.
    fn split_ligatures(&mut self, text: &str) {
        let mut box_starts: Vec<usize> = self.visual.iter().map(|glyph| glyph.index).collect();
        box_starts.sort_unstable();
        let mut letters: Vec<(usize, usize)> = text
            .grapheme_indices(true)
            .map(|(index, _)| {
                let following = box_starts.partition_point(|start| *start <= index);
                (
                    following.checked_sub(1).map_or(index, |ix| box_starts[ix]),
                    index,
                )
            })
            .collect();
        if letters.len() == self.visual.len() {
            return;
        }
        letters.sort_unstable();
        self.visual = std::mem::take(&mut self.visual)
            .into_iter()
            .flat_map(|glyph| {
                let start = letters.partition_point(|(owner, _)| *owner < glyph.index);
                let end = letters.partition_point(|(owner, _)| *owner <= glyph.index);
                let mut parts: Vec<usize> = letters[start..end].iter().map(|(_, ix)| *ix).collect();
                if parts.is_empty() {
                    parts.push(glyph.index);
                }
                if glyph.rtl {
                    parts.reverse();
                }
                let count = parts.len();
                let width = (glyph.right - glyph.left) / count as f32;
                parts
                    .into_iter()
                    .enumerate()
                    .map(move |(place, index)| GlyphBox {
                        index,
                        left: glyph.left + width * place as f32,
                        right: if place + 1 == count {
                            glyph.right
                        } else {
                            glyph.left + width * (place + 1) as f32
                        },
                        ..glyph.clone()
                    })
            })
            .collect();
    }

    fn row_end(&self, row: usize) -> usize {
        self.row_start(row + 1).unwrap_or(self.line_end)
    }

    fn row(&self, row: usize) -> impl Iterator<Item = &GlyphBox> {
        self.visual.iter().filter(move |glyph| glyph.row == row)
    }

    pub(super) fn caret_index(&self, row: usize, x: Pixels) -> usize {
        let row_start = self.row_start(row).unwrap_or(self.line_end);
        let row_end = self.row_end(row);
        let (left_end, right_end) = if self.starts_right {
            (row_end, row_start)
        } else {
            (row_start, row_end)
        };
        if self.row(row).next().is_none_or(|first| x < first.left) {
            return left_end;
        }
        let Some(glyph) = self.row(row).find(|glyph| x < glyph.right) else {
            return right_end;
        };
        let in_left_half = x < (glyph.left + glyph.right) / 2.;
        if in_left_half != glyph.rtl {
            return glyph.index;
        }
        self.row(row)
            .map(|other| other.index)
            .filter(|index| *index > glyph.index)
            .min()
            .unwrap_or(row_end)
    }

    pub(super) fn ends_inside(&self, range: Range<usize>) -> Option<[(usize, Pixels); 2]> {
        let first = self
            .visual
            .iter()
            .filter(|glyph| glyph.index <= range.start)
            .max_by_key(|glyph| glyph.index)?;
        let last = self
            .visual
            .iter()
            .filter(|glyph| glyph.index < range.end)
            .max_by_key(|glyph| glyph.index)?;
        let quarter = |glyph: &GlyphBox, from_left: bool| {
            let inset = (glyph.right - glyph.left) / 4.;
            let x = if from_left {
                glyph.left + inset
            } else {
                glyph.right - inset
            };
            (glyph.row, x)
        };
        Some([quarter(first, !first.rtl), quarter(last, last.rtl)])
    }

    pub(super) fn caret_x(&self, row: usize, index: usize) -> Option<Pixels> {
        let after_last = index >= self.row_end(row);
        let glyph = self
            .row(row)
            .filter(|glyph| glyph.index <= index)
            .max_by_key(|glyph| glyph.index)?;
        Some(if after_last == glyph.rtl {
            glyph.left
        } else {
            glyph.right
        })
    }

    pub(super) fn spans(&self, range: Range<usize>) -> Vec<RowSpan> {
        let mut spans: Vec<RowSpan> = Vec::new();
        for glyph in self
            .visual
            .iter()
            .filter(|glyph| range.contains(&glyph.index))
        {
            match spans.last_mut() {
                Some(span) if span.row == glyph.row && span.right == glyph.left => {
                    span.right = glyph.right;
                }
                _ => spans.push(RowSpan {
                    row: glyph.row,
                    left: glyph.left,
                    right: glyph.right,
                }),
            }
        }
        spans
    }
}

/// Caret positions and selection of one unwrapped line that holds right-to-left text.
#[derive(Debug, Clone)]
pub struct ReorderedLine {
    glyph_boxes: GlyphBoxes,
    /// The x position of a caret at each letter and at the end, in the order of the text.
    caret_stops: Vec<(Pixels, usize)>,
}

impl ReorderedLine {
    pub(super) fn new(layout: &LineLayout, text: &str) -> Option<Self> {
        if text.is_ascii() || text.len() != layout.len || !text.chars().any(is_right_to_left) {
            return None;
        }
        let mut glyph_boxes = wrap_in_reading_order(layout, text, None, None).glyph_boxes;
        glyph_boxes.split_ligatures(text);
        let caret_stops = caret_stops(&glyph_boxes, text);
        Some(Self {
            glyph_boxes,
            caret_stops,
        })
    }

    /// Whether the line is read from its right edge.
    pub fn starts_right(&self) -> bool {
        self.glyph_boxes.starts_right
    }

    /// The x position of a caret at each letter, and the index of the letter.
    pub fn caret_stops(&self) -> impl Iterator<Item = (Pixels, usize)> {
        let letters = self.caret_stops.len().saturating_sub(1);
        self.caret_stops[..letters].iter().copied()
    }

    /// The x position of a caret at the given index.
    pub fn caret_x(&self, index: usize) -> Pixels {
        let following = self.caret_stops.partition_point(|(_, stop)| *stop <= index);
        let stop = following.saturating_sub(1);
        self.caret_stops.get(stop).map_or(px(0.), |(x, _)| *x)
    }

    /// The caret index drawn closest to the given x coordinate. Beside the line it is the
    /// start or the end of the text, also where a word of the other direction is drawn there.
    pub fn caret_index(&self, x: Pixels) -> usize {
        let boxes = &self.glyph_boxes.visual;
        let is_left = boxes.first().is_none_or(|first| x < first.left);
        if is_left || boxes.last().is_none_or(|last| x >= last.right) {
            return self.glyph_boxes.caret_index(0, x);
        }
        self.caret_stops
            .iter()
            .min_by_key(|(stop, _)| (*stop - x).abs())
            .map_or(0, |(_, index)| *index)
    }

    /// The index of the character at the given x coordinate.
    pub fn index_at(&self, x: Pixels) -> Option<usize> {
        self.glyph_boxes
            .row(0)
            .find(|glyph| (glyph.left..glyph.right).contains(&x))
            .map(|glyph| glyph.index)
    }

    /// The stretches that the characters of a range take, from left to right.
    pub fn spans(&self, range: Range<usize>) -> Vec<Range<Pixels>> {
        self.glyph_boxes
            .spans(range)
            .into_iter()
            .map(|span| span.left..span.right)
            .collect()
    }
}

/// Where two directions meet, the end of one letter and the start of the next are drawn apart.
/// The caret stands at the letter of the embedded text, like the English word in a Persian
/// line: both ends of the word then have a place of their own.
fn caret_stops(glyph_boxes: &GlyphBoxes, text: &str) -> Vec<(Pixels, usize)> {
    let bidi = BidiInfo::new(text, None);
    let levels: Vec<_> = bidi
        .paragraphs
        .iter()
        .flat_map(|paragraph| {
            let range = paragraph.range.clone();
            bidi.reordered_levels(paragraph, range.clone())[range].to_vec()
        })
        .collect();
    let start_of = |glyph: &GlyphBox| if glyph.rtl { glyph.right } else { glyph.left };
    let end_of = |glyph: &GlyphBox| if glyph.rtl { glyph.left } else { glyph.right };
    let mut letters: Vec<_> = glyph_boxes.visual.iter().collect();
    letters.sort_unstable_by_key(|glyph| glyph.index);
    let mut stops = Vec::with_capacity(letters.len() + 1);
    let mut previous: Option<&GlyphBox> = None;
    for glyph in letters {
        let x = match previous {
            Some(previous) if levels[previous.index] > levels[glyph.index] => end_of(previous),
            _ => start_of(glyph),
        };
        stops.push((x, glyph.index));
        previous = Some(glyph);
    }
    stops.push((previous.map_or(px(0.), end_of), text.len()));
    stops
}

/// Whether text with these characters is read from the right, by its first letter that has a
/// direction. `None` without such a letter.
pub fn reads_from_right(characters: impl IntoIterator<Item = char>) -> Option<bool> {
    use unicode_bidi::BidiClass::{AL, L, R};
    characters
        .into_iter()
        .find_map(|character| match unicode_bidi::bidi_class(character) {
            L => Some(false),
            R | AL => Some(true),
            _ => None,
        })
}

fn is_right_to_left(character: char) -> bool {
    use unicode_bidi::BidiClass::{AL, R, RLE, RLI, RLO};
    matches!(
        unicode_bidi::bidi_class(character),
        R | AL | RLE | RLI | RLO
    )
}

pub(super) fn wrap_in_reading_order(
    unwrapped: &LineLayout,
    text: &str,
    wrap_width: Option<Pixels>,
    max_lines: Option<usize>,
) -> ReorderedRows {
    let glyphs = glyphs_in_reading_order(unwrapped);
    let cluster_starts: Vec<usize> = text
        .grapheme_indices(true)
        .map(|(start, _)| start)
        .collect();
    let wraps = wrap_width.map_or_else(SmallVec::new, |wrap_width| {
        let mut wraps = row_starts(
            &glyphs,
            text,
            &cluster_starts,
            unwrapped.width,
            wrap_width,
            max_lines,
        );
        wraps.dedup();
        wraps
    });
    let bidi = BidiInfo::new(text, None);
    let mut rows = RowBuilder::new(unwrapped, &bidi, cluster_starts);
    if wraps.is_empty() {
        rows.set_row_directions(&direction_runs(&bidi, 0..unwrapped.len));
        rows.push(glyphs_in_visual_order(&glyphs, 0..unwrapped.len));
        return rows.finish();
    }

    let mut row_start = 0;
    for row_end in wraps.into_iter().chain([unwrapped.len]) {
        if row_start > 0 {
            rows.start_next_row(row_start);
        }
        let direction_runs = direction_runs(&bidi, row_start..row_end);
        rows.set_row_directions(&direction_runs);
        let visual_glyphs = direction_runs
            .iter()
            .flat_map(|run| glyphs_in_visual_order(&glyphs, run.range.clone()))
            .collect();
        rows.push(visual_glyphs);
        row_start = row_end;
    }
    rows.finish()
}

fn row_starts(
    glyphs: &[ReadingGlyph],
    text: &str,
    cluster_starts: &[usize],
    line_width: Pixels,
    wrap_width: Pixels,
    max_lines: Option<usize>,
) -> SmallVec<[usize; 1]> {
    let mut next_x = px(0.);
    let mut previous_index = None;
    let positions = glyphs.iter().filter_map(|reading| {
        let x = next_x;
        next_x += reading.advance;
        if previous_index.replace(reading.glyph.index) == Some(reading.glyph.index) {
            return None;
        }
        cluster_starts.binary_search(&reading.glyph.index).ok()?;
        let character = text[reading.glyph.index..].chars().next()?;
        Some((reading.glyph.index, character, x))
    });
    wrap_points(positions, 0, line_width, wrap_width, max_lines)
}

fn glyphs_in_reading_order(layout: &LineLayout) -> Vec<ReadingGlyph<'_>> {
    let mut visual = layout
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter().map(move |glyph| (run.font_id, glyph)))
        .collect::<Vec<_>>();
    if layout.is_shaped_from_the_right() {
        visual.reverse();
    }
    let left_edge = visual.first().map_or(px(0.), |(_, glyph)| glyph.position.x);
    let right_edges = visual
        .iter()
        .skip(1)
        .map(|(_, glyph)| glyph.position.x)
        .chain([left_edge + layout.width]);
    let mut glyphs = visual
        .iter()
        .zip(right_edges)
        .enumerate()
        .map(
            |(visual_position, (&(font_id, glyph), right_edge))| ReadingGlyph {
                font_id,
                glyph,
                visual_position,
                advance: right_edge - glyph.position.x,
            },
        )
        .collect::<Vec<_>>();
    glyphs.sort_by_key(|reading| reading.glyph.index);
    glyphs
}

struct DirectionRun {
    range: Range<usize>,
    rtl: bool,
}

fn direction_runs(bidi: &BidiInfo, row: Range<usize>) -> Vec<DirectionRun> {
    let mut direction_runs = Vec::new();
    for paragraph in &bidi.paragraphs {
        let start = paragraph.range.start.max(row.start);
        let end = paragraph.range.end.min(row.end);
        if start < end {
            let (levels, ranges) = bidi.visual_runs(paragraph, start..end);
            direction_runs.extend(ranges.into_iter().map(|range| DirectionRun {
                rtl: levels[range.start].is_rtl(),
                range,
            }));
        }
    }
    direction_runs
}

fn glyphs_in_visual_order<'a, 'b>(
    glyphs: &'b [ReadingGlyph<'a>],
    range: Range<usize>,
) -> Vec<&'b ReadingGlyph<'a>> {
    let start = glyphs.partition_point(|reading| reading.glyph.index < range.start);
    let end = glyphs.partition_point(|reading| reading.glyph.index < range.end);
    let mut members = glyphs[start..end].iter().collect::<Vec<_>>();
    members.sort_by_key(|reading| reading.visual_position);
    members
}

struct RowBuilder {
    rtl_ranges: Vec<Range<usize>>,
    cluster_starts: Vec<usize>,
    layout: LineLayout,
    wrap_boundaries: SmallVec<[WrapBoundary; 1]>,
    glyph_boxes: GlyphBoxes,
    row_x: Pixels,
    next_x: Pixels,
}

impl RowBuilder {
    fn new(unwrapped: &LineLayout, bidi: &BidiInfo, cluster_starts: Vec<usize>) -> Self {
        Self {
            rtl_ranges: Vec::new(),
            cluster_starts,
            layout: LineLayout {
                font_size: unwrapped.font_size,
                width: unwrapped.width,
                ascent: unwrapped.ascent,
                descent: unwrapped.descent,
                runs: Vec::with_capacity(unwrapped.runs.len()),
                len: unwrapped.len,
            },
            wrap_boundaries: SmallVec::new(),
            glyph_boxes: GlyphBoxes {
                visual: Vec::new(),
                row_starts: SmallVec::from_elem(0, 1),
                line_end: unwrapped.len,
                starts_right: bidi
                    .paragraphs
                    .first()
                    .is_some_and(|paragraph| paragraph.level.is_rtl()),
            },
            row_x: px(0.),
            next_x: px(0.),
        }
    }

    fn start_next_row(&mut self, row_start: usize) {
        self.wrap_boundaries.push(WrapBoundary {
            run_ix: self.layout.runs.len(),
            glyph_ix: 0,
        });
        self.glyph_boxes.row_starts.push(row_start);
        self.row_x = self.next_x;
    }

    fn set_row_directions(&mut self, direction_runs: &[DirectionRun]) {
        self.rtl_ranges = direction_runs
            .iter()
            .filter(|run| run.rtl)
            .map(|run| run.range.clone())
            .collect();
        self.rtl_ranges.sort_by_key(|range| range.start);
    }

    fn is_rtl(&self, index: usize) -> bool {
        let following = self
            .rtl_ranges
            .partition_point(|range| range.start <= index);
        following
            .checked_sub(1)
            .is_some_and(|range| self.rtl_ranges[range].contains(&index))
    }

    fn push(&mut self, glyphs: Vec<&ReadingGlyph>) {
        let first_run_of_row = self
            .wrap_boundaries
            .last()
            .map_or(0, |boundary| boundary.run_ix);
        for reading in glyphs {
            let index = reading.glyph.index;
            let left = self.next_x;
            self.next_x += reading.advance;
            self.push_box(index, left);
            let glyph = ShapedGlyph {
                position: point(left, reading.glyph.position.y),
                ..reading.glyph.clone()
            };
            let run_count = self.layout.runs.len();
            match self.layout.runs.last_mut() {
                Some(run) if run.font_id == reading.font_id && run_count > first_run_of_row => {
                    run.glyphs.push(glyph);
                }
                _ => self.layout.runs.push(ShapedRun {
                    font_id: reading.font_id,
                    glyphs: vec![glyph],
                }),
            }
        }
    }

    fn cluster_start(&self, index: usize) -> usize {
        let following = self
            .cluster_starts
            .partition_point(|cluster_start| *cluster_start <= index);
        let row_start = self.glyph_boxes.row_starts.last().copied().unwrap_or(0);
        following
            .checked_sub(1)
            .map_or(index, |cluster| self.cluster_starts[cluster])
            .max(row_start)
    }

    fn push_box(&mut self, glyph_index: usize, left: Pixels) {
        let index = self.cluster_start(glyph_index);
        let row = self.wrap_boundaries.len();
        let left = left - self.row_x;
        let right = self.next_x - self.row_x;
        let rtl = self.is_rtl(index);
        match self.glyph_boxes.visual.as_mut_slice() {
            [before @ .., cluster] if cluster.row == row && cluster.index == index => {
                cluster.right = right;
                if !LETTER_BEFORE_MARKS && left < cluster.left {
                    cluster.left = left;
                    if let Some(neighbor) = before.last_mut().filter(|other| other.row == row) {
                        neighbor.right = left;
                    }
                }
            }
            _ => self.glyph_boxes.visual.push(GlyphBox {
                index,
                row,
                left,
                right,
                rtl,
            }),
        }
    }

    fn finish(self) -> ReorderedRows {
        ReorderedRows {
            layout: self.layout,
            wrap_boundaries: self.wrap_boundaries,
            glyph_boxes: self.glyph_boxes,
        }
    }
}
