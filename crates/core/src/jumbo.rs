use scraper::{ElementRef, Html, Node};
use unicode_segmentation::UnicodeSegmentation;

pub const MAX_JUMBO_EMOJI: usize = 3;

const EMOJI_ITEMTYPE: &str = "schema.skype.com/Emoji";
const SKIN_TONES: std::ops::RangeInclusive<char> = '\u{1f3fb}'..='\u{1f3ff}';
const BLOCKING_ELEMENTS: [&str; 4] = ["table", "attachment", "blockquote", "pre"];
/// Deeper markup is not an emoji-only message; the cap keeps the recursion off the stack limit.
const MAX_DEPTH: usize = 64;
const IGNORED_CHARACTERS: [char; 5] = ['\u{a0}', '\u{200b}', '\u{200c}', '\u{200d}', '\u{feff}'];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JumboEmoji {
    pub id: Option<String>,
    pub glyph: String,
}

#[derive(Default)]
struct Scan {
    emoticons: Vec<JumboEmoji>,
    text: String,
    break_pending: bool,
    break_before_content: bool,
    blocked: bool,
}

impl Scan {
    fn content_follows(&mut self) {
        if self.break_pending {
            self.break_before_content = true;
        }
    }
}

/// The Teams emoji-only rule: 1 to 3 emoticons and nothing else, or 1 to 3 unicode emoji
/// without whitespace between them. Such a message shows big and without a bubble.
pub fn jumbo_emoji(html: &str) -> Option<Vec<JumboEmoji>> {
    if html.is_ascii()
        && !html.contains('&')
        && !html
            .as_bytes()
            .windows(5)
            .any(|window| window.eq_ignore_ascii_case(b"emoji"))
    {
        return None;
    }
    let fragment = Html::parse_fragment(html);
    let mut scan = Scan::default();
    walk(fragment.root_element(), &mut scan, 0);
    if scan.blocked || scan.break_before_content {
        return None;
    }
    let found = match (scan.emoticons.is_empty(), scan.text.trim().is_empty()) {
        (false, true) => scan.emoticons,
        (true, false) => unicode_emoji(scan.text.trim())?,
        _ => return None,
    };
    (1..=MAX_JUMBO_EMOJI)
        .contains(&found.len())
        .then_some(found)
}

fn walk(element: ElementRef<'_>, scan: &mut Scan, depth: usize) {
    if depth > MAX_DEPTH {
        scan.blocked = true;
        return;
    }
    for child in element.children() {
        if scan.blocked {
            return;
        }
        match child.value() {
            Node::Text(text) => {
                let visible: String = text
                    .chars()
                    .filter(|character| !IGNORED_CHARACTERS.contains(character))
                    .collect();
                if !visible.trim().is_empty() {
                    scan.content_follows();
                    scan.text.push_str(text);
                }
            }
            Node::Element(_) => {
                if let Some(child_element) = ElementRef::wrap(child) {
                    visit_element(child_element, scan, depth + 1);
                }
            }
            _ => {}
        }
    }
}

fn visit_element(element: ElementRef<'_>, scan: &mut Scan, depth: usize) {
    let value = element.value();
    let is_emoji_image = value.name() == "img"
        && value.attr("itemtype").is_some_and(|itemtype| {
            itemtype.contains(EMOJI_ITEMTYPE)
                || (itemtype == crate::emoticon_tags::CUSTOM_ITEMTYPE
                    && value
                        .attr("itemid")
                        .and_then(chatsvc::custom_emoji)
                        .is_some())
        });
    match value.name() {
        "emoji" => {
            scan.content_follows();
            scan.emoticons.push(JumboEmoji {
                id: value.attr("id").map(str::to_owned),
                glyph: glyph(element),
            });
        }
        "img" if is_emoji_image => {
            scan.content_follows();
            scan.emoticons.push(JumboEmoji {
                id: value.attr("itemid").or(value.attr("id")).map(str::to_owned),
                glyph: glyph(element),
            });
        }
        // Graph customemoji uses a hosted image, not the itemid the jumbo row needs.
        "img" | "customemoji" => scan.blocked = true,
        "br" => scan.break_pending = true,
        name if BLOCKING_ELEMENTS.contains(&name) => scan.blocked = true,
        _ => walk(element, scan, depth),
    }
}

fn glyph(element: ElementRef<'_>) -> String {
    let raw = element
        .value()
        .attr("alt")
        .filter(|alt| !alt.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| element.text().collect());
    without_repeated_skin_tone(&raw)
}

/// Graph repeats the skin tone in emoticon alt text (`👍🏼🏼`, `🤷🏽‍♂️🏽`); the extra one renders as a colour square.
pub(crate) fn without_repeated_skin_tone(glyph: &str) -> String {
    let mut cleaned = String::with_capacity(glyph.len());
    let mut previous: Option<char> = None;
    let mut tone_seen = false;
    for character in glyph.chars() {
        let is_tone = SKIN_TONES.contains(&character);
        let stray = is_tone
            && previous.is_some_and(|previous| {
                SKIN_TONES.contains(&previous) || (tone_seen && !is_pictographic(previous))
            });
        if !stray {
            cleaned.push(character);
        }
        tone_seen |= is_tone;
        previous = Some(character);
    }
    cleaned
}

fn unicode_emoji(text: &str) -> Option<Vec<JumboEmoji>> {
    text.graphemes(true)
        .map(|grapheme| {
            is_emoji_grapheme(grapheme).then(|| JumboEmoji {
                id: None,
                glyph: grapheme.to_owned(),
            })
        })
        .collect()
}

pub(crate) fn is_emoji_grapheme(grapheme: &str) -> bool {
    let mut characters = grapheme.chars();
    characters.next().is_some_and(is_pictographic)
        && characters.all(|character| {
            is_pictographic(character)
                || matches!(
                    character,
                    '\u{1f3fb}'..='\u{1f3ff}' | '\u{200d}' | '\u{fe0f}' | '\u{20e3}'
                )
        })
}

fn is_pictographic(character: char) -> bool {
    matches!(
        character,
        '\u{a9}'
            | '\u{ae}'
            | '\u{203c}'
            | '\u{2049}'
            | '\u{2122}'
            | '\u{2139}'
            | '\u{2194}'..='\u{21aa}'
            | '\u{231a}'..='\u{23ff}'
            | '\u{24c2}'
            | '\u{25aa}'..='\u{27bf}'
            | '\u{2934}'..='\u{2935}'
            | '\u{2b05}'..='\u{2b55}'
            | '\u{3030}'
            | '\u{303d}'
            | '\u{3297}'
            | '\u{3299}'
            | '\u{1f000}'..='\u{1f0ff}'
            | '\u{1f10d}'..='\u{1f1ad}'
            | '\u{1f201}'..='\u{1f3fa}'
            | '\u{1f400}'..='\u{1faff}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deeply_nested_markup_is_not_jumbo_and_does_not_overflow() {
        let html = "<span>".repeat(20_000) + "😀";
        let nested = std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(move || jumbo_emoji(&html))
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(nested, None);
    }

    #[test]
    fn repeated_skin_tones_from_graph_are_dropped() {
        assert_eq!(without_repeated_skin_tone("👍🏼🏼"), "👍🏼");
        assert_eq!(without_repeated_skin_tone("🤷🏽\u{200d}♂️🏽"), "🤷🏽\u{200d}♂️");
        assert_eq!(
            without_repeated_skin_tone("🧑🏻\u{200d}🤝\u{200d}🧑🏿"),
            "🧑🏻\u{200d}🤝\u{200d}🧑🏿"
        );
        assert_eq!(
            jumbo_emoji(r#"<emoji id="yes" alt="👍🏼🏼"></emoji>"#),
            Some(vec![emoticon("yes", "👍🏼")])
        );
    }

    fn emoticon(id: &str, glyph: &str) -> JumboEmoji {
        JumboEmoji {
            id: Some(id.to_owned()),
            glyph: glyph.to_owned(),
        }
    }

    fn glyphs(found: Option<Vec<JumboEmoji>>) -> Option<Vec<String>> {
        found.map(|found| found.into_iter().map(|emoji| emoji.glyph).collect())
    }

    #[test]
    fn one_to_three_emoticons_with_whitespace_and_wrappers_are_jumbo() {
        let html = r#"<p><emoji id="smile" alt="🙂" title="Smile"></emoji>&nbsp;<img itemtype="http://schema.skype.com/Emoji" itemid="heart" alt="❤️" src="https://x/e.png"></p>"#;
        assert_eq!(
            jumbo_emoji(html),
            Some(vec![emoticon("smile", "🙂"), emoticon("heart", "❤️")])
        );
    }

    #[test]
    fn graph_custom_emoji_keep_the_whole_message_inline() {
        let custom = r#"<customemoji alt="cat" source="https://graph.microsoft.com/v1.0/chats/c/messages/m/hostedContents/aWQ9/$value"></customemoji>"#;
        assert_eq!(jumbo_emoji(&format!("🙂{custom}")), None);
        assert_eq!(
            jumbo_emoji(&format!("{custom}<emoji alt=\"🙂\"></emoji>")),
            None
        );
    }

    #[test]
    fn four_emoticons_text_quotes_tables_and_images_are_not_jumbo() {
        let four = r#"<emoji id="a" alt="🙂"></emoji>"#.repeat(4);
        assert_eq!(jumbo_emoji(&four), None);
        assert_eq!(
            jumbo_emoji(r#"hi <emoji id="smile" alt="🙂"></emoji>"#),
            None
        );
        assert_eq!(
            jumbo_emoji(r#"<attachment id="1"></attachment><emoji id="smile" alt="🙂"></emoji>"#),
            None
        );
        assert_eq!(
            jumbo_emoji(r#"<emoji id="smile" alt="🙂"></emoji><img src="https://x/photo.png">"#),
            None
        );
        assert_eq!(jumbo_emoji("<p></p>"), None);
    }

    #[test]
    fn a_break_before_the_next_emoji_ends_jumbo_but_a_trailing_break_does_not() {
        assert_eq!(
            jumbo_emoji(r#"<emoji id="a" alt="🙂"></emoji><br><emoji id="b" alt="🙂"></emoji>"#),
            None
        );
        assert_eq!(
            jumbo_emoji(r#"<emoji id="a" alt="🙂"></emoji><br>"#),
            Some(vec![emoticon("a", "🙂")])
        );
    }

    #[test]
    fn unicode_only_needs_one_to_three_emoji_without_whitespace() {
        assert_eq!(
            glyphs(jumbo_emoji("<p>😀👍🏽❤️</p>")),
            Some(vec!["😀".into(), "👍🏽".into(), "❤️".into()])
        );
        assert_eq!(glyphs(jumbo_emoji("<p>👨‍👩‍👧</p>")), Some(vec!["👨‍👩‍👧".into()]));
        assert_eq!(jumbo_emoji("<p>😀 😀</p>"), None);
        assert_eq!(jumbo_emoji("<p>😀😀😀😀</p>"), None);
        assert_eq!(jumbo_emoji("<p>ok 😀</p>"), None);
        assert_eq!(jumbo_emoji("<p>12</p>"), None);
    }
}
