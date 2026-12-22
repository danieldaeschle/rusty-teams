//! Emoji presentation for glyphs drawn as text.
//!
//! macOS picks Apple Color Emoji through the CoreText cascade only for code points whose
//! default presentation is emoji. A text-default emoji such as U+2764 (heavy black heart)
//! without U+FE0F falls through to a monochrome text font. Teams sends the heart reaction in
//! that bare form, so display strings get U+FE0F here. Keys, comparisons and the wire format
//! keep their own form: call this only on the string handed to the renderer.

const EMOJI_VARIATION: char = '\u{FE0F}';
const TEXT_VARIATION: char = '\u{FE0E}';
const SKIN_TONES: std::ops::RangeInclusive<char> = '\u{1F3FB}'..='\u{1F3FF}';

/// Code points with `Emoji=Yes` and `Emoji_Presentation=No`, ASCII keycap bases left out.
/// Derived from Unicode 16.0 `emoji-data.txt`
/// (https://www.unicode.org/Public/16.0.0/ucd/emoji/emoji-data.txt) as the `Emoji` set
/// minus the `Emoji_Presentation` set.
const TEXT_DEFAULT: &[(u32, u32)] = &[
    (0x00A9, 0x00A9),
    (0x00AE, 0x00AE),
    (0x203C, 0x203C),
    (0x2049, 0x2049),
    (0x2122, 0x2122),
    (0x2139, 0x2139),
    (0x2194, 0x2199),
    (0x21A9, 0x21AA),
    (0x2328, 0x2328),
    (0x23CF, 0x23CF),
    (0x23ED, 0x23EF),
    (0x23F1, 0x23F2),
    (0x23F8, 0x23FA),
    (0x24C2, 0x24C2),
    (0x25AA, 0x25AB),
    (0x25B6, 0x25B6),
    (0x25C0, 0x25C0),
    (0x25FB, 0x25FC),
    (0x2600, 0x2604),
    (0x260E, 0x260E),
    (0x2611, 0x2611),
    (0x2618, 0x2618),
    (0x261D, 0x261D),
    (0x2620, 0x2620),
    (0x2622, 0x2623),
    (0x2626, 0x2626),
    (0x262A, 0x262A),
    (0x262E, 0x262F),
    (0x2638, 0x263A),
    (0x2640, 0x2640),
    (0x2642, 0x2642),
    (0x265F, 0x2660),
    (0x2663, 0x2663),
    (0x2665, 0x2666),
    (0x2668, 0x2668),
    (0x267B, 0x267B),
    (0x267E, 0x267E),
    (0x2692, 0x2692),
    (0x2694, 0x2697),
    (0x2699, 0x2699),
    (0x269B, 0x269C),
    (0x26A0, 0x26A0),
    (0x26A7, 0x26A7),
    (0x26B0, 0x26B1),
    (0x26C8, 0x26C8),
    (0x26CF, 0x26CF),
    (0x26D1, 0x26D1),
    (0x26D3, 0x26D3),
    (0x26E9, 0x26E9),
    (0x26F0, 0x26F1),
    (0x26F4, 0x26F4),
    (0x26F7, 0x26F9),
    (0x2702, 0x2702),
    (0x2708, 0x2709),
    (0x270C, 0x270D),
    (0x270F, 0x270F),
    (0x2712, 0x2712),
    (0x2714, 0x2714),
    (0x2716, 0x2716),
    (0x271D, 0x271D),
    (0x2721, 0x2721),
    (0x2733, 0x2734),
    (0x2744, 0x2744),
    (0x2747, 0x2747),
    (0x2763, 0x2764),
    (0x27A1, 0x27A1),
    (0x2934, 0x2935),
    (0x2B05, 0x2B07),
    (0x3030, 0x3030),
    (0x303D, 0x303D),
    (0x3297, 0x3297),
    (0x3299, 0x3299),
    (0x1F170, 0x1F171),
    (0x1F17E, 0x1F17F),
    (0x1F202, 0x1F202),
    (0x1F237, 0x1F237),
    (0x1F321, 0x1F321),
    (0x1F324, 0x1F32C),
    (0x1F336, 0x1F336),
    (0x1F37D, 0x1F37D),
    (0x1F396, 0x1F397),
    (0x1F399, 0x1F39B),
    (0x1F39E, 0x1F39F),
    (0x1F3CB, 0x1F3CE),
    (0x1F3D4, 0x1F3DF),
    (0x1F3F3, 0x1F3F3),
    (0x1F3F5, 0x1F3F5),
    (0x1F3F7, 0x1F3F7),
    (0x1F43F, 0x1F43F),
    (0x1F441, 0x1F441),
    (0x1F4FD, 0x1F4FD),
    (0x1F549, 0x1F54A),
    (0x1F56F, 0x1F570),
    (0x1F573, 0x1F579),
    (0x1F587, 0x1F587),
    (0x1F58A, 0x1F58D),
    (0x1F590, 0x1F590),
    (0x1F5A5, 0x1F5A5),
    (0x1F5A8, 0x1F5A8),
    (0x1F5B1, 0x1F5B2),
    (0x1F5BC, 0x1F5BC),
    (0x1F5C2, 0x1F5C4),
    (0x1F5D1, 0x1F5D3),
    (0x1F5DC, 0x1F5DE),
    (0x1F5E1, 0x1F5E1),
    (0x1F5E3, 0x1F5E3),
    (0x1F5E8, 0x1F5E8),
    (0x1F5EF, 0x1F5EF),
    (0x1F5F3, 0x1F5F3),
    (0x1F5FA, 0x1F5FA),
    (0x1F6CB, 0x1F6CB),
    (0x1F6CD, 0x1F6CF),
    (0x1F6E0, 0x1F6E5),
    (0x1F6E9, 0x1F6E9),
    (0x1F6F0, 0x1F6F0),
    (0x1F6F3, 0x1F6F3),
];

fn is_text_default(character: char) -> bool {
    let code = u32::from(character);
    TEXT_DEFAULT
        .binary_search_by(|&(start, end)| {
            if end < code {
                std::cmp::Ordering::Less
            } else if start > code {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// Text-default emoji that read as pictures: symbols, dingbats, clocks and the
/// supplementary pictographs. Leaves out ©, ®, ™, ‼, ⁉, ℹ, arrows, geometric shapes and
/// the like, which a plain message uses as ordinary text.
fn is_pictorial(character: char) -> bool {
    matches!(
        u32::from(character),
        0x2328
            | 0x23CF..=0x23FA
            | 0x2600..=0x27A0
            | 0x27A2..=0x27BF
            | 0x3297
            | 0x3299
            | 0x1F000..
    )
}

fn with_emoji_variation(glyph: &str, wanted: impl Fn(char) -> bool) -> String {
    let mut shown = String::with_capacity(glyph.len() + 3);
    let mut characters = glyph.chars().peekable();
    while let Some(character) = characters.next() {
        shown.push(character);
        let selected = characters.peek().is_some_and(|next| {
            *next == EMOJI_VARIATION || *next == TEXT_VARIATION || SKIN_TONES.contains(next)
        });
        if is_text_default(character) && wanted(character) && !selected {
            shown.push(EMOJI_VARIATION);
        }
    }
    shown
}

/// Whether a grapheme shows as an emoji picture on its own: its first code point defaults to
/// emoji presentation, or the grapheme asks for it (U+FE0F, a skin tone, a joiner or a keycap).
/// ©, ™, arrows and the like without U+FE0F are text.
pub fn shows_as_emoji(grapheme: &str) -> bool {
    const JOINER: char = '\u{200D}';
    const KEYCAP: char = '\u{20E3}';
    let Some(first) = grapheme.chars().next() else {
        return false;
    };
    !is_text_default(first)
        || grapheme.chars().any(|character| {
            character == EMOJI_VARIATION
                || character == JOINER
                || character == KEYCAP
                || SKIN_TONES.contains(&character)
        })
}

/// The glyph as it should be drawn: U+FE0F after every text-default emoji code point that has
/// no variation selector or skin tone after it. Everything else stays as it is.
pub fn emoji_presentation(glyph: &str) -> String {
    with_emoji_variation(glyph, |_| true)
}

/// Like [`emoji_presentation`], for a message drawn as big emoji. The jumbo check also counts
/// ©, ™, arrows and similar text symbols as emoji; those keep text presentation so a message
/// of only "™" does not turn into a colored picture.
pub fn jumbo_presentation(glyph: &str) -> String {
    with_emoji_variation(glyph, is_pictorial)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_default_emoji_get_emoji_presentation() {
        assert_eq!(emoji_presentation("\u{2764}"), "\u{2764}\u{FE0F}");
        assert_eq!(emoji_presentation("\u{263A}"), "\u{263A}\u{FE0F}");
        assert_eq!(emoji_presentation("\u{270C}"), "\u{270C}\u{FE0F}");
        assert_eq!(emoji_presentation("\u{2600}"), "\u{2600}\u{FE0F}");
        assert_eq!(emoji_presentation("\u{1F5E8}"), "\u{1F5E8}\u{FE0F}");
        assert_eq!(
            emoji_presentation("\u{2764}\u{200D}\u{1F525}"),
            "\u{2764}\u{FE0F}\u{200D}\u{1F525}"
        );
        assert_eq!(
            emoji_presentation("\u{1F3F3}\u{200D}\u{1F308}"),
            "\u{1F3F3}\u{FE0F}\u{200D}\u{1F308}"
        );
    }

    #[test]
    fn qualified_and_emoji_default_glyphs_stay() {
        for glyph in [
            "\u{2764}\u{FE0F}",
            "\u{1F44D}",
            "\u{1F606}",
            "\u{1F62E}",
            "\u{1F641}",
            "\u{1F620}",
            "\u{1F44D}\u{1F3FC}",
            "\u{270C}\u{1F3FD}",
            "\u{2764}\u{FE0E}",
            "\u{2764}\u{FE0F}\u{200D}\u{1F525}",
            "",
            "abc",
        ] {
            assert_eq!(emoji_presentation(glyph), glyph);
        }
    }

    #[test]
    fn jumbo_colors_pictures_but_not_text_symbols() {
        for glyph in ["\u{2764}", "\u{263A}", "\u{270C}", "\u{2600}", "\u{1F5E8}"] {
            assert_eq!(jumbo_presentation(glyph), format!("{glyph}\u{FE0F}"));
        }
        for glyph in [
            "\u{00A9}", "\u{00AE}", "\u{2122}", "\u{203C}", "\u{2049}", "\u{2139}", "\u{2194}",
            "\u{27A1}", "\u{2B05}", "\u{25B6}", "#", "1",
        ] {
            assert_eq!(jumbo_presentation(glyph), glyph);
        }
        assert_eq!(jumbo_presentation("\u{2764}\u{FE0F}"), "\u{2764}\u{FE0F}");
        assert_eq!(jumbo_presentation("\u{1F44D}"), "\u{1F44D}");
    }

    #[test]
    fn table_is_sorted_and_disjoint() {
        assert!(TEXT_DEFAULT.iter().all(|(start, end)| start <= end));
        assert!(TEXT_DEFAULT.windows(2).all(|pair| pair[0].1 < pair[1].0));
    }
}
