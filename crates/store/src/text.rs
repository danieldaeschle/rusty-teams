use ego_tree::iter::Edge;
use scraper::{Html, Node};

/// Tags that only format: a word goes on across them.
const INLINE_TAGS: [&str; 19] = [
    "a", "abbr", "at", "b", "bdi", "bdo", "code", "del", "em", "font", "i", "ins", "mark", "s",
    "span", "strong", "sub", "sup", "u",
];

pub fn plain_text(html: &str) -> String {
    let document = Html::parse_fragment(html);
    let mut text = String::new();
    for edge in document.root_element().traverse() {
        let (Edge::Open(node) | Edge::Close(node)) = edge;
        match node.value() {
            Node::Text(part) if matches!(edge, Edge::Open(_)) => text.push_str(part),
            Node::Element(element) if !INLINE_TAGS.contains(&element.name()) => text.push(' '),
            _ => {}
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether the text of a message has formatting that may sit inside a word.
pub(crate) const HAS_INLINE_TAGS: &str = "(body_html LIKE '%<strong%' OR body_html LIKE '%<b>%' \
     OR body_html LIKE '%<em%' OR body_html LIKE '%<i>%' OR body_html LIKE '%<u>%' \
     OR body_html LIKE '%<s>%' OR body_html LIKE '%<a %' OR body_html LIKE '%<code%' \
     OR body_html LIKE '%<font%' OR body_html LIKE '%<span%')";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_tags_and_collapses_whitespace() {
        assert_eq!(
            plain_text("<p>Hello <b>big</b></p>\n<p>world &amp; co</p>"),
            "Hello big world & co"
        );
        assert_eq!(
            plain_text("<p>un<b>glaub</b>lich <a href=\"x\">list</a>.</p><p>a<br>b</p>"),
            "unglaublich list. a b"
        );
        assert_eq!(
            plain_text(
                "<ul><li>one</li><li>two</li></ul><table><tr><td>x</td><td>y</td></tr></table>"
            ),
            "one two x y"
        );
    }
}
