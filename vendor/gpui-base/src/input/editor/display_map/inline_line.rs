//! A visual row whose offsets remain in source UTF-8 bytes.
use gpui::{
    App, Pixels, Point, ReorderedLine, ShapedLine, SharedString, TextAlign, Window, point, px,
};
use std::ops::{Deref, Range};

/// A shaped line whose caret positions also hold for right-to-left text.
pub(crate) struct CaretLine {
    line: ShapedLine,
    reordered: Option<ReorderedLine>,
}

impl From<ShapedLine> for CaretLine {
    fn from(line: ShapedLine) -> Self {
        Self {
            reordered: line.reordered(),
            line,
        }
    }
}

impl Deref for CaretLine {
    type Target = ShapedLine;

    fn deref(&self) -> &ShapedLine {
        &self.line
    }
}

impl CaretLine {
    fn starts_right(&self) -> bool {
        self.reordered
            .as_ref()
            .is_some_and(ReorderedLine::starts_right)
    }

    /// The x position of a caret at each letter, and the index of the letter. Reads the glyphs
    /// once: `x_for_index` for each letter would read them all every time.
    fn caret_stops(&self) -> Vec<(Pixels, usize)> {
        if let Some(line) = &self.reordered {
            return line.caret_stops().collect();
        }
        let mut glyphs = self.line.runs.iter().flat_map(|run| &run.glyphs).peekable();
        self.line
            .text
            .char_indices()
            .map(|(ix, _)| {
                while glyphs.next_if(|glyph| glyph.index < ix).is_some() {}
                let x = glyphs
                    .peek()
                    .map_or(self.line.width, |glyph| glyph.position.x);
                (x, ix)
            })
            .collect()
    }

    fn x_for_index(&self, ix: usize) -> Pixels {
        self.reordered
            .as_ref()
            .map_or_else(|| self.line.x_for_index(ix), |line| line.caret_x(ix))
    }

    fn closest_index_for_x(&self, x: Pixels) -> usize {
        self.reordered.as_ref().map_or_else(
            || self.line.closest_index_for_x(x),
            |line| line.caret_index(x),
        )
    }

    fn index_for_x(&self, x: Pixels) -> Option<usize> {
        match &self.reordered {
            Some(line) => line.index_at(x),
            None => self.line.index_for_x(x),
        }
    }

    fn spans(&self, range: Range<usize>) -> Vec<Range<Pixels>> {
        match &self.reordered {
            Some(line) => line.spans(range),
            None => vec![self.x_for_index(range.start)..self.x_for_index(range.end)],
        }
    }
}

pub(crate) struct InlineFragment {
    pub(crate) range: Range<usize>,
    pub(crate) x: Pixels,
    pub(crate) width: Pixels,
    pub(crate) text: Option<CaretLine>,
    pub(crate) placement: Option<(Pixels, Pixels)>,
}

pub(crate) struct InputLine {
    pub(crate) len: usize,
    pub(crate) width: Pixels,
    pub(crate) text: SharedString,
    pub(crate) height: Option<Pixels>,
    pub(crate) inline_offset: Pixels,
    content: Content,
}
// Keep the ordinary shaped row inline: boxing it would add an allocation to
// every existing plain-text row. Only token rows allocate fragment storage.
#[allow(clippy::large_enum_variant)]
enum Content {
    Text(CaretLine),
    Inline(Vec<InlineFragment>),
}
impl From<ShapedLine> for InputLine {
    fn from(line: ShapedLine) -> Self {
        Self {
            len: line.len,
            width: line.width,
            text: line.text.clone(),
            height: None,
            inline_offset: px(0.),
            content: Content::Text(line.into()),
        }
    }
}
impl InputLine {
    pub(crate) fn inline(text: SharedString, fragments: Vec<InlineFragment>) -> Self {
        let width = fragments.last().map_or(px(0.), |f| f.x + f.width);
        Self {
            len: text.len(),
            text,
            width,
            height: None,
            inline_offset: px(0.),
            content: Content::Inline(fragments),
        }
    }
    pub(crate) fn with_height(mut self, height: Option<Pixels>) -> Self {
        self.height = height;
        self
    }
    #[cfg(test)]
    pub(crate) fn fragments(&self) -> Option<&[InlineFragment]> {
        match &self.content {
            Content::Inline(fragments) => Some(fragments),
            Content::Text(_) => None,
        }
    }
    pub(crate) fn with_inline_offset(mut self, inline_offset: Pixels) -> Self {
        self.inline_offset = inline_offset;
        self
    }
    pub(crate) fn x_for_index(&self, ix: usize) -> Pixels {
        match &self.content {
            Content::Text(line) => line.x_for_index(ix),
            Content::Inline(fragments) => {
                for f in fragments {
                    if ix < f.range.end {
                        return f.x
                            + f.text.as_ref().map_or(
                                if ix <= f.range.start { px(0.) } else { f.width },
                                |line| line.x_for_index(ix.saturating_sub(f.range.start)),
                            );
                    }
                }
                // The end of a right-to-left piece is its left edge.
                fragments.last().map_or(self.width, |f| {
                    let end = f
                        .text
                        .as_ref()
                        .map_or(f.width, |line| line.x_for_index(line.len));
                    f.x + end
                })
            }
        }
    }
    /// Whether the row holds right-to-left text.
    pub(crate) fn is_reordered(&self) -> bool {
        match &self.content {
            Content::Text(line) => line.reordered.is_some(),
            Content::Inline(fragments) => fragments
                .iter()
                .filter_map(|f| f.text.as_ref())
                .any(|line| line.reordered.is_some()),
        }
    }
    /// The places a caret can take in this row, from left to right as they are drawn.
    pub(crate) fn caret_stops(&self, with_end: bool) -> Vec<(Pixels, usize)> {
        let mut stops = match &self.content {
            Content::Text(line) => line.caret_stops(),
            Content::Inline(fragments) => fragments
                .iter()
                .flat_map(|f| {
                    let letters = f
                        .text
                        .as_ref()
                        .map_or(vec![(px(0.), 0)], CaretLine::caret_stops);
                    letters
                        .into_iter()
                        .map(|(x, ix)| (f.x + x, f.range.start + ix))
                })
                .collect(),
        };
        if with_end {
            stops.push((self.x_for_index(self.len), self.len));
        }
        stops.sort_unstable();
        stops
    }
    /// Whether the row is read from its right edge. Several pieces are placed from the left.
    pub(crate) fn starts_right(&self) -> bool {
        match &self.content {
            Content::Text(line) => line.starts_right(),
            Content::Inline(fragments) => match fragments.as_slice() {
                [
                    InlineFragment {
                        text: Some(line), ..
                    },
                ] => line.starts_right(),
                _ => false,
            },
        }
    }
    /// How far the rows below this one are indented to line up with the text at `ix`. Negative in
    /// a row that starts on the right, where the indent is on that side.
    pub(crate) fn indent_width(&self, ix: usize) -> Pixels {
        if self.starts_right() {
            self.x_for_index(ix) - self.width
        } else {
            self.x_for_index(ix) - self.x_for_index(0)
        }
    }
    /// The stretches that a range takes in this row, from left to right. Only right-to-left
    /// text can take more than one.
    pub(crate) fn spans(&self, range: Range<usize>) -> Vec<Range<Pixels>> {
        let fragments = match &self.content {
            Content::Text(line) => return line.spans(range),
            Content::Inline(fragments) => fragments,
        };
        let is_reordered =
            |f: &InlineFragment| f.text.as_ref().is_some_and(|line| line.reordered.is_some());
        if !fragments.iter().any(is_reordered) {
            return vec![self.x_for_index(range.start)..self.x_for_index(range.end)];
        }
        let mut spans: Vec<Range<Pixels>> = Vec::new();
        for f in fragments {
            let start = range.start.max(f.range.start);
            let end = range.end.min(f.range.end);
            if start >= end {
                continue;
            }
            let parts = match &f.text {
                Some(line) => line.spans(start - f.range.start..end - f.range.start),
                None => vec![px(0.)..f.width],
            };
            for part in parts {
                let part = f.x + part.start..f.x + part.end;
                match spans.last_mut() {
                    Some(last) if last.end == part.start => last.end = part.end,
                    _ => spans.push(part),
                }
            }
        }
        spans
    }
    pub(crate) fn closest_index_for_x(&self, x: Pixels) -> usize {
        match &self.content {
            Content::Text(line) => line.closest_index_for_x(x),
            Content::Inline(fragments) => {
                for f in fragments {
                    if x <= f.x + f.width {
                        return f.text.as_ref().map_or(
                            if x - f.x < f.width / 2. {
                                f.range.start
                            } else {
                                f.range.end
                            },
                            |line| f.range.start + line.closest_index_for_x(x - f.x),
                        );
                    }
                }
                match fragments.as_slice() {
                    [
                        InlineFragment {
                            text: Some(line), ..
                        },
                    ] => line.closest_index_for_x(x),
                    _ => self.len,
                }
            }
        }
    }
    pub(crate) fn index_for_x(&self, x: Pixels) -> Option<usize> {
        match &self.content {
            Content::Text(line) => line.index_for_x(x),
            Content::Inline(_) => {
                (x >= px(0.) && x <= self.width).then(|| self.closest_index_for_x(x))
            }
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn paint(
        &self,
        pos: Point<Pixels>,
        height: Pixels,
        align: TextAlign,
        width: Option<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.paint_pass(pos, height, align, width, false, window, cx);
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn paint_background(
        &self,
        pos: Point<Pixels>,
        height: Pixels,
        align: TextAlign,
        width: Option<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.paint_pass(pos, height, align, width, true, window, cx);
    }
    #[allow(clippy::too_many_arguments)]
    fn paint_pass(
        &self,
        pos: Point<Pixels>,
        height: Pixels,
        align: TextAlign,
        width: Option<Pixels>,
        background: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let paint =
            |line: &ShapedLine, pos, height, align, width, window: &mut Window, cx: &mut App| {
                if background {
                    let _ = line.paint_background(pos, height, align, width, window, cx);
                } else {
                    let _ = line.paint(pos, height, align, width, window, cx);
                }
            };
        match &self.content {
            Content::Text(line) => paint(line, pos, height, align, width, window, cx),
            Content::Inline(fragments) => {
                let remaining = (width.unwrap_or(self.width) - self.width).max(px(0.));
                let offset = match align {
                    TextAlign::Right => remaining,
                    TextAlign::Center => remaining / 2.,
                    _ => px(0.),
                };
                for f in fragments {
                    if let Some(line) = &f.text {
                        let (y, height) = f.placement.unwrap_or((px(0.), height));
                        paint(
                            line,
                            pos + point(offset + f.x, y),
                            height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    }
                }
            }
        }
    }
}
