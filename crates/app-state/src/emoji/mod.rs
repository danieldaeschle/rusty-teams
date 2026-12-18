pub mod recent;

use app_base::emoji::typing;
use std::ops::Range;
use std::sync::OnceLock;

pub use recent::Recent;
pub use typing::{active_query, closing_code, smiley_before_space, trailing_smiley, typed_char};

#[derive(Debug)]
pub struct Emoji {
    pub glyph: &'static str,
    pub codes: Vec<&'static str>,
    pub aliases: Vec<&'static str>,
}

impl Emoji {
    pub fn display_code(&self) -> &'static str {
        self.codes
            .iter()
            .find(|code| code.starts_with(char::is_alphabetic))
            .or(self.codes.first())
            .copied()
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub glyph: &'static str,
    pub code: &'static str,
    pub alias: Option<&'static str>,
    pub highlight: Range<usize>,
    pub recent: bool,
}

pub enum Suggestion {
    BuiltIn(Match),
    Custom {
        key: String,
        highlight: Range<usize>,
        recent: bool,
    },
}

/// Finds `query_lower` (already lowercased) in `haystack` case-insensitively,
/// returning `(is_exact, is_prefix, highlight_range)` with valid UTF-8 byte offsets
/// into the original `haystack`.
fn find_case_insensitive(haystack: &str, query_lower: &str) -> Option<(bool, bool, Range<usize>)> {
    if haystack.is_ascii() {
        let lower = haystack.to_ascii_lowercase();
        let start = lower.find(query_lower)?;
        return Some((
            lower == query_lower,
            start == 0,
            start..start + query_lower.len(),
        ));
    }
    // Whole-string lowercasing handles contextual Greek final sigma. Its
    // byte length matches the ordinary lowercase sigma, so each character's
    // lowercase width also maps the full-string result back to its source.
    let lower = haystack.to_lowercase();
    let mut lower_start = 0;
    let mut mapping: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    for (orig_start, ch) in haystack.char_indices() {
        let orig_end = orig_start + ch.len_utf8();
        let lower_end = lower_start + ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        mapping.push((lower_start..lower_end, orig_start..orig_end));
        lower_start = lower_end;
    }
    let match_start = lower.find(query_lower)?;
    let match_end = match_start + query_lower.len();
    let orig_start = mapping
        .iter()
        .find(|(lower_range, _)| lower_range.end > match_start)?
        .1
        .start;
    let orig_end = mapping
        .iter()
        .rfind(|(lower_range, _)| lower_range.start < match_end)?
        .1
        .end;
    Some((lower == query_lower, match_start == 0, orig_start..orig_end))
}

/// Match the visible name, retaining the full Teams key for insertion. Keep
/// partial custom matches within reach even on a full page of built-ins.
pub fn suggestions(
    query: &str,
    recent: &[String],
    custom: &[String],
    limit: usize,
    first_row: usize,
) -> Vec<Suggestion> {
    let query = query.to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let mut matches = custom
        .iter()
        .filter_map(|key| {
            let name = chatsvc::custom_emoji(key)?.name;
            let (exact, prefix, highlight) = find_case_insensitive(name, &query)?;
            let rank = recent.iter().position(|item| item == key);
            Some((
                (!exact, !prefix, rank.unwrap_or(usize::MAX)),
                Suggestion::Custom {
                    key: key.clone(),
                    highlight,
                    recent: rank.is_some(),
                },
            ))
        })
        .collect::<Vec<_>>();
    matches.sort_by_key(|(rank, _)| *rank);
    let split = matches.partition_point(|((partial, ..), _)| !partial);
    let mut results: Vec<_> = search(&query, recent, limit)
        .into_iter()
        .map(Suggestion::BuiltIn)
        .collect();
    let at = results.len().min(first_row);
    results.splice(at..at, matches.drain(split..).map(|(_, found)| found));
    results.splice(0..0, matches.into_iter().map(|(_, found)| found));
    results
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Tier {
    Exact,
    CodePrefix,
    AliasPrefix,
    WordStart,
    Contains,
}

fn index(language: &str) -> &'static [Emoji] {
    static ENGLISH: OnceLock<Vec<Emoji>> = OnceLock::new();
    static GERMAN: OnceLock<Vec<Emoji>> = OnceLock::new();
    let (parsed, data) = match language {
        "de" => (&GERMAN, include_str!("../../../app/assets/emoji/emoji.tsv")),
        _ => (
            &ENGLISH,
            include_str!("../../../app/assets/emoji/emoji-en.tsv"),
        ),
    };
    parsed.get_or_init(|| {
        data.lines()
            .filter_map(|line| {
                let mut fields = line.split('\t');
                let glyph = fields.next()?;
                let codes = fields.next()?.split(' ').collect();
                let aliases = fields
                    .next()
                    .unwrap_or_default()
                    .split('|')
                    .filter(|alias| !alias.is_empty())
                    .collect();
                Some(Emoji {
                    glyph,
                    codes,
                    aliases,
                })
            })
            .collect()
    })
}

fn tier(candidate: &str, query: &str, separator: char) -> Option<(Tier, usize)> {
    if candidate == query {
        return Some((Tier::Exact, 0));
    }
    if candidate.starts_with(query) {
        return Some((Tier::CodePrefix, 0));
    }
    let start = candidate.find(query)?;
    let tier = if candidate[..start].ends_with(separator) {
        Tier::WordStart
    } else {
        Tier::Contains
    };
    Some((tier, start))
}

/// Tier, then the alias position: a label beats a loose tag. Only the label (position 0) can be exact.
fn best_match(emoji: &'static Emoji, query: &str) -> Option<(Tier, usize, Match)> {
    let code_hit = emoji
        .codes
        .iter()
        .filter_map(|code| tier(code, query, '_').map(|(tier, start)| (tier, start, *code)))
        .min_by_key(|(tier, ..)| *tier);
    let alias_query = query.replace('_', " ");
    let alias_hit = emoji
        .aliases
        .iter()
        .enumerate()
        .filter_map(|(position, alias)| {
            tier(alias, &alias_query, ' ').map(|(tier, start)| {
                let tier = match tier {
                    Tier::Exact if position == 0 => Tier::Exact,
                    Tier::Exact | Tier::CodePrefix => Tier::AliasPrefix,
                    other => other,
                };
                (tier, position, start, *alias)
            })
        })
        .min_by_key(|(tier, position, ..)| (*tier, *position));
    let code_wins = match (&code_hit, &alias_hit) {
        (Some(code), Some(alias)) => code.0 <= alias.0,
        (code, _) => code.is_some(),
    };
    if code_wins {
        let (tier, start, code) = code_hit?;
        return Some((
            tier,
            0,
            Match {
                glyph: emoji.glyph,
                code,
                alias: None,
                highlight: start..start + query.len(),
                recent: false,
            },
        ));
    }
    let (tier, position, start, alias) = alias_hit?;
    Some((
        tier,
        position,
        Match {
            glyph: emoji.glyph,
            code: emoji.display_code(),
            alias: Some(alias),
            highlight: start..start + alias_query.len(),
            recent: false,
        },
    ))
}

pub fn glyphs() -> impl Iterator<Item = &'static str> {
    index(&app_base::ui_locale::active_language())
        .iter()
        .map(|emoji| emoji.glyph)
}

/// Ranked by: recent, exact, shortcode prefix, localized prefix, word start, contains, emoji order.
pub fn search(query: &str, recent: &[String], limit: usize) -> Vec<Match> {
    search_in(
        &app_base::ui_locale::active_language(),
        query,
        recent,
        limit,
    )
}

fn search_in(language: &str, query: &str, recent: &[String], limit: usize) -> Vec<Match> {
    let query = query.to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(usize, Tier, usize, usize, Match)> = index(language)
        .iter()
        .enumerate()
        .filter_map(|(order, emoji)| {
            let (tier, position, mut found) = best_match(emoji, &query)?;
            let recent_rank = recent
                .iter()
                .position(|glyph| glyph == emoji.glyph)
                .filter(|_| tier < Tier::Contains);
            found.recent = recent_rank.is_some();
            Some((
                recent_rank.unwrap_or(usize::MAX),
                tier,
                position,
                order,
                found,
            ))
        })
        .collect();
    hits.sort_by_key(|(recent_rank, tier, position, order, _)| {
        (*recent_rank, *tier, *position, *order)
    });
    hits.into_iter()
        .take(limit)
        .map(|(.., found)| found)
        .collect()
}

/// Keep existing colon codes stable when an English tag collides with a German alias.
pub fn lookup(code: &str) -> Option<&'static str> {
    let code = code.to_lowercase();
    let existing = index("de");
    if let Some(emoji) = existing
        .iter()
        .find(|emoji| emoji.codes.contains(&code.as_str()))
    {
        return Some(emoji.glyph);
    }
    let alias = code.replace('_', " ");
    let find_alias = |entries: &[Emoji]| {
        entries
            .iter()
            .filter_map(|emoji| {
                let position = emoji.aliases.iter().position(|known| *known == alias)?;
                Some((position, emoji.glyph))
            })
            .min_by_key(|(position, _)| *position)
            .map(|(_, glyph)| glyph)
    };
    find_alias(existing).or_else(|| find_alias(index("en")))
}

#[cfg(test)]
mod tests {
    use super::{Recent, index, lookup, search, search_in};

    fn glyphs(query: &str, recent: &[String]) -> Vec<&'static str> {
        search(query, recent, 7)
            .into_iter()
            .map(|found| found.glyph)
            .collect()
    }

    #[test]
    fn english_prefix_finds_thumbs() {
        let found = glyphs("th", &[]);
        assert!(found.contains(&"👍"));
        assert!(found.contains(&"👎"));
    }

    #[test]
    fn a_tag_never_beats_an_english_prefix() {
        let found = glyphs("th", &[]);
        assert!(!found.contains(&"🇹🇭"));
    }

    #[test]
    fn recent_emoji_rank_first() {
        let recent = vec!["🤔".to_owned()];
        assert_eq!(glyphs("th", &recent)[0], "🤔");
        assert!(search("th", &recent, 7)[0].recent);
    }

    #[test]
    fn keyword_search_follows_the_ui_language_with_english_fallback() {
        for language in ["en", "fr"] {
            let found = search_in(language, "tears_of_joy", &[], 7);
            assert_eq!(found[0].glyph, "😂");
            assert_eq!(found[0].alias, Some("face with tears of joy"));
            assert!(search_in(language, "daumen", &[], 7).is_empty());
        }
        assert!(search_in("de", "tears of joy", &[], 7).is_empty());
    }

    #[test]
    fn both_indexes_have_the_same_glyphs_and_shortcodes_in_order() {
        let entries = |language| {
            index(language)
                .iter()
                .map(|emoji| (emoji.glyph, &emoji.codes))
        };
        assert!(entries("en").eq(entries("de")));
    }

    #[test]
    fn german_alias_finds_english_code() {
        let found = search_in("de", "dau", &[], 7);
        let thumbs = found.iter().find(|found| found.glyph == "👍").unwrap();
        assert_eq!(thumbs.code, "thumbsup");
        assert_eq!(thumbs.alias, Some("daumen hoch"));
        assert_eq!(thumbs.highlight, 0..3);
    }

    #[test]
    fn exact_alias_beats_alias_prefix() {
        let found = search_in("de", "herz", &[], 40);
        let exact = found.iter().position(|found| found.glyph == "💔").unwrap();
        let prefix = found.iter().position(|found| found.glyph == "😍").unwrap();
        assert!(exact < prefix);
    }

    #[test]
    fn quick_reactions_lead_with_a_case_insensitive_query() {
        let found = search_in("de", "Herz", &Recent::default().glyphs(), 7);
        assert_eq!(found[0].glyph, "❤️");
        assert_eq!(found[0].alias, Some("herz"));
    }

    #[test]
    fn lookup_takes_english_and_german_codes() {
        assert_eq!(lookup("thumbsup"), Some("👍"));
        assert_eq!(lookup("+1"), Some("👍"));
        assert_eq!(lookup("thumbs_up"), Some("👍"));
        assert_eq!(lookup("daumen_hoch"), Some("👍"));
        assert_eq!(lookup("auto"), Some("🚗"));
        assert_eq!(lookup("pause"), Some("⏸️"));
        assert_eq!(lookup("1"), Some("1️⃣"));
        assert_eq!(lookup("ganzneu"), None);
    }

    #[test]
    fn custom_emoji_highlights_stay_on_utf8_boundaries_for_case_changing_unicode() {
        let custom = vec![
            "İstanbul;0-demo-1".to_owned(),
            "ẞ_test;0-demo-2".to_owned(),
            "Party_Time;0-demo-3".to_owned(),
            "ΟΣ;0-demo-4".to_owned(),
            "malformed_no_object_id".to_owned(),
        ];
        let find_custom = |query: &str, prefix: &str| {
            super::suggestions(query, &[], &custom, 10, 5)
                .into_iter()
                .find_map(|s| match s {
                    super::Suggestion::Custom { key, highlight, .. } if key.starts_with(prefix) => {
                        Some((key, highlight))
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("expected custom suggestion {prefix} for {query:?}"))
        };

        // 'İ' (2 bytes) lowercases to "i\u{307}" (3 bytes): matching "tan" must slice "tan" in original.
        let (key, highlight) = find_custom("tan", "İstanbul");
        assert_eq!(key, "İstanbul;0-demo-1");
        let name = chatsvc::custom_emoji(&key).unwrap().name;
        assert_eq!(name.get(highlight), Some("tan"));

        // Matching "i" inside 'İ' must highlight the full 'İ' char boundary, never panicking mid-char.
        let (key, highlight) = find_custom("i", "İstanbul");
        let name = chatsvc::custom_emoji(&key).unwrap().name;
        assert_eq!(name.get(highlight), Some("İ"));

        // 'ẞ' (3 bytes) lowercases to 'ß' (2 bytes): matching "test" and "ß" must stay aligned.
        let (key, highlight) = find_custom("test", "ẞ_test");
        assert_eq!(key, "ẞ_test;0-demo-2");
        let name = chatsvc::custom_emoji(&key).unwrap().name;
        assert_eq!(name.get(highlight), Some("test"));

        let (key, highlight) = find_custom("ß", "ẞ_test");
        let name = chatsvc::custom_emoji(&key).unwrap().name;
        assert_eq!(name.get(highlight), Some("ẞ"));

        let (key, highlight) = find_custom("ΟΣ", "ΟΣ");
        let name = chatsvc::custom_emoji(&key).unwrap().name;
        assert_eq!(name.get(highlight), Some("ΟΣ"));
    }
}
