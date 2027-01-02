//! The links and mentions of a text as controls that a screen reader can reach and press.

use std::ops::Range;

use gpui_kit::*;
use teams_core::{CITATION_LINK_PREFIX, PROFILE_LINK_PREFIX};

use super::blocks::{Block, CODE_PADDING, IMAGE_PLACEHOLDER, Inline, inlines};
use super::hooks::{is_openable_link, open_link, open_profile_link};
use crate::key_stops::{key_stop, key_stops_wanted};
use crate::list_cursor::TabStop as _;

#[derive(Debug, Clone, PartialEq)]
pub struct SpokenLink {
    range: Range<usize>,
    url: String,
    words: String,
}

/// Whether a screen reader finds something to press in the texts.
pub fn has_links(blocks: &[Block]) -> bool {
    let mut inlines = inlines(blocks).into_iter();
    inlines.any(|inline| !spoken_links(inline).is_empty())
}

/// The addresses that the words of a text don't give away. A mouse finds them in the tooltip.
pub fn hidden_addresses(blocks: &[Block]) -> Vec<String> {
    let links = inlines(blocks).into_iter().flat_map(spoken_links);
    links
        .filter(|link| !opens_a_card(&link.url) && !shows_address(link))
        .map(|link| format!("{}: {}", link.words, link.url))
        .collect()
}

/// Words often leave out how an address starts.
fn shows_address(link: &SpokenLink) -> bool {
    let words = without_root_slash(&link.words);
    let url = without_root_slash(&link.url);
    let usual_start = match words.contains('@') {
        true => "mailto:",
        false => "https://",
    };
    words == url || url.strip_prefix(usual_start) == Some(words)
}

/// Only a whole site has the same address with and without its last slash.
fn without_root_slash(address: &str) -> &str {
    let site = address.split_once("://").map_or(address, |(_, site)| site);
    match site.strip_suffix('/') {
        Some(host) if !host.contains(['/', '?', '#']) => &address[..address.len() - 1],
        _ => address,
    }
}

/// The links that open something. One with a bold word or code in it comes in several segments.
pub(super) fn spoken_links(inline: &Inline) -> Vec<SpokenLink> {
    let mut links: Vec<SpokenLink> = Vec::new();
    for segment in &inline.segments {
        let Some(url) = segment.link.as_ref().filter(|url| opens_something(url)) else {
            continue;
        };
        let words = inline.words_of(segment);
        match links.last_mut() {
            Some(last) if last.url == *url && is_joined(inline, last, segment.range.start) => {
                last.range.end = segment.range.end;
                last.words.push_str(&words);
            }
            _ => links.push(SpokenLink {
                range: segment.range.clone(),
                url: url.clone(),
                words,
            }),
        }
    }
    links.retain(|link| !link.words.trim().is_empty());
    for link in &mut links {
        link.words = spoken_words(link);
    }
    links
}

fn is_joined(inline: &Inline, link: &SpokenLink, next: usize) -> bool {
    let between = &inline.text[link.range.end..next];
    between.replace(CODE_PADDING, "").is_empty()
}

/// A link around nothing but a picture says its address.
fn spoken_words(link: &SpokenLink) -> String {
    let words = link.words.replace(IMAGE_PLACEHOLDER, "");
    match words.trim() {
        "" => link.url.clone(),
        words => words.to_owned(),
    }
}

/// A mention opens the card of the person, and the number after a bot's sentence its source.
fn opens_a_card(url: &str) -> bool {
    url.starts_with(PROFILE_LINK_PREFIX) || url.starts_with(CITATION_LINK_PREFIX)
}

fn opens_something(url: &str) -> bool {
    opens_a_card(url) || is_openable_link(url)
}

/// The links of a text as elements over it, without a mark on the screen: a click still goes to
/// the text.
#[derive(Default)]
pub struct LinkControls(Vec<AnyElement>);

/// The links of a text that is being built.
#[derive(Default)]
pub(super) struct TextLinks {
    links: Vec<SpokenLink>,
    are_key_stops: bool,
}

impl TextLinks {
    pub(super) fn of(links: Vec<SpokenLink>) -> TextLinks {
        TextLinks {
            links,
            are_key_stops: key_stops_wanted(),
        }
    }
}

impl LinkControls {
    /// `parts_of` gives the places of a range of the text in the window, one for each line.
    pub(super) fn prepaint(
        links: &TextLinks,
        parts_of: impl Fn(&Range<usize>) -> Vec<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut App,
    ) -> LinkControls {
        if !window.is_a11y_active() && !links.are_key_stops {
            return LinkControls::default();
        }
        let controls = links.links.iter().filter_map(|link| {
            let area = widest(parts_of(&link.range))?;
            // The link can be below the fold of a long post. A card must open where something shows.
            let shown = window.content_mask().bounds;
            let anchor = area.center().clamp(&shown.origin, &shown.bottom_right());
            let control = link_control(link, anchor);
            let mut control = match links.are_key_stops {
                true => link_with_keys(control, link, anchor).into_any_element(),
                false => control.into_any_element(),
            };
            control.prepaint_as_root(area.origin, area.size.map(Into::into), window, cx);
            Some(control)
        });
        LinkControls(controls.collect())
    }

    pub(super) fn paint(&mut self, window: &mut Window, cx: &mut App) {
        for control in &mut self.0 {
            control.paint(window, cx);
        }
    }
}

/// One area around all lines of a link would cover the other links in them.
fn widest(parts: Vec<Bounds<Pixels>>) -> Option<Bounds<Pixels>> {
    let parts = parts.into_iter();
    parts.reduce(|widest, part| match part.size.width > widest.size.width {
        true => part,
        false => widest,
    })
}

fn link_control(link: &SpokenLink, anchor: Point<Pixels>) -> Stateful<Div> {
    let role = match opens_a_card(&link.url) {
        true => Role::Button,
        false => Role::Link,
    };
    let url = link.url.clone();
    div()
        .id(("spoken-link", link.range.start))
        .size_full()
        .role(role)
        .aria_label(link.words.clone())
        .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
            open(&url, anchor, cx)
        })
}

/// A click goes to the text below it, so that only the keys have to open the link here.
fn link_with_keys(
    control: Stateful<Div>,
    link: &SpokenLink,
    anchor: Point<Pixels>,
) -> Stateful<Div> {
    let url = link.url.clone();
    let control = match is_openable_link(&url) {
        true => control.menu_key_as_right_click(),
        false => control,
    };
    key_stop(control).on_key_down(move |event, _, cx| {
        let keys = &event.keystroke;
        let is_press = matches!(keys.key.as_str(), "enter" | "space") && !keys.modifiers.modified();
        if is_press && !event.is_held {
            cx.stop_propagation();
            open(&url, anchor, cx);
        }
    })
}

fn open(url: &str, anchor: Point<Pixels>, cx: &mut App) {
    if !open_profile_link(url, anchor, cx) {
        open_link(url, cx);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use gpui_kit::{
        AccessibleAction, App, Context, IntoElement, Modifiers, ParentElement as _, Pixels, Point,
        Render, Styled as _, TestAppContext, TextAlign, Window, div, px,
    };
    use teams_core::{PROFILE_LINK_PREFIX, Span};

    use super::{has_links, hidden_addresses, inlines, spoken_links};
    use crate::render::hooks::RenderHooks;
    use crate::render::{Block, layout_blocks, render_blocks};

    /// Texts below each other in a narrow column.
    struct Texts {
        texts: Vec<Vec<Block>>,
        align: TextAlign,
    }

    impl Render for Texts {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let texts = self.texts.iter().enumerate();
            let texts = texts
                .map(|(index, blocks)| render_blocks(blocks, &format!("text-{index}"), false, cx));
            div().w(px(160.)).text_align(self.align).children(texts)
        }
    }

    fn text(words: &str) -> Span {
        Span::Text(words.to_owned())
    }

    fn link(url: &str, children: Vec<Span>) -> Span {
        let url = url.to_owned();
        Span::Link { url, children }
    }

    fn mention(name: &str) -> Span {
        Span::Mention {
            name: name.to_owned(),
            id: Some(format!("{PROFILE_LINK_PREFIX}{name}")),
        }
    }

    fn words(spans: &[Span]) -> Vec<String> {
        let blocks = layout_blocks(spans);
        let links = inlines(&blocks).into_iter().flat_map(spoken_links);
        links.map(|link| link.words).collect()
    }

    #[test]
    fn a_link_has_one_name_however_its_words_are_styled() {
        let docs = "https://docs.test";
        let styled = vec![
            text("the "),
            Span::Code("foo".to_owned()),
            text(" "),
            Span::Bold(vec![text("docs")]),
        ];
        let neighbours = [
            link(docs, styled),
            link("https://wiki.test", vec![text("wiki")]),
            text(" or "),
            link(docs, vec![text("docs")]),
        ];
        assert_eq!(words(&neighbours), ["the foo docs", "wiki", "docs"]);
        let picture = Span::CustomEmoji {
            name: "parrot".to_owned(),
            url: "https://pictures.test/parrot".to_owned(),
            glyph: None,
        };
        let shipped = link(docs, vec![text("Ship "), picture]);
        assert_eq!(words(&[shipped]), ["Ship :parrot:"]);
        let blank = link(docs, vec![text(" ")]);
        assert_eq!(words(&[text("a"), blank, text("b")]), [""; 0]);
    }

    #[test]
    fn only_a_link_that_opens_something_is_a_control() {
        let has = |url| has_links(&layout_blocks(&[link(url, vec![text("a file")])]));
        assert!(has("https://docs.test"));
        assert!(!has("file:///etc/passwd"));
        assert!(has_links(&layout_blocks(&[mention("Ann")])));
        assert!(!has_links(&layout_blocks(&[text("plain")])));
    }

    #[test]
    fn a_link_with_other_words_gives_its_address_away() {
        let hidden = |words: &str, url: &str| {
            hidden_addresses(&layout_blocks(&[link(url, vec![text(words)])]))
        };
        let disguised = hidden("https://bank.test", "https://evil.test");
        assert_eq!(disguised, ["https://bank.test: https://evil.test"]);
        let longer = hidden("https://bank.test", "https://bank.test.evil.test");
        assert_eq!(longer.len(), 1);
        assert_eq!(hidden("https://bank.test", "http://bank.test").len(), 1);
        assert_eq!(hidden("ann@bank.test", "https://ann@bank.test").len(), 1);
        for end in ["/?id=1", "/a", "/#top"] {
            let (words, url) = (
                format!("bank.test{end}"),
                format!("https://bank.test{end}/"),
            );
            assert_eq!(hidden(&words, &url).len(), 1, "{words}");
        }
        for shown in ["https://bank.test", "bank.test/", "https://bank.test/"] {
            assert_eq!(hidden(shown, "https://bank.test/"), [""; 0], "{shown}");
        }
        assert_eq!(hidden("ann@bank.test", "mailto:ann@bank.test"), [""; 0]);
        assert_eq!(hidden_addresses(&layout_blocks(&[mention("Ann")])), [""; 0]);
    }

    #[test]
    fn addresses_come_in_the_order_of_the_text() {
        let html = "<p><a href=\"https://a.test\">here</a></p><ul><li><a href=\"https://b.test\">\
                    here</a></li><li><a href=\"https://c.test\">here</a></li></ul>";
        let addresses = hidden_addresses(&layout_blocks(&teams_core::html_to_spans(html)));
        let expected = ["a", "b", "c"].map(|site| format!("here: https://{site}.test"));
        assert_eq!(addresses, expected);
    }

    thread_local! {
        static OPENED: RefCell<Vec<(String, Point<Pixels>)>> = const { RefCell::new(Vec::new()) };
    }

    fn record(url: &str, position: Point<Pixels>, _: &mut App) -> bool {
        OPENED.with_borrow_mut(|opened| opened.push((url.to_owned(), position)));
        true
    }

    fn last_opened() -> (String, Point<Pixels>) {
        OPENED.with_borrow_mut(|opened| opened.pop().expect("a link was opened"))
    }

    /// Every kind of text, with links that go on in the next line.
    fn texts_with_mentions() -> Vec<Vec<Block>> {
        let raised = Span::Superscript(vec![text("1")]);
        let and = || text(" and then ");
        let hebrew = "\u{5e9}\u{5dc}\u{5d5}\u{5dd} ";
        let texts = [
            vec![
                text("Ask "),
                mention("Ann"),
                and(),
                mention("Maximilian Lang"),
            ],
            vec![raised, mention("Bob"), and(), mention("Katharina Kurz")],
            vec![text(hebrew), mention("Dan"), text(hebrew)],
        ];
        texts.iter().map(|spans| layout_blocks(spans)).collect()
    }

    #[gpui_kit::test]
    fn a_press_opens_what_a_click_at_its_place_opens(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            cx.set_global(RenderHooks {
                open_profile_link: record,
                jump_to_quoted: |_, _| {},
                inline_image: |_, _| None,
                open_link: |_, _| {},
                copy_link: |_, _| {},
            })
        });
        for align in [TextAlign::Left, TextAlign::Right] {
            let texts = texts_with_mentions();
            let (_, visual) = cx.add_window_view(|_, _| Texts { texts, align });
            visual.update(|window, _| {
                window.activate_a11y_for_test();
                window.refresh();
            });
            visual.run_until_parked();
            for name in ["Ann", "Maximilian Lang", "Bob", "Katharina Kurz", "Dan"] {
                let label = format!("@{name}");
                visual.update(|window, cx| {
                    window.request_a11y_action_for_test(&label, AccessibleAction::Click, cx)
                });
                let (pressed, place) = last_opened();
                assert_eq!(pressed, format!("{PROFILE_LINK_PREFIX}{name}"));
                visual.simulate_click(place, Modifiers::default());
                assert_eq!(last_opened(), (pressed, place), "{align:?}");
            }
        }
    }
}
