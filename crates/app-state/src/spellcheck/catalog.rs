pub struct Language {
    pub code: &'static str,
    pub name: &'static str,
    pub remote: &'static str,
    pub system: &'static [&'static str],
}

const fn language(
    code: &'static str,
    name: &'static str,
    remote: &'static str,
    system: &'static [&'static str],
) -> Language {
    Language {
        code,
        name,
        remote,
        system,
    }
}

pub const LANGUAGES: &[Language] = &[
    language("bg", "Български", "bg", &["bg_BG"]),
    language("ca", "Català", "ca", &["ca_ES", "ca"]),
    language("cs", "Čeština", "cs", &["cs_CZ"]),
    language("da", "Dansk", "da", &["da_DK"]),
    language("de", "Deutsch", "de", &["de_DE", "de_DE_frami"]),
    language(
        "de-AT",
        "Deutsch (Österreich)",
        "de-AT",
        &["de_AT", "de_AT_frami"],
    ),
    language(
        "de-CH",
        "Deutsch (Schweiz)",
        "de-CH",
        &["de_CH", "de_CH_frami"],
    ),
    language("el", "Ελληνικά", "el", &["el_GR"]),
    language("en-US", "English (US)", "en", &["en_US"]),
    language("en-GB", "English (UK)", "en-GB", &["en_GB"]),
    language("en-AU", "English (Australia)", "en-AU", &["en_AU"]),
    language("en-CA", "English (Canada)", "en-CA", &["en_CA"]),
    language("es", "Español", "es", &["es_ES", "es"]),
    language("es-MX", "Español (México)", "es-MX", &["es_MX"]),
    language("et", "Eesti", "et", &["et_EE"]),
    language("fr", "Français", "fr", &["fr_FR", "fr"]),
    language("hr", "Hrvatski", "hr", &["hr_HR"]),
    language("hu", "Magyar", "hu", &["hu_HU"]),
    language("it", "Italiano", "it", &["it_IT"]),
    language("lt", "Lietuvių", "lt", &["lt_LT"]),
    language("lv", "Latviešu", "lv", &["lv_LV"]),
    language("nb", "Norsk bokmål", "nb", &["nb_NO"]),
    language("nl", "Nederlands", "nl", &["nl_NL", "nl"]),
    language("pl", "Polski", "pl", &["pl_PL"]),
    language("pt-BR", "Português (Brasil)", "pt", &["pt_BR"]),
    language("pt-PT", "Português (Portugal)", "pt-PT", &["pt_PT"]),
    language("ro", "Română", "ro", &["ro_RO"]),
    language("ru", "Русский", "ru", &["ru_RU"]),
    language("sk", "Slovenčina", "sk", &["sk_SK"]),
    language("sl", "Slovenščina", "sl", &["sl_SI"]),
    language("sr", "Српски", "sr", &["sr_RS"]),
    language("sv", "Svenska", "sv", &["sv_SE"]),
    language("tr", "Türkçe", "tr", &["tr_TR"]),
    language("uk", "Українська", "uk", &["uk_UA"]),
    language("vi", "Tiếng Việt", "vi", &["vi_VN"]),
];

pub fn find(code: &str) -> Option<&'static Language> {
    LANGUAGES.iter().find(|language| language.code == code)
}

pub fn native_name(code: &str) -> &str {
    find(code).map_or(code, |language| language.name)
}

pub fn match_tag(tag: &str) -> Option<&'static str> {
    let tag = tag.replace('_', "-");
    let tag = tag.split(['.', '@']).next().unwrap_or_default();
    if let Some(language) = LANGUAGES
        .iter()
        .find(|language| language.code.eq_ignore_ascii_case(tag))
    {
        return Some(language.code);
    }
    let primary = tag
        .split('-')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if primary.is_empty() {
        return None;
    }
    LANGUAGES
        .iter()
        .find(|language| language.code == primary)
        .or_else(|| {
            LANGUAGES
                .iter()
                .find(|language| language.code.split('-').next() == Some(primary.as_str()))
        })
        .map(|language| language.code)
}

pub fn default_languages(tags: &[&str]) -> Vec<String> {
    let mut codes: Vec<String> = Vec::new();
    for code in tags.iter().filter_map(|tag| match_tag(tag)) {
        if !codes.iter().any(|known| known == code) {
            codes.push(code.to_owned());
        }
    }
    codes
}

#[cfg(test)]
mod tests {
    use super::{default_languages, match_tag, native_name};

    #[test]
    fn os_tags_map_to_dictionary_languages() {
        assert_eq!(match_tag("pl_PL.UTF-8"), Some("pl"));
        assert_eq!(match_tag("en-GB"), Some("en-GB"));
        assert_eq!(match_tag("en"), Some("en-US"));
        assert_eq!(match_tag("pt_BR"), Some("pt-BR"));
        assert_eq!(match_tag("de-LI"), Some("de"));
        assert_eq!(match_tag("C"), None);
        assert_eq!(match_tag(""), None);
    }

    #[test]
    fn defaults_keep_order_and_drop_duplicates() {
        assert_eq!(default_languages(&["pl-PL", "en", "pl"]), ["pl", "en-US"]);
    }

    #[test]
    fn unknown_codes_show_as_they_are() {
        assert_eq!(native_name("pl"), "Polski");
        assert_eq!(native_name("xx"), "xx");
    }
}
