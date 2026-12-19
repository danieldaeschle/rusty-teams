//! Saving a whole chat to disk: one HTML and one Markdown document, with the images and the
//! shared files of the chat next to them. Pure rendering and planning; the downloads and the
//! writing live in the app state.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use scraper::{ElementRef, Html, Node};

use crate::markdown::escape_html;
use crate::spans::Span;
use crate::stored::{ImageRef, attachments, images, message_quote, message_spans, quote_html};
use store::MessageRecord;

/// A file attachment of the chat, found while planning the export. `id` is the `<attachment id>`
/// marker in the body when the body carries one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportFile {
    pub id: Option<String>,
    pub name: String,
    pub url: String,
}

/// The images and files of the records, in order of first appearance and deduplicated by url.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportPlan {
    pub images: Vec<ImageRef>,
    pub files: Vec<ExportFile>,
}

impl ExportPlan {
    pub fn collect(records: &[MessageRecord]) -> Self {
        let mut plan = ExportPlan::default();
        for record in records {
            for image in images(record) {
                if !plan.images.iter().any(|seen| seen.key() == image.key()) {
                    plan.images.push(image);
                }
            }
            for attachment in attachments(record) {
                if !attachment.is_file() {
                    continue;
                }
                let (Some(url), Some(name)) = (attachment.url.clone(), attachment.name.clone())
                else {
                    continue;
                };
                if plan.files.iter().any(|seen| seen.url == url) {
                    continue;
                }
                plan.files.push(ExportFile {
                    id: attachment.id,
                    name,
                    url,
                });
            }
        }
        plan
    }
}

/// One exported message, ready for the documents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedMessage {
    pub author: String,
    pub created_at: DateTime<Utc>,
    pub edited: bool,
    pub html: String,
    pub markdown: String,
}

/// The HTML body of `record` with the images pointed at `images` (image url to relative path) and
/// the file markers replaced by links into `files` (attachment id and url to relative path).
/// A url that is not in the maps keeps its original form, so an export of a message whose picture
/// could not be downloaded still shows the remote one. `video_label` names the link a video clip
/// becomes, in the UI language.
pub fn message_html(
    record: &MessageRecord,
    images: &HashMap<String, String>,
    files: &HashMap<String, String>,
    video_label: &str,
) -> String {
    if record.deleted {
        return String::new();
    }
    let mut seen_files = Vec::new();
    let fragment = Html::parse_fragment(&record.body_html);
    let mut html = String::new();
    for node in fragment.root_element().children() {
        match ElementRef::wrap(node) {
            Some(element) => render_element(
                element,
                images,
                files,
                video_label,
                &mut seen_files,
                &mut html,
            ),
            None => match node.value() {
                Node::Text(text) => {
                    let text: &str = text;
                    html.push_str(&escape_html(text));
                }
                _ => {}
            },
        }
    }
    let quote = message_quote(record);
    let mut prefix = String::new();
    if let Some(quote) = &quote {
        let id = quote.message_id.clone();
        if !record.body_html.contains(&id) {
            prefix.push_str(&quote_html(quote));
        }
    }
    let mut suffix = String::new();
    for file in attachments(record) {
        let Some(url) = file.url.as_deref().filter(|_| file.is_file()) else {
            continue;
        };
        let marker = files
            .get(url)
            .cloned()
            .or_else(|| file.id.as_deref().and_then(|id| files.get(id)).cloned());
        let Some(path) = marker else {
            continue;
        };
        if seen_files.contains(&path) {
            continue;
        }
        let name = file.name.clone().unwrap_or_default();
        suffix.push_str(&format!(
            r#"<p><a href="{}">{}</a></p>"#,
            escape_html(&path),
            escape_html(&name)
        ));
    }
    format!("{prefix}{html}{suffix}")
}

#[allow(clippy::too_many_arguments)]
fn render_element(
    element: ElementRef<'_>,
    images: &HashMap<String, String>,
    files: &HashMap<String, String>,
    video_label: &str,
    seen_files: &mut Vec<String>,
    out: &mut String,
) {
    let value = element.value();
    let is_emoji = value.attr("itemtype").is_some_and(|itemtype| {
        itemtype.contains("schema.skype.com/Emoji") || itemtype.contains("CustomEmoji")
    });
    match value.name() {
        "at" => {
            out.push('@');
            out.push_str(&element.text().collect::<String>());
        }
        "attachment" => {
            if let Some(path) = file_link(element.attr("id"), files) {
                seen_files.push(path.clone());
                out.push_str(&format!(
                    r#"<a href="{}">{}</a>"#,
                    escape_html(&path),
                    escape_html(&file_label(&path))
                ));
            }
        }
        "img" if !is_emoji => {
            let src = value.attr("src").unwrap_or_default();
            match images.get(src) {
                Some(path) => {
                    let alt = value.attr("alt").unwrap_or("image");
                    out.push_str(&format!(
                        r#"<img src="{}" alt="{}" style="max-width:100%;">"#,
                        escape_html(path),
                        escape_html(alt)
                    ));
                }
                None => render_default(element, images, files, video_label, seen_files, out),
            }
        }
        "video" if !is_emoji => {
            let src = value.attr("src").unwrap_or_default();
            if src.is_empty() {
                return;
            }
            out.push_str(&format!(
                r#"<p><a href="{}">{}</a></p>"#,
                escape_html(src),
                escape_html(video_label)
            ));
        }
        _ => render_default(element, images, files, video_label, seen_files, out),
    }
}

fn file_link(id: Option<&str>, files: &HashMap<String, String>) -> Option<String> {
    id.and_then(|id| files.get(id)).cloned()
}

fn file_label(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned()
}

fn render_default(
    element: ElementRef<'_>,
    images: &HashMap<String, String>,
    files: &HashMap<String, String>,
    video_label: &str,
    seen_files: &mut Vec<String>,
    out: &mut String,
) {
    let value = element.value();
    const VOID: [&str; 8] = ["br", "hr", "img", "input", "meta", "link", "source", "wbr"];
    let mut attrs = String::new();
    for (name, value) in value.attrs() {
        if name.to_ascii_lowercase().starts_with("on") {
            continue;
        }
        attrs.push_str(&format!(" {}=\"{}\"", name, escape_html(value)));
    }
    if VOID.contains(&value.name()) {
        out.push_str(&format!("<{}{}>", value.name(), attrs));
        return;
    }
    out.push_str(&format!("<{}{}>", value.name(), attrs));
    render_children(element, images, files, video_label, seen_files, out);
    out.push_str(&format!("</{}>", value.name()));
}

fn render_children(
    element: ElementRef<'_>,
    images: &HashMap<String, String>,
    files: &HashMap<String, String>,
    video_label: &str,
    seen_files: &mut Vec<String>,
    out: &mut String,
) {
    for node in element.children() {
        match ElementRef::wrap(node) {
            Some(child) => render_element(child, images, files, video_label, seen_files, out),
            None => match node.value() {
                Node::Text(text) => {
                    let text: &str = text;
                    out.push_str(&escape_html(text));
                }
                _ => {}
            },
        }
    }
}

/// The Markdown of one message: the formatted body, then the shared files as links.
pub fn message_markdown(
    record: &MessageRecord,
    images: &HashMap<String, String>,
    files: &HashMap<String, String>,
) -> String {
    if record.deleted {
        return String::new();
    }
    let mut markdown = spans_to_markdown(&message_spans(record), images);
    for file in attachments(record) {
        let Some(url) = file.url.as_deref().filter(|_| file.is_file()) else {
            continue;
        };
        let Some(path) = files
            .get(url)
            .cloned()
            .or_else(|| file.id.as_deref().and_then(|id| files.get(id)).cloned())
        else {
            continue;
        };
        if markdown.lines().any(|line| line.contains(path.as_str())) {
            continue;
        }
        let name = file.name.clone().unwrap_or_default();
        push_block(&mut markdown);
        markdown.push_str(&format!("[{name}]({path})"));
    }
    markdown
}

/// Spans to Markdown, covering the whole [`Span`] enum. Colors, sizes and the like lose their
/// styling but keep their text; images become links into `images` by url.
pub fn spans_to_markdown(spans: &[Span], images: &HashMap<String, String>) -> String {
    let mut out = String::new();
    for span in spans {
        render_span_markdown(span, images, &mut out);
    }
    out.trim().to_owned()
}

fn render_span_markdown(span: &Span, images: &HashMap<String, String>, out: &mut String) {
    match span {
        Span::Text(text) => out.push_str(text),
        Span::Bold(children) => wrap_inline(out, "**", children, images),
        Span::Italic(children) => wrap_inline(out, "*", children, images),
        Span::Strike(children) => wrap_inline(out, "~~", children, images),
        Span::Underline(children) | Span::Superscript(children) | Span::Subscript(children) => {
            render_spans(children, images, out)
        }
        Span::Sized(_, children) | Span::Indent { children, .. } => {
            render_spans(children, images, out)
        }
        Span::Colored { children, .. } => render_spans(children, images, out),
        Span::Code(code) => {
            out.push('`');
            out.push_str(code);
            out.push('`');
        }
        Span::CodeBlock { language, code } => {
            push_block(out);
            out.push_str(&format!(
                "```{}\n{}\n```",
                language.as_deref().unwrap_or(""),
                code
            ));
            push_block(out);
        }
        Span::Link { url, children } => {
            let mut text = String::new();
            render_spans(children, images, &mut text);
            let text = if text.trim().is_empty() { url } else { &text };
            out.push_str(&format!("[{text}]({url})"));
        }
        Span::Mention { name, .. } => {
            out.push('@');
            out.push_str(name);
        }
        Span::Heading { level, children } => {
            let mut text = String::new();
            render_spans(children, images, &mut text);
            push_block(out);
            out.push_str(&format!(
                "{} {}\n",
                "#".repeat((*level).clamp(1, 6) as usize),
                text.trim()
            ));
        }
        Span::LineBreak => out.push('\n'),
        Span::Rule => {
            push_block(out);
            out.push_str("---\n");
        }
        Span::List {
            ordered,
            start,
            items,
        } => {
            push_block(out);
            for (offset, item) in items.iter().enumerate() {
                let mut text = String::new();
                render_spans(item, images, &mut text);
                let marker = if *ordered {
                    format!("{}. ", *start as usize + offset)
                } else {
                    "- ".to_owned()
                };
                out.push_str(&marker);
                out.push_str(text.trim_start());
                out.push('\n');
            }
        }
        Span::Table {
            header_rows, rows, ..
        } => {
            push_block(out);
            for (index, row) in rows.iter().enumerate() {
                out.push('|');
                for cell in row {
                    let mut text = String::new();
                    render_spans(cell, images, &mut text);
                    out.push(' ');
                    out.push_str(text.trim().replace('|', "\\|").as_str());
                    out.push_str(" |");
                }
                out.push('\n');
                if index + 1 == (*header_rows).max(1) {
                    out.push('|');
                    for _ in row {
                        out.push_str(" --- |");
                    }
                    out.push('\n');
                }
            }
        }
        Span::Image { hosted_content_url } => {
            let path = images
                .get(hosted_content_url)
                .map(String::as_str)
                .unwrap_or(hosted_content_url);
            out.push_str(&format!("![image]({path})"));
        }
        Span::CustomEmoji { name, .. } => {
            out.push(':');
            out.push_str(name);
            out.push(':');
        }
        Span::Quote { children, .. } | Span::BlockQuote(children) => {
            push_block(out);
            let mut text = String::new();
            render_spans(children, images, &mut text);
            for line in text.trim().lines() {
                out.push_str("> ");
                out.push_str(line);
                out.push('\n');
            }
        }
    }
}

fn render_spans(spans: &[Span], images: &HashMap<String, String>, out: &mut String) {
    for span in spans {
        render_span_markdown(span, images, out);
    }
}

fn wrap_inline(out: &mut String, mark: &str, children: &[Span], images: &HashMap<String, String>) {
    let mut text = String::new();
    render_spans(children, images, &mut text);
    out.push_str(mark);
    out.push_str(text.trim());
    out.push_str(mark);
}

/// A blank line around a block, so Markdown renders it as one.
fn push_block(out: &mut String) {
    let trimmed = out.trim_end_matches('\n').to_owned();
    out.clear();
    out.push_str(&trimmed);
    out.push_str("\n\n");
}

/// The full HTML document of the chat.
pub fn html_document(title: &str, messages: &[ExportedMessage], removed: &str) -> String {
    let mut html = format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <title>{}</title>\n<style>\n\
         body {{ font-family: 'Segoe UI', system-ui, sans-serif; margin: 24px; color: #242424; }}\n\
         h1 {{ font-size: 20px; }}\n\
         section {{ margin: 18px 0; }}\n\
         header {{ font-size: 12px; color: #666; margin-bottom: 4px; }}\n\
         header strong {{ color: #242424; font-size: 13px; }}\n\
         .body img {{ max-width: 100%; }}\n\
         .body blockquote {{ border-left: 3px solid #ccc; margin: 4px 0; padding: 2px 10px; color: #555; }}\n\
         .body pre {{ background: #f0f0f0; padding: 8px; overflow-x: auto; }}\n\
         .body code {{ background: #f0f0f0; }}\n\
         .body table {{ border-collapse: collapse; }}\n\
         .body td, .body th {{ border: 1px solid #ccc; padding: 4px 8px; }}\n\
         .removed {{ color: #999; font-style: italic; }}\n\
         </style>\n</head>\n<body>\n<h1>{}</h1>\n",
        escape_html(title),
        escape_html(title)
    );
    for message in messages {
        let body = if message.html.is_empty() {
            format!(r#"<p class="removed">{}</p>"#, escape_html(removed))
        } else {
            message.html.clone()
        };
        html.push_str(&format!(
            "<section>\n<header><strong>{}</strong> <time datetime=\"{}\">{}</time>{}</header>\n\
             <div class=\"body\">{}</div>\n</section>\n",
            escape_html(&message.author),
            message.created_at.to_rfc3339(),
            message.created_at.format("%d/%m/%Y %H:%M"),
            if message.edited { " (edited)" } else { "" },
            body
        ));
    }
    html.push_str("</body>\n</html>\n");
    html
}

/// The full Markdown document of the chat.
pub fn markdown_document(title: &str, messages: &[ExportedMessage], removed: &str) -> String {
    let mut markdown = format!("# {title}\n");
    for message in messages {
        markdown.push_str(&format!(
            "\n**{}** · {}{}\n\n",
            message.author,
            message.created_at.format("%d/%m/%Y %H:%M"),
            if message.edited { " (edited)" } else { "" }
        ));
        markdown.push_str(if message.markdown.is_empty() {
            removed
        } else {
            &message.markdown
        });
        markdown.push_str("\n\n---\n");
    }
    markdown
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn record(body_html: &str, attachments_json: &str) -> MessageRecord {
        MessageRecord {
            conversation_id: "c".to_owned(),
            message_id: "m".to_owned(),
            reply_to_id: None,
            sender_id: Some("u".to_owned()),
            sender_name: Some("Ada".to_owned()),
            created_at: Utc.with_ymd_and_hms(2026, 12, 19, 10, 30, 0).unwrap(),
            edited_at: None,
            deleted: false,
            body_html: body_html.to_owned(),
            attachments_json: attachments_json.to_owned(),
            reactions_json: "[]".to_owned(),
            mentions_json: "[]".to_owned(),
            sender_application_id: None,
            links_json: "[]".to_owned(),
            subject: None,
            call_event_json: None,
            importance: Default::default(),
        }
    }

    fn map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn the_plan_collects_images_and_files_once_each() {
        let first = record(
            r#"<p>a</p><img src="https://x/1.png">"#,
            r#"[{"content_type":"reference","name":"plan.pdf","url":"https://x/plan.pdf","id":"F1"}]"#,
        );
        let second = record(
            r#"<img src="https://x/1.png"><img src="https://x/2.png">"#,
            r#"[{"content_type":"reference","name":"plan.pdf","url":"https://x/plan.pdf"},{"content_type":"reference","name":"data.csv","url":"https://x/data.csv"}]"#,
        );
        let plan = ExportPlan::collect(&[first, second]);
        assert_eq!(plan.images.len(), 2);
        assert_eq!(plan.files.len(), 2);
        assert_eq!(plan.files[0].id.as_deref(), Some("F1"));
    }

    #[test]
    fn the_html_renames_images_links_files_and_mentions() {
        let stored = record(
            r#"<p>hi <at id="0">Ada</at></p><attachment id="F1"></attachment><p><img src="https://x/1.png" alt="one"></p>"#,
            r#"[{"content_type":"reference","name":"plan.pdf","url":"https://x/plan.pdf","id":"F1"}]"#,
        );
        let images = map(&[("https://x/1.png", "images/001.png")]);
        let files = map(&[
            ("F1", "attachments/plan.pdf"),
            ("https://x/plan.pdf", "attachments/plan.pdf"),
        ]);
        let html = message_html(&stored, &images, &files, "Video");
        assert!(html.contains("@Ada"), "{html}");
        assert!(html.contains(r#"src="images/001.png""#), "{html}");
        assert!(
            html.contains(r#"href="attachments/plan.pdf">plan.pdf"#),
            "{html}"
        );
        assert!(!html.contains("<at "), "{html}");
        assert!(!html.contains("<attachment"), "{html}");
    }

    #[test]
    fn an_emoji_image_keeps_its_source() {
        let stored = record(
            r#"<img itemtype="http://schema.skype.com/Emoji" src="https://x/e.png" alt="x">"#,
            "[]",
        );
        let html = message_html(&stored, &HashMap::new(), &HashMap::new(), "Video");
        assert!(html.contains(r#"src="https://x/e.png""#), "{html}");
    }

    #[test]
    fn a_video_becomes_a_link_to_its_source() {
        let stored = record(
            r#"<video src="https://eu-api.asm.skype.com/v1/objects/0-x/views/video"></video>"#,
            "[]",
        );
        let html = message_html(&stored, &HashMap::new(), &HashMap::new(), "Video");
        assert!(
            html.contains(r#"href="https://eu-api.asm.skype.com/v1/objects/0-x/views/video""#),
            "{html}"
        );
        assert!(!html.contains("<video"), "{html}");
    }

    #[test]
    fn a_deleted_message_exports_nothing() {
        let mut stored = record("<p>secret</p>", "[]");
        stored.deleted = true;
        assert_eq!(
            message_html(&stored, &HashMap::new(), &HashMap::new(), "Video"),
            ""
        );
        assert_eq!(
            message_markdown(&stored, &HashMap::new(), &HashMap::new()),
            ""
        );
    }

    #[test]
    fn the_markdown_keeps_formatting_lists_tables_and_code() {
        let stored = record(
            "<p><strong>bold</strong> and <em>it</em> <code>x=1</code></p>\
             <ul><li>one</li><li>two</li></ul>\
             <ol><li>first</li></ol>\
             <table><tr><td>a</td><td>b</td></tr><tr><td>c</td><td>d</td></tr></table>\
             <pre>let x = 1;</pre>",
            "[]",
        );
        let markdown = message_markdown(&stored, &HashMap::new(), &HashMap::new());
        assert!(markdown.contains("**bold**"), "{markdown}");
        assert!(markdown.contains("*it*"), "{markdown}");
        assert!(markdown.contains("`x=1`"), "{markdown}");
        assert!(markdown.contains("- one\n- two"), "{markdown}");
        assert!(markdown.contains("1. first"), "{markdown}");
        assert!(markdown.contains("| a | b |"), "{markdown}");
        assert!(markdown.contains("| --- | --- |"), "{markdown}");
        assert!(markdown.contains("```\nlet x = 1;\n```"), "{markdown}");
    }

    #[test]
    fn a_mention_becomes_an_at_name_and_a_link_keeps_its_url() {
        let stored = record(
            r#"<p><at id="0">Ada</at> <a href="https://x">link</a></p>"#,
            "[]",
        );
        let markdown = message_markdown(&stored, &HashMap::new(), &HashMap::new());
        assert!(markdown.contains("@Ada"), "{markdown}");
        assert!(markdown.contains("[link](https://x)"), "{markdown}");
    }

    #[test]
    fn the_documents_carry_author_time_and_the_removed_note() {
        let messages = vec![ExportedMessage {
            author: "Ada".to_owned(),
            created_at: Utc.with_ymd_and_hms(2026, 12, 19, 10, 30, 0).unwrap(),
            edited: false,
            html: String::new(),
            markdown: String::new(),
        }];
        let html = html_document("Team chat", &messages, "This message has been deleted.");
        assert!(html.contains("<title>Team chat</title>"), "{html}");
        assert!(html.contains("<strong>Ada</strong>"), "{html}");
        assert!(html.contains("2026-12-19T10:30:00+00:00"), "{html}");
        assert!(html.contains("This message has been deleted."), "{html}");
        let markdown = markdown_document("Team chat", &messages, "This message has been deleted.");
        assert!(markdown.starts_with("# Team chat\n"), "{markdown}");
        assert!(
            markdown.contains("**Ada** · 19/12/2026 10:30"),
            "{markdown}"
        );
        assert!(
            markdown.contains("This message has been deleted."),
            "{markdown}"
        );
    }

    #[test]
    fn a_quote_message_shows_its_quote_in_the_export() {
        let stored = record(
            "<p>answer</p>",
            r#"[{"content_type":"messageReference","name":null,"url":null,"text":null,"id":"Q1","quote":{"message_id":"Q1","preview":"old words","sender_name":"Bob"}}]"#,
        );
        let html = message_html(&stored, &HashMap::new(), &HashMap::new(), "Video");
        assert!(html.contains("old words"), "{html}");
        assert!(html.contains("Bob"), "{html}");
    }
}
