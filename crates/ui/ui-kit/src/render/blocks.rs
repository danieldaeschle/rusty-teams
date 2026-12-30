use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use teams_core::{Align, Cell, CellPlace, FontSize, PROFILE_LINK_PREFIX, Span};

use super::rich_copy::is_web_address;
use crate::search_filters::same_user;

pub const IMAGE_PLACEHOLDER: &str = "[image]";
pub const CODE_PADDING: &str = "\u{2004}";
pub const EMOJI_PLACEHOLDER: &str = "\u{25a0}\u{25a0}";
const URL_PREFIXES: [&str; 3] = ["https://", "http://", "www."];
const TRAILING_PUNCTUATION: &str = ".,;:!?'\"";
const BASE_FONT_PIXELS: f32 = 14.;
// CSS absolute sizes Teams sends: xx-small = 9px, x-large = 24px, against a 14px body.
const SMALL_SCALE: f32 = 9. / 14.;
const LARGE_SCALE: f32 = 24. / 14.;
const SCRIPT_SCALE: f32 = 0.75;
const SUPERSCRIPT_RAISE: f32 = 0.35;
const SUBSCRIPT_DROP: f32 = 0.2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Script {
    Super,
    Sub,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StyleFlags {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub mention: bool,
    /// A mention of the signed-in user.
    pub mention_of_me: bool,
    pub link: bool,
    pub strike: bool,
    pub underline: bool,
    pub script: Option<Script>,
    pub size: Option<FontSize>,
    pub color: Option<u32>,
    pub background: Option<u32>,
}

impl StyleFlags {
    pub fn is_plain(&self) -> bool {
        *self == StyleFlags::default()
    }

    pub fn is_flowed(&self) -> bool {
        self.script.is_some() || self.size.is_some()
    }

    pub fn baseline_raise(&self) -> f32 {
        match self.script {
            Some(Script::Super) => SUPERSCRIPT_RAISE,
            Some(Script::Sub) => -SUBSCRIPT_DROP,
            None => 0.,
        }
    }

    pub fn font_scale(&self) -> f32 {
        let size = match self.size {
            Some(FontSize::Small) => SMALL_SCALE,
            Some(FontSize::Large) => LARGE_SCALE,
            Some(FontSize::Pixels(pixels)) => f32::from(pixels) / BASE_FONT_PIXELS,
            Some(FontSize::Hidden) | None => 1.,
        };
        match self.script {
            Some(_) => size * SCRIPT_SCALE,
            None => size,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub range: Range<usize>,
    pub style: StyleFlags,
    pub link: Option<String>,
    pub emoji: Option<InlineEmoji>,
}

/// An emoji of the text that is drawn as a picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineEmoji {
    pub url: String,
    /// The emoji itself, or ":name:" when only the picture shows it.
    pub words: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inline {
    pub text: String,
    pub segments: Vec<Segment>,
}

impl Inline {
    pub fn plain(text: &str) -> Self {
        let mut inline = Inline::default();
        inline.push(text, StyleFlags::default(), None);
        inline
    }

    fn push(&mut self, text: &str, style: StyleFlags, link: Option<&str>) {
        self.push_part(text, style, link, None);
    }

    fn push_part(
        &mut self,
        text: &str,
        style: StyleFlags,
        link: Option<&str>,
        emoji: Option<&InlineEmoji>,
    ) {
        if text.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(text);
        let end = self.text.len();
        if let Some(last) = self.segments.last_mut()
            && emoji.is_none()
            && last.emoji.is_none()
            && last.style == style
            && last.link.as_deref() == link
            && last.range.end == start
        {
            last.range.end = end;
            return;
        }
        self.segments.push(Segment {
            range: start..end,
            style,
            link: link.map(str::to_owned),
            emoji: emoji.cloned(),
        });
    }

    pub fn emoji(&self) -> Vec<(Range<usize>, String)> {
        self.segments
            .iter()
            .filter_map(|segment| {
                Some((segment.range.clone(), segment.emoji.as_ref()?.url.clone()))
            })
            .collect()
    }

    pub fn plain_text(&self) -> String {
        self.segments
            .iter()
            .filter(|segment| {
                segment.emoji.is_none() || &self.text[segment.range.clone()] != EMOJI_PLACEHOLDER
            })
            .map(|segment| self.text[segment.range.clone()].replace(CODE_PADDING, ""))
            .collect()
    }

    /// The text with a word for each emoji that is only a picture.
    pub fn spoken_text(&self) -> String {
        let words = self.segments.iter().map(|segment| self.words_of(segment));
        words.collect()
    }

    pub(super) fn words_of(&self, segment: &Segment) -> String {
        let text = &self.text[segment.range.clone()];
        match &segment.emoji {
            Some(emoji) if text == EMOJI_PLACEHOLDER => emoji.words.clone(),
            _ => text.replace(CODE_PADDING, ""),
        }
    }

    fn text_with_addresses(&self) -> String {
        let mut text = String::new();
        let mut last_link = None;
        for segment in &self.segments {
            let link = segment.link.as_deref().filter(|url| is_web_address(url));
            match link {
                Some(url) if last_link == Some(url) => {}
                Some(url) => text.push_str(url),
                None if segment.emoji.is_some()
                    && &self.text[segment.range.clone()] == EMOJI_PLACEHOLDER => {}
                None => {
                    text.push_str(&self.text[segment.range.clone()].replace(CODE_PADDING, ""));
                }
            }
            last_link = link;
        }
        text
    }

    pub fn starts_rtl(&self) -> bool {
        let is_flowed = self
            .segments
            .iter()
            .any(|segment| segment.style.is_flowed());
        !is_flowed
            && self
                .text
                .chars()
                .find(|character| character.is_alphabetic())
                .is_some_and(is_rtl_letter)
    }

    /// True when the last line starts with a letter of a right-to-left script (Hebrew, Arabic, ...). That line
    /// runs right to left, so its logical end, where trailing room goes, is the visual left.
    pub fn is_rtl(&self) -> bool {
        self.text
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .and_then(|line| line.chars().find(|c| c.is_alphabetic()))
            .is_some_and(is_rtl_letter)
    }

    pub fn with_trailing_room(&self, width_in_spaces: usize) -> Inline {
        let mut padded = self.clone();
        padded.push(
            &super::selectable::TIME_ROOM
                .to_string()
                .repeat(width_in_spaces),
            StyleFlags::default(),
            None,
        );
        padded
    }

    fn slice(&self, range: Range<usize>) -> Inline {
        let mut part = Inline::default();
        for segment in &self.segments {
            let start = segment.range.start.max(range.start);
            let end = segment.range.end.min(range.end);
            if start < end {
                part.push_part(
                    &self.text[start..end],
                    segment.style,
                    segment.link.as_deref(),
                    segment.emoji.as_ref(),
                );
            }
        }
        part
    }

    pub fn is_blank(&self) -> bool {
        self.text.trim().is_empty()
    }

    fn trim_end(&mut self) {
        let trimmed = self.text.trim_end().len();
        self.text.truncate(trimmed);
        self.segments.retain_mut(|segment| {
            segment.range.end = segment.range.end.min(trimmed);
            segment.range.start < segment.range.end
        });
    }

    fn without(&self, needle: &str) -> Inline {
        let mut stripped = Inline::default();
        for segment in &self.segments {
            let text = self.text[segment.range.clone()].replace(needle, "");
            stripped.push_part(
                &text,
                segment.style,
                segment.link.as_deref(),
                segment.emoji.as_ref(),
            );
        }
        stripped.trim_end();
        let leading = stripped.text.len() - stripped.text.trim_start().len();
        if leading > 0 {
            let mut trimmed = Inline::default();
            for segment in &stripped.segments {
                let text = stripped.text[segment.range.clone()].to_owned();
                let skip = leading.saturating_sub(segment.range.start).min(text.len());
                trimmed.push_part(
                    &text[skip..],
                    segment.style,
                    segment.link.as_deref(),
                    segment.emoji.as_ref(),
                );
            }
            return trimmed;
        }
        stripped
    }

    pub fn links(&self) -> Vec<(Range<usize>, String)> {
        self.segments
            .iter()
            .filter_map(|segment| Some((segment.range.clone(), segment.link.clone()?)))
            .collect()
    }
}

impl Segment {
    fn is_mention_of(&self, user_id: &str) -> bool {
        self.style.mention
            && self
                .link
                .as_deref()
                .and_then(|link| link.strip_prefix(PROFILE_LINK_PREFIX))
                .is_some_and(|mentioned| same_user(mentioned, user_id))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Paragraph(Inline),
    Heading {
        level: u8,
        inline: Inline,
    },
    Code {
        language: Option<String>,
        code: String,
    },
    CodeLine {
        code: String,
    },
    Reply {
        message_id: Option<String>,
        children: Vec<Block>,
    },
    Quote(Vec<Block>),
    Indent {
        level: u8,
        children: Vec<Block>,
    },
    List {
        ordered: bool,
        start: u32,
        items: Vec<Vec<Block>>,
    },
    Table {
        header: bool,
        rows: Vec<Vec<TableCell>>,
    },
    Rule,
    Image {
        url: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableCell {
    pub inline: Inline,
    /// Images inside the cell, drawn in the cell by a renderer that knows them.
    pub images: Vec<String>,
    pub align: Align,
    pub place: CellPlace,
}

impl TableCell {
    fn of(spans: &[Span], align: Align) -> TableCell {
        let mut images = Vec::new();
        collect_images(spans, &mut images);
        let inline = inline_of(spans);
        let inline = if images.is_empty() {
            inline
        } else {
            inline.without(IMAGE_PLACEHOLDER)
        };
        TableCell {
            place: CellPlace::default(),
            inline,
            images,
            align,
        }
    }
}

fn collect_images(spans: &[Span], images: &mut Vec<String>) {
    for span in spans {
        match span {
            Span::Image { hosted_content_url } => images.push(hosted_content_url.clone()),
            Span::Bold(children)
            | Span::Italic(children)
            | Span::Strike(children)
            | Span::Superscript(children)
            | Span::Subscript(children)
            | Span::Sized(_, children)
            | Span::Underline(children)
            | Span::BlockQuote(children)
            | Span::Link { children, .. }
            | Span::Colored { children, .. }
            | Span::Heading { children, .. }
            | Span::Indent { children, .. } => collect_images(children, images),
            _ => {}
        }
    }
}

/// Image urls that a table draws inside its cells.
pub fn table_images(block: &Block) -> Vec<&str> {
    match block {
        Block::Table { rows, .. } => rows
            .iter()
            .flatten()
            .flat_map(|cell| cell.images.iter().map(String::as_str))
            .collect(),
        _ => Vec::new(),
    }
}

impl Block {
    pub fn markdown(&self) -> Option<String> {
        self.written(&Inline::plain_text)
    }

    /// `markdown` with the address of a link in place of its text, as Teams copies a message.
    pub fn copied_text(&self) -> Option<String> {
        self.written(&Inline::text_with_addresses)
    }

    fn written(&self, text_of: &dyn Fn(&Inline) -> String) -> Option<String> {
        let join = |blocks: &[Block]| {
            blocks
                .iter()
                .filter_map(|block| block.written(text_of))
                .collect::<Vec<_>>()
                .join("\n")
        };
        match self {
            Block::Paragraph(inline) | Block::Heading { inline, .. } => Some(text_of(inline)),
            Block::Code { code, .. } => Some(format!("```\n{code}\n```")),
            Block::CodeLine { code } => Some(format!("`{code}`")),
            Block::List {
                ordered,
                start,
                items,
            } => Some(
                items
                    .iter()
                    .enumerate()
                    .map(|(offset, item)| match ordered {
                        true => format!("{}. {}", *start as usize + offset, join(item)),
                        false => format!("- {}", join(item)),
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Block::Table { rows, .. } => Some(
                rows.iter()
                    .map(|row| {
                        row.iter()
                            .map(|cell| text_of(&cell.inline))
                            .collect::<Vec<_>>()
                            .join(" | ")
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Block::Quote(children) | Block::Indent { children, .. } => Some(join(children)),
            Block::Reply { .. } | Block::Rule | Block::Image { .. } => None,
        }
    }

    pub fn first_line(&self) -> Option<String> {
        match self {
            Block::Paragraph(inline) | Block::Heading { inline, .. } => Some(inline.plain_text()),
            Block::Code { code, .. } | Block::CodeLine { code } => Some(code.clone()),
            Block::List { items, .. } => items.first()?.iter().find_map(Block::first_line),
            Block::Table { rows, .. } => Some(rows.first()?.first()?.inline.plain_text()),
            Block::Quote(children) | Block::Indent { children, .. } => {
                children.iter().find_map(Block::first_line)
            }
            Block::Reply { .. } | Block::Rule | Block::Image { .. } => None,
        }
    }

    pub fn has_trailing_inline(&self) -> bool {
        match self {
            Block::Paragraph(_) => true,
            Block::List { items, .. } => items
                .last()
                .and_then(|item| item.last())
                .is_some_and(Block::has_trailing_inline),
            _ => false,
        }
    }

    pub fn starts_rtl(&self) -> bool {
        match self {
            Block::Paragraph(inline) | Block::Heading { inline, .. } => inline.starts_rtl(),
            _ => false,
        }
    }

    /// An entry of a checklist: the box stands for the bullet.
    pub fn starts_with_checkbox(&self) -> bool {
        matches!(self, Block::Paragraph(inline)
            if inline.text.starts_with(['\u{2610}', '\u{2611}']))
    }

    pub fn ends_rtl(&self) -> bool {
        match self {
            Block::Paragraph(inline) => inline.is_rtl(),
            Block::List { items, .. } => items
                .last()
                .and_then(|item| item.last())
                .is_some_and(Block::ends_rtl),
            _ => false,
        }
    }

    pub fn last_inline_mut(&mut self) -> Option<&mut Inline> {
        match self {
            Block::Paragraph(inline) => Some(inline),
            Block::List { items, .. } => items.last_mut()?.last_mut()?.last_inline_mut(),
            _ => None,
        }
    }
}

fn is_rtl_letter(letter: char) -> bool {
    matches!(
        letter,
        '\u{0590}'..='\u{08FF}' | '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFF}' | '\u{10800}'..='\u{10FFF}'
    )
}

fn unlink(blocks: &mut [Block]) {
    for block in blocks {
        match block {
            Block::Paragraph(inline) | Block::Heading { inline, .. } => {
                for segment in &mut inline.segments {
                    segment.link = None;
                    segment.style.link = false;
                }
            }
            Block::Reply { children, .. }
            | Block::Quote(children)
            | Block::Indent { children, .. } => unlink(children),
            Block::List { items, .. } => items.iter_mut().for_each(|item| unlink(item)),
            _ => {}
        }
    }
}

/// Marks the mentions of the signed-in user, but not those in a quoted message.
pub fn mark_mentions_of_me(blocks: &mut [Block], my_user_id: &str) {
    let mark = |inline: &mut Inline| {
        for segment in &mut inline.segments {
            segment.style.mention_of_me = segment.is_mention_of(my_user_id);
        }
    };
    let mut pending: Vec<&mut Block> = blocks.iter_mut().collect();
    while let Some(block) = pending.pop() {
        match block {
            Block::Paragraph(inline) | Block::Heading { inline, .. } => mark(inline),
            Block::Table { rows, .. } => rows
                .iter_mut()
                .flatten()
                .for_each(|cell| mark(&mut cell.inline)),
            Block::Quote(children) | Block::Indent { children, .. } => pending.extend(children),
            Block::List { items, .. } => pending.extend(items.iter_mut().flatten()),
            Block::Reply { .. }
            | Block::Code { .. }
            | Block::CodeLine { .. }
            | Block::Rule
            | Block::Image { .. } => {}
        }
    }
}

pub fn strip_image_placeholders(blocks: Vec<Block>) -> Vec<Block> {
    blocks
        .into_iter()
        .filter_map(|block| match block {
            Block::Paragraph(inline) => {
                let stripped = inline.without(IMAGE_PLACEHOLDER);
                (!stripped.is_blank()).then_some(Block::Paragraph(stripped))
            }
            Block::Reply {
                message_id,
                children,
            } => {
                let children = strip_image_placeholders(children);
                (!children.is_empty()).then_some(Block::Reply {
                    message_id,
                    children,
                })
            }
            Block::Quote(children) => {
                let children = strip_image_placeholders(children);
                (!children.is_empty()).then_some(Block::Quote(children))
            }
            Block::Indent { level, children } => {
                let children = strip_image_placeholders(children);
                (!children.is_empty()).then_some(Block::Indent { level, children })
            }
            Block::List {
                ordered,
                start,
                items,
            } => {
                let items: Vec<Vec<Block>> = items
                    .into_iter()
                    .map(strip_image_placeholders)
                    .filter(|item| !item.is_empty())
                    .collect();
                (!items.is_empty()).then_some(Block::List {
                    ordered,
                    start,
                    items,
                })
            }
            other => Some(other),
        })
        .collect()
}

pub fn emoji_urls(blocks: &[Block]) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    for (_, url) in inlines(blocks).into_iter().flat_map(Inline::emoji) {
        if !urls.contains(&url) {
            urls.push(url);
        }
    }
    urls
}

/// Every text in the blocks and in what they hold.
pub(super) fn inlines(blocks: &[Block]) -> Vec<&Inline> {
    let mut found = Vec::new();
    let mut pending: Vec<&Block> = blocks.iter().collect();
    while let Some(block) = pending.pop() {
        match block {
            Block::Paragraph(inline) | Block::Heading { inline, .. } => found.push(inline),
            Block::Table { rows, .. } => {
                found.extend(rows.iter().flatten().map(|cell| &cell.inline));
            }
            Block::Reply { children, .. }
            | Block::Quote(children)
            | Block::Indent { children, .. } => pending.extend(children),
            Block::List { items, .. } => pending.extend(items.iter().flatten()),
            Block::Code { .. } | Block::CodeLine { .. } | Block::Rule | Block::Image { .. } => {}
        }
    }
    found
}

pub fn layout_blocks(spans: &[Span]) -> Vec<Block> {
    layout_blocks_with(spans, Images::TopLevel, true)
}

/// Chat messages can draw pictures inside list items. Text previews and cards
/// still need the inline placeholder there.
pub fn layout_message_blocks(spans: &[Span]) -> Vec<Block> {
    layout_blocks_with(spans, Images::Message, true)
}

pub fn layout_card_blocks(spans: &[Span]) -> Vec<Block> {
    layout_blocks_with(spans, Images::TopLevel, false)
}

#[derive(Clone, Copy, PartialEq)]
enum Images {
    Inline,
    TopLevel,
    Message,
}

fn layout_blocks_with(spans: &[Span], images: Images, frame_code: bool) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut current = Inline::default();
    for span in spans {
        match span {
            Span::CodeBlock { language, code } => {
                flush(&mut current, &mut blocks, frame_code);
                blocks.push(Block::Code {
                    language: language.clone(),
                    code: code.trim_end_matches('\n').to_owned(),
                });
            }
            Span::Quote {
                message_id,
                children,
            } => {
                flush(&mut current, &mut blocks, frame_code);
                let mut inner = layout_blocks_with(children, Images::Inline, frame_code);
                unlink(&mut inner);
                if !inner.is_empty() {
                    blocks.push(Block::Reply {
                        message_id: message_id.clone(),
                        children: inner,
                    });
                }
            }
            Span::BlockQuote(children) => {
                flush(&mut current, &mut blocks, frame_code);
                let inner = layout_blocks_with(children, Images::Inline, frame_code);
                if !inner.is_empty() {
                    blocks.push(Block::Quote(inner));
                }
            }
            Span::Indent { level, children } => {
                flush(&mut current, &mut blocks, frame_code);
                let inner = layout_blocks_with(children, images, frame_code);
                if !inner.is_empty() {
                    blocks.push(Block::Indent {
                        level: *level,
                        children: inner,
                    });
                }
            }
            Span::List {
                ordered,
                start,
                items,
            } => {
                flush(&mut current, &mut blocks, frame_code);
                let item_images = if images == Images::Message {
                    Images::Message
                } else {
                    Images::Inline
                };
                let items: Vec<Vec<Block>> = items
                    .iter()
                    // The bullet shares the item's line, so code alone in an item is
                    // not "alone on its line": it stays an inline chip instead of
                    // becoming a framed code line.
                    .map(|item| layout_blocks_with(item, item_images, false))
                    .filter(|item| !item.is_empty())
                    .collect();
                if !items.is_empty() {
                    blocks.push(Block::List {
                        ordered: *ordered,
                        start: *start,
                        items,
                    });
                }
            }
            Span::Table {
                header_rows,
                aligns,
                rows,
                merged,
            } => {
                flush(&mut current, &mut blocks, frame_code);
                let mut rows: Vec<Vec<TableCell>> = rows
                    .iter()
                    .map(|row| {
                        (row.iter().enumerate())
                            .map(|(column, cell)| {
                                TableCell::of(cell, aligns.get(column).copied().unwrap_or_default())
                            })
                            .collect()
                    })
                    .collect();
                if !merged.is_empty() {
                    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
                    for (row_index, row) in rows.iter_mut().enumerate() {
                        row.resize_with(columns, || TableCell::of(&[], Align::Left));
                        for (column, cell) in row.iter_mut().enumerate() {
                            cell.place = CellPlace::of(merged, Cell::new(row_index, column));
                        }
                    }
                }
                if !rows.is_empty() {
                    blocks.push(Block::Table {
                        header: *header_rows > 0,
                        rows,
                    });
                }
            }
            Span::Heading { level, children } => {
                flush(&mut current, &mut blocks, frame_code);
                let inline = inline_of(children);
                if !inline.is_blank() {
                    blocks.push(Block::Heading {
                        level: *level,
                        inline,
                    });
                }
            }
            Span::Rule => {
                flush(&mut current, &mut blocks, frame_code);
                blocks.push(Block::Rule);
            }
            Span::Image { hosted_content_url } if images != Images::Inline => {
                flush(&mut current, &mut blocks, frame_code);
                blocks.push(Block::Image {
                    url: hosted_content_url.clone(),
                });
            }
            other => append_inline(
                std::slice::from_ref(other),
                StyleFlags::default(),
                None,
                &mut current,
            ),
        }
    }
    flush(&mut current, &mut blocks, frame_code);
    blocks
}

fn inline_of(spans: &[Span]) -> Inline {
    let mut inline = Inline::default();
    append_inline(spans, StyleFlags::default(), None, &mut inline);
    inline.trim_end();
    pad_code(inline)
}

fn trimmed(mut inline: Inline) -> Inline {
    inline.trim_end();
    let leading = inline.text.len() - inline.text.trim_start().len();
    if leading > 0 {
        inline.text.drain(..leading);
        inline.segments.retain_mut(|segment| {
            segment.range.start = segment.range.start.saturating_sub(leading);
            segment.range.end = segment.range.end.saturating_sub(leading);
            segment.range.start < segment.range.end
        });
    }
    inline
}

fn flush(current: &mut Inline, blocks: &mut Vec<Block>, frame_code: bool) {
    let inline = trimmed(std::mem::take(current));
    if inline.is_blank() {
        return;
    }
    if !frame_code {
        blocks.push(Block::Paragraph(pad_code(inline)));
        return;
    }
    for piece in split_code_lines(inline) {
        match piece {
            LinePiece::Text(text) => {
                let text = trimmed(text);
                if !text.is_blank() {
                    blocks.push(Block::Paragraph(pad_code(text)));
                }
            }
            LinePiece::Code(code) => blocks.push(Block::CodeLine { code }),
        }
    }
}

fn is_own_line(text: &str, range: &Range<usize>) -> bool {
    let before = &text[..range.start];
    let after = &text[range.end..];
    let line_start = before.rfind('\n').map_or(0, |position| position + 1);
    let line_end = after.find('\n').unwrap_or(after.len());
    before[line_start..].trim().is_empty() && after[..line_end].trim().is_empty()
}

enum LinePiece {
    Text(Inline),
    Code(String),
}

fn split_code_lines(inline: Inline) -> Vec<LinePiece> {
    let mut pieces = Vec::new();
    let mut cursor = 0;
    for segment in &inline.segments {
        let code = &inline.text[segment.range.clone()];
        if !segment.style.code
            || segment.link.is_some()
            || code.trim().is_empty()
            || !is_own_line(&inline.text, &segment.range)
        {
            continue;
        }
        pieces.push(LinePiece::Text(inline.slice(cursor..segment.range.start)));
        pieces.push(LinePiece::Code(code.trim().to_owned()));
        cursor = segment.range.end;
    }
    pieces.push(LinePiece::Text(inline.slice(cursor..inline.text.len())));
    pieces
}

fn pad_code(inline: Inline) -> Inline {
    if !inline.segments.iter().any(|segment| segment.style.code) {
        return inline;
    }
    let mut padded = Inline::default();
    for (index, segment) in inline.segments.iter().enumerate() {
        let text = &inline.text[segment.range.clone()];
        let touches = |neighbour: Option<&Segment>| {
            neighbour.is_some_and(|neighbour| !neighbour.style.code && !neighbour.range.is_empty())
        };
        let previous = index
            .checked_sub(1)
            .and_then(|previous| inline.segments.get(previous));
        if segment.style.code && touches(previous) {
            padded.push(CODE_PADDING, StyleFlags::default(), None);
        }
        padded.push_part(
            text,
            segment.style,
            segment.link.as_deref(),
            segment.emoji.as_ref(),
        );
        if segment.style.code && touches(inline.segments.get(index + 1)) {
            padded.push(CODE_PADDING, StyleFlags::default(), None);
        }
    }
    padded
}

fn append_inline(spans: &[Span], style: StyleFlags, link: Option<&str>, out: &mut Inline) {
    for span in spans {
        match span {
            Span::Text(text) if link.is_none() && !style.code => {
                push_linkified(text, style, out);
            }
            Span::Text(text) if !style.code => push_with_emoji(text, style, link, out),
            Span::Text(text) => out.push(text, style, link),
            Span::Bold(children) => append_inline(
                children,
                StyleFlags {
                    bold: true,
                    ..style
                },
                link,
                out,
            ),
            Span::Italic(children) => append_inline(
                children,
                StyleFlags {
                    italic: true,
                    ..style
                },
                link,
                out,
            ),
            Span::Strike(children) => append_inline(
                children,
                StyleFlags {
                    strike: true,
                    ..style
                },
                link,
                out,
            ),
            Span::Underline(children) => append_inline(
                children,
                StyleFlags {
                    underline: true,
                    ..style
                },
                link,
                out,
            ),
            Span::Superscript(children) => append_inline(
                children,
                StyleFlags {
                    script: Some(Script::Super),
                    ..style
                },
                link,
                out,
            ),
            Span::Subscript(children) => append_inline(
                children,
                StyleFlags {
                    script: Some(Script::Sub),
                    ..style
                },
                link,
                out,
            ),
            Span::Sized(FontSize::Hidden, _) => {}
            Span::Sized(size, children) => append_inline(
                children,
                StyleFlags {
                    size: Some(*size),
                    ..style
                },
                link,
                out,
            ),
            Span::Colored {
                color,
                background,
                children,
            } => append_inline(
                children,
                StyleFlags {
                    color: color.or(style.color),
                    background: background.or(style.background),
                    ..style
                },
                link,
                out,
            ),
            Span::Heading { children, .. } => {
                append_inline(
                    children,
                    StyleFlags {
                        bold: true,
                        ..style
                    },
                    link,
                    out,
                );
                out.push("\n", style, link);
            }
            Span::Code(text) => out.push(
                text,
                StyleFlags {
                    code: true,
                    ..style
                },
                link,
            ),
            Span::CodeBlock { code, .. } => out.push(
                code.trim_end_matches('\n'),
                StyleFlags {
                    code: true,
                    ..style
                },
                link,
            ),
            Span::Link { url, children } => append_inline(
                children,
                StyleFlags {
                    link: true,
                    ..style
                },
                Some(url.as_str()),
                out,
            ),
            Span::Mention { name, id } => {
                let label = format!("@{}", name.trim_start_matches('@'));
                let profile_link = id
                    .as_deref()
                    .filter(|id| id.starts_with(PROFILE_LINK_PREFIX));
                out.push(
                    &label,
                    StyleFlags {
                        mention: true,
                        ..style
                    },
                    profile_link.or(link),
                );
            }
            Span::LineBreak | Span::Rule => out.push("\n", style, link),
            Span::Quote { children, .. }
            | Span::BlockQuote(children)
            | Span::Indent { children, .. } => {
                append_inline(children, style, link, out);
                out.push("\n", style, link);
            }
            Span::List { items, .. } => {
                for item in items {
                    append_inline(item, style, link, out);
                    out.push("\n", style, link);
                }
            }
            Span::Table { rows, .. } => {
                for row in rows {
                    for (index, cell) in row.iter().enumerate() {
                        if index > 0 {
                            out.push(" ", style, link);
                        }
                        append_inline(cell, style, link, out);
                    }
                    out.push("\n", style, link);
                }
            }
            Span::Image { .. } => out.push(IMAGE_PLACEHOLDER, style, link),
            Span::CustomEmoji { name, url, glyph } => {
                let emoji = InlineEmoji {
                    url: url.clone(),
                    words: glyph.clone().unwrap_or_else(|| format!(":{name}:")),
                };
                out.push_part(EMOJI_PLACEHOLDER, style, link, Some(&emoji))
            }
        }
    }
}

fn push_linkified(text: &str, style: StyleFlags, out: &mut Inline) {
    let mut rest = text;
    while let Some((start, end)) = find_url(rest) {
        push_with_emoji(&rest[..start], style, None, out);
        let visible = &rest[start..end];
        let target = if visible.starts_with("www.") {
            format!("https://{visible}")
        } else {
            visible.to_owned()
        };
        out.push(
            visible,
            StyleFlags {
                link: true,
                ..style
            },
            Some(&target),
        );
        rest = &rest[end..];
    }
    push_with_emoji(rest, style, None, out);
}

/// Text whose emoji keep their glyph (width, copied text) and carry the Teams still image drawn
/// over it, as Teams shows emoji in a message.
fn push_with_emoji(text: &str, style: StyleFlags, link: Option<&str>, out: &mut Inline) {
    if text.is_ascii() {
        out.push(text, style, link);
        return;
    }
    let mut plain_start = 0;
    for (start, grapheme) in text.grapheme_indices(true) {
        let Some(url) = crate::emoticons::still_image_url(grapheme) else {
            continue;
        };
        out.push(&text[plain_start..start], style, link);
        let emoji = InlineEmoji {
            url,
            words: grapheme.to_owned(),
        };
        out.push_part(grapheme, style, link, Some(&emoji));
        plain_start = start + grapheme.len();
    }
    out.push(&text[plain_start..], style, link);
}

fn find_url(text: &str) -> Option<(usize, usize)> {
    let mut previous_is_boundary = true;
    for (start, character) in text.char_indices() {
        if previous_is_boundary
            && let Some(prefix) = URL_PREFIXES
                .iter()
                .find(|prefix| text[start..].starts_with(**prefix))
        {
            let length = text[start..]
                .find(char::is_whitespace)
                .unwrap_or(text.len() - start);
            let end = start + trimmed_url_length(&text[start..start + length]);
            if end > start + prefix.len() {
                return Some((start, end));
            }
        }
        previous_is_boundary = !character.is_alphanumeric();
    }
    None
}

fn trimmed_url_length(candidate: &str) -> usize {
    let mut url = candidate;
    while let Some(last) = url.chars().next_back() {
        let opener = match last {
            ')' => Some('('),
            ']' => Some('['),
            '}' => Some('{'),
            _ => None,
        };
        let trimmable = match opener {
            Some(opener) => url.matches(last).count() > url.matches(opener).count(),
            None => TRAILING_PUNCTUATION.contains(last),
        };
        if !trimmable {
            break;
        }
        url = &url[..url.len() - last.len_utf8()];
    }
    url.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> Span {
        Span::Text(value.to_owned())
    }

    #[test]
    fn a_paragraph_starting_with_a_right_to_left_letter_is_rtl() {
        assert!(Inline::plain("\u{05d6}\u{05d4} C++").is_rtl());
        assert!(Inline::plain("1. \u{0645}\u{0631}\u{062d}\u{0628}\u{0627}").is_rtl());
        assert!(!Inline::plain("hello \u{05d6}\u{05d4}").is_rtl());
        assert!(!Inline::plain("@John \u{05e9}\u{05dc}\u{05d5}\u{05dd}").is_rtl());
        assert!(!Inline::plain("123").is_rtl());
    }

    #[test]
    fn the_first_letter_decides_the_side_a_paragraph_starts_on() {
        assert!(Inline::plain("\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}\nhello").starts_rtl());
        assert!(!Inline::plain("hello\n\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}").starts_rtl());
    }

    #[test]
    fn the_paragraph_that_holds_the_time_decides_the_side_of_a_list() {
        let arabic = "\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}";
        let list = |paragraphs: &[&str]| Block::List {
            ordered: false,
            start: 1,
            items: vec![
                paragraphs
                    .iter()
                    .map(|text| Block::Paragraph(Inline::plain(text)))
                    .collect(),
            ],
        };
        assert!(list(&["hello", arabic]).ends_rtl());
        assert!(!list(&[arabic, "hello"]).ends_rtl());
    }

    #[test]
    fn the_last_item_decides_the_side_of_a_list() {
        let list = |items: &[&str]| Block::List {
            ordered: false,
            start: 1,
            items: items
                .iter()
                .map(|item| vec![Block::Paragraph(Inline::plain(item))])
                .collect(),
        };
        let arabic = "\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}";
        assert!(list(&["hello", arabic]).ends_rtl());
        assert!(!list(&[arabic, "hello"]).ends_rtl());
    }

    #[test]
    fn the_last_line_decides_the_direction() {
        assert!(Inline::plain("hello\n\u{05e9}\u{05dc}\u{05d5}\u{05dd}").is_rtl());
        assert!(!Inline::plain("\u{05e9}\u{05dc}\u{05d5}\u{05dd}\nhello").is_rtl());
        assert!(Inline::plain("hello\n\u{05e9}\u{05dc}\u{05d5}\u{05dd}\n").is_rtl());
    }

    #[test]
    fn teams_emoji_in_text_carry_their_image_and_stay_in_copied_text() {
        let blocks = layout_blocks(&[text("ok \u{1f60a} done \u{1f600}")]);
        let Block::Paragraph(inline) = &blocks[0] else {
            panic!("paragraph");
        };
        let emoji = inline.emoji();
        assert_eq!(emoji.len(), 1, "only the emoji Teams has an image for");
        assert_eq!(&inline.text[emoji[0].0.clone()], "\u{1f60a}");
        assert!(
            emoji[0]
                .1
                .starts_with("https://statics.teams.cdn.office.net/")
        );
        assert_eq!(inline.plain_text(), "ok \u{1f60a} done \u{1f600}");
    }

    #[test]
    fn an_emoji_next_to_inline_code_keeps_its_image() {
        let blocks = layout_blocks(&[
            text("run "),
            Span::Code("cargo test".into()),
            text(" \u{1f680}"),
        ]);
        let Block::Paragraph(inline) = &blocks[0] else {
            panic!("paragraph");
        };
        assert_eq!(inline.emoji().len(), 1);
    }

    #[test]
    fn org_emoji_sit_in_the_text_and_stay_out_of_copied_text() {
        let emoji = |url: &str| Span::CustomEmoji {
            name: "cat".into(),
            url: url.into(),
            glyph: None,
        };
        let blocks = layout_blocks(&[text("hi "), emoji("a"), emoji("a"), text(" ok")]);
        let Block::Paragraph(inline) = &blocks[0] else {
            panic!("paragraph expected");
        };
        assert_eq!(inline.emoji().len(), 2);
        assert_eq!(inline.plain_text(), "hi  ok");
        assert_eq!(emoji_urls(&blocks), vec!["a".to_owned()]);
        let trailing = layout_blocks(&[text("bye "), emoji("b")]);
        let Block::Paragraph(inline) = &trailing[0] else {
            panic!("paragraph expected");
        };
        assert_eq!(inline.emoji().len(), 1);
    }

    #[test]
    fn plain_text_is_one_paragraph() {
        let blocks = layout_blocks(&[text("hello ")]);
        assert_eq!(blocks, vec![Block::Paragraph(Inline::plain("hello"))]);
    }

    #[test]
    fn bold_and_italic_nest_into_flags() {
        let blocks = layout_blocks(&[
            text("a "),
            Span::Bold(vec![Span::Italic(vec![text("b")])]),
            text(" c"),
        ]);
        let Block::Paragraph(inline) = &blocks[0] else {
            panic!("paragraph expected")
        };
        assert_eq!(inline.text, "a b c");
        assert_eq!(inline.segments.len(), 3);
        assert!(inline.segments[1].style.bold && inline.segments[1].style.italic);
        assert_eq!(inline.segments[1].range, 2..3);
    }

    #[test]
    fn a_copied_message_has_the_address_in_place_of_the_link_text() {
        let url = "https://example.org/join".to_owned();
        let blocks = layout_blocks(&[
            text("Here: "),
            Span::Link {
                url,
                children: vec![text("Join "), Span::Bold(vec![text("now")])],
            },
            text("!"),
        ]);
        assert_eq!(blocks[0].markdown().unwrap(), "Here: Join now!");
        assert_eq!(
            blocks[0].copied_text().unwrap(),
            "Here: https://example.org/join!"
        );
    }

    #[test]
    fn link_keeps_url_and_range() {
        let blocks = layout_blocks(&[
            text("see "),
            Span::Link {
                url: "https://example.com".into(),
                children: vec![text("here")],
            },
        ]);
        let Block::Paragraph(inline) = &blocks[0] else {
            panic!("paragraph expected")
        };
        assert_eq!(
            inline.links(),
            vec![(4..8, "https://example.com".to_owned())]
        );
    }

    fn paragraph_inline(spans: &[Span]) -> Inline {
        let Block::Paragraph(inline) = layout_blocks(spans).remove(0) else {
            panic!("paragraph expected")
        };
        inline
    }

    #[test]
    fn plain_url_at_end_becomes_link() {
        let inline = paragraph_inline(&[text("see https://example.com/a")]);
        assert_eq!(
            inline.links(),
            vec![(4..25, "https://example.com/a".to_owned())]
        );
        assert!(inline.segments[1].style.link);
    }

    #[test]
    fn trailing_period_stays_outside_url() {
        let inline = paragraph_inline(&[text("go to http://example.com. Then")]);
        assert_eq!(
            inline.links(),
            vec![(6..24, "http://example.com".to_owned())]
        );
    }

    #[test]
    fn balanced_parentheses_stay_in_url() {
        for url in [
            "https://example.com/Rust_(language)",
            "https://example.com/Product_Support_(2nd_level)/Ticket/912",
        ] {
            for body in [
                format!("<p>({url}).</p>"),
                teams_core::markdown_to_html(&format!("([{url}]({url})).")),
            ] {
                let inline = paragraph_inline(&teams_core::html_to_spans(&body));
                assert_eq!(inline.text, format!("({url})."));
                assert_eq!(inline.links(), vec![(1..1 + url.len(), url.to_owned())]);
            }
        }
        let wrapped = paragraph_inline(&[text("(see https://example.com)")]);
        assert_eq!(wrapped.links()[0].1, "https://example.com");
    }

    #[test]
    fn www_url_gets_https_target() {
        let inline = paragraph_inline(&[text("www.example.com!")]);
        assert_eq!(inline.text, "www.example.com!");
        assert_eq!(
            inline.links(),
            vec![(0..15, "https://www.example.com".to_owned())]
        );
    }

    #[test]
    fn text_without_url_has_no_links() {
        let inline = paragraph_inline(&[text("no link, just www. and https:// here")]);
        assert!(inline.links().is_empty());
    }

    #[test]
    fn url_inside_link_stays_one_link() {
        let inline = paragraph_inline(&[Span::Link {
            url: "https://target.example".into(),
            children: vec![text("https://shown.example")],
        }]);
        assert_eq!(
            inline.links(),
            vec![(0..21, "https://target.example".to_owned())]
        );
    }

    #[test]
    fn only_mentions_of_me_are_marked() {
        let mention = |user: &str| Span::Mention {
            name: user.into(),
            id: Some(format!("{PROFILE_LINK_PREFIX}{user}")),
        };
        let marked = |spans: &[Span]| {
            let mut blocks = layout_message_blocks(spans);
            mark_mentions_of_me(&mut blocks, "me");
            format!("{blocks:?}").matches("mention_of_me: true").count()
        };
        let both = [mention("ada"), text(" and "), mention("me")];
        assert_eq!(marked(&both), 1);
        assert_eq!(marked(&[mention("8:orgid:ME")]), 1, "with the prefix");
        assert_eq!(marked(&[Span::BlockQuote(vec![mention("me")])]), 1);
        assert_eq!(marked(&[mention("ada"), text("me")]), 0);
        let quoted_message = Span::Quote {
            message_id: None,
            children: vec![mention("me")],
        };
        assert_eq!(marked(&[quoted_message]), 0);
    }

    #[test]
    fn mention_gets_an_at_sign_once() {
        let blocks = layout_blocks(&[
            Span::Mention {
                name: "Ada".into(),
                id: None,
            },
            text(" "),
            Span::Mention {
                name: "@Bob".into(),
                id: None,
            },
        ]);
        let Block::Paragraph(inline) = &blocks[0] else {
            panic!("paragraph expected")
        };
        assert_eq!(inline.text, "@Ada @Bob");
        assert!(inline.segments[0].style.mention);
    }

    #[test]
    fn code_block_splits_paragraphs() {
        let blocks = layout_blocks(&[
            text("before"),
            Span::CodeBlock {
                language: None,
                code: "let x = 1;\n".into(),
            },
            text("after"),
        ]);
        assert_eq!(
            blocks,
            vec![
                Block::Paragraph(Inline::plain("before")),
                Block::Code {
                    language: None,
                    code: "let x = 1;".into()
                },
                Block::Paragraph(Inline::plain("after")),
            ]
        );
    }

    #[test]
    fn lists_nest_and_quotes_are_blocks() {
        let blocks = layout_blocks(&[
            Span::List {
                ordered: true,
                start: 3,
                items: vec![
                    vec![text("one")],
                    vec![
                        text("two"),
                        Span::List {
                            ordered: false,
                            start: 1,
                            items: vec![vec![text("inner")]],
                        },
                    ],
                ],
            },
            Span::Quote {
                message_id: Some("m1".into()),
                children: vec![text("quoted")],
            },
        ]);
        assert_eq!(
            blocks,
            vec![
                Block::List {
                    ordered: true,
                    start: 3,
                    items: vec![
                        vec![Block::Paragraph(Inline::plain("one"))],
                        vec![
                            Block::Paragraph(Inline::plain("two")),
                            Block::List {
                                ordered: false,
                                start: 1,
                                items: vec![vec![Block::Paragraph(Inline::plain("inner"))]],
                            },
                        ],
                    ],
                },
                Block::Reply {
                    message_id: Some("m1".into()),
                    children: vec![Block::Paragraph(Inline::plain("quoted"))]
                },
            ]
        );
    }

    fn cell(text: &str) -> TableCell {
        TableCell {
            place: CellPlace::default(),
            inline: Inline::plain(text),
            images: Vec::new(),
            align: Align::Left,
        }
    }

    #[test]
    fn an_image_in_a_cell_stays_in_the_cell() {
        let image = Span::Image {
            hosted_content_url: "https://img/1".into(),
        };
        let blocks = layout_blocks(&[Span::Table {
            header_rows: 0,
            merged: Vec::new(),
            aligns: vec![],
            rows: vec![vec![vec![image], vec![text("words")]]],
        }]);
        let [Block::Table { rows, .. }] = blocks.as_slice() else {
            panic!("one table: {blocks:?}");
        };
        assert_eq!(rows[0][0].images, ["https://img/1"]);
        assert!(rows[0][0].inline.is_blank());
        assert_eq!(rows[0][1], cell("words"));
        assert_eq!(table_images(&blocks[0]), ["https://img/1"]);
    }

    #[test]
    fn a_cell_takes_its_column_alignment() {
        let blocks = layout_blocks(&[Span::Table {
            header_rows: 0,
            merged: Vec::new(),
            aligns: vec![Align::Center],
            rows: vec![vec![vec![text("a")], vec![text("b")]]],
        }]);
        let [Block::Table { rows, .. }] = blocks.as_slice() else {
            panic!("one table: {blocks:?}");
        };
        assert_eq!(
            (rows[0][0].align, rows[0][1].align),
            (Align::Center, Align::Left)
        );
    }

    #[test]
    fn heading_rule_and_table_are_blocks() {
        let blocks = layout_blocks(&[
            Span::Heading {
                level: 2,
                children: vec![text("Title")],
            },
            Span::Rule,
            Span::Table {
                header_rows: 1,
                merged: Vec::new(),
                aligns: vec![],
                rows: vec![vec![vec![text("a")], vec![text("b")]]],
            },
        ]);
        assert_eq!(
            blocks,
            vec![
                Block::Heading {
                    level: 2,
                    inline: Inline::plain("Title")
                },
                Block::Rule,
                Block::Table {
                    header: true,
                    rows: vec![vec![cell("a"), cell("b")]],
                },
            ]
        );
    }

    #[test]
    fn script_and_size_become_flags_with_a_font_scale() {
        let inline = paragraph_inline(&[
            Span::Superscript(vec![text("2")]),
            Span::Sized(FontSize::Large, vec![text("big")]),
            Span::Sized(FontSize::Small, vec![Span::Subscript(vec![text("s")])]),
            Span::Sized(FontSize::Pixels(21), vec![text("p")]),
            Span::Sized(FontSize::Hidden, vec![text("secret")]),
        ]);
        let styles: Vec<StyleFlags> = inline
            .segments
            .iter()
            .map(|segment| segment.style)
            .collect();
        assert_eq!(inline.text, "2bigsp");
        assert_eq!(styles[0].script, Some(Script::Super));
        assert_eq!(styles[0].font_scale(), 0.75);
        assert_eq!(styles[1].font_scale(), 24. / 14.);
        assert_eq!(styles[2].script, Some(Script::Sub));
        assert_eq!(styles[2].font_scale(), 9. / 14. * 0.75);
        assert_eq!(styles[3].font_scale(), 1.5);
    }

    #[test]
    fn strike_underline_and_color_become_flags() {
        let inline = paragraph_inline(&[
            Span::Strike(vec![text("old")]),
            Span::Underline(vec![text("u")]),
            Span::Colored {
                color: Some(0xff0000),
                background: Some(0xffff00),
                children: vec![text("c")],
            },
        ]);
        assert!(inline.segments[0].style.strike);
        assert!(inline.segments[1].style.underline);
        assert_eq!(inline.segments[2].style.color, Some(0xff0000));
        assert_eq!(inline.segments[2].style.background, Some(0xffff00));
    }

    #[test]
    fn code_alone_on_its_line_is_one_framed_block() {
        let blocks = layout_blocks(&[
            text("error:"),
            Span::LineBreak,
            Span::Code("a long line".into()),
        ]);
        assert_eq!(
            blocks,
            vec![
                Block::Paragraph(Inline::plain("error:")),
                Block::CodeLine {
                    code: "a long line".into()
                },
            ]
        );
        assert!(matches!(
            layout_card_blocks(&[Span::Code("mono".into())]).as_slice(),
            [Block::Paragraph(_)]
        ));
    }

    #[test]
    fn code_alone_in_a_list_item_stays_inline() {
        let blocks = layout_blocks(&[Span::List {
            ordered: false,
            start: 1,
            items: vec![vec![Span::Code("mono".into())]],
        }]);
        let [Block::List { items, .. }] = blocks.as_slice() else {
            panic!("{blocks:?}");
        };
        assert!(matches!(items[0].as_slice(), [Block::Paragraph(_)]));
    }

    #[test]
    fn inline_code_gets_room_next_to_text() {
        let inline = paragraph_inline(&[
            text("run "),
            Span::Code("x".into()),
            text(". "),
            Span::Code("y".into()),
        ]);
        assert_eq!(inline.text, "run \u{2004}x\u{2004}. \u{2004}y");
        assert_eq!(inline.plain_text(), "run x. y");
    }

    fn image(url: &str) -> Span {
        Span::Image {
            hosted_content_url: url.into(),
        }
    }

    #[test]
    fn top_level_image_is_its_own_block() {
        assert_eq!(
            layout_blocks(&[image("u")]),
            vec![Block::Image { url: "u".into() }]
        );
    }

    #[test]
    fn image_splits_the_paragraph_at_its_position() {
        let blocks = layout_blocks(&[text("a "), image("u"), text(" b")]);
        assert_eq!(
            blocks,
            vec![
                Block::Paragraph(Inline::plain("a")),
                Block::Image { url: "u".into() },
                Block::Paragraph(Inline::plain("b")),
            ]
        );
    }

    #[test]
    fn a_message_keeps_the_picture_in_its_list_item() {
        let spans = [Span::List {
            ordered: true,
            start: 3,
            items: vec![
                vec![text("before"), image("u"), text("after")],
                vec![image("v")],
            ],
        }];
        let blocks = strip_image_placeholders(layout_message_blocks(&spans));
        assert_eq!(
            blocks,
            vec![Block::List {
                ordered: true,
                start: 3,
                items: vec![
                    vec![
                        Block::Paragraph(Inline::plain("before")),
                        Block::Image { url: "u".into() },
                        Block::Paragraph(Inline::plain("after"))
                    ],
                    vec![Block::Image { url: "v".into() }],
                ],
            }]
        );
        let quoted = layout_message_blocks(&[Span::BlockQuote(spans.to_vec())]);
        assert_eq!(quoted, vec![Block::Quote(layout_blocks(&spans))]);
    }

    #[test]
    fn image_inside_a_list_keeps_the_placeholder_in_text_previews() {
        let blocks = layout_blocks(&[Span::List {
            ordered: false,
            start: 1,
            items: vec![vec![text("x "), image("u")]],
        }]);
        assert_eq!(
            blocks,
            vec![Block::List {
                ordered: false,
                start: 1,
                items: vec![vec![Block::Paragraph(Inline::plain("x [image]"))]],
            }]
        );
    }

    #[test]
    fn image_inside_a_quote_keeps_the_placeholder() {
        let blocks = layout_blocks(&[Span::BlockQuote(vec![image("u")])]);
        assert_eq!(
            blocks,
            vec![Block::Quote(vec![Block::Paragraph(Inline::plain(
                IMAGE_PLACEHOLDER
            ))])]
        );
    }

    #[test]
    fn image_blocks_have_no_text() {
        let block = Block::Image { url: "u".into() };
        assert_eq!(block.markdown(), None);
        assert_eq!(block.first_line(), None);
    }

    #[test]
    fn stripping_placeholders_keeps_the_text_around_them() {
        let blocks = layout_blocks(&[Span::List {
            ordered: false,
            start: 1,
            items: vec![vec![
                text("look "),
                Span::Bold(vec![text("here")]),
                Span::LineBreak,
                image("u"),
            ]],
        }]);
        let stripped = strip_image_placeholders(blocks);
        let Block::List { items, .. } = &stripped[0] else {
            panic!("list expected")
        };
        let Block::Paragraph(inline) = &items[0][0] else {
            panic!("paragraph expected")
        };
        assert_eq!(inline.text, "look here");
        assert!(inline.segments.last().unwrap().style.bold);
        let only_image = vec![Block::Paragraph(Inline::plain(IMAGE_PLACEHOLDER))];
        assert!(strip_image_placeholders(only_image).is_empty());
    }

    #[test]
    fn stripping_placeholders_keeps_image_blocks() {
        let blocks = vec![Block::Image { url: "u".into() }];
        assert_eq!(strip_image_placeholders(blocks.clone()), blocks);
    }

    #[test]
    fn line_break_stays_inside_paragraph() {
        let blocks = layout_blocks(&[text("a"), Span::LineBreak, text("b")]);
        assert_eq!(blocks, vec![Block::Paragraph(Inline::plain("a\nb"))]);
    }

    #[test]
    fn empty_input_has_no_blocks() {
        assert!(layout_blocks(&[]).is_empty());
        assert!(layout_blocks(&[Span::LineBreak, text("  ")]).is_empty());
    }

    #[test]
    fn has_trailing_inline_matches_last_inline_mut() {
        let mut cases = vec![
            Block::Paragraph(Inline::plain("hi")),
            Block::List {
                ordered: false,
                start: 1,
                items: vec![vec![Block::Paragraph(Inline::plain("item"))]],
            },
            Block::List {
                ordered: false,
                start: 1,
                items: vec![vec![Block::Code {
                    language: None,
                    code: "x".into(),
                }]],
            },
            Block::Code {
                language: None,
                code: "x".into(),
            },
            Block::Rule,
            Block::Quote(vec![Block::Paragraph(Inline::plain("q"))]),
        ];
        for block in &mut cases {
            assert_eq!(
                block.has_trailing_inline(),
                block.last_inline_mut().is_some(),
                "{block:?}"
            );
        }
    }
}
