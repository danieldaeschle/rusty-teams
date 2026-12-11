//! A Markdown file as the spans the chat renderer draws, with ```` ```mermaid ```` fences set aside.

use std::sync::LazyLock;

use regex::Regex;

use crate::call_event::sharepoint_thumbnail_url;
use crate::markdown::escape_html;
use crate::spans::{Span, html_to_spans};

static IMG_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)<im(?:g|age)[\s/][^>]*>").expect("valid"));
static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
    // The leading boundary keeps `data-src=` from matching as `src=`.
    Regex::new(r#"(?i)[\s/](src|alt)=(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#).expect("valid")
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewPart {
    Spans(Vec<Span>),
    /// The source of a Mermaid diagram.
    Mermaid(String),
}

/// `images` maps each image `src` to the URL to show, or `None` to show its alt text instead.
pub fn markdown_preview(text: &str, images: &dyn Fn(&str) -> Option<String>) -> Vec<PreviewPart> {
    let mut options = ::markdown::Options::gfm();
    // Safe: `html_to_spans` maps only the tags it knows and drops script and style.
    options.compile.allow_dangerous_html = true;
    // The tag filter would show a script's source as text; `html_to_spans` drops the element.
    options.compile.gfm_tagfilter = false;
    split_diagrams(text)
        .into_iter()
        .filter_map(|segment| match segment {
            Segment::Diagram(source) => Some(PreviewPart::Mermaid(source)),
            Segment::Markdown(markdown) => {
                let html = ::markdown::to_html_with_options(&markdown, &options)
                    .unwrap_or_else(|_| crate::plain_text_to_html(&markdown));
                let spans = html_to_spans(&rewrite_images(&html, images));
                (!spans.is_empty()).then_some(PreviewPart::Spans(spans))
            }
        })
        .collect()
}

/// Where the picture `src` of a Markdown file at `file_url` can be fetched: a SharePoint file
/// through its Graph thumbnail; `None` for any other host, as Teams blocks remote pictures.
pub fn preview_image_url(file_url: &str, src: &str) -> Option<String> {
    let url = url::Url::parse(file_url).ok()?.join(src).ok()?;
    sharepoint_thumbnail_url(url.as_str())
}

enum Segment {
    Markdown(String),
    Diagram(String),
}

/// shortcut: finds only fences that start a line (up to 3 spaces in), not those nested in a list or quote.
fn split_diagrams(text: &str) -> Vec<Segment> {
    let mut segments = Vec::new();
    let (mut markdown, mut diagram) = (String::new(), None::<String>);
    let mut open: Option<(char, usize)> = None;
    for line in text.split_inclusive('\n') {
        let fence = fence_of(line);
        match (&mut diagram, open, fence) {
            (Some(source), Some((mark, size)), Some((found, count, rest)))
                if found == mark && count >= size && rest.is_empty() =>
            {
                segments.push(Segment::Diagram(std::mem::take(source)));
                diagram = None;
                open = None;
            }
            (Some(source), _, _) => source.push_str(line),
            (None, None, Some((mark, count, rest))) => {
                open = Some((mark, count));
                if rest == "mermaid" {
                    if !markdown.is_empty() {
                        segments.push(Segment::Markdown(std::mem::take(&mut markdown)));
                    }
                    diagram = Some(String::new());
                } else {
                    markdown.push_str(line);
                }
            }
            (None, Some((mark, size)), Some((found, count, rest))) => {
                if found == mark && count >= size && rest.is_empty() {
                    open = None;
                }
                markdown.push_str(line);
            }
            (None, _, None) => markdown.push_str(line),
        }
    }
    if let Some(source) = diagram {
        segments.push(Segment::Diagram(source));
    }
    if !markdown.is_empty() {
        segments.push(Segment::Markdown(markdown));
    }
    segments
}

/// The fence character, its length and the rest of the line, when `line` is a code fence.
fn fence_of(line: &str) -> Option<(char, usize, &str)> {
    let line = line.trim_end_matches(['\n', '\r']);
    let indent = line.len() - line.trim_start_matches(' ').len();
    let line = line.trim_start_matches(' ');
    let mark = line
        .chars()
        .next()
        .filter(|mark| matches!(mark, '`' | '~'))?;
    let count = line.chars().take_while(|c| *c == mark).count();
    (indent <= 3 && count >= 3).then(|| (mark, count, line[count..].trim()))
}

fn rewrite_images(html: &str, images: &dyn Fn(&str) -> Option<String>) -> String {
    IMG_TAG
        .replace_all(html, |tag: &regex::Captures| {
            let (mut src, mut alt) = (String::new(), String::new());
            for attribute in ATTRIBUTE.captures_iter(&tag[0]) {
                let value = chatsvc::graph_events::unescape(
                    attribute
                        .get(2)
                        .or(attribute.get(3))
                        .or(attribute.get(4))
                        .map_or("", |m| m.as_str()),
                );
                if attribute[1].eq_ignore_ascii_case("src") {
                    src = value;
                } else {
                    alt = value;
                }
            }
            // No source would resolve to the file itself, so it stays alt text.
            match (!src.trim().is_empty()).then(|| images(&src)).flatten() {
                Some(url) => format!(
                    r#"<img src="{}" alt="{}">"#,
                    escape_html(&url),
                    escape_html(&alt)
                ),
                None => escape_html(&alt),
            }
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keep(src: &str) -> Option<String> {
        Some(src.to_owned())
    }

    fn spans(markdown: &str) -> Vec<Span> {
        match markdown_preview(markdown, &keep).remove(0) {
            PreviewPart::Spans(spans) => spans,
            other => panic!("not spans: {other:?}"),
        }
    }

    #[test]
    fn a_picture_without_a_source_is_not_looked_up() {
        for text in ["![alt text]()\n", "<img alt=\"alt text\">\n"] {
            let parts = markdown_preview(text, &|_| panic!("asked for a picture"));
            assert!(format!("{parts:?}").contains("alt text"), "{text}");
        }
    }

    #[test]
    fn headings_and_nested_lists() {
        let spans = spans("# Title\n\n- a\n  - b\n- c\n");
        assert!(matches!(spans[0], Span::Heading { level: 1, .. }));
        let Some(Span::List { items, .. }) = spans.last() else {
            panic!("no list: {spans:?}");
        };
        assert_eq!(items.len(), 2);
        assert!(matches!(items[0].last(), Some(Span::List { .. })));
    }

    #[test]
    fn task_boxes_tables_and_code_language() {
        let spans = spans(
            "- [x] done\n- [ ] todo\n\n| a | b |\n|:-:|--:|\n| 1 | 2 |\n\n```rust\nfn main() {}\n```\n",
        );
        assert!(format!("{spans:?}").contains("\u{2611} done"));
        assert!(format!("{spans:?}").contains("\u{2610} todo"));
        assert!(spans.iter().any(|span| matches!(
            span,
            Span::Table { aligns, .. } if aligns == &[crate::Align::Center, crate::Align::Right]
        )));
        assert!(spans.iter().any(|span| matches!(
            span,
            Span::CodeBlock { language: Some(language), .. } if language == "rust"
        )));
    }

    #[test]
    fn raw_html_text_stays_and_scripts_go() {
        let spans = spans(
            "<details>\n<summary>More</summary>\n\nhidden words\n\n</details>\n\n<script>alert(1)</script>\n",
        );
        let shown = format!("{spans:?}");
        assert!(shown.contains("More") && shown.contains("hidden words"));
        assert!(!shown.contains("alert"), "{shown}");
    }

    #[test]
    fn mermaid_fences_are_set_aside() {
        let parts = markdown_preview(
            "before\n\n```mermaid\nflowchart LR\n  A-->B\n```\n\n````md\n```mermaid\nnot a diagram\n```\n````\n",
            &keep,
        );
        assert_eq!(parts.len(), 3);
        assert_eq!(
            parts[1],
            PreviewPart::Mermaid("flowchart LR\n  A-->B\n".to_owned())
        );
    }

    #[test]
    fn a_failed_image_becomes_its_alt_text() {
        let spans = match markdown_preview("![a \"cat\"](x.png)", &|_| None).remove(0) {
            PreviewPart::Spans(spans) => spans,
            other => panic!("not spans: {other:?}"),
        };
        assert_eq!(spans, vec![Span::Text("a \"cat\"".to_owned())]);
    }

    #[test]
    fn relative_pictures_resolve_against_the_file() {
        let file =
            "https://contoso.sharepoint.com/sites/team/Shared%20Documents/docs/readme.md?web=1";
        let thumbnail = |src: &str| preview_image_url(file, src).expect("sharepoint picture");
        let expected = sharepoint_thumbnail_url(
            "https://contoso.sharepoint.com/sites/team/Shared%20Documents/docs/img/a.png",
        );
        assert_eq!(Some(thumbnail("img/a.png")), expected);
        assert_eq!(Some(thumbnail("./img/a.png")), expected);
        assert_ne!(thumbnail("../img/a.png"), thumbnail("img/a.png"));
        assert_eq!(preview_image_url(file, "https://evil.example/a.png"), None);
        // Teams blocks every remote picture, Giphy and its own CDN included.
        assert_eq!(
            preview_image_url(file, "https://media0.giphy.com/a.gif"),
            None
        );
        assert_eq!(
            preview_image_url(file, "https://statics.teams.cdn.office.net/a.png"),
            None
        );
        assert_eq!(preview_image_url(file, "data:image/png;base64,AAAA"), None);
    }

    #[test]
    fn single_quoted_img_attributes_are_read() {
        let parts = markdown_preview("<img src='x.png' alt='a'>", &|src| Some(format!("h/{src}")));
        assert_eq!(
            parts,
            vec![PreviewPart::Spans(vec![Span::Image {
                hosted_content_url: "h/x.png".to_owned()
            }])]
        );
    }

    #[test]
    fn img_tags_in_any_case_and_with_unquoted_values_are_read() {
        // Markdown does not pass `<img/src=...>` through as a tag, but the HTML parser after it reads one.
        for (html, alt) in [
            ("<IMG SRC=\"x.png\">", ""),
            ("<img/src=x.png>", ""),
            ("<img src=x.png alt=a>", "a"),
        ] {
            assert_eq!(
                rewrite_images(html, &|src| Some(format!("h/{src}"))),
                format!(r#"<img src="h/x.png" alt="{alt}">"#),
                "{html}"
            );
        }
    }

    #[test]
    fn data_attributes_are_not_taken_for_src_or_alt() {
        assert_eq!(
            rewrite_images(
                r#"<img data-src="no.png" src="x.png" data-alt="no" alt="a">"#,
                &|src| Some(format!("h/{src}"))
            ),
            r#"<img src="h/x.png" alt="a">"#
        );
    }

    #[test]
    fn an_image_tag_is_checked_like_img() {
        // The HTML parser reads `<image>` as `<img>`.
        let parts = markdown_preview(r#"<image src="https://t/x.png" alt="a">"#, &|_| None);
        assert!(!format!("{parts:?}").contains("Image"), "{parts:?}");
    }

    #[test]
    fn an_image_src_is_mapped() {
        let parts = markdown_preview("![a](x.png)", &|src| Some(format!("https://h/{src}")));
        assert_eq!(
            parts,
            vec![PreviewPart::Spans(vec![Span::Image {
                hosted_content_url: "https://h/x.png".to_owned()
            }])]
        );
    }
}
