//! Where the pictures and clips of a message go when its text is edited. The editor holds only
//! the text, so each one goes back beside the line it stood at.
use std::ops::Range;

use scraper::{ElementRef, Html, Node};

const VOID: [&str; 4] = ["br", "hr", "img", "input"];
const BREAKING: [&str; 16] = [
    "p",
    "div",
    "br",
    "hr",
    "ul",
    "ol",
    "li",
    "blockquote",
    "pre",
    "table",
    "tr",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
];

/// A picture or clip as its own paragraph, with the text lines around it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlacedMedia {
    pub html: String,
    before: Option<String>,
    after: Option<String>,
}

/// The media of `fragment` that `keep` answers with HTML for, in their order.
/// A part `skip` names is not in the editor and counts as no line.
pub(crate) fn placed_media(
    fragment: &Html,
    skip: impl Fn(ElementRef<'_>) -> bool,
    keep: impl Fn(ElementRef<'_>) -> Option<String>,
) -> Vec<PlacedMedia> {
    let mut lines = Lines::default();
    lines.read(fragment.root_element(), &skip, &keep);
    lines.end();
    let Lines { done, media, .. } = lines;
    media
        .into_iter()
        .map(|(html, line)| PlacedMedia {
            html,
            before: line.checked_sub(1).map(|before| done[before].clone()),
            after: done.get(line).cloned(),
        })
        .collect()
}

#[derive(Default)]
struct Lines {
    open: String,
    done: Vec<String>,
    /// The HTML and how many lines stand before it.
    media: Vec<(String, usize)>,
}

impl Lines {
    fn end(&mut self) {
        let line = plain(&std::mem::take(&mut self.open));
        if !line.is_empty() {
            self.done.push(line);
        }
    }

    fn read(
        &mut self,
        parent: ElementRef<'_>,
        skip: &impl Fn(ElementRef<'_>) -> bool,
        keep: &impl Fn(ElementRef<'_>) -> Option<String>,
    ) {
        for child in parent.children() {
            if let Node::Text(text) = child.value() {
                self.open.push_str(text);
            }
            let Some(element) = ElementRef::wrap(child).filter(|element| !skip(*element)) else {
                continue;
            };
            if let Some(html) = keep(element) {
                self.end();
                self.media.push((html, self.done.len()));
                continue;
            }
            let breaks = BREAKING.contains(&element.value().name());
            if breaks {
                self.end();
            }
            self.read(element, skip, keep);
            if breaks {
                self.end();
            }
        }
    }
}

fn plain(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `text_html` with every one of `media` at its line. One whose lines are both gone goes to the end.
pub(crate) fn with_media(text_html: &str, media: &[PlacedMedia]) -> String {
    let lines = top_lines(text_html);
    let filled: Vec<&Line> = lines.iter().filter(|line| !line.text.is_empty()).collect();
    let mut html = String::with_capacity(text_html.len());
    let mut copied = 0;
    let mut first = 0usize;
    for media in media {
        let is = |line: &Line, wanted: &Option<String>| wanted.as_ref() == Some(&line.text);
        let place = match (&media.before, &media.after) {
            (None, _) => Some(0),
            (_, None) => None,
            _ => (first.saturating_sub(1)..filled.len())
                .find(|index| is(filled[*index], &media.before))
                .map(|index| index + 1)
                .or_else(|| (first..filled.len()).find(|index| is(filled[*index], &media.after))),
        }
        .filter(|place| *place < filled.len());
        let Some(place) = place else {
            html.push_str(&text_html[copied..]);
            copied = text_html.len();
            html.push_str(&media.html);
            continue;
        };
        first = first.max(place);
        // The paragraph of the picture ends the line itself, so the break before it goes.
        let (end, start) = match place.checked_sub(1) {
            Some(before) => (filled[before].range.end, filled[place].range.start),
            None => (0, 0),
        };
        if end >= copied {
            html.push_str(&text_html[copied..end]);
            let between = &text_html[end..start];
            html.push_str(&media.html);
            html.push_str(between.strip_prefix("<br>").unwrap_or(between));
            copied = start;
        } else {
            html.push_str(&media.html);
        }
    }
    html.push_str(&text_html[copied..]);
    html
}

struct Line {
    range: Range<usize>,
    text: String,
}

/// The lines of a composed body outside any block: text up to a `<br>`, or one whole block.
fn top_lines(html: &str) -> Vec<Line> {
    let mut ranges = Vec::new();
    let mut open = 0;
    let mut depth = 0usize;
    let mut position = 0;
    while let Some(offset) = html[position..].find('<') {
        let start = position + offset;
        let Some(length) = html[start..].find('>') else {
            break;
        };
        let end = start + length + 1;
        let closing = html[start..].starts_with("</");
        let name = html[start + 1 + usize::from(closing)..end]
            .split(|character: char| !character.is_ascii_alphanumeric())
            .next()
            .unwrap_or_default();
        let breaks = BREAKING.contains(&name);
        if closing {
            depth = depth.saturating_sub(1);
            if depth == 0 && breaks {
                ranges.push(open..end);
                open = end;
            }
        } else {
            if depth == 0 && breaks {
                ranges.push(open..start);
                open = if VOID.contains(&name) { end } else { start };
            }
            if !VOID.contains(&name) {
                depth += 1;
            }
        }
        position = end;
    }
    ranges.push(open..html.len());
    ranges
        .into_iter()
        .map(|range| {
            let fragment = Html::parse_fragment(&html[range.clone()]);
            let text: String = fragment.root_element().text().collect();
            let text = plain(&text);
            Line { range, text }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edited(old: &str, new: &str) -> String {
        let keep = |element: ElementRef<'_>| {
            (element.value().name() == "img")
                .then(|| format!("<p>[{}]</p>", element.value().attr("src").unwrap()))
        };
        with_media(
            new,
            &placed_media(&Html::parse_fragment(old), |_| false, keep),
        )
    }

    #[test]
    fn a_picture_between_two_lines_stays_there() {
        for old in [
            r#"<p>above</p><p><img src="a"></p><p>below</p>"#,
            r#"above<br><img src="a"><br>below"#,
            r#"<div><div>above</div><div><span><img src="a"></span></div>below</div>"#,
        ] {
            assert_eq!(edited(old, "above<br>below"), "above<p>[a]</p>below");
            assert_eq!(edited(old, "above<br>new"), "above<p>[a]</p>new");
            assert_eq!(edited(old, "new<br>below"), "new<p>[a]</p>below");
            assert_eq!(
                edited(old, "above<br>new<br>below"),
                "above<p>[a]</p>new<br>below"
            );
            assert_eq!(edited(old, "all<br>new"), "all<br>new<p>[a]</p>");
            assert_eq!(edited(old, ""), "<p>[a]</p>");
        }
    }

    #[test]
    fn a_picture_at_an_edge_stays_at_it() {
        let first = r#"<p><img src="a"></p><p>text</p>"#;
        assert_eq!(edited(first, "changed"), "<p>[a]</p>changed");
        let last = r#"<p>text</p><p><img src="a"></p>"#;
        assert_eq!(edited(last, "text<br>more"), "text<br>more<p>[a]</p>");
        let only = r#"<p><img src="a"></p>"#;
        assert_eq!(edited(only, "now a text"), "<p>[a]</p>now a text");
    }

    #[test]
    fn several_pictures_keep_their_order() {
        let old = r#"<p><img src="a"></p><p>one</p><p><img src="b"></p><p><img src="c"></p><p>two</p><p><img src="d"></p>"#;
        assert_eq!(
            edited(old, "one<br><b>two</b>"),
            "<p>[a]</p>one<p>[b]</p><p>[c]</p><b>two</b><p>[d]</p>"
        );
        assert_eq!(
            edited(old, "<ul><li>one</li></ul>two"),
            "<p>[a]</p><ul><li>one</li></ul><p>[b]</p><p>[c]</p>two<p>[d]</p>"
        );
        assert_eq!(
            edited(old, "x"),
            "<p>[a]</p>x<p>[b]</p><p>[c]</p><p>[d]</p>"
        );
    }
}
