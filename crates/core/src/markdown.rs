use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::LazyLock;

use chatsvc::graph_events::unescape;
use regex::{Captures, Regex};

use crate::italic::italicize;
use crate::spans::Span;

/// A fence that nothing closes runs to the end of the text, as Markdown says and Teams shows it.
static CODE_FENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)```[^\n`]*\n(.*?)```|(?m:^) {0,3}```[^\n`]*\n(.*)\z").unwrap()
});
static INLINE_CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"`([^`\n]+)`").unwrap());
static BOLD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\*\*([^*\n]+)\*\*").unwrap());
static LINK_START: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[([^\]\n]+)\]\((https?://)").unwrap());

static MENTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<at>([^<>\n]{1,100})</at>").unwrap());
/// A mention as the service rewrites it inside a card: a `<span>` with the Mention item type, or the
/// numbered `<at id="0">` of message bodies.
static HTML_MENTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)<span\s[^<>]*\bitemtype\s*=\s*["']https?://schema\.skype\.com/Mention["'][^<>]*>([^<>\n]+)</span>|<at\s[^<>]*>([^<>\n]+)</at>"#,
    )
    .unwrap()
});

/// The name length `MENTION` accepts.
const MAX_MENTION_NAME: usize = 100;
const LIST_MARKER: &str = "- ";

/// Find the closing delimiter of a nonempty Markdown link destination.
pub(crate) fn link_destination_end(
    characters: impl Iterator<Item = (usize, char)>,
) -> Option<usize> {
    let mut depth = 0;
    for (index, character) in characters {
        match character {
            '(' => depth += 1,
            ')' if depth == 0 => return (index > 0).then_some(index),
            ')' => depth -= 1,
            character if character.is_whitespace() => return None,
            _ => {}
        }
    }
    None
}

/// Match parentheses within each non-whitespace run once, even when destinations are incomplete.
pub(crate) fn link_closes(
    characters: impl DoubleEndedIterator<Item = (usize, char)>,
) -> HashMap<usize, usize> {
    let mut closes = HashMap::new();
    let mut stack = Vec::new();
    for (index, character) in characters.rev() {
        match character {
            ')' => stack.push(index),
            '(' => {
                if let Some(close) = stack.pop() {
                    closes.insert(index, close);
                }
            }
            character if character.is_whitespace() => stack.clear(),
            _ => {}
        }
    }
    closes
}

pub fn escape_html(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#x27;"),
            other => escaped.push(other),
        }
    }
    escaped
}

pub fn plain_text_to_html(text: &str) -> String {
    escape_html(text).replace('\n', "<br>")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dialect {
    Message,
    Card,
}

/// Teams chat HTML for light markdown, plus `- ` list lines as `<ul><li>`.
pub fn markdown_to_html(text: &str) -> String {
    render(text, Dialect::Message)
}

/// Like `markdown_to_html`, plus `_italic_`, `*italic*` and `<at>Name</at>` mentions.
pub fn card_markdown_to_html(text: &str) -> String {
    render(text, Dialect::Card)
}

fn render(text: &str, dialect: Dialect) -> String {
    let mut html = String::new();
    let mut position = 0;
    for fence in CODE_FENCE.captures_iter(text) {
        let whole = fence.get(0).expect("group 0 always exists");
        html.push_str(&block_html(&text[position..whole.start()], dialect));
        html.push_str("<pre>");
        let code = fence.get(1).or_else(|| fence.get(2));
        let code = code.map_or("", |code| code.as_str());
        html.push_str(&escape_html(code.trim_end_matches('\n')));
        html.push_str("</pre>");
        position = whole.end();
    }
    html.push_str(&block_html(&text[position..], dialect));
    html
}

fn block_html(segment: &str, dialect: Dialect) -> String {
    if !segment.lines().any(is_list_line) {
        return inline_html(segment, dialect);
    }
    let mut html = String::new();
    let mut text_run: Vec<&str> = Vec::new();
    let mut list_run: Vec<&str> = Vec::new();
    for line in segment.split('\n') {
        if is_list_line(line) {
            flush_text(&mut html, &mut text_run, dialect);
            list_run.push(&line[LIST_MARKER.len()..]);
        } else {
            flush_list(&mut html, &mut list_run, dialect);
            text_run.push(line);
        }
    }
    flush_list(&mut html, &mut list_run, dialect);
    flush_text(&mut html, &mut text_run, dialect);
    html
}

fn is_list_line(line: &str) -> bool {
    line.starts_with(LIST_MARKER)
}

fn flush_text(html: &mut String, run: &mut Vec<&str>, dialect: Dialect) {
    if !run.is_empty() {
        html.push_str(&inline_html(&run.join("\n"), dialect));
        run.clear();
    }
}

fn flush_list(html: &mut String, run: &mut Vec<&str>, dialect: Dialect) {
    if run.is_empty() {
        return;
    }
    html.push_str("<ul>");
    for item in run.drain(..) {
        html.push_str("<li>");
        html.push_str(&inline_html(item, dialect));
        html.push_str("</li>");
    }
    html.push_str("</ul>");
}

/// `text` with the service's mentions as bare `<at>` tags, the form card authors write. The service's
/// forms hold HTML and a bare `<at>` plain text, so the name is unescaped; `<at>` names cannot hold angle brackets. A name too long for `MENTION` stays as text.
fn html_mentions_to_at(text: &str) -> Cow<'_, str> {
    HTML_MENTION.replace_all(text, |mention: &Captures| {
        let name = mention.get(1).or_else(|| mention.get(2));
        let name = unescape(name.map_or("", |name| name.as_str())).replace(['<', '>'], "");
        if !(1..=MAX_MENTION_NAME).contains(&name.chars().count()) {
            return name;
        }
        format!("<at>{name}</at>")
    })
}

pub(crate) fn split_mentions(text: &str) -> Vec<Span> {
    let text = &*html_mentions_to_at(text);
    let mut spans = Vec::new();
    let mut position = 0;
    for mention in MENTION.captures_iter(text) {
        let whole = mention.get(0).expect("group 0 always exists");
        if whole.start() > position {
            spans.push(Span::Text(text[position..whole.start()].to_owned()));
        }
        spans.push(Span::Mention {
            name: mention[1].trim().to_owned(),
            id: None,
        });
        position = whole.end();
    }
    if position < text.len() {
        spans.push(Span::Text(text[position..].to_owned()));
    }
    spans
}

fn inline_html(text: &str, dialect: Dialect) -> String {
    if dialect == Dialect::Message {
        return inline_markdown(text, dialect);
    }
    let text = &*html_mentions_to_at(text);
    let mut html = String::new();
    let mut position = 0;
    for mention in MENTION.captures_iter(text) {
        let whole = mention.get(0).expect("group 0 always exists");
        html.push_str(&inline_markdown(&text[position..whole.start()], dialect));
        html.push_str("<at>");
        html.push_str(&escape_html(&mention[1]));
        html.push_str("</at>");
        position = whole.end();
    }
    html.push_str(&inline_markdown(&text[position..], dialect));
    html
}

fn inline_markdown(text: &str, dialect: Dialect) -> String {
    let escaped = plain_text_to_html(text);
    let coded = INLINE_CODE.replace_all(&escaped, "<code>${1}</code>");
    let bolded = BOLD.replace_all(&coded, "<b>${1}</b>");
    let styled = match dialect {
        Dialect::Message => bolded.into_owned(),
        Dialect::Card => italicize(&bolded),
    };
    let mut html = String::new();
    let mut position = 0;
    let mut search_from = 0;
    let closes = link_closes(styled.char_indices());
    while let Some(captures) = LINK_START.captures_at(&styled, search_from) {
        let start = captures.get(0).expect("group 0 always exists");
        let destination_start = start.end() - captures[2].len();
        search_from = start.end();
        let Some(&destination_end) = closes.get(&(destination_start - 1)) else {
            continue;
        };
        if destination_end <= start.end() {
            continue;
        }
        html.push_str(&styled[position..start.start()]);
        html.push_str(r#"<a href=""#);
        html.push_str(&styled[destination_start..destination_end]);
        html.push_str(r#"">"#);
        html.push_str(&captures[1]);
        html.push_str("</a>");
        position = destination_end + 1;
        search_from = position;
    }
    html.push_str(&styled[position..]);
    html
}
