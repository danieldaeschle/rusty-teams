use std::ops::Range;

use gpui_kit::base::RichCopy;
use gpui_kit::{FontStyle, FontWeight, HighlightStyle};
use teams_core::escape_html;

use super::blocks::{CODE_PADDING, EMOJI_PLACEHOLDER};

/// Collects the selected ranges of one text for other programs, as Teams does: HTML with the
/// formatting, and plain text with the address of a link in place of its text.
pub(super) struct RichText<'a> {
    text: &'a str,
    styles: &'a [(Range<usize>, HighlightStyle)],
    links: &'a [(Range<usize>, String)],
    copy: RichCopy,
    last_link: Option<usize>,
}

impl<'a> RichText<'a> {
    pub(super) fn new(
        text: &'a str,
        styles: &'a [(Range<usize>, HighlightStyle)],
        links: &'a [(Range<usize>, String)],
    ) -> Self {
        RichText {
            text,
            styles,
            links,
            copy: RichCopy::default(),
            last_link: None,
        }
    }

    pub(super) fn push_line_break(&mut self) {
        self.copy.text.push('\n');
        self.copy.html.push_str("<br>");
    }

    pub(super) fn push(&mut self, range: Range<usize>) {
        let mut edges: Vec<usize> = self
            .styles
            .iter()
            .map(|(range, _)| range)
            .chain(self.links.iter().map(|(range, _)| range))
            .flat_map(|styled| [styled.start, styled.end])
            .filter(|edge| range.contains(edge))
            .chain([range.start, range.end])
            .collect();
        edges.sort_unstable();
        edges.dedup();
        for edge in edges.windows(2) {
            self.push_piece(edge[0]..edge[1]);
        }
    }

    fn push_piece(&mut self, piece: Range<usize>) {
        let shown = self.text[piece.clone()]
            .replace(CODE_PADDING, "")
            .replace(EMOJI_PLACEHOLDER, "");
        let covers = |styled: &Range<usize>| styled.start <= piece.start && piece.end <= styled.end;
        let link = self
            .links
            .iter()
            .position(|(range, url)| covers(range) && is_web_address(url));
        match link {
            Some(index) if self.last_link == Some(index) => {}
            Some(index) => self.copy.text.push_str(&self.links[index].1),
            None => self.copy.text.push_str(&shown),
        }
        self.last_link = link;

        let mut html = escape_html(&shown).replace('\n', "<br>");
        let mut style = HighlightStyle::default();
        for (_, highlight) in self.styles.iter().filter(|(range, _)| covers(range)) {
            style = style.highlight(*highlight);
        }
        let tags = [
            (style.strikethrough.is_some(), "s"),
            (style.underline.is_some() && link.is_none(), "u"),
            (style.font_style == Some(FontStyle::Italic), "i"),
            (
                style
                    .font_weight
                    .is_some_and(|weight| weight >= FontWeight::SEMIBOLD),
                "b",
            ),
        ];
        for (_, tag) in tags.into_iter().filter(|(set, _)| *set) {
            html = format!("<{tag}>{html}</{tag}>");
        }
        if let Some(index) = link {
            html = format!(
                "<a href=\"{}\">{html}</a>",
                escape_html(&self.links[index].1)
            );
        }
        self.copy.html.push_str(&html);
    }

    pub(super) fn finish(self) -> RichCopy {
        self.copy
    }
}

pub(super) fn is_web_address(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

#[cfg(test)]
mod tests {
    use gpui_kit::{FontWeight, HighlightStyle};

    use super::RichText;

    #[test]
    fn a_link_keeps_its_address_and_bold_stays_bold() {
        let text = "Join: the <team> meeting now";
        let bold = HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };
        let styles = [(0..5, bold), (10..16, bold)];
        let links = [(6..24, "https://example.org/?a=1&b=2".to_owned())];
        let mut rich = RichText::new(text, &styles, &links);
        rich.push(0..12);
        rich.push(12..text.len());
        let copy = rich.finish();
        assert_eq!(copy.text, "Join: https://example.org/?a=1&b=2 now");
        assert!(
            copy.html
                .starts_with("<b>Join:</b> <a href=\"https://example.org/?a=1&amp;b=2\">the </a>")
        );
        assert!(
            copy.html.contains("&lt;t") && copy.html.ends_with("</a> now"),
            "{}",
            copy.html
        );
    }
}
