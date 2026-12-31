use super::*;

use super::AUTOLINK_TRAILING;
use super::lines::numbered_marker;
use super::shortcuts::{autolink_prefix, bare_url_at, fence_language, valid_inner};

use super::FENCE;
use super::MARKDOWN_INDENT;
use super::PASTED_BULLETS;
use super::PLAIN_LANGUAGE;
use super::paste_colors;

use std::ops::Range;

use crate::markdown::escape_html;
use crate::mentions::MentionInput;
use crate::spans::{FontSize, Span, pasted_html_to_spans, pasted_spans};
use crate::stored::MentionInfo;
use crate::table::{TABLE_MARK, Table, markdown_table};

/// The official client sends a link whose text is its own URL with the text cut to this many
/// characters, the last one an ellipsis; the full URL stays in `href` and `title`.
const LINK_TEXT_LIMIT: usize = 100;
const LINK_ELLIPSIS: char = '…';

pub(super) struct ShortenedLinks {
    content: String,
    marks: Vec<Mark>,
    urls: Vec<String>,
}

pub(super) fn hex_color(color: u32) -> String {
    format!("#{:06X}", color & 0xFF_FFFF)
}

/// The empty paragraph Teams sends for an empty line.
const EMPTY_PARAGRAPH: &str = "<p>&nbsp;</p>";

/// A line of text is a paragraph, as Enter makes one in Teams. A `<br>` would come back from the
/// service with a line feed after it, which phones show as a space at the start of the line.
fn paragraphs_html(run: &[DraftLine], block_after: bool) -> String {
    let blank = |line: &DraftLine| line.content.trim().is_empty() && line.marks.is_empty();
    // The last empty line is only the place to go on writing.
    let run = match run {
        [before @ .., last] if !block_after && blank(last) => before,
        _ => run,
    };
    run.iter()
        .map(|line| {
            if blank(line) {
                EMPTY_PARAGRAPH.to_owned()
            } else {
                format!("<p>{}</p>", inline_html(&line.content, &line.marks))
            }
        })
        .collect()
}

fn quote_html(run: &[DraftLine]) -> String {
    let mut html = String::new();
    let mut index = 0;
    while index < run.len() {
        let in_list = run[index].kind.is_in_list();
        let end = index
            + run[index..]
                .iter()
                .take_while(|line| line.kind.is_in_list() == in_list)
                .count();
        let part = &run[index..end];
        if in_list {
            html.push_str(&list_html(part));
        } else {
            html.push_str(&paragraphs_html(part, end < run.len()));
        }
        index = end;
    }
    html
}

fn same_block(first: &LineKind, line: &LineKind) -> bool {
    match first {
        LineKind::Code(_) => line == first,
        _ if first.is_quoted() => line.is_quoted(),
        _ if first.is_in_list() => line.is_in_list() && !line.is_quoted(),
        _ => line.same_format(first),
    }
}

/// Shortens the text of each link that spells out its own URL past `LINK_TEXT_LIMIT`.
pub(super) fn shortened_links(content: &str, marks: &[Mark]) -> Option<ShortenedLinks> {
    let mut long: Vec<(Range<usize>, &String)> = marks
        .iter()
        .filter_map(|mark| match &mark.kind {
            MarkKind::Link(url) => {
                let text = content.get(mark.range.clone())?;
                let spells_url = text == url || link_url(text).as_ref() == Some(url);
                (spells_url && text.chars().count() > LINK_TEXT_LIMIT)
                    .then(|| (mark.range.clone(), url))
            }
            _ => None,
        })
        .collect();
    if long.is_empty() {
        return None;
    }
    long.sort_by_key(|(range, _)| range.start);
    long.dedup();
    let urls = long.iter().map(|(_, url)| (*url).clone()).collect();
    let mut text = content.to_owned();
    let mut marks = marks.to_vec();
    for (range, _) in long.into_iter().rev() {
        let kept = content[range.clone()]
            .char_indices()
            .nth(LINK_TEXT_LIMIT - 1)
            .map_or(range.len(), |(offset, _)| offset);
        let cut = range.start + kept;
        let end = cut + LINK_ELLIPSIS.len_utf8();
        text.replace_range(cut..range.end, &LINK_ELLIPSIS.to_string());
        let moved = |offset: usize| {
            if offset <= cut {
                offset
            } else if offset >= range.end {
                offset - range.end + end
            } else {
                end
            }
        };
        for mark in &mut marks {
            mark.range = moved(mark.range.start)..moved(mark.range.end);
        }
    }
    marks.retain(|mark| !mark.range.is_empty());
    Some(ShortenedLinks {
        content: text,
        marks,
        urls,
    })
}

pub(super) fn inline_html(content: &str, marks: &[Mark]) -> String {
    if let Some(shortened) = shortened_links(content, marks) {
        return inline_html_exact(&shortened.content, &shortened.marks, &shortened.urls);
    }
    inline_html_exact(content, marks, &[])
}

/// `titled` links carry their URL in `title` too, for the hover a shortened text needs.
pub(super) fn inline_html_exact(content: &str, marks: &[Mark], titled: &[String]) -> String {
    let mut boundaries: Vec<usize> = marks
        .iter()
        .flat_map(|mark| [mark.range.start, mark.range.end])
        .chain([0, content.len()])
        .filter(|offset| *offset <= content.len())
        .collect();
    boundaries.sort_unstable();
    boundaries.dedup();
    let mut html = String::new();
    let mut open: Vec<&MarkKind> = Vec::new();
    for window in boundaries.windows(2) {
        let segment = window[0]..window[1];
        let mut active: Vec<&MarkKind> = marks
            .iter()
            .filter(|mark| mark.range.start <= segment.start && segment.end <= mark.range.end)
            .map(|mark| &mark.kind)
            .collect();
        // An emoji is an object, not a continuing format, even next to an identical one.
        let mut custom = None;
        active.retain(|kind| match kind {
            MarkKind::CustomEmoji(key) => {
                custom = Some(key.as_str());
                false
            }
            _ => true,
        });
        active.sort();
        active.dedup();
        let common = open
            .iter()
            .zip(active.iter())
            .take_while(|(left, right)| left == right)
            .count();
        for kind in open.drain(common..).rev() {
            html.push_str(kind.close_tag());
        }
        for kind in &active[common..] {
            match kind {
                MarkKind::Link(url) if titled.contains(url) => {
                    let url = escape_html(url);
                    html.push_str(&format!("<a href=\"{url}\" title=\"{url}\">"));
                }
                _ => html.push_str(&kind.open_tag()),
            }
        }
        open.extend(active[common..].iter().copied());
        if let Some(key) = custom
            && active.contains(&&MarkKind::Code)
            && let Some(emoji) = chatsvc::custom_emoji(key)
        {
            html.push_str(&escape_html(&format!(":{}:", emoji.name)));
        } else if let Some(key) = custom {
            html.push_str(&crate::emoticon_tags::custom_span(key));
        } else {
            html.push_str(&escape_html(&content[segment]));
        }
    }
    for kind in open.into_iter().rev() {
        html.push_str(kind.close_tag());
    }
    html
}

pub(super) fn list_html(lines: &[DraftLine]) -> String {
    let close = |ordered: bool| if ordered { "</li></ol>" } else { "</li></ul>" };
    let mut html = String::new();
    let mut open: Vec<(u8, u8, bool)> = Vec::new();
    for line in lines {
        let raw_depth = line.kind.depth();
        if line.kind.is_list_continuation() && !open.is_empty() {
            let mut closed_nested = false;
            while open
                .last()
                .is_some_and(|(open_raw, _, _)| *open_raw > raw_depth)
            {
                let (_, _, was_ordered) = open.pop().unwrap_or_default();
                html.push_str(close(was_ordered));
                closed_nested = true;
            }
            if !closed_nested {
                html.push_str("<br>");
            }
            html.push_str(&inline_html(&line.content, &line.marks));
            continue;
        }
        let ordered = line.kind.list_ordered() == Some(true);
        let depth = raw_depth.min(open.last().map_or(0, |(_, depth, _)| depth + 1));
        while open
            .last()
            .is_some_and(|(_, open_depth, _)| *open_depth > depth)
        {
            let (_, _, was_ordered) = open.pop().unwrap_or_default();
            html.push_str(close(was_ordered));
        }
        match open.last().copied() {
            Some((_, open_depth, open_ordered))
                if open_depth == depth && open_ordered == ordered =>
            {
                html.push_str("</li>");
            }
            Some((_, open_depth, open_ordered)) if open_depth == depth => {
                html.push_str(close(open_ordered));
                open.pop();
                html.push_str(&list_open(ordered, line.number));
                open.push((raw_depth, depth, ordered));
            }
            _ => {
                html.push_str(&list_open(ordered, line.number));
                open.push((raw_depth, depth, ordered));
            }
        }
        html.push_str("<li>");
        html.push_str(&inline_html(&line.content, &line.marks));
    }
    for (_, _, ordered) in open.into_iter().rev() {
        html.push_str(close(ordered));
    }
    html
}

pub(super) fn list_open(ordered: bool, number: Option<u32>) -> String {
    match (ordered, number) {
        (false, _) => "<ul>".to_owned(),
        (true, Some(start)) if start != 1 => format!("<ol start=\"{start}\">"),
        (true, _) => "<ol>".to_owned(),
    }
}

/// The body the composer would send for this text.
pub(crate) fn sent_html(markdown: &str) -> String {
    Draft::from_markdown(markdown).to_html()
}

/// Text that `from_markdown` would format: pasting it converts.
pub fn has_markdown(text: &str) -> bool {
    formats(&Draft::from_markdown(text))
}

fn formats(draft: &Draft) -> bool {
    !draft.marks.is_empty() || draft.lines.iter().any(|kind| *kind != LineKind::Text)
}

/// A line of a Markdown text, before its inline formats are parsed.
pub(super) enum MarkdownBlock {
    /// The content starts at byte `start` of line `source`.
    Line {
        kind: LineKind,
        number: Option<u32>,
        source: usize,
        start: usize,
    },
    Code {
        language: Option<String>,
        source: usize,
    },
    Table {
        rows: Vec<Vec<(String, Vec<Mark>)>>,
        sources: Range<usize>,
    },
}

/// What may become a block. Refused lines stay text.
pub(super) struct BlockRules<'a> {
    /// A fence nobody closed is text.
    pub closed_only: bool,
    /// The lines between two fences.
    pub code: &'a dyn Fn(Range<usize>) -> bool,
    pub table: &'a dyn Fn(Range<usize>) -> bool,
    /// The heading, list or quote marker at the start of a line.
    pub marker: &'a dyn Fn(usize, Range<usize>) -> bool,
}

pub(super) fn markdown_blocks(sources: &[&str], rules: &BlockRules) -> Vec<MarkdownBlock> {
    let closes = |line: &&str| line.trim() == FENCE;
    let last_close = sources.iter().rposition(|line| closes(line));
    let mut blocks = Vec::with_capacity(sources.len());
    let mut position = 0;
    // The end of a table that was refused: its other lines do not start one either.
    let mut refused_table = 0;
    while position < sources.len() {
        let raw = sources[position];
        let source = position;
        position += 1;
        let trimmed = raw.trim_start();
        if trimmed.starts_with(FENCE)
            && !trimmed[FENCE.len()..].contains('`')
            && (!rules.closed_only || last_close.is_some_and(|close| close > source))
            && let Some(language) = fence_language(trimmed)
        {
            let end = sources[position..]
                .iter()
                .position(closes)
                .map_or(sources.len(), |length| position + length);
            if (rules.code)(position..end) {
                blocks.extend((position..end).map(|source| MarkdownBlock::Code {
                    language: language.clone(),
                    source,
                }));
                position = end + 1;
                continue;
            }
        }
        if source >= refused_table
            && let Some((rows, consumed)) = markdown_table(&sources[source..])
        {
            // Every row grows to the widest one, so a small text can ask for a huge table.
            if !Table::fills_within_budget(&rows) || !(rules.table)(source..source + consumed) {
                refused_table = source + consumed;
                position = source;
                continue;
            }
            let rows = rows
                .into_iter()
                .map(|row| row.iter().map(|cell| parse_inline(cell)).collect())
                .collect();
            position = source + consumed;
            blocks.push(MarkdownBlock::Table {
                rows,
                sources: source..position,
            });
            continue;
        }
        let indent: usize = raw[..raw.len() - trimmed.len()]
            .chars()
            .map(|character| if character == '\t' { 4 } else { 1 })
            .sum();
        let depth = ((indent / MARKDOWN_INDENT) as u8).min(MAX_DEPTH);
        let (kind, number, content) = if let Some((level, rest)) = heading_prefix(trimmed) {
            (LineKind::Heading(level), None, rest)
        } else if let Some(rest) = PASTED_BULLETS
            .iter()
            .find_map(|bullet| trimmed.strip_prefix(bullet))
        {
            (LineKind::Bullet(depth), None, rest)
        } else if let Some((length, number)) = numbered_marker(trimmed) {
            (LineKind::Numbered(depth), Some(number), &trimmed[length..])
        } else if let Some(rest) = trimmed
            .strip_prefix("> ")
            .or_else(|| (trimmed == ">").then_some(""))
        {
            (LineKind::Quote, None, rest)
        } else {
            (LineKind::Text, None, raw)
        };
        let marker = raw.len() - content.len();
        let (kind, number, content) = if marker > 0 && !(rules.marker)(source, 0..marker) {
            (LineKind::Text, None, raw)
        } else {
            (kind, number, content)
        };
        blocks.push(MarkdownBlock::Line {
            kind,
            number,
            source,
            start: raw.len() - content.len(),
        });
    }
    blocks
}

fn markdown_lines(text: &str) -> Vec<DraftLine> {
    let sources: Vec<&str> = text
        .split('\n')
        .map(|raw| raw.strip_suffix('\r').unwrap_or(raw))
        .collect();
    let rules = BlockRules {
        closed_only: false,
        code: &|_| true,
        table: &|_| true,
        marker: &|_, _| true,
    };
    markdown_blocks(&sources, &rules)
        .into_iter()
        .map(|block| match block {
            MarkdownBlock::Line {
                kind,
                number,
                source,
                start,
            } => {
                let (content, marks) = parse_inline(&sources[source][start..]);
                DraftLine {
                    kind,
                    number,
                    content,
                    marks,
                }
            }
            MarkdownBlock::Code { language, source } => DraftLine {
                kind: LineKind::Code(language),
                number: None,
                content: sources[source].to_owned(),
                marks: Vec::new(),
            },
            MarkdownBlock::Table { rows, .. } => {
                table_line(Table::from_rich_rows(rows).with_header_rows(1))
            }
        })
        .collect()
}

pub(super) fn table_line(table: Table) -> DraftLine {
    DraftLine {
        kind: LineKind::Table(table),
        number: None,
        content: TABLE_MARK.to_string(),
        marks: Vec::new(),
    }
}

/// `# ` to `###### `: the level, capped at the three Teams offers, and the rest of the line.
pub(super) fn heading_prefix(line: &str) -> Option<(u8, &str)> {
    let hashes = line.bytes().take_while(|byte| *byte == b'#').count();
    let rest = line[hashes..].strip_prefix(' ')?;
    (1..=6)
        .contains(&hashes)
        .then(|| ((hashes as u8).min(MAX_HEADING), rest))
}

pub(super) fn parse_inline(source: &str) -> (String, Vec<Mark>) {
    let (text, marks, _) = parse_mapped(source, &Typed::all(source));
    (text, marks)
}

/// A part of the parsed text and the part of the source it was copied from.
pub(super) struct TextRun {
    pub at: usize,
    pub source: Range<usize>,
}

/// The part of a text the user wrote; in an edit, the rest was sent before.
#[derive(Debug, Clone)]
pub(super) struct Typed(pub Option<Range<usize>>);

impl Typed {
    fn all(source: &str) -> Typed {
        Typed(Some(0..source.len()))
    }

    /// Whether the user wrote some of `part`, or deleted something inside it or at its edge.
    pub(super) fn touches(&self, part: &Range<usize>) -> bool {
        self.0.as_ref().is_some_and(|typed| {
            if typed.is_empty() {
                part.start <= typed.start && typed.start <= part.end
            } else {
                typed.start < part.end && part.start < typed.end
            }
        })
    }
}

/// `parse_inline`, with where each part of the text came from. Markers the user did not touch
/// stay text.
pub(super) fn parse_mapped(source: &str, typed: &Typed) -> (String, Vec<Mark>, Vec<TextRun>) {
    let mut text = String::with_capacity(source.len());
    let mut marks = Vec::new();
    let mut runs = Vec::new();
    parse_into(source, 0, &mut text, &mut marks, &mut runs, typed, true);
    (text, marks, runs)
}

/// Appends `part`, which starts at `from` in the source.
fn push_run(text: &mut String, runs: &mut Vec<TextRun>, part: &str, from: usize) {
    let source = from..from + part.len();
    match runs.last_mut() {
        Some(last) if last.source.end == from => last.source.end = source.end,
        _ => runs.push(TextRun {
            at: text.len(),
            source,
        }),
    }
    text.push_str(part);
}

/// `base` is where `source` starts in the text the runs refer to.
fn parse_into(
    source: &str,
    base: usize,
    text: &mut String,
    marks: &mut Vec<Mark>,
    runs: &mut Vec<TextRun>,
    typed: &Typed,
    autolink: bool,
) {
    let mut scans = Scans::default();
    let mut at = 0;
    let mut previous: Option<char> = None;
    while let Some(character) = source[at..].chars().next() {
        let rest = &source[at..];
        if autolink
            && !no_link_at(source, at, &mut scans)
            && let Some(length) = bare_url_at(rest, previous)
            && let Some(url) = link_url(&rest[..length])
        {
            let start = text.len();
            push_run(text, runs, &rest[..length], base + at);
            marks.push(Mark {
                range: start..text.len(),
                kind: MarkKind::Link(url),
            });
            previous = rest[..length].chars().next_back();
            at += length;
            continue;
        }
        if let Some((inner, consumed, kind)) = inline_at(source, at, previous, &mut scans) {
            let start = text.len();
            // `[label](url)` opens with one character, the others with half their markers.
            let opener = match kind {
                MarkKind::Link(_) => 1,
                _ => (consumed - inner.len()) / 2,
            };
            let from = base + at + opener;
            let end = base + at + consumed;
            let formats =
                typed.touches(&(base + at..from)) || typed.touches(&(from + inner.len()..end));
            if !formats {
                push_run(text, runs, &rest[..opener], base + at);
            }
            match kind {
                MarkKind::Code => push_run(text, runs, inner, from),
                MarkKind::Link(_) => parse_into(inner, from, text, marks, runs, typed, false),
                _ => parse_into(inner, from, text, marks, runs, typed, autolink),
            }
            if formats {
                marks.push(Mark {
                    range: start..text.len(),
                    kind,
                });
            } else {
                let closer = opener + inner.len();
                push_run(text, runs, &rest[closer..consumed], base + at + closer);
            }
            previous = rest[..consumed].chars().next_back();
            at += consumed;
            continue;
        }
        let end = at + character.len_utf8();
        push_run(text, runs, &source[at..end], base + at);
        previous = Some(character);
        at = end;
    }
}

/// The next byte offset at or after a position where a search matches, remembered so that
/// asking again from a later position before that match costs nothing. One `parse_into`
/// asks from ever later positions, which keeps a line of many openers linear.
#[derive(Default)]
struct NextMatch {
    searched: bool,
    from: usize,
    found: Option<usize>,
}

impl NextMatch {
    fn at_or_after(
        &mut self,
        from: usize,
        search: impl FnOnce(usize) -> Option<usize>,
    ) -> Option<usize> {
        let known =
            self.searched && self.from <= from && self.found.is_none_or(|found| found >= from);
        if !known {
            self.searched = true;
            self.from = from;
            self.found = search(from);
        }
        self.found
    }
    /// The next character at or after `from` that `matches`.
    fn char_at_or_after(
        &mut self,
        source: &str,
        from: usize,
        matches: impl Fn(char) -> bool,
    ) -> Option<usize> {
        self.at_or_after(from, |from| {
            source[from..].find(matches).map(|offset| from + offset)
        })
    }
}

#[derive(Default)]
struct Scans {
    /// `]` or a line break: where a link label ends.
    label_end: NextMatch,
    /// Where a link URL starting at each byte ends; filled for the whole source at the first
    /// link.
    destination_ends: Option<Vec<usize>>,
    /// An `_` that closes italics.
    underscore_closer: NextMatch,
    /// Whitespace: where a bare URL's word ends.
    word_end: NextMatch,
    /// A custom emoji placeholder.
    custom_emoji: NextMatch,
    /// A character that cannot be in a URL scheme.
    scheme_end: NextMatch,
    /// A character an autolink keeps at its end: not trailing punctuation or `)`.
    kept_at_end: NextMatch,
    /// Where the last link URL that `link_url` refused starts.
    refused_url: Option<usize>,
}

/// A bare URL at `at` that `link_url` is sure to refuse, found without scanning its whole
/// word: a long word of such URLs would otherwise be scanned once per URL.
fn no_link_at(source: &str, at: usize, scans: &mut Scans) -> bool {
    let Some(prefix) = autolink_prefix(&source[at..]) else {
        return false;
    };
    let word_end = scans
        .word_end
        .char_at_or_after(source, at, char::is_whitespace)
        .unwrap_or(source.len());
    // A custom emoji is not trailing punctuation, so it ends up in the URL.
    if scans
        .custom_emoji
        .char_at_or_after(source, at, |character| character == CUSTOM_EMOJI_MARK)
        .is_some_and(|emoji| emoji < word_end)
    {
        return true;
    }
    if prefix != "www." {
        return false;
    }
    // `www.a:b` reads as the scheme `www.a`, unless a port follows the colon or the colon is
    // trailing punctuation dropped from the URL.
    let Some(colon) = scans
        .scheme_end
        .char_at_or_after(source, at, |character| {
            !(character.is_ascii_alphanumeric() || "+.-".contains(character))
        })
        .filter(|&end| source[end..].starts_with(':'))
    else {
        return false;
    };
    let after = colon + 1;
    if source[after..].starts_with(|character: char| character.is_ascii_digit()) {
        return false;
    }
    scans
        .kept_at_end
        .char_at_or_after(source, after, |character| {
            !AUTOLINK_TRAILING.contains(character) && character != ')'
        })
        .is_some_and(|kept| kept < word_end)
}

impl Scans {
    /// The `)` that ends a link URL starting at `start`, as `link_destination_end` finds it: the
    /// first one outside balanced parentheses, before any whitespace, not at `start`. Computed
    /// for every start in `source` in one pass from the end, so a line of many links, or of
    /// openers whose URL never closes, stays linear.
    fn destination_end(&mut self, source: &str, start: usize) -> Option<usize> {
        let ends = self.destination_ends.get_or_insert_with(|| {
            let mut ends = vec![NO_END; source.len() + 1];
            let mut closes = Vec::new();
            let mut next = NO_END;
            for (index, character) in source.char_indices().rev() {
                next = match character {
                    ')' => {
                        closes.push(index);
                        index
                    }
                    '(' => closes.pop().map_or(NO_END, |close| ends[close + 1]),
                    character if character.is_whitespace() => {
                        closes.clear();
                        NO_END
                    }
                    _ => next,
                };
                ends[index] = next;
            }
            ends
        });
        let end = ends[start];
        (end != NO_END && end > start).then_some(end)
    }
}

/// No URL end: whitespace or the end of the source comes first.
const NO_END: usize = usize::MAX;

/// A format starting at `at` in `source`: its inner text, the bytes it spans, its kind.
fn inline_at<'a>(
    source: &'a str,
    at: usize,
    previous: Option<char>,
    scans: &mut Scans,
) -> Option<(&'a str, usize, MarkKind)> {
    let rest = &source[at..];
    if let Some(after) = rest.strip_prefix('`') {
        let end = after.find('`')?;
        let inner = &after[..end];
        return (!inner.trim().is_empty()).then_some((inner, end + 2, MarkKind::Code));
    }
    if rest.starts_with('[') {
        // `[label](url)`: a label without `]` or a line break, a URL without whitespace whose
        // parentheses are balanced, both not empty.
        let label_start = at + 1;
        let label_end = scans
            .label_end
            .char_at_or_after(source, label_start, |character| {
                character == ']' || character == '\n'
            })?;
        if label_end == label_start || !source[label_end..].starts_with("](") {
            return None;
        }
        let url_start = label_end + 2;
        let url_end = scans.destination_end(source, url_start)?;
        // Openers sharing a label end share the URL too: one that `link_url` refused is not
        // checked again for each of them.
        if scans.refused_url == Some(url_start) {
            return None;
        }
        let Some(url) = link_url(&source[url_start..url_end]) else {
            scans.refused_url = Some(url_start);
            return None;
        };
        return Some((
            &source[label_start..label_end],
            url_end + 1 - at,
            MarkKind::Link(url),
        ));
    }
    for (marker, kind) in [("**", MarkKind::Bold), ("~~", MarkKind::Strike)] {
        if let Some(after) = rest.strip_prefix(marker) {
            let end = after.find(marker)?;
            let inner = &after[..end];
            return valid_inner(inner).then_some((inner, end + 4, kind));
        }
    }
    for marker in ['*', '_'] {
        let Some(after) = rest.strip_prefix(marker) else {
            continue;
        };
        if previous.is_some_and(|previous| previous.is_alphanumeric() || previous == marker)
            || after.starts_with(marker)
        {
            return None;
        }
        // A closer has no marker right before it and no word character or marker right after.
        let closes = |end: usize| {
            let before = source[..end].chars().next_back();
            let next = source[end + 1..].chars().next();
            before != Some(marker)
                && !next.is_some_and(|next| next.is_alphanumeric() || next == marker)
        };
        let after_start = at + 1;
        // Like CommonMark, an `_` inside a word or a run (`AI__MCP__DEV`) is text, not a closer.
        let end = if marker == '_' {
            scans.underscore_closer.at_or_after(after_start, |from| {
                source[from..]
                    .match_indices(marker)
                    .map(|(end, _)| from + end)
                    .find(|&end| closes(end))
            })?
        } else {
            source[after_start..]
                .find(marker)
                .map(|end| after_start + end)
                .filter(|&end| closes(end))?
        };
        let inner = &source[after_start..end];
        return valid_inner(inner).then_some((inner, end + 1 - at, MarkKind::Italic));
    }
    None
}

fn custom_emoji_key(name: &str, source: &str) -> Option<String> {
    let hosted = source
        .strip_prefix("https://graph.microsoft.com/")
        .and_then(chatsvc::hosted_content_image_url);
    let source = hosted.as_deref().unwrap_or(source);
    if !chatsvc::is_ams_object_url(source) {
        return None;
    }
    let url = url::Url::parse(source).ok()?;
    let (id, _) = url
        .path()
        .strip_prefix("/v1/objects/")?
        .split_once("/views/")?;
    let key = format!("{name};{id}");
    chatsvc::custom_emoji(&key)?;
    Some(key)
}

/// A table has every row as long as its longest one. One long row over many short ones would take
/// millions of empty cells.
fn is_mostly_filler<T>(rows: &[Vec<T>]) -> bool {
    const FILLED_CELLS: usize = 100_000;
    let longest = rows.iter().map(Vec::len).max().unwrap_or(0);
    rows.len().saturating_mul(longest) > FILLED_CELLS
        && rows.len() * longest / 10 > rows.iter().map(Vec::len).sum::<usize>()
}

fn cell_content(spans: &[Span], pasted: bool) -> (String, Vec<Mark>) {
    let mut builder = SpanLines {
        pasted,
        ..SpanLines::default()
    };
    builder.walk(spans, &LineKind::Text, &[]);
    let mut text = String::new();
    let mut marks = Vec::new();
    for (index, line) in builder.finish().into_iter().enumerate() {
        if index > 0 {
            text.push('\n');
        }
        let offset = text.len();
        text.push_str(&line.content);
        marks.extend(line.marks.into_iter().map(|mark| Mark {
            range: mark.range.start + offset..mark.range.end + offset,
            kind: mark.kind,
        }));
    }
    (text, marks)
}

#[derive(Default)]
struct SpanLines<'a> {
    lines: Vec<DraftLine>,
    open: bool,
    mention_info: &'a [MentionInfo],
    /// Line and byte column before list markers are inserted.
    mentions: Vec<(usize, usize, MentionInput)>,
    /// The sources of the images kept as an `IMAGE_SLOT` each, `None` when images are dropped.
    images: Option<Vec<String>>,
    /// The sources of the images an edit shows, an `OBJECT_MARK` each.
    shown: &'a [String],
    /// The images of `shown` that have a place, in order.
    placed: Vec<String>,
    /// Clipboard HTML: colours snap to the Teams palettes or go, as the Teams compose box
    /// pastes them.
    pasted: bool,
}

impl SpanLines<'_> {
    fn start_line(&mut self, kind: &LineKind, number: Option<u32>) {
        self.lines.push(DraftLine {
            kind: kind.clone(),
            number,
            content: String::new(),
            marks: Vec::new(),
        });
        self.open = true;
    }

    fn append(&mut self, text: &str, kind: &LineKind, marks: &[MarkKind]) {
        let cleaned;
        let is_emoji = marks
            .iter()
            .any(|kind| matches!(kind, MarkKind::CustomEmoji(_)));
        // Also decoded from an entity: in the message box these characters stand for something.
        let taken = |character: char| {
            (self.images.is_some() && character == IMAGE_SLOT)
                || (!self.shown.is_empty() && character == super::OBJECT_MARK)
                || (self.pasted
                    && (character == super::OBJECT_MARK
                        || character == TABLE_MARK
                        || (character == super::CUSTOM_EMOJI_MARK && !is_emoji)))
        };
        let text = if text.contains(taken) {
            cleaned = text.replace(taken, "");
            &cleaned
        } else {
            text
        };
        for (index, piece) in text.split('\n').enumerate() {
            if index > 0 || !self.open {
                self.start_line(&continue_or_keep(kind), None);
            }
            let Some(line) = self.lines.last_mut() else {
                continue;
            };
            let start = line.content.len();
            line.content.push_str(piece);
            let end = line.content.len();
            if end > start {
                line.marks.extend(marks.iter().map(|kind| Mark {
                    range: start..end,
                    kind: kind.clone(),
                }));
            }
        }
    }

    fn walk(&mut self, spans: &[Span], kind: &LineKind, marks: &[MarkKind]) {
        let with = |extra: MarkKind| {
            let mut marks = marks.to_vec();
            marks.push(extra);
            marks
        };
        for (index, span) in spans.iter().enumerate() {
            let block_follows = matches!(
                spans.get(index + 1),
                Some(
                    Span::List { .. }
                        | Span::BlockQuote(_)
                        | Span::CodeBlock { .. }
                        | Span::Heading { .. }
                        | Span::Table { .. }
                        | Span::Rule
                        | Span::Indent { .. }
                )
            );
            match span {
                Span::Text(text) => self.append(text, kind, marks),
                Span::Bold(children) => self.walk(children, kind, &with(MarkKind::Bold)),
                Span::Italic(children) => self.walk(children, kind, &with(MarkKind::Italic)),
                Span::Strike(children) => self.walk(children, kind, &with(MarkKind::Strike)),
                Span::Underline(children) => self.walk(children, kind, &with(MarkKind::Underline)),
                Span::Superscript(children) => {
                    self.walk(children, kind, &with(MarkKind::Superscript))
                }
                Span::Subscript(children) => self.walk(children, kind, &with(MarkKind::Subscript)),
                Span::Sized(FontSize::Small, children) => {
                    self.walk(children, kind, &with(MarkKind::Size(SizeStep::Small)))
                }
                Span::Sized(FontSize::Large, children) => {
                    self.walk(children, kind, &with(MarkKind::Size(SizeStep::Large)))
                }
                Span::Sized(_, children) => self.walk(children, kind, marks),
                Span::Colored {
                    color,
                    background,
                    children,
                } => {
                    // Teams snaps each element's colour before nesting applies: a colour
                    // that goes leaves the outer one, one that stays replaces it.
                    let pasted = self.pasted;
                    let color = color.and_then(|color| {
                        if pasted {
                            paste_colors::text_color(color)
                        } else {
                            Some(color)
                        }
                    });
                    let background = background.and_then(|background| {
                        if pasted {
                            paste_colors::highlight(background)
                        } else {
                            Some(background)
                        }
                    });
                    let mut colored = marks.to_vec();
                    if let Some(color) = color {
                        colored.retain(|mark| !matches!(mark, MarkKind::Color(_)));
                        colored.push(MarkKind::Color(color));
                    }
                    if let Some(background) = background {
                        colored.retain(|mark| !matches!(mark, MarkKind::Highlight(_)));
                        colored.push(MarkKind::Highlight(background));
                    }
                    self.walk(children, kind, &colored)
                }
                Span::Code(text) => self.append(text, kind, &with(MarkKind::Code)),
                Span::Link { url, children } => {
                    self.walk(children, kind, &with(MarkKind::Link(url.clone())))
                }
                Span::Mention { name, id } => {
                    let name = name.trim_start_matches('@');
                    let label = format!("@{name}");
                    self.append(&label, kind, marks);
                    if !self.mention_info.is_empty()
                        && let Some(id) = id.as_deref().and_then(|id| id.parse::<i64>().ok())
                        && let Some(input) = self
                            .mention_info
                            .iter()
                            .find(|info| info.id == Some(id))
                            .and_then(|info| info.edit_input(name))
                        && let Some(line) = self.lines.last()
                        && let Some(before) = line.content.strip_suffix(&label)
                    {
                        self.mentions
                            .push((self.lines.len() - 1, before.len(), input));
                    }
                }
                Span::Rule if *kind == LineKind::Text => {
                    self.lines.push(DraftLine {
                        kind: LineKind::Rule,
                        number: None,
                        content: RULE_MARK.to_string(),
                        marks: Vec::new(),
                    });
                    self.open = false;
                }
                Span::Indent { level, children }
                    if *kind == LineKind::Text
                        && !children
                            .iter()
                            .any(|child| matches!(child, Span::Heading { .. })) =>
                {
                    let indent = LineKind::Indent((*level).clamp(1, MAX_INDENT));
                    self.start_line(&indent, None);
                    self.walk(children, &indent, marks);
                    self.open = false;
                }
                Span::Indent { children, .. } => self.walk(children, kind, marks),
                // A break after a block starts the next paragraph; one more is an empty line.
                Span::LineBreak
                    if !self.open
                        && !block_follows
                        && matches!(kind, LineKind::Text | LineKind::Quote)
                        && self.lines.last().is_some_and(|line| line.kind != *kind) =>
                {
                    self.start_line(kind, None);
                }
                Span::LineBreak | Span::Rule if !self.open || block_follows => {}
                Span::LineBreak | Span::Rule => {
                    let continued = match kind {
                        LineKind::Quote | LineKind::Code(_) | LineKind::Indent(_) => kind.clone(),
                        _ => kind.as_continuation().unwrap_or(LineKind::Text),
                    };
                    self.start_line(&continued, None);
                }
                Span::Heading { level, children } => {
                    let heading = LineKind::Heading((*level).clamp(1, MAX_HEADING));
                    self.start_line(&heading, None);
                    self.walk(children, &heading, marks);
                    self.open = false;
                }
                Span::CodeBlock { language, code } => {
                    let code_kind = LineKind::Code(language.clone());
                    for line in code.trim_end_matches('\n').split('\n') {
                        self.start_line(&code_kind, None);
                        self.append(line, &code_kind, &[]);
                    }
                    self.open = false;
                }
                Span::BlockQuote(children) => {
                    self.open = false;
                    if children.is_empty() {
                        self.start_line(&LineKind::Quote, None);
                    }
                    self.walk(children, &LineKind::Quote, marks);
                    self.open = false;
                }
                Span::List {
                    ordered,
                    start,
                    items,
                } => {
                    let depth = if kind.is_in_list() {
                        (kind.depth() + 1).min(MAX_DEPTH)
                    } else {
                        0
                    };
                    let item_kind = LineKind::list_item(*ordered, depth, kind.is_quoted());
                    for (position, item) in items.iter().enumerate() {
                        let number = (position == 0).then_some(*start);
                        self.start_line(&item_kind, number);
                        self.walk(item, &item_kind, marks);
                    }
                    self.open = false;
                }
                Span::Table {
                    header_rows,
                    rows,
                    merged,
                    ..
                } => {
                    let rows: Vec<Vec<_>> = rows
                        .iter()
                        .map(|row| {
                            row.iter()
                                .map(|cell| cell_content(cell, self.pasted))
                                .collect()
                        })
                        .collect();
                    if is_mostly_filler(&rows) {
                        self.lines.extend(rows.iter().map(|row| {
                            let cells: Vec<&str> = row.iter().map(|(text, _)| &**text).collect();
                            DraftLine::text(&cells.join("\t").replace('\n', " "))
                        }));
                        self.open = false;
                        continue;
                    }
                    self.lines.push(table_line(
                        Table::from_rich_rows(rows)
                            .with_header_rows(*header_rows)
                            .with_merged(merged),
                    ));
                    self.open = false;
                }
                Span::Image { hosted_content_url }
                    if self.images.is_some() && fetchable_image(hosted_content_url) =>
                {
                    if !self.open {
                        self.start_line(&continue_or_keep(kind), None);
                    }
                    if let Some(line) = self.lines.last_mut() {
                        line.content.push(IMAGE_SLOT);
                    }
                    self.images
                        .get_or_insert_default()
                        .push(hosted_content_url.trim().to_owned());
                }
                Span::Image { hosted_content_url } if self.shown.contains(hosted_content_url) => {
                    if !self.open {
                        self.start_line(&continue_or_keep(kind), None);
                    }
                    if let Some(line) = self.lines.last_mut() {
                        line.content.push(super::OBJECT_MARK);
                        self.placed.push(hosted_content_url.clone());
                    }
                }
                Span::CustomEmoji { name, url, .. } => {
                    if let Some(key) = custom_emoji_key(name, url) {
                        self.append(
                            &CUSTOM_EMOJI_MARK.to_string(),
                            kind,
                            &with(MarkKind::CustomEmoji(key)),
                        );
                    } else {
                        self.append(&format!(":{name}:"), kind, marks);
                    }
                }
                Span::Image { .. } | Span::Quote { .. } => {}
            }
        }
    }

    fn finish(mut self) -> Vec<DraftLine> {
        let blank =
            |line: &DraftLine| line.kind == LineKind::Text && line.content.trim().is_empty();
        while self.lines.len() > 1 && self.lines.last().is_some_and(blank) {
            self.lines.pop();
        }
        while self.lines.len() > 1 && self.lines.first().is_some_and(blank) {
            self.lines.remove(0);
        }
        if self.lines.is_empty() {
            self.lines.push(DraftLine::text(""));
        }
        self.lines
    }
}

fn continue_or_keep(kind: &LineKind) -> LineKind {
    kind.as_continuation().unwrap_or_else(|| kind.clone())
}

fn fetchable_image(src: &str) -> bool {
    let src = src.trim();
    let lower = src.to_ascii_lowercase();
    if let Some(media) = lower.strip_prefix("data:") {
        let raster = [
            "image/png",
            "image/jpeg",
            "image/jpg",
            "image/gif",
            "image/webp",
            "image/bmp",
        ]
        .iter()
        .any(|kind| media.starts_with(kind));
        return raster && crate::images::data_url_image(src).is_some();
    }
    url::Url::parse(src)
        .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
}

impl Draft {
    pub fn from_markdown(text: &str) -> Draft {
        Draft::from_lines(&markdown_lines(text))
    }

    /// The HTML a browser or Office puts on the clipboard, when it has more than colors: an
    /// editor's colored code (VS Code) is better served by the plain text.
    pub fn from_pasted_html(html: &str) -> Option<PastedHtml> {
        let spans = pasted_html_to_spans(html)?;
        let mut builder = SpanLines {
            images: Some(Vec::new()),
            pasted: true,
            ..SpanLines::default()
        };
        builder.walk(&spans, &LineKind::Text, &[]);
        let images = builder.images.take().unwrap_or_default();
        let draft = Draft::from_lines(&builder.finish());
        let formatted = !images.is_empty()
            || draft.lines.iter().any(|kind| *kind != LineKind::Text)
            || draft.marks.iter().any(|mark| {
                !matches!(
                    mark.kind,
                    MarkKind::Color(_) | MarkKind::Highlight(_) | MarkKind::Size(_)
                )
            });
        formatted.then_some(PastedHtml { draft, images })
    }

    /// The text of the clipboard's HTML without pictures, for a clipboard that has no plain text.
    pub fn pasted_html_text(html: &str) -> String {
        Draft::from_spans(&pasted_spans(html)).plain_text()
    }

    pub(crate) fn inline_lines_html(&self) -> Vec<String> {
        self.to_lines()
            .iter()
            .map(|line| inline_html(&line.content, &line.marks))
            .collect()
    }

    pub fn from_spans(spans: &[Span]) -> Draft {
        let mut builder = SpanLines::default();
        builder.walk(spans, &LineKind::Text, &[]);
        Draft::from_lines(&builder.finish())
    }

    /// Resolve user and bot mentions while `<at>` spans are still distinct from literal `@name`s.
    pub fn from_spans_with_mentions(
        spans: &[Span],
        infos: &[MentionInfo],
    ) -> (Draft, Vec<MentionInput>) {
        let (draft, mentions, _) = Draft::from_sent_spans(spans, infos, &[]);
        (draft, mentions)
    }

    /// A sent message to edit, with an `OBJECT_MARK` where each picture of `shown` stands.
    /// The last value names the picture of each mark. One that also stands where no mark can, as
    /// in a table, gets none.
    pub fn from_sent_spans(
        spans: &[Span],
        infos: &[MentionInfo],
        shown: &[String],
    ) -> (Draft, Vec<MentionInput>, Vec<String>) {
        let mut builder = SpanLines {
            mention_info: infos,
            shown,
            ..Default::default()
        };
        builder.walk(spans, &LineKind::Text, &[]);
        let count =
            |urls: &[String], url: &String| urls.iter().filter(|other| *other == url).count();
        let partly = |url: &&String| {
            builder.placed.contains(url) && count(&builder.placed, url) < count(shown, url)
        };
        if shown.iter().any(|url| partly(&url)) {
            let whole: Vec<String> = shown.iter().filter(|url| !partly(url)).cloned().collect();
            return Self::from_sent_spans(spans, infos, &whole);
        }
        let draft = Draft::from_lines(&builder.lines);
        let mentions = builder
            .mentions
            .into_iter()
            .filter_map(|(line, column, input)| {
                input.at_offset(&draft, draft.content_range(line).start + column)
            })
            .collect();
        (draft.trimmed(), mentions, builder.placed)
    }

    /// Teams chat HTML.
    pub fn to_html(&self) -> String {
        let lines = self.slice(0..self.text.len());
        let mut html = String::new();
        let mut index = 0;
        while index < lines.len() {
            let kind = &lines[index].kind;
            let run_end = index
                + lines[index..]
                    .iter()
                    .take_while(|line| same_block(kind, &line.kind))
                    .count();
            let run = &lines[index..run_end];
            match kind {
                LineKind::Text => html.push_str(&paragraphs_html(run, run_end < lines.len())),
                _ if kind.is_quoted() => {
                    html.push_str("<blockquote>");
                    html.push_str(&quote_html(run));
                    html.push_str("</blockquote>");
                }
                LineKind::Heading(_) => {
                    for line in run {
                        let level = match line.kind {
                            LineKind::Heading(level) => level.clamp(1, MAX_HEADING),
                            _ => 1,
                        };
                        let inline = inline_html(&line.content, &line.marks);
                        html.push_str(&format!("<h{level}>{inline}</h{level}>"));
                    }
                }
                LineKind::Indent(_) => {
                    for line in run {
                        let level = match line.kind {
                            LineKind::Indent(level) => u32::from(level.clamp(1, MAX_INDENT)),
                            _ => 1,
                        };
                        let inline = inline_html(&line.content, &line.marks);
                        let margin = level * INDENT_PIXELS;
                        html.push_str(&format!(
                            "<p style=\"margin-left:{margin}px;\">{inline}</p>"
                        ));
                    }
                }
                LineKind::Table(_) => {
                    for line in run {
                        if let LineKind::Table(table) = &line.kind {
                            html.push_str(&table.to_html());
                        }
                    }
                }
                LineKind::Rule => html.push_str(&RULE_HTML.repeat(run.len())),
                LineKind::Code(language) => {
                    let language = language.as_deref().unwrap_or(PLAIN_LANGUAGE);
                    html.push_str(&format!(
                        "<pre class=\"language-{} skipProofing\" spellcheck=\"false\"><code>",
                        // Teams' ids are case-sensitive: `dockerFile`.
                        escape_html(language)
                    ));
                    let code = run
                        .iter()
                        .map(|line| escape_html(&line.clone().visible_content()))
                        .collect::<Vec<_>>()
                        .join("<br>");
                    html.push_str(&code);
                    html.push_str("</code></pre>");
                }
                _ => html.push_str(&list_html(run)),
            }
            index = run_end;
        }
        html
    }
    /// The text without list and quote markers and object marks.
    pub fn plain_text(&self) -> String {
        self.slice(0..self.text.len())
            .into_iter()
            .map(|line| match &line.kind {
                LineKind::Table(table) => table.plain_text(),
                LineKind::Rule => String::new(),
                _ => line.visible_content(),
            })
            .collect::<Vec<_>>()
            .join("\n")
            .replace(&format!(" {OBJECT_MARK} "), " ")
            .replace(OBJECT_MARK, "")
    }
}

impl DraftLine {
    fn visible_content(mut self) -> String {
        if self.content.contains(CUSTOM_EMOJI_MARK) {
            self.marks
                .sort_by_key(|mark| std::cmp::Reverse(mark.range.start));
            for mark in self.marks {
                if let MarkKind::CustomEmoji(key) = mark.kind
                    && let Some(emoji) = chatsvc::custom_emoji(&key)
                {
                    self.content
                        .replace_range(mark.range, &format!(":{}:", emoji.name));
                }
            }
        }
        self.content
    }
}

#[cfg(test)]
mod tests {
    use super::Scans;
    use crate::markdown::link_destination_end;

    /// Every string of up to seven of these characters, from every start: the ends found in one
    /// pass match a scan from that start.
    #[test]
    fn destination_ends_match_a_scan_from_each_start() {
        const CHARACTERS: [char; 5] = ['(', ')', 'a', ' ', 'é'];
        let mut indices = Vec::new();
        for length in 0..=7 {
            indices.clear();
            indices.resize(length, 0);
            loop {
                let source: String = indices.iter().map(|&index| CHARACTERS[index]).collect();
                let mut scans = Scans::default();
                for (start, _) in source.char_indices() {
                    assert_eq!(
                        scans.destination_end(&source, start),
                        link_destination_end(source[start..].char_indices()).map(|end| start + end),
                        "{source:?} from {start}"
                    );
                }
                let Some(position) = indices
                    .iter()
                    .rposition(|&index| index + 1 < CHARACTERS.len())
                else {
                    break;
                };
                indices[position] += 1;
                indices[position + 1..].fill(0);
            }
        }
    }
}
