use std::collections::{HashMap, HashSet};
use std::ops::Range;
#[cfg(target_os = "macos")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::sync::{Arc, Mutex, OnceLock};
#[cfg(target_os = "macos")]
use std::time::{Duration, Instant, SystemTime};

use super::SpellcheckState;

const APOSTROPHES: [char; 2] = ['\'', '\u{2019}'];
const OPENING_PUNCTUATION: [char; 7] = ['(', '[', '{', '"', '\'', '\u{201c}', '\u{2018}'];
const URI_SCHEMES: [&str; 8] = [
    "http", "https", "mailto", "file", "msteams", "ftp", "ssh", "tel",
];
#[cfg(target_os = "macos")]
const REPLACEMENTS_RECHECK_INTERVAL: Duration = Duration::from_secs(5);
#[cfg(target_os = "macos")]
const REPLACEMENTS_BUSY_TIMEOUT: Duration = Duration::from_millis(50);
#[cfg(target_os = "macos")]
const REPLACEMENTS_RELATIVE_PATH: &str = "Library/KeyboardServices/TextReplacements.db";
#[cfg(target_os = "macos")]
const REPLACEMENTS_QUERY: &str = "SELECT ZSHORTCUT, ZPHRASE \
    FROM ZTEXTREPLACEMENTENTRY \
    WHERE (ZWASDELETED = 0 OR ZWASDELETED IS NULL) \
      AND typeof(ZSHORTCUT) = 'text' \
      AND typeof(ZPHRASE) = 'text'";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemSettings {
    pub autocorrect: bool,
    pub auto_capitalize: bool,
    pub double_space_period: bool,
    pub text_replacements: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextReplacements {
    entries: HashMap<String, String>,
}

impl TextReplacements {
    pub fn from_pairs<I, K, V>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let mut entries = HashMap::new();
        for (shortcut, phrase) in pairs {
            let shortcut = shortcut.into();
            let phrase = phrase.into();
            if !shortcut.is_empty() && !phrase.is_empty() && shortcut != phrase {
                entries.insert(shortcut, phrase);
            }
        }
        Self { entries }
    }

    pub fn match_word(&self, word: &str) -> Option<String> {
        if let Some(phrase) = self.entries.get(word) {
            return Some(phrase.clone());
        }
        if is_title_cased(word) {
            let lower = word.to_lowercase();
            if let Some(phrase) = self.entries.get(&lower) {
                return Some(capitalize_first_unconditional(phrase));
            }
        }
        None
    }
}

pub fn is_boundary(character: char) -> bool {
    matches!(
        character,
        ' ' | '\t' | '\n' | '.' | ',' | '!' | '?' | ';' | ':' | ')' | ']' | '}'
    )
}

fn is_word_char(character: char) -> bool {
    character.is_alphanumeric() || APOSTROPHES.contains(&character)
}

fn is_title_cased(word: &str) -> bool {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let mut has_tail = false;
    first.is_uppercase()
        && chars.all(|character| {
            has_tail = true;
            character.is_lowercase() || APOSTROPHES.contains(&character)
        })
        && has_tail
}

fn capitalize_first_unconditional(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(text.len());
    out.extend(first.to_uppercase());
    out.push_str(chars.as_str());
    out
}

pub fn capitalize_first(word: &str) -> Option<String> {
    let mut chars = word.chars();
    let first = chars.next()?;
    if !first.is_lowercase() {
        return None;
    }
    if chars.any(|character| character.is_uppercase() || character.is_numeric()) {
        return None;
    }
    let capitalized = capitalize_first_unconditional(word);
    (capitalized != word).then_some(capitalized)
}

fn trim_opening_punctuation(chunk: &str) -> &str {
    chunk.trim_start_matches(OPENING_PUNCTUATION.as_slice())
}

fn has_internal_dot(chunk: &str) -> bool {
    chunk.char_indices().any(|(index, character)| {
        character == '.'
            && chunk[..index]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric)
            && chunk[index + 1..]
                .chars()
                .next()
                .is_some_and(char::is_alphanumeric)
    })
}

pub fn is_excluded_chunk(chunk: &str) -> bool {
    let trimmed = trim_opening_punctuation(chunk);
    let lower = trimmed.to_ascii_lowercase();
    lower.contains("://")
        || lower.starts_with("www.")
        || lower.starts_with("mailto:")
        || lower.starts_with("file:")
        || lower.starts_with("msteams:")
        || trimmed.contains('@')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('`')
        || trimmed.starts_with('#')
        || trimmed.starts_with(':')
        || has_internal_dot(trimmed)
}

/// Detects an unclosed inline backtick earlier on the same line while typing raw code.
pub fn is_inside_unclosed_backtick(text: &str, offset: usize) -> bool {
    let Some(before) = text.get(..offset) else {
        return false;
    };
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    before[line_start..]
        .chars()
        .filter(|character| *character == '`')
        .count()
        % 2
        == 1
}

fn chunk_before(text: &str, end: usize) -> (usize, &str) {
    let before = &text[..end];
    let start = before
        .char_indices()
        .rev()
        .find(|(_, character)| character.is_whitespace())
        .map_or(0, |(index, character)| index + character.len_utf8());
    (start, &text[start..end])
}

/// Matches two trailing spaces right after a word character, replacing them with `". "`.
pub fn double_space_period(text: &str, cursor: usize) -> Option<(Range<usize>, &'static str)> {
    let before = text.get(..cursor)?;
    let stem = before.strip_suffix("  ")?;
    if text
        .get(cursor..)
        .and_then(|after| after.chars().next())
        .is_some_and(|next| !next.is_whitespace())
    {
        return None;
    }
    let last = stem.chars().next_back()?;
    if !last.is_alphanumeric() {
        return None;
    }
    let end = stem.len();
    if is_inside_unclosed_backtick(text, end) {
        return None;
    }
    let (_, chunk) = chunk_before(text, end);
    if is_excluded_chunk(chunk) || chunk.starts_with('-') {
        return None;
    }
    Some((cursor - 2..cursor, ". "))
}

/// Returns the byte range of the word ending immediately before the boundary char at `cursor`.
pub fn word_before_boundary(text: &str, cursor: usize) -> Option<Range<usize>> {
    let before = text.get(..cursor)?;
    let boundary = before.chars().next_back()?;
    if !is_boundary(boundary) {
        return None;
    }
    if text
        .get(cursor..)
        .and_then(|after| after.chars().next())
        .is_some_and(is_word_char)
    {
        return None;
    }
    let end = cursor - boundary.len_utf8();
    if is_inside_unclosed_backtick(text, end) {
        return None;
    }
    let (chunk_start, chunk) = chunk_before(text, end);
    if chunk.is_empty() || is_excluded_chunk(chunk) {
        return None;
    }
    let word_end_in_chunk = chunk
        .char_indices()
        .rev()
        .find(|(_, character)| !APOSTROPHES.contains(character))
        .map_or(0, |(index, character)| index + character.len_utf8());
    if word_end_in_chunk != chunk.len() {
        return None;
    }
    let word_start_in_chunk = chunk
        .char_indices()
        .rev()
        .take_while(|(_, character)| is_word_char(*character))
        .last()
        .map(|(index, _)| index)?;
    let raw_word = &chunk[word_start_in_chunk..chunk.len()];
    let word = raw_word.trim_matches(APOSTROPHES.as_slice());
    if word.is_empty() {
        return None;
    }
    let start = chunk_start + word_start_in_chunk + raw_word.find(word).unwrap_or(0);
    let prefix = text[..start].chars().next_back();
    if matches!(
        prefix,
        Some('@' | '#' | ':' | '`' | '_' | '-' | '/' | '\\' | '.')
    ) {
        return None;
    }
    let word_text = &text[start..start + word.len()];
    if boundary == ':'
        && URI_SCHEMES
            .iter()
            .any(|scheme| word_text.eq_ignore_ascii_case(scheme))
    {
        return None;
    }
    Some(start..start + word.len())
}

pub fn should_autocorrect(word: &str, own_words: &HashSet<String>) -> bool {
    let mut chars = word.chars();
    let Some(_) = chars.next() else {
        return false;
    };
    let alphabetic_count = word
        .chars()
        .filter(|character| character.is_alphabetic())
        .count();
    if alphabetic_count < 2
        || word.chars().any(|character| character.is_numeric())
        || word.chars().all(|character| !character.is_lowercase())
        || chars.any(|character| character.is_uppercase())
    {
        return false;
    }
    !own_words.contains(word) && !own_words.contains(&word.to_lowercase())
}

/// The languages chosen for the spell check decide, not the one macOS runs in: a word that is right
/// in one of them stays. Without a chosen language macOS decides alone.
pub fn needs_correction(word: &str, spellcheck: &SpellcheckState) -> bool {
    spellcheck.languages.is_empty()
        || spellcheck.speller.as_ref().is_some_and(|speller| {
            speller.is_empty() || !speller.check(word, &spellcheck.own_words)
        })
}

/// macOS names a language `en`, `en_GB` or `pt-BR`, the spell check `en-US`.
pub fn is_chosen_language(language: &str, chosen: &[String]) -> bool {
    let primary = |code: &str| {
        code.split(['-', '_'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
    };
    chosen.is_empty() || chosen.iter().any(|code| primary(code) == primary(language))
}

pub fn is_sentence_start(text: &str, word_start: usize) -> bool {
    let Some(before) = text.get(..word_start) else {
        return false;
    };
    let before = before.trim_end_matches(OPENING_PUNCTUATION.as_slice());
    let before_spaces = before.trim_end_matches([' ', '\t']);
    if before_spaces.is_empty() || before_spaces.ends_with('\n') {
        return true;
    }
    before_spaces.len() < before.len() && before_spaces.ends_with(['.', '!', '?'])
}

#[cfg(any(target_os = "macos", test))]
pub fn utf16_range(text: &str, byte_range: Range<usize>) -> (usize, usize) {
    let location = text[..byte_range.start].encode_utf16().count();
    let length = text[byte_range].encode_utf16().count();
    (location, length)
}

fn overlaps(range: &Range<usize>, excluded: &[Range<usize>]) -> bool {
    excluded
        .iter()
        .any(|other| range.start < other.end && other.start < range.end)
}

pub fn substitute(
    text: &str,
    cursor: usize,
    unchecked: &[Range<usize>],
    own_words: &HashSet<String>,
    spellcheck_enabled: bool,
    settings: SystemSettings,
    replacements: &TextReplacements,
    correct: impl Fn(&str, Range<usize>) -> Option<String>,
) -> Option<(Range<usize>, String)> {
    let boundary = text.get(..cursor)?.chars().next_back()?;
    if settings.double_space_period
        && boundary == ' '
        && let Some((range, replacement)) = double_space_period(text, cursor)
        && !overlaps(&range, unchecked)
        && !unchecked.iter().any(|other| other.end == range.start)
    {
        return Some((range, replacement.to_owned()));
    }
    let word_range = word_before_boundary(text, cursor)?;
    if overlaps(&word_range, unchecked) {
        return None;
    }
    let original = &text[word_range.clone()];
    if settings.text_replacements
        && let Some(phrase) = replacements.match_word(original)
        && phrase != original
    {
        return Some((word_range, phrase));
    }
    let mut candidate = original.to_owned();
    let mut changed = false;
    if spellcheck_enabled
        && settings.autocorrect
        && should_autocorrect(&candidate, own_words)
        && let Some(fixed) = correct(text, word_range.clone())
        && !fixed.is_empty()
        && fixed != candidate
    {
        candidate = fixed;
        changed = true;
    }
    if settings.auto_capitalize
        && is_sentence_start(text, word_range.start)
        && let Some(capitalized) = capitalize_first(&candidate)
    {
        candidate = capitalized;
        changed = true;
    }
    (changed && candidate != original).then_some((word_range, candidate))
}

/// All off in tests: a test types the same text on every Mac, whatever its keyboard settings say.
#[cfg(target_os = "macos")]
pub fn system_settings() -> SystemSettings {
    use objc2_app_kit::NSSpellChecker;

    if cfg!(any(test, feature = "test-support")) {
        return SystemSettings {
            autocorrect: false,
            auto_capitalize: false,
            double_space_period: false,
            text_replacements: false,
        };
    }
    SystemSettings {
        autocorrect: NSSpellChecker::isAutomaticSpellingCorrectionEnabled(),
        auto_capitalize: NSSpellChecker::isAutomaticCapitalizationEnabled(),
        double_space_period: NSSpellChecker::isAutomaticPeriodSubstitutionEnabled(),
        text_replacements: NSSpellChecker::isAutomaticTextReplacementEnabled(),
    }
}

#[cfg(target_os = "macos")]
pub fn correction(
    text: &str,
    word_range: Range<usize>,
    spellcheck: &SpellcheckState,
) -> Option<String> {
    use objc2_app_kit::NSSpellChecker;
    use objc2_foundation::{NSRange, NSString};

    let original = text.get(word_range.clone())?;
    if !needs_correction(original, spellcheck) {
        return None;
    }
    let checker = NSSpellChecker::sharedSpellChecker();
    let ns_text = NSString::from_str(text);
    let (location, length) = utf16_range(text, word_range);
    let ns_range = NSRange::new(location, length);
    let language = checker
        .languageForWordRange_inString_orthography(ns_range, &ns_text, None)
        .unwrap_or_else(|| checker.language());
    let name = language.to_string();
    if name == "Multilingual" || !is_chosen_language(&name, &spellcheck.languages) {
        return None;
    }
    let suggested = checker.correctionForWordRange_inString_language_inSpellDocumentWithTag(
        ns_range, &ns_text, &language, 0,
    )?;
    let suggested = suggested.to_string();
    (!suggested.is_empty() && suggested != original).then_some(suggested)
}

#[cfg(target_os = "macos")]
pub fn text_replacements_db_path() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|dirs| dirs.home_dir().join(REPLACEMENTS_RELATIVE_PATH))
}

#[cfg(target_os = "macos")]
pub fn load_text_replacements_from(path: &Path) -> rusqlite::Result<TextReplacements> {
    use rusqlite::{Connection, OpenFlags};

    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(REPLACEMENTS_BUSY_TIMEOUT)?;
    let mut statement = connection.prepare(REPLACEMENTS_QUERY)?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut pairs = Vec::new();
    for row in rows {
        pairs.push(row?);
    }
    Ok(TextReplacements::from_pairs(pairs))
}

#[cfg(target_os = "macos")]
struct CachedReplacements {
    last_checked: Instant,
    db_mtime: Option<SystemTime>,
    wal_mtime: Option<SystemTime>,
    entries: Arc<TextReplacements>,
}

#[cfg(target_os = "macos")]
fn file_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

#[cfg(target_os = "macos")]
pub fn system_text_replacements() -> Arc<TextReplacements> {
    static CACHE: OnceLock<Mutex<Option<CachedReplacements>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    let now = Instant::now();
    let previous = {
        let Ok(guard) = cache.lock() else {
            return Arc::new(TextReplacements::default());
        };
        if let Some(cached) = guard.as_ref()
            && now.duration_since(cached.last_checked) < REPLACEMENTS_RECHECK_INTERVAL
        {
            return Arc::clone(&cached.entries);
        }
        guard.as_ref().map(|cached| {
            (
                cached.db_mtime,
                cached.wal_mtime,
                Arc::clone(&cached.entries),
            )
        })
    };
    let Some(db_path) = text_replacements_db_path() else {
        return previous
            .map(|(_, _, entries)| entries)
            .unwrap_or_else(|| Arc::new(TextReplacements::default()));
    };
    let wal_path = db_path.with_extension("db-wal");
    let db_mtime = file_mtime(&db_path);
    let wal_mtime = file_mtime(&wal_path);
    let (next_db_mtime, next_wal_mtime, entries) = match previous {
        Some((prev_db, prev_wal, prev_entries)) if prev_db == db_mtime && prev_wal == wal_mtime => {
            (prev_db, prev_wal, prev_entries)
        }
        previous => {
            let loaded = if db_mtime.is_some() {
                match load_text_replacements_from(&db_path) {
                    Ok(entries) => Some(Arc::new(entries)),
                    Err(error) => {
                        log::debug!("reading macOS text replacements failed: {error}");
                        None
                    }
                }
            } else {
                Some(Arc::new(TextReplacements::default()))
            };
            match (loaded, previous) {
                (Some(entries), _) => (db_mtime, wal_mtime, entries),
                (None, Some((prev_db, prev_wal, prev_entries))) => {
                    (prev_db, prev_wal, prev_entries)
                }
                (None, None) => (None, None, Arc::new(TextReplacements::default())),
            }
        }
    };
    if let Ok(mut guard) = cache.lock() {
        *guard = Some(CachedReplacements {
            last_checked: now,
            db_mtime: next_db_mtime,
            wal_mtime: next_wal_mtime,
            entries: Arc::clone(&entries),
        });
    }
    entries
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;

    use super::{
        SpellcheckState, SystemSettings, TextReplacements, capitalize_first, double_space_period,
        is_chosen_language, is_sentence_start, needs_correction, should_autocorrect, substitute,
        utf16_range, word_before_boundary,
    };
    use crate::spellcheck::Speller;

    fn dictionary(words: &str) -> spellbook::Dictionary {
        spellbook::Dictionary::new("SET UTF-8\n", words).unwrap()
    }

    #[test]
    fn a_word_right_in_any_chosen_language_is_left_alone() {
        let mut spellcheck = SpellcheckState {
            enabled: true,
            languages: vec!["fr".into(), "en-US".into()],
            ..Default::default()
        };
        assert!(
            !needs_correction("detials", &spellcheck),
            "the dictionaries are not loaded yet"
        );
        spellcheck.speller = Some(Arc::new(Speller::new(vec![
            dictionary("1\nd\u{e9}tails\n"),
            dictionary("2\ndetails\nwhy\n"),
        ])));
        for word in ["details", "why", "Why", "d\u{e9}tails"] {
            assert!(!needs_correction(word, &spellcheck), "{word}");
        }
        assert!(needs_correction("detials", &spellcheck));

        let nothing_chosen = SpellcheckState::default();
        assert!(needs_correction("details", &nothing_chosen));
    }

    #[test]
    fn only_a_chosen_language_corrects() {
        let chosen = ["fr".to_owned(), "en-US".to_owned()];
        for language in ["fr", "fr_CA", "en", "en_GB"] {
            assert!(is_chosen_language(language, &chosen), "{language}");
        }
        assert!(!is_chosen_language("es", &chosen));
        assert!(is_chosen_language("es", &[]));
    }

    fn all_on() -> SystemSettings {
        SystemSettings {
            autocorrect: true,
            auto_capitalize: true,
            double_space_period: true,
            text_replacements: true,
        }
    }

    #[test]
    fn word_before_boundary_extracts_plain_words() {
        assert_eq!(word_before_boundary("hello ", 6), Some(0..5));
        assert_eq!(word_before_boundary("hello, ", 6), Some(0..5));
        assert_eq!(word_before_boundary("(teh ", 5), Some(1..4));
        assert_eq!(word_before_boundary("(teh)", 5), Some(1..4));
        assert_eq!(word_before_boundary("don't ", 6), Some(0..5));
        assert_eq!(word_before_boundary("'quoted ", 8), Some(1..7));
    }

    #[test]
    fn word_before_boundary_skips_excluded_tokens() {
        for text in [
            "https://exampel.com ",
            "www.exampel.com ",
            "mailto:ada@example.com ",
            "file:///tmp/a ",
            "msteams://join ",
            "ada@exampel.com ",
            "@alice ",
            "#general ",
            ":thumbsup:",
            ":unknown:",
            "`teh ",
            "crates/ui/composer ",
            "src\\main.rs ",
            "example.com ",
            "foo_bar ",
            "--teh ",
            "my-pkg-omw ",
            "https:",
            "http:",
            "mailto:",
            "file:",
            "msteams:",
        ] {
            assert_eq!(
                word_before_boundary(text, text.len()),
                None,
                "expected skip for {text:?}"
            );
        }
    }

    #[test]
    fn word_before_boundary_skips_splitting_a_word() {
        assert_eq!(word_before_boundary("hello world", 6), None);
    }

    #[test]
    fn double_space_period_replaces_two_spaces_after_word() {
        assert_eq!(double_space_period("hello  ", 7), Some((5..7, ". ")));
        assert_eq!(double_space_period("hello   ", 8), None);
        assert_eq!(double_space_period("hello.  ", 8), None);
        assert_eq!(double_space_period("https://a.b  ", 13), None);
        assert_eq!(double_space_period("`code  ", 7), None);
        assert_eq!(double_space_period("--help  ", 8), None);
        assert_eq!(double_space_period("  ", 2), None);
        assert_eq!(double_space_period("hello  world", 7), None);
    }

    #[test]
    fn should_autocorrect_respects_acronyms_digits_casing_and_own_words() {
        let own = HashSet::from(["contoso".to_owned()]);
        assert!(should_autocorrect("teh", &own));
        assert!(!should_autocorrect("a", &own));
        assert!(!should_autocorrect("v2", &own));
        assert!(!should_autocorrect("NASA", &own));
        assert!(!should_autocorrect("macOS", &own));
        assert!(!should_autocorrect("getUser", &own));
        assert!(!should_autocorrect("Contoso", &own));
    }

    #[test]
    fn sentence_start_and_capitalization() {
        assert!(is_sentence_start("hello ", 0));
        assert!(is_sentence_start("  hello ", 2));
        assert!(is_sentence_start("(hello ", 1));
        assert!(is_sentence_start("\"hello ", 1));
        assert!(is_sentence_start("hi\nhello ", 3));
        assert!(is_sentence_start("hi.\n  hello ", 6));
        assert!(is_sentence_start("Hi. hello ", 4));
        assert!(is_sentence_start("Hi!  hello ", 5));
        assert!(!is_sentence_start("Hi.hello ", 3));
        assert!(!is_sentence_start("hi there ", 3));
        assert_eq!(capitalize_first("hello"), Some("Hello".to_owned()));
        assert_eq!(capitalize_first("über"), Some("Über".to_owned()));
        assert_eq!(capitalize_first("macOS"), None);
        assert_eq!(capitalize_first("x86"), None);
        assert_eq!(capitalize_first("Hello"), None);
    }

    #[test]
    fn text_replacements_expand_exact_and_title_cased() {
        let replacements = TextReplacements::from_pairs([
            ("omw", "on my way!"),
            ("brb", "be right back"),
            ("o'c", "o'clock"),
        ]);
        assert_eq!(replacements.match_word("omw"), Some("on my way!".into()));
        assert_eq!(replacements.match_word("Omw"), Some("On my way!".into()));
        assert_eq!(replacements.match_word("O'c"), Some("O'clock".into()));
        assert_eq!(replacements.match_word("BRB"), None);
        assert_eq!(replacements.match_word("other"), None);
    }

    #[test]
    fn substitute_orders_expansion_autocorrect_and_capitalization() {
        let own = HashSet::new();
        let replacements = TextReplacements::from_pairs([("omw", "on my way!")]);
        let correct = |text: &str, range: std::ops::Range<usize>| {
            (text.get(range) == Some("teh")).then(|| "the".to_owned())
        };
        assert_eq!(
            substitute("omw ", 4, &[], &own, true, all_on(), &replacements, correct),
            Some((0..3, "on my way!".to_owned()))
        );
        assert_eq!(
            substitute("teh ", 4, &[], &own, true, all_on(), &replacements, correct),
            Some((0..3, "The".to_owned()))
        );
        assert_eq!(
            substitute(
                "say teh ",
                8,
                &[],
                &own,
                true,
                all_on(),
                &replacements,
                correct
            ),
            Some((4..7, "the".to_owned()))
        );
        assert_eq!(
            substitute(
                "say teh ",
                8,
                &[],
                &own,
                false,
                all_on(),
                &replacements,
                correct
            ),
            None
        );
        assert_eq!(
            substitute(
                "say teh ",
                8,
                &[4..7],
                &own,
                true,
                all_on(),
                &replacements,
                correct
            ),
            None
        );
        assert_eq!(
            substitute(
                "hello  ",
                7,
                &[],
                &own,
                false,
                all_on(),
                &replacements,
                correct
            ),
            Some((5..7, ". ".to_owned()))
        );
        assert_eq!(
            substitute(
                "foo  ",
                5,
                &[0..3],
                &own,
                false,
                all_on(),
                &replacements,
                correct
            ),
            None
        );
        assert_eq!(
            substitute(
                "https:",
                6,
                &[],
                &own,
                true,
                all_on(),
                &replacements,
                correct
            ),
            None
        );
    }

    #[test]
    fn utf16_range_accounts_for_non_bmp_characters() {
        let text = "😀 teh ";
        let start = text.find("teh").unwrap();
        assert_eq!(utf16_range(text, start..start + 3), (3, 3));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn load_text_replacements_from_sqlite_reads_active_entries_only() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let connection = rusqlite::Connection::open(file.path()).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE ZTEXTREPLACEMENTENTRY (
                    Z_PK INTEGER PRIMARY KEY,
                    ZWASDELETED INTEGER,
                    ZSHORTCUT VARCHAR,
                    ZPHRASE VARCHAR
                );
                INSERT INTO ZTEXTREPLACEMENTENTRY VALUES (1, 0, 'omw', 'On my way!');
                INSERT INTO ZTEXTREPLACEMENTENTRY VALUES (2, NULL, 'brb', 'Be right back');
                INSERT INTO ZTEXTREPLACEMENTENTRY VALUES (3, 1, 'old', 'Deleted');
                INSERT INTO ZTEXTREPLACEMENTENTRY VALUES (4, 0, NULL, 'Missing shortcut');
                INSERT INTO ZTEXTREPLACEMENTENTRY VALUES (5, 0, 'same', 'same');",
            )
            .unwrap();
        drop(connection);

        let loaded = super::load_text_replacements_from(file.path()).unwrap();
        assert_eq!(loaded.match_word("omw"), Some("On my way!".into()));
        assert_eq!(loaded.match_word("brb"), Some("Be right back".into()));
        assert_eq!(loaded.match_word("old"), None);
        assert_eq!(loaded.match_word("same"), None);
    }
}
