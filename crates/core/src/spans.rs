use scraper::{ElementRef, Html, Node};

use crate::ams_video::video_thumbnail_url;
use crate::jumbo::without_repeated_skin_tone;
use crate::stored::quote_time;
use crate::table::MergedCell;

mod word_lists;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontSize {
    Small,
    Large,
    Hidden,
    Pixels(u16),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Span {
    Text(String),
    Bold(Vec<Span>),
    Italic(Vec<Span>),
    Code(String),
    CodeBlock {
        language: Option<String>,
        code: String,
    },
    Link {
        url: String,
        children: Vec<Span>,
    },
    Mention {
        name: String,
        id: Option<String>,
    },
    Strike(Vec<Span>),
    Superscript(Vec<Span>),
    Subscript(Vec<Span>),
    Sized(FontSize, Vec<Span>),
    Underline(Vec<Span>),
    Colored {
        color: Option<u32>,
        background: Option<u32>,
        children: Vec<Span>,
    },
    Heading {
        level: u8,
        children: Vec<Span>,
    },
    LineBreak,
    Rule,
    List {
        ordered: bool,
        start: u32,
        items: Vec<Vec<Span>>,
    },
    Table {
        header_rows: usize,
        /// Per column, read from the first row; empty when every column is left-aligned.
        aligns: Vec<Align>,
        rows: Vec<Vec<Vec<Span>>>,
        merged: Vec<MergedCell>,
    },
    Image {
        hosted_content_url: String,
    },
    CustomEmoji {
        name: String,
        url: String,
        /// A standard Teams emoji's glyph, for text-only places such as previews. The chat still
        /// draws its picture.
        glyph: Option<String>,
    },
    Quote {
        message_id: Option<String>,
        children: Vec<Span>,
    },
    BlockQuote(Vec<Span>),
    Indent {
        level: u8,
        children: Vec<Span>,
    },
}

pub(crate) const BLOCK_ELEMENTS: [&str; 17] = [
    "p",
    "div",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "tr",
    "ul",
    "ol",
    "hr",
    "blockquote",
    "pre",
    "codeblock",
    "table",
    "figure",
];
pub(crate) const SKIPPED_ELEMENTS: [&str; 4] = ["script", "style", "attachment", "head"];
const LANGUAGE_PREFIX: &str = "language-";
const EMOJI_ITEMTYPE: &str = "schema.skype.com/Emoji";
const REPLY_ITEMTYPE: &str = "schema.skype.com/Reply";
pub const CODE_BLOCK_ITEMTYPE: &str = "http://schema.skype.com/CodeBlockEditor";
const MAX_HEADING_LEVEL: u8 = 3;
const MARK_BACKGROUND: u32 = 0xffff00;
const MAX_CONSECUTIVE_BREAKS: usize = 2;
const INDENTED_ELEMENTS: [&str; 8] = ["p", "div", "h1", "h2", "h3", "h4", "h5", "h6"];
const INDENT_STEP_PIXELS: f32 = 40.;
const MAX_INDENT_LEVEL: u8 = 8;
use crate::code_languages::PLAIN_LANGUAGE;

pub fn html_to_spans(html: &str) -> Vec<Span> {
    let fragment = Html::parse_fragment(html);
    let mut spans = convert_children(fragment.root_element());
    tidy(&mut spans, true);
    spans
}

/// One piece of a calendar event body, in document order: formatted content or a picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalendarBodyPart {
    Content(Vec<Span>),
    Image {
        url: String,
        link: Option<String>,
        alt: Option<String>,
        width: Option<u32>,
        height: Option<u32>,
    },
}

/// Splits a calendar event body into formatted content and pictures, keeping the link around
/// an image (an Outlook "Click here" button) and the image's alt text and declared size.
const MAX_CALENDAR_DEPTH: usize = 64;
const CALENDAR_WRAPPERS: [&str; 26] = [
    "p",
    "div",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "b",
    "strong",
    "i",
    "em",
    "u",
    "s",
    "strike",
    "span",
    "blockquote",
    "ul",
    "ol",
    "li",
    "table",
    "thead",
    "tbody",
    "tr",
    "td",
    "th",
];

#[derive(Clone)]
struct CalendarWrapper {
    open: String,
    close: String,
}

pub fn calendar_body_parts(html: &str) -> Vec<CalendarBodyPart> {
    let fragment = Html::parse_fragment(html);
    let mut parts = Vec::new();
    let mut pending = String::new();
    let mut wrappers = Vec::new();
    collect_calendar_children(
        fragment.root_element(),
        None,
        &mut parts,
        &mut pending,
        &mut wrappers,
        0,
    );
    flush_calendar_content(&mut pending, &mut parts, &wrappers);
    parts
}

fn collect_calendar_children(
    element: ElementRef<'_>,
    link: Option<&str>,
    parts: &mut Vec<CalendarBodyPart>,
    pending: &mut String,
    wrappers: &mut Vec<CalendarWrapper>,
    depth: usize,
) {
    for child in element.children() {
        match child.value() {
            Node::Text(text) => append_calendar_text(text, link, pending),
            Node::Element(_) => {
                if let Some(child_element) = ElementRef::wrap(child) {
                    collect_calendar_element(
                        child_element,
                        link,
                        parts,
                        pending,
                        wrappers,
                        depth + 1,
                    );
                }
            }
            _ => {}
        }
    }
}

fn collect_calendar_element(
    element: ElementRef<'_>,
    link: Option<&str>,
    parts: &mut Vec<CalendarBodyPart>,
    pending: &mut String,
    wrappers: &mut Vec<CalendarWrapper>,
    depth: usize,
) {
    if depth > MAX_CALENDAR_DEPTH {
        let text = element.text().collect::<String>();
        append_calendar_text(&text, link, pending);
        return;
    }
    let value = element.value();
    if value.name() == "img" {
        let is_emoji = value
            .attr("itemtype")
            .is_some_and(|itemtype| itemtype.contains("schema.skype.com/Emoji"));
        if is_emoji {
            append_calendar_html(&element.html(), link, pending);
            return;
        }
        let url = value
            .attr("src")
            .map(str::trim)
            .filter(|url| !url.is_empty());
        let alt = value
            .attr("alt")
            .map(str::trim)
            .filter(|alt| !alt.is_empty())
            .map(str::to_owned);
        if let Some(url) = url {
            flush_calendar_content(pending, parts, wrappers);
            parts.push(CalendarBodyPart::Image {
                url: url.to_owned(),
                link: link.map(str::to_owned),
                alt,
                width: pixel_attribute(value.attr("width")),
                height: pixel_attribute(value.attr("height")),
            });
        } else if let Some(alt) = alt {
            append_calendar_text(&alt, link, pending);
        } else if let Some(href) = link {
            append_calendar_text(href, link, pending);
        }
        return;
    }
    let has_image = element
        .descendants()
        .filter_map(ElementRef::wrap)
        .any(|descendant| descendant.value().name() == "img");
    if !has_image {
        append_calendar_html(&element.html(), link, pending);
        return;
    }
    let next_link = if value.name() == "a" {
        value
            .attr("href")
            .map(str::trim)
            .filter(|href| !href.is_empty())
            .or(link)
    } else {
        link
    };
    flush_calendar_content(pending, parts, wrappers);
    let wrapper = calendar_wrapper(element);
    if let Some(wrapper) = wrapper.clone() {
        wrappers.push(wrapper);
    }
    collect_calendar_children(element, next_link, parts, pending, wrappers, depth);
    flush_calendar_content(pending, parts, wrappers);
    if wrapper.is_some() {
        wrappers.pop();
    }
}

fn calendar_wrapper(element: ElementRef<'_>) -> Option<CalendarWrapper> {
    let value = element.value();
    let name = value.name();
    if !CALENDAR_WRAPPERS.contains(&name) {
        return None;
    }
    let mut open = format!("<{name}");
    for attribute in ["style", "align", "dir"] {
        if let Some(attribute_value) = value.attr(attribute) {
            open.push_str(&format!(
                " {attribute}=\"{}\"",
                crate::markdown::escape_html(attribute_value)
            ));
        }
    }
    open.push('>');
    Some(CalendarWrapper {
        open,
        close: format!("</{name}>"),
    })
}

fn append_calendar_text(text: &str, link: Option<&str>, pending: &mut String) {
    if text.is_empty() {
        return;
    }
    append_calendar_html(&crate::markdown::escape_html(text), link, pending);
}

fn append_calendar_html(html: &str, link: Option<&str>, pending: &mut String) {
    if let Some(href) = link {
        pending.push_str(&format!(
            "<a href=\"{}\">{html}</a>",
            crate::markdown::escape_html(href)
        ));
    } else {
        pending.push_str(html);
    }
}

fn flush_calendar_content(
    pending: &mut String,
    parts: &mut Vec<CalendarBodyPart>,
    wrappers: &[CalendarWrapper],
) {
    let html = pending.trim();
    if html.is_empty() {
        pending.clear();
        return;
    }
    let mut wrapped = html.to_owned();
    for wrapper in wrappers.iter().rev() {
        wrapped = format!("{}{wrapped}{}", wrapper.open, wrapper.close);
    }
    let spans = html_to_spans(&wrapped);
    pending.clear();
    if !spans.is_empty() {
        parts.push(CalendarBodyPart::Content(spans));
    }
}

fn pixel_attribute(value: Option<&str>) -> Option<u32> {
    let raw = value?.trim();
    let raw = raw
        .strip_suffix("px")
        .or_else(|| raw.strip_suffix("PX"))
        .unwrap_or(raw)
        .trim();
    let parsed = raw.parse::<f32>().ok()?;
    (parsed.is_finite() && parsed > 0. && parsed <= 10_000.)
        .then(|| parsed.round() as u32)
        .filter(|value| *value > 0)
}

/// `None` for a table that pastes better as the clipboard's plain text.
pub(crate) fn pasted_html_to_spans(html: &str) -> Option<Vec<Span>> {
    Some(pasted_spans(html)).filter(|spans| cell_count(spans) <= MAX_PASTED_CELLS)
}

pub(crate) fn pasted_spans(html: &str) -> Vec<Span> {
    if starts_inside_table(html) {
        let table = pasted_fragment_to_spans(&format!("<table>{html}"));
        // One cell stays part of the sentence it is pasted into.
        if cell_count(&table) > 1 {
            return table;
        }
    }
    pasted_fragment_to_spans(html)
}

/// Each cell gets its own input, so typing next to a larger table lags.
const MAX_PASTED_CELLS: usize = 2000;

fn cell_count(spans: &[Span]) -> usize {
    let cells = |span: &Span| match span {
        Span::Table { rows, .. } => rows.len() * rows.iter().map(Vec::len).max().unwrap_or(0),
        _ => 0,
    };
    spans.iter().map(cells).sum()
}

fn pasted_fragment_to_spans(html: &str) -> Vec<Span> {
    let mut fragment = Html::parse_fragment(html);
    word_lists::normalize(&mut fragment);
    space_paragraphs(&mut fragment);
    unmark(&mut fragment);
    let mut spans = convert_children(fragment.root_element());
    tidy(&mut spans, false);
    spans
}

/// Excel's clipboard fragment starts inside its `<table>`, and Windows hands over only the
/// fragment. The parser drops rows and cells without a table, but adds a missing `<tr>` itself.
fn starts_inside_table(html: &str) -> bool {
    const TABLE_PARTS: [&str; 9] = [
        "caption", "colgroup", "col", "thead", "tbody", "tfoot", "tr", "td", "th",
    ];
    first_tag(html).is_some_and(|name| {
        let mut parts = TABLE_PARTS.iter();
        parts.any(|part| name.eq_ignore_ascii_case(part))
    })
}

/// The name of the tag the HTML starts with, after whitespace and comments.
fn first_tag(html: &str) -> Option<&str> {
    let mut rest = html.trim_start();
    while let Some(comment) = rest.strip_prefix("<!--") {
        rest = comment.split_once("-->")?.1.trim_start();
    }
    rest.strip_prefix('<')?
        .split(|character: char| character.is_ascii_whitespace() || matches!(character, '/' | '>'))
        .next()
}

/// Teams pastes a `<mark>` as plain text: only its own styles count, like a span's.
fn unmark(fragment: &mut Html) {
    let marks: Vec<_> = fragment
        .root_element()
        .descendants()
        .filter_map(ElementRef::wrap)
        .filter(|element| element.value().name() == "mark")
        .map(|element| element.id())
        .collect();
    for id in marks {
        if let Some(mut node) = fragment.tree.get_mut(id)
            && let Node::Element(element) = node.value()
        {
            element.name.local = "span".into();
        }
    }
}

/// A bottom margin from this size reads as an empty line: Word's 8pt spacing does.
const PARAGRAPH_SPACING_PIXELS: f32 = 8.;

fn space_paragraphs(fragment: &mut Html) {
    let Some(br) = Html::parse_fragment("<br>")
        .root_element()
        .first_child()
        .map(|node| node.value().clone())
    else {
        return;
    };
    let spaced: Vec<_> = fragment
        .root_element()
        .descendants()
        .filter_map(ElementRef::wrap)
        .filter(|element| spaced_paragraph(*element))
        .map(|element| element.id())
        .collect();
    for id in spaced {
        if let Some(mut paragraph) = fragment.tree.get_mut(id) {
            paragraph.insert_after(br.clone());
        }
    }
}

fn spaced_paragraph(element: ElementRef<'_>) -> bool {
    let value = element.value();
    if value.name() != "p" || is_blank(element) {
        return false;
    }
    let spacing = value
        .attr("style")
        .and_then(bottom_margin)
        .is_some_and(|pixels| pixels >= PARAGRAPH_SPACING_PIXELS);
    if !spacing {
        return false;
    }
    let next = element.next_siblings().find(|node| match node.value() {
        Node::Text(text) => !text.trim().is_empty(),
        Node::Element(next) => !SKIPPED_ELEMENTS.contains(&next.name()),
        _ => false,
    });
    match next.map(|node| (node, ElementRef::wrap(node))) {
        None => false,
        Some((_, None)) => true,
        Some((_, Some(next))) => match next.value().name() {
            "br" => false,
            "p" | "div" => !is_blank(next),
            _ => true,
        },
    }
}

fn is_blank(element: ElementRef<'_>) -> bool {
    raw_text(element).trim().is_empty()
        && !element
            .descendants()
            .filter_map(ElementRef::wrap)
            .any(|child| child.value().name() == "img")
}

fn bottom_margin(style: &str) -> Option<f32> {
    style
        .split(';')
        .filter_map(|declaration| declaration.split_once(':'))
        .fold(None, |bottom, (name, value)| {
            let name = name.trim().to_ascii_lowercase();
            if !matches!(
                name.as_str(),
                "margin" | "margin-bottom" | "margin-block" | "margin-block-end"
            ) {
                return bottom;
            }
            let values: Vec<&str> = css_value(value).split_whitespace().collect();
            let set = match (name.as_str(), &values[..]) {
                ("margin", [all] | [all, _]) => Some(*all),
                ("margin", [_, _, bottom, ..]) => Some(*bottom),
                ("margin-bottom" | "margin-block-end", [bottom]) => Some(*bottom),
                ("margin-block", [bottom] | [_, bottom]) => Some(*bottom),
                _ => None,
            };
            match set {
                Some(token) => css_pixels(token),
                None => bottom,
            }
        })
}

fn css_pixels(length: &str) -> Option<f32> {
    const UNITS: [(&str, f32); 4] = [("px", 1.), ("pt", 96. / 72.), ("rem", 16.), ("em", 16.)];
    let length = length.to_ascii_lowercase();
    if length == "0" {
        return Some(0.);
    }
    UNITS.iter().find_map(|(unit, scale)| {
        let number = length.strip_suffix(unit)?.trim().parse::<f32>().ok()?;
        Some(number * scale)
    })
}

fn convert_children(element: ElementRef<'_>) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut break_pending = false;
    // A block right after a `<br>` starts on the line the `<br>` opened, as in a browser.
    let mut after_br = false;
    for child in element.children() {
        match child.value() {
            Node::Text(text) => {
                let text: &str = text;
                after_br &= text.trim().is_empty();
                if break_pending && text.trim().is_empty() {
                    continue;
                }
                if break_pending && !spans.is_empty() {
                    spans.push(Span::LineBreak);
                }
                break_pending = false;
                push_text(&mut spans, text);
            }
            Node::Element(_) => {
                let Some(child_element) = ElementRef::wrap(child) else {
                    continue;
                };
                // The empty paragraph Teams puts before a code block only links it to its editor.
                if child_element.value().attr("itemtype") == Some(CODE_BLOCK_ITEMTYPE)
                    && raw_text(child_element).trim().is_empty()
                {
                    continue;
                }
                let is_block = BLOCK_ELEMENTS.contains(&child_element.value().name());
                if ((is_block && !after_br) || break_pending) && !spans.is_empty() {
                    spans.push(Span::LineBreak);
                }
                convert_element(child_element, &mut spans);
                break_pending = is_block;
                after_br = child_element.value().name() == "br";
            }
            _ => {}
        }
    }
    spans
}

/// How deep elements nest before the rest becomes plain text. Conversion and everything that
/// walks the spans afterwards recurse per level, so a message or file of a few thousand nested
/// tags would overflow a thread's stack and abort the app. Real messages nest a few levels.
/// It caps elements, not spans: one styled element can wrap its text in up to six spans
/// (`apply_styles`), so a span tree can still be a few hundred levels deep.
const MAX_NESTING: usize = 64;

thread_local! {
    static NESTING: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts one level of nesting for as long as it lives.
struct NestingLevel;

impl NestingLevel {
    /// `None` once `MAX_NESTING` is reached.
    fn enter() -> Option<Self> {
        NESTING.with(|depth| {
            (depth.get() < MAX_NESTING).then(|| {
                depth.set(depth.get() + 1);
                NestingLevel
            })
        })
    }
}

impl Drop for NestingLevel {
    fn drop(&mut self) {
        NESTING.with(|depth| depth.set(depth.get() - 1));
    }
}

fn convert_element(element: ElementRef<'_>, spans: &mut Vec<Span>) {
    let name = element.value().name();
    if SKIPPED_ELEMENTS.contains(&name) {
        return;
    }
    let Some(_level) = NestingLevel::enter() else {
        // `text()` walks the tree without recursion.
        push_text(spans, &raw_text(element));
        return;
    };
    match block_indent(element) {
        Some(level) => {
            let mut children = Vec::new();
            convert_unindented(element, &mut children);
            spans.push(Span::Indent { level, children });
        }
        None => convert_unindented(element, spans),
    }
}

fn block_indent(element: ElementRef<'_>) -> Option<u8> {
    let value = element.value();
    if !INDENTED_ELEMENTS.contains(&value.name()) {
        return None;
    }
    let margin = style_value(value.attr("style")?, "margin-left")?;
    let pixels: f32 = margin.trim().strip_suffix("px")?.trim().parse().ok()?;
    let level = (pixels / INDENT_STEP_PIXELS).round();
    (level >= 1.).then(|| level.min(f32::from(MAX_INDENT_LEVEL)) as u8)
}

fn convert_unindented(element: ElementRef<'_>, spans: &mut Vec<Span>) {
    let name = element.value().name();
    match name {
        "b" | "strong"
            if element
                .value()
                .attr("style")
                .and_then(|style| style_value(style, "font-weight"))
                .is_some_and(|weight| weight.eq_ignore_ascii_case("normal") || weight == "400") =>
        {
            spans.extend(convert_children(element))
        }
        "b" | "strong" => spans.push(Span::Bold(convert_children(element))),
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => spans.push(Span::Heading {
            level: name[1..].parse::<u8>().unwrap_or(1).min(MAX_HEADING_LEVEL),
            children: convert_children(element),
        }),
        "i" | "em" => spans.push(Span::Italic(convert_children(element))),
        "s" | "strike" | "del" => spans.push(Span::Strike(convert_children(element))),
        "sup" => spans.push(Span::Superscript(convert_children(element))),
        "sub" => spans.push(Span::Subscript(convert_children(element))),
        "u" | "ins" => spans.push(Span::Underline(convert_children(element))),
        "span" if element.value().attr("itemprop") == Some("time") => {
            push_quote_time(element, spans)
        }
        "span" | "font" | "mark" | "p" => spans.extend(styled_children(element)),
        "ul" | "ol" => spans.push(list(element)),
        "table" => spans.push(table(element)),
        "code" => spans.push(Span::Code(raw_text(element))),
        "pre" | "codeblock" => spans.push(code_block(element)),
        "a" => push_link(element, spans),
        "at" => spans.push(Span::Mention {
            name: raw_text(element).trim().to_owned(),
            id: element.value().attr("id").map(str::to_owned),
        }),
        "br" => spans.push(Span::LineBreak),
        "hr" => spans.push(Span::Rule),
        "li" => spans.push(Span::List {
            ordered: false,
            start: 1,
            items: vec![convert_children(element)],
        }),
        "blockquote" if is_reply(element) => spans.push(Span::Quote {
            message_id: element.value().attr("itemid").map(str::to_owned),
            children: convert_children(element),
        }),
        "blockquote" => spans.push(Span::BlockQuote(convert_children(element))),
        "emoji" => push_emoji(element, spans),
        "customemoji" => push_custom_emoji(element, spans),
        "img" => push_image(element, spans),
        "input" if element.value().attr("type") == Some("checkbox") => {
            let checked = element.value().attr("checked").is_some();
            push_text(spans, if checked { "\u{2611} " } else { "\u{2610} " });
        }
        "video" => push_video(element, spans),
        _ => {
            let mut children = convert_children(element);
            if BLOCK_ELEMENTS.contains(&name) && matches!(children.last(), Some(Span::LineBreak)) {
                children.pop();
            }
            spans.extend(children)
        }
    }
}

fn is_reply(element: ElementRef<'_>) -> bool {
    element
        .value()
        .attr("itemtype")
        .is_some_and(|itemtype| itemtype.contains(REPLY_ITEMTYPE))
}

fn list(element: ElementRef<'_>) -> Span {
    let mut items: Vec<Vec<Span>> = Vec::new();
    for child in element.children().filter_map(ElementRef::wrap) {
        match child.value().name() {
            "li" => items.push(convert_children(child)),
            "ul" | "ol" => {
                let nested = nested_list(child);
                match items.last_mut() {
                    Some(previous) => previous.extend(nested),
                    // A capped list without text adds no empty bullet.
                    None if nested.is_empty() => {}
                    None => items.push(nested),
                }
            }
            _ => {}
        }
    }
    Span::List {
        ordered: element.value().name() == "ol",
        start: element
            .value()
            .attr("start")
            .and_then(|start| start.trim().parse().ok())
            .unwrap_or(1),
        items,
    }
}

/// A list directly inside a list recurses here, not through `convert_element`, so it takes a
/// nesting level itself; past the cap it keeps only its text.
fn nested_list(element: ElementRef<'_>) -> Vec<Span> {
    let mut spans = Vec::new();
    match NestingLevel::enter() {
        Some(_level) => spans.push(list(element)),
        None => push_text(&mut spans, &raw_text(element)),
    }
    spans
}

fn table(element: ElementRef<'_>) -> Span {
    let rows: Vec<(bool, Vec<Option<ElementRef<'_>>>)> = rows_in_columns(element)
        .into_iter()
        .filter(|(_, cells)| !cells.is_empty())
        .collect();
    let aligns: Vec<Align> = rows.first().map_or_else(Vec::new, |(_, cells)| {
        let align = |cell: &Option<_>| cell.map_or(Align::Left, cell_align);
        cells.iter().map(align).collect()
    });
    let merged = merged_cells(&rows);
    Span::Table {
        merged,
        header_rows: rows.iter().take_while(|(header, _)| *header).count(),
        aligns: if aligns.iter().all(|align| *align == Align::Left) {
            Vec::new()
        } else {
            aligns
        },
        rows: rows
            .into_iter()
            .map(|(_, cells)| {
                let content = |cell: Option<_>| cell.map(convert_children).unwrap_or_default();
                cells.into_iter().map(content).collect()
            })
            .collect(),
    }
}

/// The cells over several places, as far as the places they cover are still in `rows`.
fn merged_cells(rows: &[(bool, PlacedRow<'_>)]) -> Vec<MergedCell> {
    let width = rows.iter().map(|(_, row)| row.len()).max().unwrap_or(0);
    let free = |row: usize, column: usize| {
        column < width
            && rows
                .get(row)
                .is_some_and(|(_, row)| !matches!(row.get(column), Some(Some(_))))
    };
    let mut merged: Vec<MergedCell> = Vec::new();
    for (row, (_, cells)) in rows.iter().enumerate() {
        for (column, cell) in cells.iter().enumerate() {
            let Some(cell) = cell else {
                continue;
            };
            let wanted = span_attribute(*cell, "colspan");
            let columns = (1..wanted.min(width))
                .take_while(|next| free(row, column + next))
                .count()
                + 1;
            let wanted = covered_rows(*cell);
            let below = (1..wanted.min(rows.len())).take_while(|next| {
                (column..column + columns).all(|column| free(row + next, column))
            });
            let rows = below.count() + 1;
            if rows * columns > 1 {
                merged.push(MergedCell {
                    row,
                    column,
                    rows,
                    columns,
                });
            }
        }
    }
    merged
}

/// A row's cells in their columns, with `None` where a merged cell covers the place.
type PlacedRow<'a> = Vec<Option<ElementRef<'a>>>;

/// The rows of a table with cells in their columns. The flag tells the header rows.
fn rows_in_columns<'a>(table: ElementRef<'a>) -> Vec<(bool, PlacedRow<'a>)> {
    let mut merged = MergedCells::default();
    let mut section = None;
    let mut rows: Vec<_> = table
        .descendants()
        .filter_map(ElementRef::wrap)
        .filter(|row| row.value().name() == "tr" && belongs_to(*row, table))
        .filter_map(|row| {
            let parent = row.parent().map(|parent| parent.id());
            if section != parent {
                // A merged cell ends with its `<thead>` or `<tbody>`.
                merged = MergedCells::default();
                section = parent;
            }
            let placed = merged.place_row(row);
            (!is_sizing_row(row)).then(|| (is_header_row(row), placed))
        })
        .collect();
    drop_covered_columns(&mut rows);
    rows
}

/// Excel ends a table with merged cells with a hidden, empty row that only sets the widths.
fn is_sizing_row(row: ElementRef<'_>) -> bool {
    let style = row.value().attr("style");
    style
        .and_then(|style| style_value(style, "display"))
        .is_some_and(|display| display.trim().eq_ignore_ascii_case("none"))
        && is_blank(row)
}

/// A column in which no cell starts has no width in a browser.
fn drop_covered_columns(rows: &mut [(bool, PlacedRow<'_>)]) {
    let mut starts = [false; MERGED_COLUMNS];
    for (_, row) in rows.iter() {
        for (column, cell) in row.iter().take(MERGED_COLUMNS).enumerate() {
            starts[column] |= cell.is_some();
        }
    }
    for (_, row) in rows {
        let mut columns = 0..;
        row.retain(|_| columns.next().and_then(|column| starts.get(column)) != Some(&false));
    }
}

/// Merged cells count up to this column: `colspan` can say any number.
const MERGED_COLUMNS: usize = 100;

/// For how many more rows a merged cell covers each column.
#[derive(Default)]
struct MergedCells(Vec<usize>);

impl MergedCells {
    fn place_row<'a>(&mut self, row: ElementRef<'a>) -> Vec<Option<ElementRef<'a>>> {
        let mut placed = Vec::new();
        for cell in cells_of(row) {
            let covered = self.covered_from(placed.len());
            placed.extend(std::iter::repeat_n(None, covered));
            self.cover(placed.len(), cell);
            placed.push(Some(cell));
        }
        for rows in &mut self.0 {
            *rows = rows.saturating_sub(1);
        }
        placed
    }

    fn covered_from(&self, column: usize) -> usize {
        let columns = self.0.iter().skip(column);
        columns.take_while(|rows| **rows > 0).count()
    }

    fn cover(&mut self, column: usize, cell: ElementRef<'_>) {
        let end = column.saturating_add(span_attribute(cell, "colspan"));
        let end = end.min(MERGED_COLUMNS);
        if self.0.len() < end {
            self.0.resize(end, 0);
        }
        if let Some(columns) = self.0.get_mut(column..end) {
            columns.fill(covered_rows(cell));
        }
    }
}

/// `rowspan="0"` covers all rows that are left in the part of the table.
fn covered_rows(cell: ElementRef<'_>) -> usize {
    match cell.value().attr("rowspan").map(str::trim) {
        Some("0") => usize::MAX,
        _ => span_attribute(cell, "rowspan"),
    }
}

fn span_attribute(cell: ElementRef<'_>, name: &str) -> usize {
    let value = cell.value().attr(name);
    value
        .and_then(|value| value.trim().parse().ok())
        .filter(|span| *span > 0)
        .unwrap_or(1)
}

fn cell_align(cell: ElementRef<'_>) -> Align {
    let value = cell.value();
    let named = value
        .attr("style")
        .and_then(|style| style_value(style, "text-align"))
        .or_else(|| value.attr("align"));
    match named
        .map(|name| name.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("center") => Align::Center,
        Some("right") => Align::Right,
        _ => Align::Left,
    }
}

fn is_header_row(row: ElementRef<'_>) -> bool {
    let in_head = row
        .parent()
        .and_then(ElementRef::wrap)
        .is_some_and(|parent| parent.value().name() == "thead");
    let mut cells = cells_of(row).peekable();
    in_head || (cells.peek().is_some() && cells.all(|cell| cell.value().name() == "th"))
}

fn belongs_to(row: ElementRef<'_>, table: ElementRef<'_>) -> bool {
    row.ancestors()
        .filter_map(ElementRef::wrap)
        .find(|ancestor| ancestor.value().name() == "table")
        .is_some_and(|owner| owner.id() == table.id())
}

fn cells_of<'a>(row: ElementRef<'a>) -> impl Iterator<Item = ElementRef<'a>> {
    row.children()
        .filter_map(ElementRef::wrap)
        .filter(|cell| matches!(cell.value().name(), "td" | "th"))
}

fn styled_children(element: ElementRef<'_>) -> Vec<Span> {
    let value = element.value();
    let mut children = convert_children(element);
    if value.name() == "p" && matches!(children.last(), Some(Span::LineBreak)) {
        children.pop();
    }
    if children.is_empty() || (matches!(value.name(), "p" | "a") && value.attr("style").is_none()) {
        return children;
    }
    if value.name() != "p" {
        return apply_styles(element, children);
    }
    let mut content = children
        .iter()
        .enumerate()
        .filter_map(|(index, child)| (!matches!(child, Span::LineBreak)).then_some(index));
    let Some(first) = content.next() else {
        return children;
    };
    let last = content.next_back().unwrap_or(first);
    if first == 0 && last + 1 == children.len() {
        return apply_styles(element, children);
    }
    let formatted = apply_styles(element, children.drain(first..=last).collect());
    children.splice(first..first, formatted);
    children
}

fn apply_styles(element: ElementRef<'_>, mut children: Vec<Span>) -> Vec<Span> {
    let value = element.value();
    let style = value.attr("style").unwrap_or_default();
    let decoration = style_value(style, "text-decoration").unwrap_or_default();
    let decorated = |keyword| {
        decoration
            .split_ascii_whitespace()
            .any(|word| word.eq_ignore_ascii_case(keyword))
    };
    if decorated("line-through") {
        children = vec![Span::Strike(children)];
    }
    if decorated("underline") {
        children = vec![Span::Underline(children)];
    }
    if style_value(style, "font-style").is_some_and(|value| value.eq_ignore_ascii_case("italic")) {
        children = vec![Span::Italic(children)];
    }
    if style_value(style, "font-weight").is_some_and(is_bold_weight) {
        children = vec![Span::Bold(children)];
    }
    if matches!(value.name(), "p" | "a") {
        return children;
    }
    let color = style_value(style, "color")
        .or_else(|| value.attr("color"))
        .and_then(parse_color);
    let background = style_value(style, "background-color")
        .or_else(|| style_value(style, "background"))
        .and_then(parse_color)
        .or((value.name() == "mark").then_some(MARK_BACKGROUND));
    let size = style_value(style, "font-size").and_then(parse_font_size);
    if color.is_some() || background.is_some() {
        children = vec![Span::Colored {
            color,
            background,
            children,
        }];
    }
    match size {
        Some(size) => vec![Span::Sized(size, children)],
        None => children,
    }
}

/// Bold as CKEditor reads `font-weight`: `bold` or 600 and up.
fn is_bold_weight(value: &str) -> bool {
    value.eq_ignore_ascii_case("bold") || value.parse::<u16>().is_ok_and(|weight| weight >= 600)
}

fn parse_font_size(value: &str) -> Option<FontSize> {
    let value = value.trim().to_ascii_lowercase();
    match value.as_str() {
        "xx-small" => Some(FontSize::Small),
        "x-large" => Some(FontSize::Large),
        "x-small" => Some(FontSize::Pixels(10)),
        "small" | "smaller" => Some(FontSize::Pixels(13)),
        "large" | "larger" => Some(FontSize::Pixels(18)),
        "xx-large" => Some(FontSize::Pixels(32)),
        "0" => Some(FontSize::Hidden),
        _ => {
            let pixels: f32 = value.strip_suffix("px")?.trim().parse().ok()?;
            if pixels <= 0. {
                Some(FontSize::Hidden)
            } else {
                Some(FontSize::Pixels(
                    pixels.round().min(f32::from(u16::MAX)) as u16
                ))
            }
        }
    }
}

fn css_value(value: &str) -> &str {
    match value.rsplit_once('!') {
        Some((value, priority)) if priority.trim().eq_ignore_ascii_case("important") => {
            value.trim()
        }
        _ => value.trim(),
    }
}

fn style_value<'a>(style: &'a str, property: &str) -> Option<&'a str> {
    style.split(';').find_map(|declaration| {
        let (name, value) = declaration.split_once(':')?;
        (name.trim().eq_ignore_ascii_case(property)).then(|| css_value(value))
    })
}

pub fn parse_color(value: &str) -> Option<u32> {
    let value = value.trim().to_ascii_lowercase();
    if let Some(hex) = value.strip_prefix('#') {
        return match hex.len() {
            3 => {
                let expanded: String = hex.chars().flat_map(|digit| [digit, digit]).collect();
                u32::from_str_radix(&expanded, 16).ok()
            }
            6 => u32::from_str_radix(hex, 16).ok(),
            _ => None,
        };
    }
    if let Some(arguments) = value
        .strip_prefix("rgba(")
        .or_else(|| value.strip_prefix("rgb("))
        .and_then(|rest| rest.strip_suffix(')'))
    {
        // Fully transparent is no colour, as in a browser.
        if arguments.split(',').nth(3).is_some_and(|alpha| {
            let alpha = alpha.trim();
            alpha
                .strip_suffix('%')
                .unwrap_or(alpha)
                .trim()
                .parse::<f32>()
                == Ok(0.)
        }) {
            return None;
        }
        let channels: Vec<u32> = arguments
            .split(',')
            .take(3)
            .map(|channel| {
                channel
                    .trim()
                    .parse::<f32>()
                    .ok()
                    .map(|level| level.clamp(0., 255.) as u32)
            })
            .collect::<Option<_>>()?;
        let [red, green, blue] = channels[..] else {
            return None;
        };
        return Some(red << 16 | green << 8 | blue);
    }
    NAMED_COLORS
        .iter()
        .find(|(name, _)| *name == value)
        .map(|(_, hex)| *hex)
}

const NAMED_COLORS: [(&str, u32); 18] = [
    ("black", 0x000000),
    ("white", 0xffffff),
    ("red", 0xff0000),
    ("green", 0x008000),
    ("lime", 0x00ff00),
    ("blue", 0x0000ff),
    ("yellow", 0xffff00),
    ("orange", 0xffa500),
    ("purple", 0x800080),
    ("fuchsia", 0xff00ff),
    ("aqua", 0x00ffff),
    ("teal", 0x008080),
    ("gray", 0x808080),
    ("grey", 0x808080),
    // The rest of Word's highlight names.
    ("silver", 0xc0c0c0),
    ("navy", 0x000080),
    ("maroon", 0x800000),
    ("olive", 0x808000),
];

fn code_block(element: ElementRef<'_>) -> Span {
    let language = language_of(element).or_else(|| {
        element
            .descendants()
            .filter_map(ElementRef::wrap)
            .find_map(language_of)
    });
    Span::CodeBlock {
        language: language.filter(|language| language != PLAIN_LANGUAGE),
        code: code_text(element).trim_end_matches('\n').to_owned(),
    }
}

fn code_text(element: ElementRef<'_>) -> String {
    let mut text = String::new();
    for node in element.descendants() {
        match node.value() {
            Node::Text(piece) => text.push_str(piece),
            Node::Element(child) if child.name() == "br" => text.push('\n'),
            _ => {}
        }
    }
    text
}

fn language_of(element: ElementRef<'_>) -> Option<String> {
    element
        .value()
        .classes()
        .filter_map(|class| class.strip_prefix(LANGUAGE_PREFIX))
        // Teams marks a language it guessed with this second class.
        .find(|language| !language.is_empty() && *language != "was-auto-selected")
        .map(str::to_owned)
}

fn push_link(element: ElementRef<'_>, spans: &mut Vec<Span>) {
    let children = styled_children(element);
    match element.value().attr("href") {
        Some(url) if !url.is_empty() => spans.push(Span::Link {
            url: url.to_owned(),
            children,
        }),
        _ => spans.extend(children),
    }
}

fn push_emoji(element: ElementRef<'_>, spans: &mut Vec<Span>) {
    let glyph = element
        .value()
        .attr("alt")
        .map(str::to_owned)
        .filter(|alt| !alt.is_empty())
        .unwrap_or_else(|| raw_text(element));
    push_text(spans, &without_repeated_skin_tone(&glyph));
}

// Graph can still supply the base64 AMS object id when the hosted link
// is opaque. Do not turn an arbitrary Graph id into a Teams reaction key.
fn graph_emoji_image(id: &str, name: &str) -> Option<String> {
    use base64::Engine as _;
    use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};

    let bytes = STANDARD
        .decode(id)
        .or_else(|_| URL_SAFE_NO_PAD.decode(id))
        .ok()?;
    let object = std::str::from_utf8(&bytes).ok()?;
    let (region, rest) = object.strip_prefix("0-")?.split_once("-d")?;
    let (kind, identifier) = rest.split_once('-')?;
    if region.is_empty() || kind.parse::<u32>().is_err() || identifier.is_empty() {
        return None;
    }
    Some(chatsvc::custom_emoji(&format!("{name};{object}"))?.image_url())
}

/// The glyph of a standard Teams emoji, by id: its first name, or a person with skin tones such as
/// `yes` (👍). `None` when the glyph only stands in for it (`stingray` is listed as 🙂) or is a
/// Teams code like `(oreo)`.
fn standard_glyph(id: &str) -> Option<String> {
    chatsvc::reaction_glyph_for_key(id)
        .filter(|glyph| !glyph.is_ascii())
        .filter(|glyph| {
            chatsvc::reaction_key(glyph).as_deref() == Some(id) || chatsvc::is_diverse_emoji(id)
        })
}

fn push_custom_emoji(element: ElementRef<'_>, spans: &mut Vec<Span>) {
    let value = element.value();
    let id = value.attr("itemid").or_else(|| value.attr("id"));
    // A Teams itemid already has the sendable name and object id, even if
    // the image was proxied or the alt text changed.
    if let Some(emoji) = id.and_then(chatsvc::custom_emoji) {
        spans.push(Span::CustomEmoji {
            name: emoji.name.to_owned(),
            url: emoji.image_url(),
            glyph: None,
        });
        return;
    }
    let name = value.attr("alt").unwrap_or_default().to_owned();
    let source = value
        .attr("source")
        .or_else(|| value.attr("src"))
        .filter(|source| !source.is_empty());
    let fallback = value
        .attr("id")
        .filter(|_| value.name() == "customemoji")
        .filter(|_| {
            source.is_none_or(|url| {
                url.starts_with("https://graph.microsoft.com/")
                    && chatsvc::hosted_content_image_url(url).is_none()
            })
        })
        .and_then(|id| graph_emoji_image(id, &name));
    match fallback.or_else(|| source.map(str::to_owned)) {
        Some(url) => spans.push(Span::CustomEmoji {
            name,
            url,
            glyph: id.and_then(standard_glyph),
        }),
        None if !name.is_empty() => push_text(spans, &format!(":{name}:")),
        None => {}
    }
}

fn push_image(element: ElementRef<'_>, spans: &mut Vec<Span>) {
    let value = element.value();
    if value.attr("itemtype") == Some(crate::emoticon_tags::CUSTOM_ITEMTYPE) {
        return push_custom_emoji(element, spans);
    }
    let is_emoji = value
        .attr("itemtype")
        .is_some_and(|itemtype| itemtype.contains(EMOJI_ITEMTYPE));
    if is_emoji {
        if let Some(alt) = value.attr("alt") {
            push_text(spans, &without_repeated_skin_tone(alt));
        }
        return;
    }
    if let Some(source) = value.attr("src").filter(|source| !source.is_empty()) {
        spans.push(Span::Image {
            hosted_content_url: source.to_owned(),
        });
    }
}

/// A Teams video clip draws as its thumbnail; other videos keep only their fallback content.
fn push_video(element: ElementRef<'_>, spans: &mut Vec<Span>) {
    match element.value().attr("src").and_then(video_thumbnail_url) {
        Some(thumbnail) => spans.push(Span::Image {
            hosted_content_url: thumbnail,
        }),
        None => spans.extend(convert_children(element)),
    }
}

fn raw_text(element: ElementRef<'_>) -> String {
    element.text().collect()
}

/// The service sends the reply time as an empty span that only carries the quoted message id.
fn push_quote_time(element: ElementRef<'_>, spans: &mut Vec<Span>) {
    if !raw_text(element).trim().is_empty() {
        spans.extend(styled_children(element));
        return;
    }
    if let Some(time) = element.value().attr("itemid").and_then(quote_time) {
        push_text(spans, &format!(" {time}"));
    }
}

fn push_text(spans: &mut Vec<Span>, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(Span::Text(existing)) = spans.last_mut() {
        existing.push_str(text);
    } else {
        spans.push(Span::Text(text.to_owned()));
    }
}

/// `limit` keeps at most `MAX_CONSECUTIVE_BREAKS` line breaks in a row.
fn tidy(spans: &mut Vec<Span>, limit: bool) {
    tidy_children(spans, true, limit);
}

fn tidy_children(spans: &mut Vec<Span>, block: bool, limit: bool) {
    for span in spans.iter_mut() {
        match span {
            Span::Bold(children)
            | Span::Italic(children)
            | Span::Strike(children)
            | Span::Superscript(children)
            | Span::Subscript(children)
            | Span::Sized(_, children)
            | Span::Underline(children)
            | Span::Colored { children, .. }
            | Span::Link { children, .. } => tidy_children(children, false, limit),
            Span::Heading { children, .. }
            | Span::Quote { children, .. }
            | Span::BlockQuote(children)
            | Span::Indent { children, .. } => tidy(children, limit),
            Span::List { items, .. } => items.iter_mut().for_each(|item| tidy(item, limit)),
            Span::Table { rows, .. } => {
                rows.iter_mut().flatten().for_each(|cell| tidy(cell, limit))
            }
            _ => {}
        }
    }
    collapse_whitespace(spans, block);
    if block {
        trim_inline_edge(spans, true);
        trim_inline_edge(spans, false);
    }
    if limit {
        limit_breaks(spans);
    }
    trim_breaks(spans);
}

fn trim_inline_edge(spans: &mut Vec<Span>, leading: bool) {
    let edge = if leading {
        spans.first_mut()
    } else {
        spans.last_mut()
    };
    let emptied = match edge {
        Some(Span::Text(text)) => {
            *text = if leading {
                text.trim_start().to_owned()
            } else {
                text.trim_end().to_owned()
            };
            text.is_empty()
        }
        Some(
            Span::Bold(children)
            | Span::Italic(children)
            | Span::Strike(children)
            | Span::Superscript(children)
            | Span::Subscript(children)
            | Span::Sized(_, children)
            | Span::Underline(children)
            | Span::Colored { children, .. }
            | Span::Link { children, .. },
        ) => {
            trim_inline_edge(children, leading);
            false
        }
        _ => false,
    };
    if emptied {
        if leading {
            spans.remove(0);
        } else {
            spans.pop();
        }
    }
}

fn collapse_whitespace(spans: &mut Vec<Span>, block: bool) {
    let mut collapsed: Vec<Span> = Vec::with_capacity(spans.len());
    let count = spans.len();
    for (index, span) in std::mem::take(spans).into_iter().enumerate() {
        let Span::Text(text) = span else {
            collapsed.push(span);
            continue;
        };
        let mut text = squeeze_spaces(&text);
        let at_edge = |neighbour: Option<&Span>| {
            matches!(
                neighbour,
                None if block
            ) || matches!(
                neighbour,
                Some(
                    Span::LineBreak
                        | Span::Rule
                        | Span::List { .. }
                        | Span::Table { .. }
                        | Span::Heading { .. }
                        | Span::Quote { .. }
                        | Span::BlockQuote(_)
                        | Span::Indent { .. }
                )
            )
        };
        if at_edge(collapsed.last()) {
            text = text.trim_start().to_owned();
        }
        if block && index + 1 == count {
            text = text.trim_end().to_owned();
        }
        if !text.is_empty() {
            collapsed.push(Span::Text(text));
        }
    }
    for index in 0..collapsed.len() {
        let followed_by_break = matches!(collapsed.get(index + 1), Some(Span::LineBreak));
        if followed_by_break && let Span::Text(text) = &mut collapsed[index] {
            *text = text.trim_end().to_owned();
        }
    }
    collapsed.retain(|span| !matches!(span, Span::Text(text) if text.is_empty()));
    *spans = collapsed;
}

fn squeeze_spaces(text: &str) -> String {
    let mut squeezed = String::with_capacity(text.len());
    let mut previous_space = false;
    for character in text.chars() {
        let is_space = character.is_whitespace() && !matches!(character, '\u{a0}' | '\u{202f}');
        if is_space {
            if !previous_space {
                squeezed.push(' ');
            }
        } else {
            squeezed.push(character);
        }
        previous_space = is_space;
    }
    squeezed
}

fn limit_breaks(spans: &mut Vec<Span>) {
    let mut run = 0;
    spans.retain(|span| {
        if matches!(span, Span::LineBreak) {
            run += 1;
            run <= MAX_CONSECUTIVE_BREAKS
        } else {
            run = 0;
            true
        }
    });
}

fn trim_breaks(spans: &mut Vec<Span>) {
    while matches!(spans.last(), Some(Span::LineBreak)) {
        spans.pop();
    }
    let leading = spans
        .iter()
        .take_while(|span| matches!(span, Span::LineBreak))
        .count();
    spans.drain(..leading);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_reply_time_shows_the_time_of_the_quoted_message() {
        let quoted = r#"<blockquote itemscope="" itemtype="http://schema.skype.com/Reply" itemid="1751975663649"><strong itemprop="mri">Ann</strong><span itemprop="time" itemid="1751975663649"></span><p itemprop="preview">old</p></blockquote>"#;
        let expected = quote_time("1751975663649").unwrap();
        let spans = html_to_spans(quoted);
        let [Span::Quote { children, .. }] = spans.as_slice() else {
            panic!("expected a quote");
        };
        assert!(
            children.contains(&Span::Text(format!(" {expected}"))),
            "{children:?}"
        );
    }

    #[test]
    fn a_received_mark_is_yellow_and_a_pasted_one_plain() {
        assert_eq!(
            html_to_spans("<mark>x</mark>"),
            vec![Span::Colored {
                color: None,
                background: Some(MARK_BACKGROUND),
                children: vec![Span::Text("x".into())],
            }]
        );
        assert_eq!(
            pasted_fragment_to_spans("<mark>x</mark>"),
            vec![Span::Text("x".into())]
        );
    }

    #[test]
    fn word_highlight_names_and_transparent_colours_parse() {
        assert_eq!(parse_color("silver"), Some(0xc0c0c0));
        assert_eq!(parse_color("Navy"), Some(0x000080));
        assert_eq!(parse_color("rgba(255, 255, 0, 0)"), None);
        assert_eq!(parse_color("rgba(255, 255, 0, 0%)"), None);
        assert_eq!(parse_color("rgba(255, 255, 0, 0.5)"), Some(0xffff00));
    }

    /// French sets a no-break space or a narrow one before `?`; neither becomes a plain
    /// space, where the line could break.
    #[test]
    fn no_break_spaces_stay_no_break_spaces() {
        assert_eq!(
            html_to_spans("vendredi\u{a0}? samedi\u{202f}?"),
            vec![Span::Text("vendredi\u{a0}? samedi\u{202f}?".into())]
        );
    }

    #[test]
    fn spaces_at_the_edge_of_inline_formatting_survive() {
        assert_eq!(
            html_to_spans("Hello<b> world</b>"),
            vec![
                Span::Text("Hello".into()),
                Span::Bold(vec![Span::Text(" world".into())])
            ]
        );
        assert_eq!(
            html_to_spans("<b> Note </b>"),
            vec![Span::Bold(vec![Span::Text("Note".into())])]
        );
        assert_eq!(
            html_to_spans("<strong>Note: </strong>text"),
            vec![
                Span::Bold(vec![Span::Text("Note: ".into())]),
                Span::Text("text".into())
            ]
        );
    }
}

#[cfg(test)]
mod nesting_tests {
    use super::{MAX_NESTING, Span, html_to_spans};

    fn depth(spans: &[Span]) -> usize {
        spans
            .iter()
            .map(|span| match span {
                Span::Bold(children)
                | Span::Italic(children)
                | Span::BlockQuote(children)
                | Span::Indent { children, .. } => 1 + depth(children),
                Span::List { items, .. } => {
                    1 + items.iter().map(|item| depth(item)).max().unwrap_or(0)
                }
                _ => 1,
            })
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn deeply_nested_html_keeps_its_text_without_overflowing_the_stack() {
        for (open, tag) in [
            ("<div>", "div"),
            ("<blockquote>", "blockquote"),
            ("<b>", "b"),
            // A list directly inside a list takes another path than other elements.
            ("<ul>", "ul"),
            ("<ol><li>x</li>", "ol"),
        ] {
            let html = open.repeat(5_000) + "deep text";
            // A small stack, like a background thread's: before the cap, 1,000 levels aborted.
            let spans = std::thread::Builder::new()
                .stack_size(512 * 1024)
                .spawn(move || html_to_spans(&html))
                .unwrap()
                .join()
                .expect("conversion does not overflow the stack");
            assert!(depth(&spans) <= MAX_NESTING + 1, "{tag}: {}", depth(&spans));
            assert!(format!("{spans:?}").contains("deep text"), "{tag}");
        }
    }
}
