//! Markdown mode: what was typed as Markdown becomes formatting when the message is sent.
//! Formatting the draft already has stays, as in an edit of a sent message.

use super::*;

use super::html::{
    BlockRules, MarkdownBlock, TextRun, Typed, markdown_blocks, parse_mapped, table_line,
};
use super::lines::{marker_len, overlaps};

use std::ops::Range;

use crate::mentions::MentionInput;
use crate::table::Table;

/// A line with each part the parser must not look into (code, links, emoji, images, mentions)
/// replaced by one placeholder.
struct MaskedLine<'a> {
    line: &'a DraftLine,
    text: String,
    /// Where each placeholder sits in `text`, and what it stands for in the line.
    atoms: Vec<(usize, Range<usize>)>,
    has_mention: bool,
    /// What the user wrote of `text`.
    typed: Typed,
}

/// A link the app made from the URL it covers. The parser makes it again, so it must not hide
/// the URL of a typed `[label](url)`.
fn is_auto_link(line: &DraftLine, mark: &Mark) -> bool {
    matches!(&mark.kind, MarkKind::Link(url)
        if line.content.get(mark.range.clone()).and_then(link_url).as_ref() == Some(url))
}

impl<'a> MaskedLine<'a> {
    /// `None` when a placeholder in the text stands for nothing.
    fn new(
        line: &'a DraftLine,
        mentions: Vec<Range<usize>>,
        typed: Option<Range<usize>>,
    ) -> Option<Self> {
        let has_mention = !mentions.is_empty();
        let mut hidden = mentions;
        hidden.extend(
            line.marks
                .iter()
                .filter(|mark| {
                    matches!(
                        mark.kind,
                        MarkKind::Code | MarkKind::Link(_) | MarkKind::CustomEmoji(_)
                    ) && !is_auto_link(line, mark)
                })
                .map(|mark| mark.range.clone()),
        );
        // An image right behind a URL must not become part of the link.
        hidden.extend(
            line.content
                .match_indices(OBJECT_MARK)
                .map(|(at, image)| at..at + image.len()),
        );
        hidden.sort_by_key(|range| (range.start, range.end));
        let mut masked = MaskedLine {
            line,
            text: String::with_capacity(line.content.len()),
            atoms: Vec::new(),
            has_mention,
            typed: Typed(None),
        };
        let mut copied = 0;
        let mut hidden = hidden.into_iter().peekable();
        while let Some(mut atom) = hidden.next() {
            while let Some(next) = hidden.next_if(|next| next.start < atom.end) {
                atom.end = atom.end.max(next.end);
            }
            masked.copy(copied..atom.start)?;
            masked.atoms.push((masked.text.len(), atom.clone()));
            masked.text.push(CUSTOM_EMOJI_MARK);
            copied = atom.end;
        }
        masked.copy(copied..line.content.len())?;
        masked.typed.0 =
            typed.map(|typed| masked.offset(typed.start, false)..masked.offset(typed.end, true));
        Some(masked)
    }

    /// Where an offset of the line is in `text`; one inside a hidden part goes to its edge.
    fn offset(&self, offset: usize, after: bool) -> usize {
        let mark = CUSTOM_EMOJI_MARK.len_utf8();
        let next = self.atoms.partition_point(|(_, atom)| atom.start < offset);
        let Some((at, atom)) = next.checked_sub(1).map(|last| &self.atoms[last]) else {
            return offset;
        };
        if offset < atom.end {
            return if after { at + mark } else { *at };
        }
        at + mark + offset - atom.end
    }

    fn copy(&mut self, range: Range<usize>) -> Option<()> {
        let plain = self.line.content.get(range)?;
        (!plain.contains(CUSTOM_EMOJI_MARK)).then(|| self.text.push_str(plain))
    }

    /// The custom emoji in reading order; marks are sorted by kind.
    fn emoji(&self) -> Vec<Mark> {
        let mut emoji: Vec<Mark> = self
            .line
            .marks
            .iter()
            .filter(|mark| matches!(mark.kind, MarkKind::CustomEmoji(_)))
            .cloned()
            .collect();
        emoji.sort_by_key(|mark| mark.range.start);
        emoji
    }

    fn has_object(&self) -> bool {
        self.line.content.contains(OBJECT_MARK)
    }

    /// A Markdown table cell has no place for an image, a mention or formatting from before.
    fn fits_table(&self) -> bool {
        !self.has_object()
            && !self.has_mention
            && self.line.marks.iter().all(|mark| {
                matches!(mark.kind, MarkKind::CustomEmoji(_)) || is_auto_link(self.line, mark)
            })
    }

    /// The text from `start` on, parsed, with the hidden parts and earlier marks back in.
    fn parse(&self, kind: LineKind, number: Option<u32>, start: usize) -> ConvertedLine {
        let (parsed, parsed_marks, runs) = parse_mapped(
            &self.text[start..],
            &Typed(self.typed.0.clone().and_then(|typed| {
                (typed.end >= start).then(|| typed.start.saturating_sub(start)..typed.end - start)
            })),
        );
        let mut content = String::with_capacity(self.line.content.len());
        let mut pieces: Vec<Piece> = Vec::new();
        // Each placeholder in `parsed`, and how much longer the text up to it got; a short
        // one is shorter than its placeholder.
        let growth =
            |atom: &Range<usize>| atom.len() as isize - CUSTOM_EMOJI_MARK.len_utf8() as isize;
        let mut grown: Vec<(usize, isize)> = Vec::new();
        let mut atoms = self
            .atoms
            .iter()
            .skip_while(|(at, _)| *at < start)
            .peekable();
        // How far the masked text is behind the line at the current position.
        let mut behind = self
            .atoms
            .iter()
            .take_while(|(at, _)| *at < start)
            .map(|(_, atom)| growth(atom))
            .sum::<isize>();
        let in_line = |masked: usize, behind: isize| (masked as isize + behind) as usize;
        for TextRun { at, source } in runs {
            let end = start + source.end;
            let mut position = start + source.start;
            while let Some((mark, atom)) = atoms.next_if(|(mark, _)| *mark < end) {
                let before = in_line(position, behind)..in_line(*mark, behind);
                pieces.push(Piece::copy(&mut content, &self.line.content, before));
                let before = grown.last().map_or(0, |(_, total)| *total);
                grown.push((at + mark - (start + source.start), before + growth(atom)));
                pieces.push(Piece::copy(&mut content, &self.line.content, atom.clone()));
                position = mark + CUSTOM_EMOJI_MARK.len_utf8();
                behind += growth(atom);
            }
            let rest = in_line(position, behind)..in_line(end, behind);
            pieces.push(Piece::copy(&mut content, &self.line.content, rest));
        }
        pieces.retain(|piece| !piece.source.is_empty());
        let moved = |offset: usize| {
            let before = grown.partition_point(|(at, _)| *at < offset);
            let grown = before.checked_sub(1).map_or(0, |last| grown[last].1);
            in_line(offset, grown)
        };
        let mut marks: Vec<Mark> = parsed_marks
            .into_iter()
            .map(|mark| Mark {
                range: moved(mark.range.start)..moved(mark.range.end),
                kind: mark.kind,
            })
            .collect();
        debug_assert_eq!(moved(parsed.len()), content.len());
        let new_marks = marks.len();
        for mark in &self.line.marks {
            let Some((range, kept)) = placed(&pieces, &mark.range) else {
                continue;
            };
            let inside_new = |code: bool| {
                marks[..new_marks].iter().any(|new| {
                    (matches!(new.kind, MarkKind::Link(_)) || (code && new.kind == MarkKind::Code))
                        && overlaps(&new.range, &range)
                })
            };
            let dropped = match &mark.kind {
                MarkKind::Link(_) if is_auto_link(self.line, mark) => {
                    kept < mark.range.len() || inside_new(true)
                }
                MarkKind::Link(_) => inside_new(false),
                _ => false,
            };
            if !dropped {
                marks.push(Mark {
                    range,
                    kind: mark.kind.clone(),
                });
            }
        }
        ConvertedLine {
            line: DraftLine {
                kind,
                number,
                content,
                marks,
            },
            pieces,
        }
    }
}

/// A part of the source line and where it starts in the converted one.
struct Piece {
    source: Range<usize>,
    at: usize,
}

impl Piece {
    fn copy(content: &mut String, line: &str, source: Range<usize>) -> Piece {
        let at = content.len();
        content.push_str(&line[source.clone()]);
        Piece { source, at }
    }
}

/// Where `range` of the source line went, and how many of its bytes are left. Only Markdown
/// markers go missing in between, so what is left is one range.
fn placed(pieces: &[Piece], range: &Range<usize>) -> Option<(Range<usize>, usize)> {
    let mut found: Option<Range<usize>> = None;
    let mut kept = 0;
    let first = pieces.partition_point(|piece| piece.source.end <= range.start);
    for piece in pieces[first..]
        .iter()
        .take_while(|piece| piece.source.start < range.end)
    {
        let start = piece.source.start.max(range.start);
        let end = piece.source.end.min(range.end);
        kept += end - start;
        let start = piece.at + start - piece.source.start;
        let end = piece.at + end - piece.source.start;
        found = Some(found.map_or(start..end, |found| found.start..end));
    }
    Some((found?, kept))
}

struct ConvertedLine {
    line: DraftLine,
    pieces: Vec<Piece>,
}

impl ConvertedLine {
    fn unchanged(line: DraftLine) -> ConvertedLine {
        let source = 0..line.content.len();
        ConvertedLine {
            line,
            pieces: vec![Piece { source, at: 0 }],
        }
    }
}

/// A run of plain text lines, where Markdown blocks can start. Yields the source line of each.
fn convert_text(lines: &[MaskedLine]) -> Vec<(usize, ConvertedLine)> {
    let sources: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
    let touched = |line: usize| lines[line].typed.touches(&(0..lines[line].text.len()));
    // An empty block would send nothing of what was typed.
    let fits_code = |range: Range<usize>| {
        let code = &lines[range.clone()];
        code.iter().any(|line| !line.text.trim().is_empty())
            && code
                .iter()
                .all(|line| !line.has_mention && !line.has_object())
            && (touched(range.start - 1) || touched(range.end))
    };
    let fits_table = |range: Range<usize>| {
        lines[range.clone()].iter().all(MaskedLine::fits_table) && range.into_iter().any(touched)
    };
    let rules = BlockRules {
        closed_only: true,
        code: &fits_code,
        table: &fits_table,
        marker: &|line, marker| lines[line].typed.touches(&marker),
    };
    let mut converted = Vec::with_capacity(lines.len());
    for block in markdown_blocks(&sources, &rules) {
        match block {
            MarkdownBlock::Line {
                kind,
                number,
                source,
                start,
            } => converted.push((source, lines[source].parse(kind, number, start))),
            MarkdownBlock::Code { language, source } => {
                let line = &lines[source];
                converted.push((
                    source,
                    ConvertedLine::unchanged(DraftLine {
                        kind: LineKind::Code(language),
                        number: None,
                        content: line.line.content.clone(),
                        marks: line.emoji(),
                    }),
                ));
            }
            MarkdownBlock::Table { mut rows, sources } => {
                let source = sources.start;
                // Cells keep the emoji of their lines in reading order.
                let mut emoji = lines[sources].iter().flat_map(MaskedLine::emoji);
                for (content, marks) in rows.iter_mut().flatten() {
                    for ((start, found), mark) in
                        content.match_indices(CUSTOM_EMOJI_MARK).zip(&mut emoji)
                    {
                        marks.push(Mark {
                            range: start..start + found.len(),
                            kind: mark.kind,
                        });
                    }
                }
                converted.push((
                    source,
                    ConvertedLine::unchanged(table_line(
                        Table::from_rich_rows(rows).with_header_rows(1),
                    )),
                ));
            }
        }
    }
    converted
}

impl Draft {
    /// The draft with its typed Markdown as formatting. Lines, marks and tables that are
    /// already formatted stay.
    pub fn into_markdown(self) -> Draft {
        self.markdown_with_mentions(&[], Some(0..self.text.len()))
            .map_or(self, |(draft, _)| draft)
    }

    /// `into_markdown` for a draft with a mention at each of the ranges. `None` when one would
    /// lose its place, as in typed inline code: the message is better sent as it is.
    ///
    /// Only Markdown the user touched counts: `typed` is what they wrote, all of a new message
    /// and `None` for an edit that changed nothing. Text sent before can hold literal markers.
    pub fn markdown_with_mentions(
        &self,
        mentions: &[(MentionInput, Range<usize>)],
        typed: Option<Range<usize>>,
    ) -> Option<(Draft, Vec<MentionInput>)> {
        let lines = self.to_lines();
        let starts: Vec<usize> = self
            .line_ranges()
            .into_iter()
            .zip(&self.lines)
            .map(|(line, kind)| line.start + marker_len(kind, &self.text[line]))
            .collect();
        // Each mention's line and its range in it.
        let mut placed_mentions = Vec::with_capacity(mentions.len());
        let mut by_line = vec![Vec::new(); lines.len()];
        for (_, range) in mentions {
            let index = starts
                .partition_point(|start| *start <= range.start)
                .checked_sub(1)?;
            let inside = range.start - starts[index]..range.end - starts[index];
            lines.get(index)?.content.get(inside.clone())?;
            by_line[index].push(inside.clone());
            placed_mentions.push((index, inside));
        }

        let typed_in = |index: usize| {
            let typed = typed.as_ref()?;
            let line = starts[index]..starts[index] + lines[index].content.len();
            let inside = typed.start.max(line.start)..typed.end.min(line.end);
            // A line that was only pushed down is not typed.
            (inside.start < inside.end || (typed.is_empty() && inside.start == inside.end))
                .then(|| inside.start - line.start..inside.end - line.start)
        };
        let mut converted: Vec<(usize, ConvertedLine)> = Vec::with_capacity(lines.len());
        let mut run: Vec<MaskedLine> = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            if line.kind == LineKind::Text {
                run.push(MaskedLine::new(
                    line,
                    std::mem::take(&mut by_line[index]),
                    typed_in(index),
                )?);
                continue;
            }
            let first = index - run.len();
            let text = convert_text(&std::mem::take(&mut run));
            converted.extend(
                text.into_iter()
                    .map(|(source, line)| (first + source, line)),
            );
            let kept = match line.kind {
                LineKind::Code(_) | LineKind::Table(_) | LineKind::Rule => {
                    ConvertedLine::unchanged(line.clone())
                }
                _ => MaskedLine::new(line, std::mem::take(&mut by_line[index]), typed_in(index))?
                    .parse(line.kind.clone(), line.number, 0),
            };
            converted.push((index, kept));
        }
        let first = lines.len() - run.len();
        let text = convert_text(&run);
        converted.extend(
            text.into_iter()
                .map(|(source, line)| (first + source, line)),
        );

        let (sources, converted): (Vec<usize>, Vec<ConvertedLine>) = converted.into_iter().unzip();
        let (new_lines, pieces): (Vec<DraftLine>, Vec<Vec<Piece>>) = converted
            .into_iter()
            .map(|converted| (converted.line, converted.pieces))
            .unzip();
        let draft = Draft::from_lines(&new_lines);
        let inputs = if mentions.is_empty() {
            Vec::new()
        } else {
            let ranges = draft.line_ranges();
            mentions
                .iter()
                .zip(placed_mentions)
                .map(|((input, _), (index, inside))| {
                    let line = sources.binary_search(&index).ok()?;
                    let (at, _) = placed(&pieces[line], &inside)?;
                    let range = ranges.get(line)?.clone();
                    let marker = marker_len(&draft.lines[line], &draft.text[range.clone()]);
                    input
                        .clone()
                        .at_offset(&draft, range.start + marker + at.start)
                })
                .collect::<Option<_>>()?
        };
        Some((draft, inputs))
    }

    /// The ``` typed on the last line of a code block ends the block: the line becomes text.
    /// Returns the new cursor.
    pub fn close_typed_fence(&mut self, cursor: usize) -> Option<usize> {
        self.journal = Journal::default();
        let index = self.line_at(cursor);
        let content = self.content_range(index);
        let kind = &self.lines[index];
        let ends_block = matches!(kind, LineKind::Code(_))
            && index > 0
            && self.lines[index - 1] == *kind
            && self.lines.get(index + 1) != Some(kind);
        if !ends_block || cursor != content.end || &self.text[content.clone()] != FENCE {
            return None;
        }
        self.splice(content.clone(), "", &[]);
        let cursor = self.set_line_kind(index, LineKind::Text, None, content.start);
        Some(self.repair(cursor))
    }
}
