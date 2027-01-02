//! Marks what the settings search found on the open page.

use std::cell::{Cell, RefCell};
use std::ops::Range;

use gpui_kit::*;

use crate::theme;

const MARK_OPACITY: f32 = 0.4;

thread_local! {
    static QUERY: RefCell<String> = const { RefCell::new(String::new()) };
    static FIRST_HIT: Cell<Option<Pixels>> = const { Cell::new(None) };
}

/// Rows drawn from now on mark this text. An empty one marks nothing.
pub fn set_query(query: &str) {
    QUERY.set(query.trim().to_lowercase());
}

/// Forgets where the first mark was, so that the next frame tells it again.
pub fn forget_first_hit() {
    FIRST_HIT.set(None);
}

/// Top of the highest mark of the last frame, in window coordinates.
pub fn first_hit() -> Option<Pixels> {
    FIRST_HIT.get()
}

fn hits(text: &str, query: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    if query.is_empty() {
        return found;
    }
    let mut start = 0;
    while start < text.len() {
        let mut rest = query;
        let mut end = start;
        for letter in text[start..].chars() {
            let lower: String = letter.to_lowercase().collect();
            let Some(left) = rest.strip_prefix(lower.as_str()) else {
                break;
            };
            rest = left;
            end += letter.len_utf8();
            if rest.is_empty() {
                break;
            }
        }
        if rest.is_empty() {
            found.push(start..end);
            start = end;
        } else {
            start += text[start..].chars().next().map_or(1, char::len_utf8);
        }
    }
    found
}

/// A text of a settings row, with the searched words marked.
pub fn marked(text: SharedString) -> AnyElement {
    let ranges = QUERY.with_borrow(|query| hits(&text, query));
    if ranges.is_empty() {
        return text.into_any_element();
    }
    let mark = HighlightStyle {
        background_color: Some(theme::accent().opacity(MARK_OPACITY)),
        ..HighlightStyle::default()
    };
    div()
        .relative()
        // Before the text: what measures sits where the next child would.
        .child(
            canvas(
                |bounds, _, _| {
                    let top = FIRST_HIT
                        .get()
                        .map_or(bounds.top(), |top| top.min(bounds.top()));
                    FIRST_HIT.set(Some(top));
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full(),
        )
        .child(StyledText::new(text).with_highlights(ranges.into_iter().map(|range| (range, mark))))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::hits;

    #[test]
    fn every_hit_is_marked_whatever_the_case() {
        assert_eq!(hits("Play sounds, Sound on", "sound"), [5..10, 13..18]);
        assert_eq!(hits("Töne für GRÖSSE", "grösse"), [11..18]);
        assert!(hits("Sounds", "").is_empty());
        assert!(hits("Sounds", "camera").is_empty());
        assert_eq!(hits("soso so", "so"), [0..2, 2..4, 5..7]);
    }
}
