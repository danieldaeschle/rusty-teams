use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::OnceLock;

use store::Store;

const META_KEY: &str = "ui.locale";
const PREFERENCE_KEY: &str = "preference";

/// `Auto` follows the operating system when that language is shipped.
/// `Fixed` is a language code from [`available_locales`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LocalePreference {
    #[default]
    Auto,
    Fixed(&'static str),
}

/// Set again on every language change, so views and state can observe it.
#[derive(Default)]
pub struct ActiveLocale {
    pub preference: LocalePreference,
}

impl gpui_kit::Global for ActiveLocale {}

impl LocalePreference {
    pub fn key(self) -> &'static str {
        match self {
            LocalePreference::Auto => "auto",
            LocalePreference::Fixed(code) => code,
        }
    }

    /// `auto`, a shipped language code, or [`LocalePreference::Auto`] when the code is unknown.
    pub fn from_stored(key: &str) -> LocalePreference {
        let key = key.trim();
        if key.is_empty() || key == "auto" {
            return LocalePreference::Auto;
        }
        match available_locales()
            .iter()
            .copied()
            .find(|code| *code == key)
        {
            Some(code) => LocalePreference::Fixed(code),
            None => LocalePreference::Auto,
        }
    }
}

/// Language codes from `locales/<code>.yml`. English stays first because it is the fallback.
pub fn available_locales() -> &'static [&'static str] {
    static LOCALES: OnceLock<Vec<&'static str>> = OnceLock::new();
    LOCALES.get_or_init(|| {
        let mut locales: Vec<&'static str> = rust_i18n::available_locales!()
            .into_iter()
            .map(|locale| match locale {
                Cow::Borrowed(locale) => locale,
                // Compiled catalogs are `'static`. An owned copy is kept for the process.
                Cow::Owned(locale) => Box::leak(locale.into_boxed_str()),
            })
            .collect();
        locales.sort_by(|left, right| (*left != "en").cmp(&(*right != "en")).then(left.cmp(right)));
        locales
    })
}

/// Name of `code` in that language (`meta.native_name`), or the code when that language has none.
///
/// A missing key falls back to the English catalog, which would label every unnamed language "English".
pub fn native_name(code: &str) -> String {
    let name = rust_i18n::t!("meta.native_name", locale = code).to_string();
    let english = rust_i18n::t!("meta.native_name", locale = "en").to_string();
    display_name(code, &name, &english)
}

fn display_name(code: &str, name: &str, english: &str) -> String {
    if name.is_empty() || name == "meta.native_name" || (code != "en" && name == english) {
        code.to_owned()
    } else {
        name.to_owned()
    }
}

pub fn os_language_tag() -> String {
    sys_locale::get_locale().unwrap_or_else(|| "en".to_owned())
}

pub fn effective_locale(pref: LocalePreference) -> &'static str {
    effective_locale_for(pref, &os_language_tag(), &available_locales())
}

pub(crate) fn effective_locale_for(
    pref: LocalePreference,
    os_tag: &str,
    locales: &[&'static str],
) -> &'static str {
    match pref {
        LocalePreference::Fixed(code) => code,
        LocalePreference::Auto => match_os_locale(os_tag, locales),
    }
}

/// Lookup as in RFC 4647: `zh-Hant-TW` tries `zh-Hant-TW`, then `zh-Hant`, then `zh`.
/// If none of those is shipped, a regional file for the language (`fr` matches `fr-CA`) is used, else English.
fn match_os_locale(os_tag: &str, locales: &[&'static str]) -> &'static str {
    let tag = os_tag.trim().replace('_', "-").to_lowercase();
    let mut candidate = tag.as_str();
    loop {
        if let Some(code) = locales
            .iter()
            .copied()
            .find(|code| code.eq_ignore_ascii_case(candidate))
        {
            return code;
        }
        let Some(index) = candidate.rfind('-') else {
            break;
        };
        candidate = candidate[..index].trim_end_matches("-x");
        if candidate.is_empty() {
            break;
        }
    }
    let mut parts = tag.split('-');
    let language = parts.next().unwrap_or_default();
    // The first regional catalog is zh-CN, even for a Traditional Chinese OS.
    if language == "zh" {
        let preferred = match parts.next() {
            Some("hant" | "hk" | "mo" | "tw") => "zh-TW",
            _ => "zh-CN",
        };
        if locales.contains(&preferred) {
            return preferred;
        }
    }
    let regional = format!("{language}-");
    if let Some(code) = locales
        .iter()
        .copied()
        .find(|code| code.to_lowercase().starts_with(&regional))
    {
        return code;
    }
    locales
        .iter()
        .copied()
        .find(|code| *code == "en")
        .unwrap_or("en")
}

thread_local! {
    /// Set only by [`locale_test_lock`]: the language of the current test thread.
    static THREAD_LOCALE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Whether the interface is laid out from the right in this language, as in Teams.
fn reads_from_right(locale: &str) -> bool {
    matches!(locale.split('-').next(), Some("ar" | "he" | "fa" | "ur"))
}

pub fn apply_locale(locale: &str) {
    let thread_scoped = THREAD_LOCALE.with(|cell| {
        let mut cell = cell.borrow_mut();
        let scoped = cell.is_some();
        if scoped {
            *cell = Some(locale.to_owned());
            gpui_kit::set_mirrored_on_this_thread(Some(reads_from_right(locale)));
        }
        scoped
    });
    // The catalog language of a test thread stays on that thread, so tests that read text
    // without the guard never see another test's language.
    // `gpui_kit` shares the same process-wide `rust_i18n` language, so it is left alone too.
    if !thread_scoped {
        gpui_kit::set_mirrored(reads_from_right(locale));
        rust_i18n::set_locale(locale);
        gpui_kit::component::set_locale(locale);
    }
}

pub fn load(store: &Store) -> LocalePreference {
    store
        .meta(META_KEY)
        .ok()
        .flatten()
        .map(|text| parse(&text))
        .unwrap_or_default()
}

pub fn save(store: &Store, pref: LocalePreference) {
    let _ = store.set_meta(META_KEY, &serialize(pref));
}

fn serialize(pref: LocalePreference) -> String {
    format!("{PREFERENCE_KEY}={}", pref.key())
}

fn parse(text: &str) -> LocalePreference {
    for line in text.lines() {
        if let Some((PREFERENCE_KEY, value)) = line.split_once('=') {
            return LocalePreference::from_stored(value);
        }
    }
    LocalePreference::default()
}

/// The language `tr` reads text in: a test's own language while it holds a [`LocaleTestGuard`].
pub fn active_language() -> String {
    THREAD_LOCALE
        .with(|cell| cell.borrow().clone())
        .unwrap_or_else(|| rust_i18n::locale().to_string())
}

pub fn tr(key: &str) -> String {
    let thread_locale = THREAD_LOCALE.with(|cell| cell.borrow().clone());
    match thread_locale {
        Some(locale) => rust_i18n::t!(key, locale = &locale).to_string(),
        None => rust_i18n::t!(key).to_string(),
    }
}

pub fn tr_args(key: &str, args: &HashMap<String, String>) -> String {
    if args.is_empty() {
        return tr(key);
    }
    let patterns: Vec<&str> = args.keys().map(String::as_str).collect();
    let values: Vec<String> = patterns.iter().map(|name| args[*name].clone()).collect();
    rust_i18n::replace_patterns(&tr(key), &patterns, &values)
}

/// `tr_with("regional.until", &[("time", "14:30")])` for a pattern with `%{time}`.
pub fn tr_with(key: &str, args: &[(&str, &str)]) -> String {
    let (patterns, values): (Vec<&str>, Vec<String>) = args
        .iter()
        .map(|(name, value)| (*name, (*value).to_owned()))
        .unzip();
    rust_i18n::replace_patterns(&tr(key), &patterns, &values)
}

/// [`tr`] for a text that names a shortcut with Ctrl, which is on Cmd on a Mac.
pub fn tr_shortcut(key: &str) -> String {
    platform_keys(&tr(key))
}

/// A text with the names of the keys that this computer has.
pub fn platform_keys(text: &str) -> String {
    if cfg!(target_os = "macos") {
        with_mac_keys(text)
    } else {
        text.replace("Ctrl", &tr("shortcuts.key.ctrl"))
    }
}

fn with_mac_keys(text: &str) -> String {
    text.replace("Ctrl", "Cmd").replace("Strg", "Cmd")
}

/// Separator between an i18n key and a detail payload in `CallUpdate::Notice`.
pub const NOTICE_DETAIL_SEP: char = '\u{1f}';

/// The code of Windows for "access denied", as its errors end with it.
const WINDOWS_ACCESS_DENIED: &str = "0x80070005";
const CAMERA_NOTICES: &str = "calls.notice.camera_";

/// Why a camera does not start. When Windows blocks cameras for desktop apps, its error only says
/// "Access is denied", so this says where to allow it.
pub fn camera_failure(reason: &str) -> String {
    if reason.contains(WINDOWS_ACCESS_DENIED) {
        tr("calls.camera_blocked_by_windows")
    } else {
        reason.to_owned()
    }
}

/// Resolve a call/UI notice payload: a bare key, or a key with up to two details (`%{detail}`,
/// `%{detail2}`) after [`NOTICE_DETAIL_SEP`]. A detail that is itself a `calls.notice.` key is
/// translated first.
pub fn localize_notice(payload: &str) -> String {
    let mut parts = payload.split(NOTICE_DETAIL_SEP);
    let key = parts.next().unwrap_or_default();
    let details: Vec<String> = parts
        .map(|detail| {
            if detail.starts_with("calls.notice.") && !detail.contains(' ') {
                tr(detail)
            } else if key.starts_with(CAMERA_NOTICES) {
                camera_failure(detail)
            } else {
                detail.to_owned()
            }
        })
        .collect();
    match details.as_slice() {
        [] if payload.contains('.') && !payload.contains(char::is_whitespace) => tr(payload),
        [] => payload.to_owned(),
        [first] => tr_with(key, &[("detail", first)]),
        [first, second, ..] => tr_with(key, &[("detail", first), ("detail2", second)]),
    }
}

/// Held by a test that reads or sets the UI language, which then belongs to this thread alone, so
/// such tests run side by side. The guard cannot move to another thread.
#[doc(hidden)]
pub struct LocaleTestGuard {
    _thread: std::marker::PhantomData<*const ()>,
}

impl Drop for LocaleTestGuard {
    fn drop(&mut self) {
        THREAD_LOCALE.with(|cell| *cell.borrow_mut() = None);
        gpui_kit::set_mirrored_on_this_thread(None);
    }
}

/// Gives the test its own language, starting in English. Nothing waits for another test.
#[doc(hidden)]
pub fn locale_test_lock() -> LocaleTestGuard {
    let held = THREAD_LOCALE.with(|cell| cell.replace(Some("en".to_owned())));
    assert!(held.is_none(), "this test already holds its language");
    LocaleTestGuard {
        _thread: std::marker::PhantomData,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::*;
    use tempfile::tempdir;

    const SHIPPED: [&str; 2] = ["de", "en"];

    /// One map of dotted keys per `locales/<code>.yml`.
    fn catalogs() -> BTreeMap<String, BTreeMap<String, String>> {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("locales");
        let mut paths: Vec<_> = std::fs::read_dir(&root)
            .expect("locales")
            .map(|entry| entry.expect("locale entry").path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "yml"))
            .collect();
        paths.sort();
        paths
            .into_iter()
            .map(|path| {
                let code = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .expect("locale code")
                    .to_owned();
                let text = std::fs::read_to_string(&path).expect("read locale");
                (code, flatten_catalog(&text))
            })
            .collect()
    }

    fn flatten_catalog(text: &str) -> BTreeMap<String, String> {
        let lines: Vec<&str> = text.lines().collect();
        let mut index = 0;
        let entries = parse_map(&lines, &mut index, 0);
        let mut flat = BTreeMap::new();
        flatten_into("", &entries, &mut flat);
        flat
    }

    enum Node {
        Map(Vec<(String, Node)>),
        Value(String),
    }

    fn parse_map(lines: &[&str], index: &mut usize, indent: usize) -> Vec<(String, Node)> {
        let mut entries = Vec::new();
        while *index < lines.len() {
            let raw = lines[*index];
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                *index += 1;
                continue;
            }
            let current = raw.len() - raw.trim_start().len();
            if current < indent {
                break;
            }
            assert_eq!(current, indent, "unexpected indent in {raw}");
            let (key, rest) = trimmed.split_once(':').expect("key");
            let rest = rest.trim();
            *index += 1;
            let node = if rest.is_empty() {
                Node::Map(parse_map(lines, index, indent + 2))
            } else {
                Node::Value(unquote(rest))
            };
            entries.push((unquote(key.trim()), node));
        }
        entries
    }

    fn flatten_into(prefix: &str, entries: &[(String, Node)], out: &mut BTreeMap<String, String>) {
        for (key, node) in entries {
            if prefix.is_empty() && key.starts_with('_') {
                continue;
            }
            let full = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            match node {
                Node::Value(value) => {
                    out.insert(full, value.clone());
                }
                Node::Map(children) => flatten_into(&full, children, out),
            }
        }
    }

    fn unquote(raw: &str) -> String {
        if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
            return raw[1..raw.len() - 1]
                .replace("\\\"", "\"")
                .replace("\\\\", "\\");
        }
        if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
            return raw[1..raw.len() - 1].replace("''", "'");
        }
        raw.to_owned()
    }

    fn placeholders(text: &str) -> Vec<&str> {
        let mut names = Vec::new();
        let mut rest = text;
        while let Some(start) = rest.find("%{") {
            let after = &rest[start + 2..];
            let Some(end) = after.find('}') else {
                break;
            };
            names.push(&after[..end]);
            rest = &after[end + 1..];
        }
        names
    }

    /// The texts that `tr_shortcut` and `platform_keys` change.
    #[test]
    fn a_mac_reads_cmd_in_every_language() {
        const KEYS: [&str; 11] = [
            "sidebar.new_chat_shortcut",
            "sidebar.filter.show_shortcut",
            "composer.format.bold",
            "composer.format.italic",
            "composer.format.underline",
            "composer.format.link",
            "image_viewer.zoom_in",
            "image_viewer.zoom_out",
            "image_viewer.copy_image",
            "image_viewer.save_as",
            "settings.account.enter_new_line",
        ];
        let catalogs = catalogs();
        for key in KEYS {
            assert!(catalogs["en"].contains_key(key), "{key}");
            for (code, text) in catalogs
                .iter()
                .filter_map(|(code, c)| Some((code, c.get(key)?)))
            {
                let shown = with_mac_keys(text);
                assert!(shown.contains("Cmd"), "{code}: {shown}");
                assert!(
                    !shown.contains("Ctrl") && !shown.contains("Strg"),
                    "{code}: {shown}"
                );
            }
        }
    }

    #[test]
    fn calendar_strings_exist_in_english_and_german() {
        const PREFIXES: [&str; 5] = [
            "calendar.view.",
            "calendar.weekday.",
            "calendar.weekday_short.",
            "calendar.month.",
            "settings.calendar.",
        ];
        let catalogs = catalogs();
        let covered: Vec<_> = catalogs["en"]
            .keys()
            .filter(|key| PREFIXES.iter().any(|prefix| key.starts_with(prefix)))
            .collect();
        assert!(
            covered.len() > 60,
            "only {} calendar keys found",
            covered.len()
        );
        let missing: Vec<_> = covered
            .iter()
            .filter(|key| !catalogs["de"].contains_key(key.as_str()))
            .collect();
        assert!(missing.is_empty(), "missing de: {missing:?}");
    }

    #[test]
    fn every_key_resolves_in_english_german_and_french() {
        let _guard = locale_test_lock();
        let catalogs = catalogs();
        assert!(
            catalogs["en"].len() > 500,
            "only {} keys found",
            catalogs["en"].len()
        );
        for locale in ["en", "de", "fr"] {
            apply_locale(locale);
            let raw: Vec<_> = catalogs[locale]
                .keys()
                .filter(|key| tr(key) == key.as_str())
                .collect();
            assert!(raw.is_empty(), "{locale} shows raw keys: {raw:?}");
        }
        apply_locale("en");
    }

    #[test]
    fn a_test_language_stays_on_its_thread() {
        let _guard = locale_test_lock();
        apply_locale("de");
        assert_eq!(tr("common.cancel"), "Abbrechen");
        // A test that holds no guard reads the process-wide language, which stays English.
        let elsewhere = std::thread::spawn(|| tr("common.cancel")).join().unwrap();
        assert_eq!(elsewhere, "Cancel");
    }

    #[test]
    fn two_tests_hold_a_language_of_their_own_at_once() {
        let _guard = locale_test_lock();
        apply_locale("de");
        assert_eq!(tr("common.cancel"), "Abbrechen");
        let (sender, answer) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _guard = locale_test_lock();
            apply_locale("fr");
            let _ = sender.send(tr("common.cancel"));
        });
        let elsewhere = answer.recv_timeout(std::time::Duration::from_secs(10));
        assert_eq!(elsewhere.as_deref(), Ok("Annuler"));
        assert_eq!(tr("common.cancel"), "Abbrechen");
    }

    fn rust_sources(directory: &std::path::Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(directory).expect("source dir") {
            let entry = entry.expect("source entry");
            let path = entry.path();
            if entry.file_type().expect("source file type").is_dir() {
                if path.file_name().is_some_and(|name| name != "target") {
                    rust_sources(&path, out);
                }
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }

    fn literal_tr_keys(source: &str) -> Vec<String> {
        let mut keys = Vec::new();
        for call in ["tr(", "tr_with(", "tr_args(", "tr_shortcut("] {
            for (start, _) in source.match_indices(call) {
                let preceded_by_identifier = source[..start]
                    .chars()
                    .next_back()
                    .is_some_and(|previous| previous.is_alphanumeric() || previous == '_');
                if preceded_by_identifier {
                    continue;
                }
                let Some(literal) = source[start + call.len()..].trim_start().strip_prefix('"')
                else {
                    continue;
                };
                let Some(key) = literal.split('"').next() else {
                    continue;
                };
                let is_key = key.contains('.')
                    && key.chars().all(|c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.'
                    });
                if is_key {
                    keys.push(key.to_owned());
                }
            }
        }
        keys
    }

    #[test]
    fn every_literal_key_in_code_exists_in_english() {
        const DELIBERATELY_MISSING: [&str; 1] = ["catalog.does_not_exist_yet"];
        let english = &catalogs()["en"];
        let crates = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut sources = Vec::new();
        rust_sources(&crates, &mut sources);
        let mut missing = Vec::new();
        for path in sources {
            let source = std::fs::read_to_string(&path).expect("read source");
            for key in literal_tr_keys(&source) {
                if !english.contains_key(&key) && !DELIBERATELY_MISSING.contains(&key.as_str()) {
                    let relative = path.strip_prefix(&crates).unwrap_or(&path);
                    missing.push(format!("{key} ({})", relative.display()));
                }
            }
        }
        missing.sort();
        missing.dedup();
        assert!(missing.is_empty(), "keys missing from en.yml: {missing:#?}");
    }

    /// Languages that still lack keys, which then show in English. Every other language has
    /// every key of `en.yml`, so a change that adds a key translates it into each of them. Once
    /// a language here is complete, the test below asks to take it off, and it stays complete.
    const PARTIAL_LOCALES: [&str; 3] = ["es", "ja", "nl"];

    #[test]
    fn locale_files_share_placeholders_and_complete_languages_stay_complete() {
        let catalogs = catalogs();
        let english = &catalogs["en"];
        for code in PARTIAL_LOCALES {
            assert!(catalogs.contains_key(code), "no locale file for {code}");
        }
        for (code, keys) in &catalogs {
            if code == "en" {
                continue;
            }
            let extra: Vec<_> = keys
                .keys()
                .filter(|key| !english.contains_key(*key))
                .collect();
            assert!(extra.is_empty(), "{code} has unknown keys: {extra:?}");
            let missing: Vec<_> = english
                .keys()
                .filter(|key| !keys.contains_key(*key))
                .collect();
            if PARTIAL_LOCALES.contains(&code.as_str()) {
                assert!(
                    !missing.is_empty(),
                    "{code} has every key now: take it off PARTIAL_LOCALES so it stays complete"
                );
            } else {
                assert!(
                    missing.is_empty(),
                    "{code} is missing keys, add them to locales/{code}.yml: {missing:#?}"
                );
            }
            if code == "de" || code.starts_with("de-") {
                let sharp_s: Vec<_> = keys
                    .iter()
                    .filter(|(_, value)| value.contains('ß'))
                    .map(|(key, _)| key.as_str())
                    .collect();
                assert!(sharp_s.is_empty(), "{code} uses ß: {sharp_s:?}");
            }
            let own_name = keys
                .get("meta.native_name")
                .map(String::as_str)
                .unwrap_or("");
            assert!(!own_name.is_empty(), "{code} needs meta.native_name");
            if code != "en" {
                assert_ne!(
                    own_name,
                    english
                        .get("meta.native_name")
                        .map(String::as_str)
                        .unwrap_or(""),
                    "{code} meta.native_name must be that language's own name"
                );
            }
            for (key, value) in keys {
                let mut actual = placeholders(value);
                actual.sort_unstable();
                let mut expected = placeholders(&english[key]);
                expected.sort_unstable();
                assert_eq!(actual, expected, "{code} {key}");
            }
        }
    }

    #[test]
    fn shipped_languages_match_locale_files() {
        let mut files: Vec<_> = catalogs().into_keys().collect();
        files.sort();
        let mut shipped: Vec<_> = available_locales()
            .iter()
            .copied()
            .map(str::to_owned)
            .collect();
        shipped.sort();
        assert_eq!(shipped, files);
        assert_eq!(native_name("en"), "English");
        assert_eq!(native_name("de"), "Deutsch");
        assert_eq!(display_name("fr", "English", "English"), "fr");
        assert_eq!(display_name("fr", "Français", "English"), "Français");
        assert_eq!(display_name("en", "English", "English"), "English");
    }

    #[test]
    fn ui_locale_effective_prefers_explicit_english_and_german() {
        let _guard = locale_test_lock();
        assert_eq!(
            effective_locale_for(LocalePreference::Fixed("en"), "de-DE", &SHIPPED),
            "en"
        );
        assert_eq!(
            effective_locale_for(LocalePreference::Fixed("de"), "en-US", &SHIPPED),
            "de"
        );
    }

    #[test]
    fn ui_locale_effective_auto_follows_os_tag() {
        let _guard = locale_test_lock();
        assert_eq!(
            effective_locale_for(LocalePreference::Auto, "de-DE", &SHIPPED),
            "de"
        );
        assert_eq!(
            effective_locale_for(LocalePreference::Auto, "de", &SHIPPED),
            "de"
        );
        assert_eq!(
            effective_locale_for(LocalePreference::Auto, "en-US", &SHIPPED),
            "en"
        );
        assert_eq!(
            effective_locale_for(LocalePreference::Auto, "fr-FR", &SHIPPED),
            "en"
        );
    }

    #[test]
    fn ui_locale_auto_picks_a_shipped_language() {
        let locales = ["de", "en", "fr"];
        assert_eq!(
            effective_locale_for(LocalePreference::Auto, "fr-CH", &locales),
            "fr"
        );
        assert_eq!(
            effective_locale_for(LocalePreference::Auto, "fr", &locales),
            "fr"
        );
        assert_eq!(
            effective_locale_for(LocalePreference::Fixed("fr"), "de-DE", &locales),
            "fr"
        );
        let regional = ["en", "fr-CA"];
        assert_eq!(
            effective_locale_for(LocalePreference::Auto, "fr-CH", &regional),
            "fr-CA"
        );
        let chinese = ["en", "zh-Hans", "zh-Hant"];
        assert_eq!(
            effective_locale_for(LocalePreference::Auto, "zh-Hant-TW", &chinese),
            "zh-Hant"
        );
        assert_eq!(
            effective_locale_for(LocalePreference::Auto, "zh-Hans-CN", &chinese),
            "zh-Hans"
        );
    }

    #[test]
    fn auto_keeps_the_chinese_script_with_regional_catalogs() {
        let locales = ["en", "zh-CN", "zh-TW"];
        for tag in ["zh-CN", "zh-Hans", "zh-Hans-TW", "zh-SG", "zh"] {
            assert_eq!(match_os_locale(tag, &locales), "zh-CN", "{tag}");
        }
        for tag in ["zh-TW", "zh-Hant", "zh_Hant_TW", "zh-HK", "zh-MO"] {
            assert_eq!(match_os_locale(tag, &locales), "zh-TW", "{tag}");
        }
    }

    #[test]
    fn ui_locale_load_save_roundtrip_in_store() {
        let _guard = locale_test_lock();
        let store = Store::open_in_memory().expect("in-memory store");
        assert_eq!(load(&store), LocalePreference::Auto);
        save(&store, LocalePreference::Fixed("de"));
        assert_eq!(load(&store), LocalePreference::Fixed("de"));
        save(&store, LocalePreference::Fixed("en"));
        assert_eq!(load(&store), LocalePreference::Fixed("en"));
    }

    #[test]
    fn ui_locale_persists_via_tempfile_store() {
        let _guard = locale_test_lock();
        let directory = tempdir().expect("tempdir");
        let path = directory.path().join("locale.sqlite3");
        let store = Store::open(&path).expect("store on disk");
        save(&store, LocalePreference::Fixed("de"));
        drop(store);
        let store = Store::open(&path).expect("reopen store");
        assert_eq!(load(&store), LocalePreference::Fixed("de"));
    }

    #[test]
    fn ui_locale_unknown_preference_falls_back_to_auto() {
        let _guard = locale_test_lock();
        let store = Store::open_in_memory().expect("in-memory store");
        let _ = store.set_meta(META_KEY, "preference=zz");
        assert_eq!(load(&store), LocalePreference::Auto);
    }

    #[test]
    fn ui_locale_tr_resolves_catalog_in_en_and_de() {
        let _guard = locale_test_lock();
        apply_locale("en");
        assert_eq!(tr("common.cancel"), "Cancel");
        assert_eq!(tr("sidebar.delete_section"), "Remove section");
        apply_locale("de");
        assert_eq!(tr("common.cancel"), "Abbrechen");
        assert_eq!(tr("sidebar.delete_section"), "Abschnitt entfernen");
    }

    #[test]
    fn help_signed_in_status_resolves_in_all_three_languages() {
        let _guard = locale_test_lock();
        for (locale, yes, no) in [
            ("en", "Yes", "No"),
            ("de", "Ja", "Nein"),
            ("fr", "Oui", "Non"),
        ] {
            apply_locale(locale);
            assert_eq!(tr("settings.help.yes"), yes);
            assert_eq!(tr("settings.help.no"), no);
        }
    }

    #[test]
    fn ui_locale_tr_args_substitutes_detail() {
        let _guard = locale_test_lock();
        apply_locale("en");
        let mut args = HashMap::new();
        args.insert("detail".to_owned(), "timeout".to_owned());
        assert_eq!(
            tr_args("notice.generic_detail", &args),
            "Something went wrong: timeout"
        );
    }

    #[test]
    fn ui_locale_notice_localizes_call_on_hold_in_de() {
        let _guard = locale_test_lock();
        apply_locale("de");
        let localized = localize_notice("calls.notice.on_hold");
        assert_eq!(localized, "Setzen Sie den Anruf zuerst fort");
    }

    #[test]
    fn a_notice_with_two_details_names_both() {
        let _guard = locale_test_lock();
        apply_locale("en");
        assert_eq!(
            localize_notice(
                "calls.notice.device_disconnected_using\u{1f}Headset\u{1f}Built-in Speakers"
            ),
            "Headset disconnected. Using Built-in Speakers."
        );
        assert_eq!(
            localize_notice("calls.notice.device_disconnected\u{1f}Headset"),
            "Headset disconnected."
        );
        assert_eq!(
            localize_notice("calls.notice.sharing_start\u{1f}calls.notice.on_hold"),
            format!("Sharing could not start: {}", tr("calls.notice.on_hold"))
        );
        assert_eq!(localize_notice("Plain text. Stays."), "Plain text. Stays.");
        let blocked = "Could not open device 0: Access is denied. (0x80070005)";
        assert_eq!(
            localize_notice(&format!("calls.notice.camera_start\u{1f}{blocked}")),
            format!(
                "Camera could not start: {}",
                tr("calls.camera_blocked_by_windows")
            )
        );
        assert!(
            localize_notice(&format!("calls.notice.sharing_start\u{1f}{blocked}"))
                .contains("Access is denied")
        );
    }

    #[test]
    fn ui_locale_sidebar_and_status_menu_in_de() {
        let _guard = locale_test_lock();
        apply_locale("de");
        assert_eq!(tr("sidebar.quick_views"), "Schnellansichten");
        assert_eq!(tr("status_menu.view_account"), "Konto anzeigen");
        assert_eq!(tr("shell.settings_and_more"), "Einstellungen und mehr");
    }

    #[test]
    fn ui_locale_auth_banner_and_splash_keys() {
        let _guard = locale_test_lock();
        apply_locale("en");
        assert_eq!(tr("auth.banner.connecting"), "Connecting...");
        assert_ne!(tr("auth.banner.connecting"), "auth.banner.connecting");
        apply_locale("de");
        assert!(tr("auth.banner.connecting").contains("Verbindung"));
        assert!(tr("auth.splash.awaiting_browser").contains("Browser"));
    }

    #[test]
    fn ui_locale_tray_keys_resolve() {
        let _guard = locale_test_lock();
        apply_locale("en");
        assert_eq!(tr("tray.open"), "Open");
        assert_eq!(tr("tray.quit"), "Quit");
        assert_eq!(tr("tray.hide_icon"), "Hide this icon");
        assert_eq!(tr("tray.notifications"), "Notifications");
        apply_locale("de");
        assert_eq!(tr("tray.notifications"), "Benachrichtigungen");
    }

    #[test]
    fn ui_locale_notify_action_keys_resolve() {
        let _guard = locale_test_lock();
        apply_locale("en");
        assert_eq!(tr("notify.mark_read"), "Mark as read");
        assert_eq!(tr("notify.reply"), "Reply");
        assert_eq!(tr("notify.decline"), "Decline");
        assert_eq!(tr("notify.accept"), "Accept");
        assert_eq!(tr("notify.audio"), "Audio");
        assert_eq!(tr("notify.video"), "Video");
        assert_eq!(tr("notify.join"), "Join");
        assert_eq!(tr("notify.snooze"), "Snooze");
        apply_locale("de");
        assert_eq!(tr("notify.mark_read"), "Als gelesen markieren");
        assert_eq!(tr("notify.reply"), "Antworten");
        assert_eq!(tr("notify.decline"), "Ablehnen");
        assert_eq!(tr("notify.accept"), "Annehmen");
        assert_eq!(tr("notify.audio"), "Audio");
        assert_eq!(tr("notify.video"), "Video");
        assert_eq!(tr("notify.join"), "Teilnehmen");
        assert_eq!(tr("notify.snooze"), "Schlummern");
    }

    #[test]
    fn ui_locale_fallback_missing_key_returns_english_or_key() {
        let _guard = locale_test_lock();
        apply_locale("de");
        assert_eq!(tr("common.cancel"), "Abbrechen");
        let missing = tr("catalog.does_not_exist_yet");
        assert!(!missing.is_empty());
    }
}
