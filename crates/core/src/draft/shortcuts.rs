use super::*;

use super::html::heading_prefix;
use super::lines::{marker_text, overlaps};

use super::AUTOLINK_PREFIXES;
use super::AUTOLINK_TRAILING;
use super::FENCE;
use super::LINK_SCHEMES;
use super::TYPED_LINK;

use std::ops::Range;

use crate::markdown::link_destination_end;

pub(super) fn line_shortcut(before: &str) -> Option<(LineKind, u32)> {
    match before {
        "- " | "* " => Some((LineKind::Bullet(0), 1)),
        ">" => Some((LineKind::Quote, 1)),
        _ if before.starts_with('#') => heading_prefix(before)
            .and_then(|(level, rest)| rest.is_empty().then_some((LineKind::Heading(level), 1))),
        _ => {
            let digits = before.strip_suffix(". ")?;
            let all_digits = !digits.is_empty()
                && digits.len() <= 9
                && digits.bytes().all(|byte| byte.is_ascii_digit());
            all_digits.then(|| (LineKind::Numbered(0), digits.parse().unwrap_or(1)))
        }
    }
}

pub(super) fn fence_language(line: &str) -> Option<Option<String>> {
    let info = line.trim().strip_prefix(FENCE)?;
    let valid = info
        .chars()
        .all(|character| character.is_alphanumeric() || "+#-_.".contains(character));
    valid.then(|| teams_language(info))
}

/// Whether a typed ``` fence explicitly asked for Plain Text (`plaintext`, `text`, `txt`).
pub fn is_explicit_plain_fence(line: &str) -> bool {
    let Some(info) = line.trim().strip_prefix(FENCE) else {
        return false;
    };
    !info.is_empty()
        && crate::code_language(info).is_some_and(|lang| lang.id == crate::PLAIN_LANGUAGE)
}

/// The id Teams knows for a typed language, so ```py sends `language-python`; Plain Text is none.
pub(super) fn teams_language(info: &str) -> Option<String> {
    let id = crate::code_language(info)
        .map_or_else(|| info.to_lowercase(), |language| language.id.to_owned());
    (!info.is_empty() && id != crate::PLAIN_LANGUAGE).then_some(id)
}

pub(super) fn valid_inner(inner: &str) -> bool {
    !inner.is_empty()
        && !inner.starts_with(char::is_whitespace)
        && !inner.ends_with(char::is_whitespace)
}

pub(super) fn word_before(text: &str) -> bool {
    text.chars()
        .next_back()
        .is_some_and(|character| character.is_alphanumeric())
}

/// `https://` added when there is no scheme. `None` for any scheme but http, https and mailto.
pub fn link_url(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || text.contains(char::is_whitespace) || text.contains(CUSTOM_EMOJI_MARK) {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if LINK_SCHEMES.iter().any(|scheme| lower.starts_with(scheme)) {
        return Some(text.to_owned());
    }
    let scheme = text.split_once(':').filter(|(scheme, rest)| {
        let host = scheme.contains('.') || scheme.eq_ignore_ascii_case("localhost");
        let host_and_port = host && rest.starts_with(|character: char| character.is_ascii_digit());
        !host_and_port
            && scheme.starts_with(|character: char| character.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "+.-".contains(character))
    });
    scheme.is_none().then(|| format!("https://{text}"))
}

pub(super) fn autolink_prefix(text: &str) -> Option<&'static str> {
    AUTOLINK_PREFIXES.into_iter().find(|prefix| {
        text.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    })
}

/// Length of the URL at the start of `rest`, when `previous` does not continue a word.
pub(super) fn bare_url_at(rest: &str, previous: Option<char>) -> Option<usize> {
    if previous.is_some_and(char::is_alphanumeric) {
        return None;
    }
    bare_url_len(rest)
}

/// Length of the URL a word starts with, without trailing punctuation.
pub(super) fn bare_url_len(rest: &str) -> Option<usize> {
    // The prefixes hold no whitespace: checking them first keeps a long word from being
    // scanned at every character.
    let prefix = autolink_prefix(rest)?;
    let word = &rest[..rest.find(char::is_whitespace).unwrap_or(rest.len())];
    let mut end = word.len();
    // Balance of `)` over `(` in `word[..end]`, kept as trailing characters are dropped.
    let mut unbalanced = word.matches(')').count() as isize - word.matches('(').count() as isize;
    while let Some(last) = word[..end].chars().next_back() {
        let trailing = match last {
            ')' => unbalanced > 0,
            other => AUTOLINK_TRAILING.contains(other),
        };
        if !trailing {
            break;
        }
        if last == ')' {
            unbalanced -= 1;
        }
        end -= last.len_utf8();
    }
    (end > prefix.len()).then_some(end)
}

/// The markers of a format closed by the last typed character, relative to `before`.
pub(super) fn typed_inline(before: &str) -> Option<(Range<usize>, Range<usize>, MarkKind)> {
    let end = before.len();
    if before.ends_with(')') {
        return TYPED_LINK.captures_iter(before).find_map(|captures| {
            let whole = captures.get(0)?;
            let label = captures.get(1)?;
            let destination = &before[whole.end()..];
            let close = link_destination_end(destination.char_indices())?;
            (close + 1 == destination.len()).then_some(())?;
            Some((
                whole.start()..whole.start() + 1,
                label.end()..end,
                MarkKind::Link(link_url(&destination[..close])?),
            ))
        });
    }
    for (marker, kind) in [("**", MarkKind::Bold), ("~~", MarkKind::Strike)] {
        if let Some(body) = before.strip_suffix(marker) {
            let open = body.rfind(marker)?;
            return valid_inner(&body[open + 2..]).then(|| (open..open + 2, body.len()..end, kind));
        }
    }
    if let Some(body) = before.strip_suffix('`') {
        let open = body.rfind('`')?;
        let usable = !body[open + 1..].trim().is_empty() && !body[..open].ends_with('`');
        return usable.then(|| (open..open + 1, body.len()..end, MarkKind::Code));
    }
    for (marker, kind) in [
        ('*', MarkKind::Bold),
        ('_', MarkKind::Italic),
        ('~', MarkKind::Strike),
    ] {
        if let Some(body) = before.strip_suffix(marker) {
            if body.ends_with(marker) {
                return None;
            }
            let open = body.rfind(marker)?;
            let opening_ok = !word_before(&body[..open]) && !body[..open].ends_with(marker);
            return (opening_ok && valid_inner(&body[open + 1..]))
                .then(|| (open..open + 1, body.len()..end, kind));
        }
    }
    None
}

impl Draft {
    /// Markdown typed just before `cursor` turns into formatting. Returns the new cursor and
    /// the style for what is typed next, so text after `**bold**` is not bold.
    pub fn convert_typed(&mut self, cursor: usize) -> Option<(usize, TypingStyle)> {
        self.journal = Journal::default();
        let index = self.line_at(cursor);
        if matches!(self.lines[index], LineKind::Code(_)) {
            return None;
        }
        let content = self.content_range(index);
        if cursor < content.start || cursor > content.end {
            return None;
        }
        let before = &self.text[content.start..cursor];
        // Teams opens the block on the third backtick; undo gives back the fence for ```lang + Enter.
        if self.lines[index] == LineKind::Text && before == FENCE && cursor == content.end {
            self.splice(content.clone(), "", &[]);
            let cursor = self.set_line_kind(index, LineKind::Code(None), None, content.start);
            // A block of the same language right below joins this one under its header.
            let cursor = self.repair(cursor);
            return Some((
                cursor,
                TypingStyle {
                    at: cursor,
                    ..TypingStyle::default()
                },
            ));
        }
        if self.lines[index] == LineKind::Text
            && let Some((kind, number)) = line_shortcut(before)
        {
            self.splice(content.start..cursor, &marker_text(&kind, number), &[]);
            self.lines[index] = kind;
            let after_marker = self.content_range(index).start;
            let cursor = self.repair(after_marker);
            return Some((
                cursor,
                TypingStyle {
                    at: cursor,
                    ..TypingStyle::default()
                },
            ));
        }
        let (open, close, kind) = typed_inline(before)?;
        let open = content.start + open.start..content.start + open.end;
        let close = content.start + close.start..content.start + close.end;
        let inside_code = self.marks.iter().any(|mark| {
            mark.kind == MarkKind::Code
                && (overlaps(&mark.range, &open) || overlaps(&mark.range, &close))
        });
        if inside_code {
            return None;
        }
        self.splice(close.clone(), "", &[]);
        self.splice(open.clone(), "", &[]);
        let inner = open.start..close.start - open.len();
        self.add_mark(inner, kind.clone());
        let cursor = cursor - open.len() - close.len();
        Some((
            cursor,
            TypingStyle {
                at: cursor,
                add: Vec::new(),
                remove: vec![kind],
            },
        ))
    }
    /// A URL typed just before the space or newline at `cursor - 1` becomes a link.
    pub fn autolink_typed(&mut self, cursor: usize) -> bool {
        self.journal = Journal::default();
        let Some(end) = cursor.checked_sub(1) else {
            return false;
        };
        if !matches!(self.text.get(end..cursor), Some(" " | "\n")) {
            return false;
        }
        self.link_word_ending_at(end)
    }
    /// Links the URL in the word that ends at `end`. Leaves the journal alone.
    pub fn link_word_ending_at(&mut self, end: usize) -> bool {
        let index = self.line_at(end);
        if matches!(self.lines[index], LineKind::Code(_)) {
            return false;
        }
        let content_start = self.content_range(index).start;
        let Some(before) = self.text.get(content_start..end) else {
            return false;
        };
        let word_start = before.rfind(char::is_whitespace).map_or(0, |at| {
            at + before[at..].chars().next().map_or(1, char::len_utf8)
        });
        let word = &before[word_start..];
        let Some(found) = word.char_indices().find_map(|(offset, _)| {
            let previous = word[..offset].chars().next_back();
            let length = bare_url_at(&word[offset..], previous)?;
            Some(offset..offset + length)
        }) else {
            return false;
        };
        let range =
            content_start + word_start + found.start..content_start + word_start + found.end;
        let taken = self.marks.iter().any(|mark| {
            matches!(mark.kind, MarkKind::Code | MarkKind::Link(_)) && overlaps(&mark.range, &range)
        });
        let Some(url) = link_url(&self.text[range.clone()]).filter(|_| !taken) else {
            return false;
        };
        self.add_mark(range, MarkKind::Link(url));
        true
    }
}
