use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::markdown::escape_html;
use crate::table::{TABLE_MARK, Table};

pub const MAX_DEPTH: u8 = 2;
pub const MAX_HEADING: u8 = 3;
pub const OBJECT_MARK: char = '\u{FFFC}';
/// One editing unit. Its mark carries the Teams key, separate from uploaded images.
pub const CUSTOM_EMOJI_MARK: char = '\u{FFF7}';
pub const RULE_MARK: char = '\u{FFFA}';
/// The marker of a code block's first line: the composer shows the block's header there.
pub const CODE_HEADER_MARK: char = '\u{FFF9}';
/// Where a pasted image goes, until the paste is in the draft.
pub(crate) const IMAGE_SLOT: char = '\u{FFF8}';
pub const MAX_INDENT: u8 = 8;
pub const INDENT_PIXELS: u32 = 40;
pub const RULE_HTML: &str = "<hr>";
const BULLETS: [&str; 3] = ["•", "◦", "▪"];
const PASTED_BULLETS: [&str; 6] = ["- ", "* ", "+ ", "• ", "◦ ", "▪ "];
const LINK_SCHEMES: [&str; 3] = ["http://", "https://", "mailto:"];
const AUTOLINK_PREFIXES: [&str; 4] = ["http://", "https://", "www.", "mailto:"];
const AUTOLINK_TRAILING: &str = ".,;:!?'\"";
const FENCE: &str = "```";
const PLAIN_LANGUAGE: &str = "plaintext";
const MARKDOWN_INDENT: usize = 2;

static TYPED_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[([^\]\n]+)\]\(([^)\s]+)\)$").unwrap());
static LINK_AT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[([^\]\n]+)\]\(([^)\s]+)\)").unwrap());

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SizeStep {
    Small,
    Large,
}

impl SizeStep {
    fn css(self) -> &'static str {
        match self {
            SizeStep::Small => "xx-small",
            SizeStep::Large => "x-large",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum MarkKind {
    Link(String),
    Bold,
    Italic,
    Underline,
    Strike,
    Superscript,
    Subscript,
    Size(SizeStep),
    Color(u32),
    Highlight(u32),
    Code,
    CustomEmoji(String),
}

impl MarkKind {
    pub fn same_format(&self, other: &MarkKind) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }

    fn covers(&self, other: &MarkKind) -> bool {
        match (self, other) {
            (MarkKind::Size(left), MarkKind::Size(right)) => left == right,
            (MarkKind::Color(left), MarkKind::Color(right)) => left == right,
            (MarkKind::Highlight(left), MarkKind::Highlight(right)) => left == right,
            _ => self.same_format(other),
        }
    }

    fn opposite_script(&self) -> Option<MarkKind> {
        match self {
            MarkKind::Superscript => Some(MarkKind::Subscript),
            MarkKind::Subscript => Some(MarkKind::Superscript),
            _ => None,
        }
    }

    fn continues_at_end(&self) -> bool {
        matches!(
            self,
            MarkKind::Bold
                | MarkKind::Italic
                | MarkKind::Underline
                | MarkKind::Strike
                | MarkKind::Superscript
                | MarkKind::Subscript
                | MarkKind::Size(_)
                | MarkKind::Color(_)
                | MarkKind::Highlight(_)
        )
    }

    fn open_tag(&self) -> String {
        match self {
            MarkKind::Link(url) => format!("<a href=\"{}\">", escape_html(url)),
            MarkKind::Bold => "<b>".to_owned(),
            MarkKind::Italic => "<i>".to_owned(),
            MarkKind::Underline => "<u>".to_owned(),
            MarkKind::Strike => "<s>".to_owned(),
            MarkKind::Superscript => "<sup>".to_owned(),
            MarkKind::Subscript => "<sub>".to_owned(),
            MarkKind::Size(step) => format!("<span style=\"font-size:{};\">", step.css()),
            MarkKind::Color(color) => format!("<span style=\"color:{};\">", hex_color(*color)),
            MarkKind::Highlight(color) => {
                format!("<span style=\"background-color:{};\">", hex_color(*color))
            }
            MarkKind::Code => "<code>".to_owned(),
            MarkKind::CustomEmoji(_) => String::new(),
        }
    }

    fn close_tag(&self) -> &'static str {
        match self {
            MarkKind::Link(_) => "</a>",
            MarkKind::Bold => "</b>",
            MarkKind::Italic => "</i>",
            MarkKind::Underline => "</u>",
            MarkKind::Strike => "</s>",
            MarkKind::Superscript => "</sup>",
            MarkKind::Subscript => "</sub>",
            MarkKind::Size(_) | MarkKind::Color(_) | MarkKind::Highlight(_) => "</span>",
            MarkKind::Code => "</code>",
            MarkKind::CustomEmoji(_) => "",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Mark {
    pub range: Range<usize>,
    pub kind: MarkKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LineKind {
    Text,
    Indent(u8),
    Bullet(u8),
    Numbered(u8),
    Quote,
    Code(Option<String>),
    Heading(u8),
    Table(Table),
    Rule,
    /// A bullet or numbered item inside a quote.
    QuotedList {
        ordered: bool,
        depth: u8,
    },
    /// A line inside the list item above it, after a soft break: no marker of its own.
    ListContinuation {
        ordered: bool,
        depth: u8,
        quoted: bool,
    },
}

impl LineKind {
    /// A list item with a marker, inside a quote or not.
    pub fn is_list(&self) -> bool {
        matches!(
            self,
            LineKind::Bullet(_) | LineKind::Numbered(_) | LineKind::QuotedList { .. }
        )
    }

    pub fn is_list_continuation(&self) -> bool {
        matches!(self, LineKind::ListContinuation { .. })
    }

    /// A list item or a line inside one.
    pub fn is_in_list(&self) -> bool {
        self.is_list() || self.is_list_continuation()
    }

    /// A line the quote bar covers.
    pub fn is_quoted(&self) -> bool {
        matches!(
            self,
            LineKind::Quote
                | LineKind::QuotedList { .. }
                | LineKind::ListContinuation { quoted: true, .. }
        )
    }

    /// Whether the list the line belongs to is numbered, or `None` outside lists.
    pub fn list_ordered(&self) -> Option<bool> {
        match self {
            LineKind::Bullet(_) => Some(false),
            LineKind::Numbered(_) => Some(true),
            LineKind::QuotedList { ordered, .. } | LineKind::ListContinuation { ordered, .. } => {
                Some(*ordered)
            }
            _ => None,
        }
    }

    /// The item with a marker for a list of this style.
    pub fn list_item(ordered: bool, depth: u8, quoted: bool) -> LineKind {
        match (quoted, ordered) {
            (true, _) => LineKind::QuotedList { ordered, depth },
            (false, true) => LineKind::Numbered(depth),
            (false, false) => LineKind::Bullet(depth),
        }
    }

    /// The line a soft break inside this list line starts.
    pub fn as_continuation(&self) -> Option<LineKind> {
        Some(LineKind::ListContinuation {
            ordered: self.list_ordered()?,
            depth: self.depth(),
            quoted: self.is_quoted(),
        })
    }

    /// What a list line becomes when it leaves the list: quoted text in a quote.
    pub fn exit_list(&self) -> LineKind {
        if self.is_quoted() {
            LineKind::Quote
        } else {
            LineKind::Text
        }
    }

    fn with_list_style(&self, ordered: bool, quoted: bool) -> LineKind {
        let item = LineKind::list_item(ordered, self.depth(), quoted);
        match self {
            LineKind::ListContinuation { .. } => item.as_continuation().unwrap_or(item),
            _ => item,
        }
    }

    pub fn is_table(&self) -> bool {
        matches!(self, LineKind::Table(_))
    }

    /// A line that holds one object mark alone: a table or a horizontal rule.
    pub fn object_mark(&self) -> Option<char> {
        match self {
            LineKind::Table(_) => Some(TABLE_MARK),
            LineKind::Rule => Some(RULE_MARK),
            _ => None,
        }
    }

    pub fn depth(&self) -> u8 {
        match self {
            LineKind::Bullet(depth)
            | LineKind::Numbered(depth)
            | LineKind::QuotedList { depth, .. }
            | LineKind::ListContinuation { depth, .. } => *depth,
            _ => 0,
        }
    }

    /// Whether this line carries the format of the toolbar's `format`: a quoted list is
    /// both a quote and a list.
    pub fn same_format(&self, format: &LineKind) -> bool {
        match format {
            LineKind::Quote => self.is_quoted(),
            LineKind::Bullet(_) | LineKind::Numbered(_) => {
                self.list_ordered() == format.list_ordered()
            }
            _ => std::mem::discriminant(self) == std::mem::discriminant(format),
        }
    }

    pub fn with_depth(&self, depth: u8) -> LineKind {
        match self {
            LineKind::Bullet(_) => LineKind::Bullet(depth),
            LineKind::Numbered(_) => LineKind::Numbered(depth),
            LineKind::QuotedList { ordered, .. } => LineKind::QuotedList {
                ordered: *ordered,
                depth,
            },
            LineKind::ListContinuation {
                ordered, quoted, ..
            } => LineKind::ListContinuation {
                ordered: *ordered,
                depth,
                quoted: *quoted,
            },
            other => other.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatState {
    Off,
    Mixed,
    On,
}

/// Formats switched on or off for text typed at `at` before any is typed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TypingStyle {
    pub at: usize,
    pub add: Vec<MarkKind>,
    pub remove: Vec<MarkKind>,
}

impl TypingStyle {
    pub fn apply(&self, mut kinds: Vec<MarkKind>) -> Vec<MarkKind> {
        kinds.retain(|kind| !self.remove.iter().any(|removed| removed.same_format(kind)));
        for added in &self.add {
            if !kinds.iter().any(|kind| kind.same_format(added)) {
                kinds.push(added.clone());
            }
        }
        kinds
    }

    pub fn toggle(&mut self, kind: MarkKind, active: &[MarkKind]) {
        let is_active = self
            .apply(active.to_vec())
            .iter()
            .any(|existing| existing.same_format(&kind));
        self.add.retain(|added| !added.same_format(&kind));
        self.remove.retain(|removed| !removed.same_format(&kind));
        let inherited = active.iter().any(|existing| existing.same_format(&kind));
        match (is_active, inherited) {
            (true, true) => self.remove.push(kind.clone()),
            (false, false) => self.add.push(kind.clone()),
            _ => {}
        }
        if let Some(opposite) = kind.opposite_script()
            && self.add.contains(&kind)
        {
            self.add.retain(|added| !added.same_format(&opposite));
            self.remove
                .retain(|removed| !removed.same_format(&opposite));
            if active
                .iter()
                .any(|existing| existing.same_format(&opposite))
            {
                self.remove.push(opposite);
            }
        }
    }

    /// `None` is the normal size.
    pub fn set_size(&mut self, size: Option<SizeStep>, active: &[MarkKind]) {
        self.set_exclusive(
            MarkKind::Size(SizeStep::Small),
            size.map(MarkKind::Size),
            active,
        );
    }

    /// `None` is Automatic.
    pub fn set_color(&mut self, color: Option<u32>, active: &[MarkKind]) {
        self.set_exclusive(MarkKind::Color(0), color.map(MarkKind::Color), active);
    }

    /// `None` is No highlight.
    pub fn set_highlight(&mut self, color: Option<u32>, active: &[MarkKind]) {
        self.set_exclusive(
            MarkKind::Highlight(0),
            color.map(MarkKind::Highlight),
            active,
        );
    }

    /// Text typed next drops every format but a link.
    pub fn clear(&mut self, active: &[MarkKind]) {
        self.add.clear();
        self.remove = active
            .iter()
            .filter(|kind| !matches!(kind, MarkKind::Link(_)))
            .cloned()
            .collect();
    }

    fn set_exclusive(&mut self, marker: MarkKind, value: Option<MarkKind>, active: &[MarkKind]) {
        self.add.retain(|added| !added.same_format(&marker));
        self.remove.retain(|removed| !removed.same_format(&marker));
        if active.iter().any(|existing| existing.same_format(&marker)) {
            self.remove.push(marker);
        }
        self.add.extend(value);
    }

    pub fn is_empty(&self) -> bool {
        self.add.is_empty() && self.remove.is_empty()
    }
}

/// One line without its marker: what the clipboard and `from_lines` carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftLine {
    pub kind: LineKind,
    pub number: Option<u32>,
    pub content: String,
    pub marks: Vec<Mark>,
}

impl DraftLine {
    fn text(content: &str) -> DraftLine {
        DraftLine {
            kind: LineKind::Text,
            number: None,
            content: content.to_owned(),
            marks: Vec::new(),
        }
    }

    fn trim_start(&mut self) {
        let cut = self.content.len() - self.content.trim_start().len();
        self.content.drain(..cut);
        for mark in &mut self.marks {
            mark.range = mark.range.start.saturating_sub(cut)..mark.range.end.saturating_sub(cut);
        }
        self.marks.retain(|mark| !mark.range.is_empty());
    }

    fn trim_end(&mut self) {
        let length = self.content.trim_end().len();
        self.content.truncate(length);
        for mark in &mut self.marks {
            mark.range = mark.range.start.min(length)..mark.range.end.min(length);
        }
        self.marks.retain(|mark| !mark.range.is_empty());
    }
}

pub type Edit = (Range<usize>, String);

mod edits;
mod html;
mod lines;
mod marks;
mod paste_colors;
mod shortcuts;

use edits::Journal;
pub use edits::{changed_span, map_offset, reverse_edits};
pub use html::has_markdown;
use html::hex_color;
pub(crate) use marks::range_within;
pub use paste_colors::{FONT_COLORS, HIGHLIGHT_COLORS};
pub use shortcuts::link_url;

/// Composer text plus formatting. List and quote lines carry their marker in `text`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    text: String,
    marks: Vec<Mark>,
    lines: Vec<LineKind>,
    journal: Journal,
}

impl Default for Draft {
    fn default() -> Self {
        Draft::plain("")
    }
}

/// Formatted text from the clipboard's HTML and the sources of its images, in order.
/// [`Draft::insert_pasted`] puts it in a draft and says where each image goes.
#[derive(Debug, Clone, PartialEq)]
pub struct PastedHtml {
    pub(crate) draft: Draft,
    pub images: Vec<String>,
}

impl PastedHtml {
    /// Whether it has any text besides its images.
    pub fn has_text(&self) -> bool {
        self.draft
            .text()
            .chars()
            .any(|c| c != IMAGE_SLOT && !c.is_whitespace())
    }

    /// The text, with a placeholder character where each image goes.
    pub fn draft(&self) -> &Draft {
        &self.draft
    }
}

impl Draft {
    pub fn plain(text: &str) -> Draft {
        Draft {
            text: text.to_owned(),
            marks: Vec::new(),
            lines: vec![LineKind::Text; text.matches('\n').count() + 1],
            journal: Journal::default(),
        }
    }

    /// Text with inline formats only, as a table cell holds it.
    pub fn inline(text: &str, marks: &[Mark]) -> Draft {
        let mut draft = Draft::plain(text);
        draft.marks = marks.to_vec();
        draft.normalize_marks();
        draft
    }

    pub fn from_lines(lines: &[DraftLine]) -> Draft {
        let mut draft = Draft::plain("");
        draft.insert_lines(0..0, lines);
        draft.journal = Journal::default();
        draft
    }

    pub fn to_lines(&self) -> Vec<DraftLine> {
        self.slice(0..self.text.len())
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn marks(&self) -> &[Mark] {
        &self.marks
    }

    pub fn lines(&self) -> &[LineKind] {
        &self.lines
    }

    pub fn is_blank(&self) -> bool {
        self.plain_text().trim().is_empty()
    }
}

#[cfg(test)]
mod tests;
