//! The HTML flavour of the clipboard, so a copy from Azure DevOps, Outlook or a browser keeps
//! the links its plain text does not carry (issue #296).
//!
//! The composer inserts markdown and turns it into the draft, so the HTML is reduced to that:
//! `<a href="url">text</a>` becomes `[text](url)`, and every other tag only keeps its words and
//! line breaks. Nothing is converted when the HTML says different words than the plain text the
//! clipboard offers next to it, so a paste never silently changes what the user copied.

/// Markdown for the clipboard's HTML when it says the same words as `plain`, the text flavour
/// the clipboard offers beside it. `None` when the platform has no HTML flavour for this copy,
/// the HTML carries no link, or the two disagree.
pub fn markdown_for_clipboard(plain: &str) -> Option<String> {
    let html = read_html()?;
    markdown_if_same_words(&html, plain)
}

/// `None` unless the HTML has a link and reads as `plain` once its tags are gone.
pub fn markdown_if_same_words(html: &str, plain: &str) -> Option<String> {
    let converted = convert(html);
    if converted.links == 0 || !same_words(&converted.text, plain) {
        return None;
    }
    Some(converted.markdown)
}

#[cfg(windows)]
fn read_html() -> Option<String> {
    windows_html::read()
}

/// Linux and macOS hand the HTML MIME type to whoever asks for it, but the session browser and
/// this process share the clipboard through gpui, which reads text and images only. The fix is
/// Windows' `HTML Format` for now; the conversion below is platform independent.
#[cfg(not(windows))]
fn read_html() -> Option<String> {
    None
}

#[cfg(windows)]
mod windows_html {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
    };
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows::core::w;

    pub fn read() -> Option<String> {
        unsafe {
            OpenClipboard(None).ok()?;
            let found = read_open_clipboard();
            CloseClipboard().ok();
            found
        }
    }

    unsafe fn read_open_clipboard() -> Option<String> {
        let format = unsafe { RegisterClipboardFormatW(w!("HTML Format")) };
        if format == 0 {
            return None;
        }
        let handle = unsafe { GetClipboardData(format) }.ok()?;
        if handle.is_invalid() {
            return None;
        }
        let global = HGLOBAL(handle.0);
        let pointer = unsafe { GlobalLock(global) };
        if pointer.is_null() {
            return None;
        }
        let bytes = unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), GlobalSize(global)) };
        let raw = String::from_utf8_lossy(bytes);
        let fragment = super::fragment(&raw).to_owned();
        let _ = unsafe { GlobalUnlock(global) };
        Some(fragment)
    }
}

/// The HTML body of a `HTML Format` payload, whose header lists byte offsets into itself.
pub fn fragment(raw: &str) -> &str {
    let Some(start) = header_offset(raw, "StartFragment") else {
        return raw;
    };
    let end = header_offset(raw, "EndFragment").unwrap_or(raw.len());
    if start >= end || end > raw.len() || !raw.is_char_boundary(start) || !raw.is_char_boundary(end)
    {
        return raw;
    }
    &raw[start..end]
}

fn header_offset(raw: &str, key: &str) -> Option<usize> {
    let header_end = raw.find('<').unwrap_or(raw.len());
    raw[..header_end].lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case(key)
            .then(|| value.trim().parse().ok())?
    })
}

struct Converted {
    markdown: String,
    text: String,
    links: usize,
}

fn convert(html: &str) -> Converted {
    let mut converter = Converter::default();
    converter.walk(fragment(html));
    Converted {
        markdown: tidy(&converter.markdown),
        text: tidy(&converter.text),
        links: converter.links,
    }
}

#[derive(Default)]
struct Converter {
    markdown: String,
    text: String,
    links: usize,
}

impl Converter {
    fn push_text(&mut self, raw: &str) {
        if raw.is_empty() {
            return;
        }
        let decoded = decode_entities(raw);
        self.markdown.push_str(&decoded);
        self.text.push_str(&decoded);
    }

    fn line_break(&mut self) {
        line_break_in(&mut self.markdown);
        line_break_in(&mut self.text);
    }

    /// The list marker is markdown only: the plain text flavour of a bullet list usually reads
    /// the items without it, and `same_words` compares against that.
    fn bullet(&mut self) {
        self.line_break();
        self.markdown.push_str("- ");
    }

    /// Walks one fragment, writing the markdown and the words the same HTML reads as.
    fn walk(&mut self, html: &str) {
        let mut rest = html;
        loop {
            let Some(open) = rest.find('<') else {
                self.push_text(rest);
                return;
            };
            self.push_text(&rest[..open]);
            let after = &rest[open..];
            if let Some(comment) = after.strip_prefix("<!--") {
                let Some(end) = comment.find("-->") else {
                    return;
                };
                rest = &comment[end + 3..];
                continue;
            }
            let Some(close) = after.find('>') else {
                self.push_text(after);
                return;
            };
            let tag = after[1..close].trim();
            let after_tag = &after[close + 1..];
            let (closing, body) = match tag.strip_prefix('/') {
                Some(body) => (true, body.trim_start()),
                None => (false, tag),
            };
            let name_end = body
                .find(|character: char| character.is_whitespace() || character == '/')
                .unwrap_or(body.len());
            let name = body[..name_end].to_ascii_lowercase();
            let attrs = &body[name_end..];
            if name == "script" || name == "style" {
                let Some(end) = find_closing(after_tag, &name) else {
                    return;
                };
                let after_close = &after_tag[end..];
                let Some(gt) = after_close.find('>') else {
                    return;
                };
                rest = &after_close[gt + 1..];
                continue;
            }
            if closing {
                if is_block(&name) {
                    self.line_break();
                }
                rest = after_tag;
                continue;
            }
            match name.as_str() {
                "br" => self.line_break(),
                "li" => self.bullet(),
                "img" => {
                    if let Some(alt) = attribute(attrs, "alt") {
                        self.push_text(&alt);
                    }
                }
                "a" => {
                    let href = attribute(attrs, "href").filter(|href| !href.trim().is_empty());
                    if let Some(end) = find_closing(after_tag, "a") {
                        let mut child = Converter::default();
                        child.walk(&after_tag[..end]);
                        match href {
                            Some(href) => {
                                self.links += 1;
                                self.markdown.push('[');
                                self.markdown.push_str(child.markdown.trim());
                                self.markdown.push_str("](");
                                self.markdown.push_str(href.trim());
                                self.markdown.push(')');
                            }
                            None => self.markdown.push_str(&child.markdown),
                        }
                        self.text.push_str(&child.text);
                        let after_close = &after_tag[end..];
                        let Some(gt) = after_close.find('>') else {
                            return;
                        };
                        rest = &after_close[gt + 1..];
                        continue;
                    }
                }
                _ => {
                    if is_block(&name) {
                        self.line_break();
                    }
                }
            }
            rest = after_tag;
        }
    }
}

fn is_block(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "tr"
            | "td"
            | "th"
            | "table"
            | "ul"
            | "ol"
            | "li"
            | "blockquote"
            | "pre"
            | "hr"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
    )
}

fn line_break_in(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

/// The index of the `</name` that closes the element starting at `html[0]`.
fn find_closing(html: &str, name: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(found) = html[from..].find("</") {
        let index = from + found;
        let rest = html[index + 2..].trim_start();
        if rest.len() > name.len()
            && rest.is_char_boundary(name.len())
            && rest[..name.len()].eq_ignore_ascii_case(name)
        {
            let tail = &rest[name.len()..];
            if tail.starts_with('>') || tail.starts_with(char::is_whitespace) {
                return Some(index);
            }
        }
        from = index + 2;
    }
    None
}

fn attribute(attrs: &str, wanted: &str) -> Option<String> {
    let lower = attrs.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = lower[from..].find(wanted) {
        let index = from + found;
        from = index + wanted.len();
        if index > 0 && !attrs[..index].ends_with(char::is_whitespace) {
            continue;
        }
        let after = attrs[index + wanted.len()..].trim_start();
        let Some(value) = after.strip_prefix('=') else {
            continue;
        };
        let value = value.trim_start();
        let raw = match value.chars().next() {
            Some('"') => value[1..].split('"').next().unwrap_or_default(),
            Some('\'') => value[1..].split('\'').next().unwrap_or_default(),
            _ => value
                .split(|character: char| character.is_whitespace() || character == '>')
                .next()
                .unwrap_or_default(),
        };
        return Some(decode_entities(raw));
    }
    None
}

fn decode_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(index) = rest.find('&') {
        out.push_str(&rest[..index]);
        let tail = &rest[index..];
        let Some(end) = tail.find(';').filter(|end| *end <= 12) else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        match entity_char(&tail[1..end]) {
            Some(character) => {
                out.push(character);
                rest = &tail[end + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn entity_char(entity: &str) -> Option<char> {
    let named = match entity {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "ndash" => '–',
        "mdash" => '—',
        "hellip" => '…',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        _ => {
            let digits = entity.strip_prefix('#')?;
            let code = match digits.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => digits.parse().ok()?,
            };
            return char::from_u32(code);
        }
    };
    Some(named)
}

fn same_words(left: &str, right: &str) -> bool {
    normalize(left) == normalize(right)
}

fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One line break between blocks, no trailing blank lines, no trailing spaces.
fn tidy(text: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    for line in text.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            if lines.last().is_some_and(|last| last.trim().is_empty()) {
                continue;
            }
            lines.push("");
        } else {
            lines.push(line);
        }
    }
    while lines.first().is_some_and(|line| line.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const AZURE_LINK: &str = "https://dev.azure.com/org/project/_git/repo/pullrequest/2469";

    #[test]
    fn a_link_only_in_the_html_becomes_a_markdown_link() {
        let html = format!(
            "<a href=\"{AZURE_LINK}\" target=\"_blank\">Pull Request 2469</a><span>: Fix regex voor \
             release-branch suffix in faalmail</span>"
        );
        let plain = "Pull Request 2469: Fix regex voor release-branch suffix in faalmail";

        assert_eq!(
            markdown_if_same_words(&html, plain).as_deref(),
            Some(
                "[Pull Request 2469](https://dev.azure.com/org/project/_git/repo/pullrequest/2469): \
                 Fix regex voor release-branch suffix in faalmail"
            )
        );
    }

    #[test]
    fn an_html_paragraph_keeps_its_lines_and_links() {
        let html = "<html><body><p>See <a href=\"https://a.b\">the page</a><br>Then reply.</p>\
                    <div>Second line &amp; more</div></body></html>";
        let plain = "See the page\nThen reply.\nSecond line & more";

        assert_eq!(
            markdown_if_same_words(html, plain).as_deref(),
            Some("See [the page](https://a.b)\nThen reply.\nSecond line & more")
        );
    }

    #[test]
    fn html_without_a_link_stays_a_plain_paste() {
        assert_eq!(markdown_if_same_words("<b>hello</b>", "hello"), None);
    }

    #[test]
    fn html_that_reads_other_words_stays_a_plain_paste() {
        let html = format!("<a href=\"{AZURE_LINK}\">Pull Request 2469</a>: Fix regex");
        assert_eq!(
            markdown_if_same_words(&html, "something else entirely"),
            None
        );
    }

    #[test]
    fn entities_become_their_characters() {
        let html = "<a href=\"https://a.b?x=1&amp;y=2\">Tom &amp; Jerry</a> \
                    &#8212; </span>&#x41;&nbsp;end";
        let plain = "Tom & Jerry — A end";

        assert_eq!(
            markdown_if_same_words(html, plain).as_deref(),
            Some("[Tom & Jerry](https://a.b?x=1&y=2) — A end")
        );
    }

    #[test]
    fn a_list_keeps_its_items_on_their_own_lines() {
        let html = "<ul><li><a href=\"https://a.b\">one</a></li><li>two</li></ul>";
        let plain = "one\ntwo";

        assert_eq!(
            markdown_if_same_words(html, plain).as_deref(),
            Some("- [one](https://a.b)\n- two")
        );
    }

    #[test]
    fn alt_text_of_a_picture_counts_as_its_words() {
        let html = "<span><img src=\"cid:emoji\" alt=\"😀\"></span> <a href=\"https://a.b\">hi</a>";
        assert_eq!(
            markdown_if_same_words(html, "😀 hi").as_deref(),
            Some("😀 [hi](https://a.b)")
        );
    }

    #[test]
    fn a_cf_html_header_is_skipped() {
        let body = "<a href=\"https://a.b\">x</a>";
        let build = |start: usize, end: usize| {
            format!(
                "Version:0.9\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\n\
                 StartFragment:{start:010}\r\nEndFragment:{end:010}\r\n{body}"
            )
        };
        let start = build(0, 0).len() - body.len();
        let payload = build(start, start + body.len());

        assert_eq!(fragment(&payload), body);
    }

    #[test]
    fn html_without_a_header_is_its_own_fragment() {
        assert_eq!(fragment("<b>x</b>"), "<b>x</b>");
    }
}
