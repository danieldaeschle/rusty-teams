pub struct Language {
    pub code: &'static str,
    pub name: &'static str,
    pub remote: &'static str,
    pub system: &'static [&'static str],
    pub sha256: [&'static str; 2],
}

const fn language(
    code: &'static str,
    name: &'static str,
    remote: &'static str,
    system: &'static [&'static str],
    sha256: [&'static str; 2],
) -> Language {
    Language {
        code,
        name,
        remote,
        system,
        sha256,
    }
}

pub const LANGUAGES: &[Language] = &[
    language(
        "bg",
        "Български",
        "bg",
        &["bg_BG"],
        [
            "cb6bfc56d6b1e70c812061086d7ec5ad6aaf6d35acd927a035f1cee0188ea477",
            "44408b1ee50301e8f9a133b0ec92565bb8be49818c444d91821876d447f58906",
        ],
    ),
    language(
        "ca",
        "Català",
        "ca",
        &["ca_ES", "ca"],
        [
            "bfc7d8412c9450ec63e00d13f2153191a11d04868b14d51cf6c50eace71efdb2",
            "e272aeff4b2d1a92b428a22b52c685292d04936e34dfe7786e27539175cbef2e",
        ],
    ),
    language(
        "cs",
        "Čeština",
        "cs",
        &["cs_CZ"],
        [
            "175e02acb4786042a9c87e3cb6d3746e3a5b3079752118c2d4f0bb2c756ce72b",
            "bbc0a495671c29337279182799e171c173a21ae8968c89dd0fb7c713b40c7832",
        ],
    ),
    language(
        "da",
        "Dansk",
        "da",
        &["da_DK"],
        [
            "cb5ef704de0ab8575c883c97981d5d242260c7ebe47b28c15c205443aca15976",
            "9a12345e1881c96f18cc460dbd062e47509571d5f2a2a9bf041da169856dc19e",
        ],
    ),
    language(
        "de",
        "Deutsch",
        "de",
        &["de_DE", "de_DE_frami"],
        [
            "57fdd1b16aac2131003c91e0cf2a488becb970382a402a9ce089307301cb3ef0",
            "b5c781a0cf6f285fb6b9b8ab02fbea104b987104a1efdda8a835837e89e3ec77",
        ],
    ),
    language(
        "de-AT",
        "Deutsch (Österreich)",
        "de-AT",
        &["de_AT", "de_AT_frami"],
        [
            "04ebc966a0b1130d8fc62886bb801e77bf7d6a11accf205954c364d3c0c68864",
            "02cbbeb74af85497b861b5782413b6c8c8ffab5c9423ef2e92265599b9359870",
        ],
    ),
    language(
        "de-CH",
        "Deutsch (Schweiz)",
        "de-CH",
        &["de_CH", "de_CH_frami"],
        [
            "11d773a903ece02c71b5094d71dcf3afe27cad0383cfe063fddbde26b8443785",
            "abb1abcc1951abba255d4e6289e5d44293338ae29d1331dea16c75bd89a43e1c",
        ],
    ),
    language(
        "el",
        "Ελληνικά",
        "el",
        &["el_GR"],
        [
            "5d2e3580af6d3523ac4470335a4b05968e59dddc58e1a7f2b260c81342e80063",
            "f08daefb302600beb1b345e4fd77f4ecf6617aa080a72efe6ae7eec0ad5b2ac7",
        ],
    ),
    language(
        "en-US",
        "English (US)",
        "en",
        &["en_US"],
        [
            "8ae1f19d4840d957728ad90555d5a8dff6cc5c046279c95ff0c00fc0a0136c7b",
            "f0b1a234bd178bdd01875b2a392a9647f888b8fe879f79c52aae62c2759b3647",
        ],
    ),
    language(
        "en-GB",
        "English (UK)",
        "en-GB",
        &["en_GB"],
        [
            "8ae1f19d4840d957728ad90555d5a8dff6cc5c046279c95ff0c00fc0a0136c7b",
            "869fe17ba4ee4b5401c60a666ee2d6a3dcc237f460b7294435df1cc6a799aa57",
        ],
    ),
    language(
        "en-AU",
        "English (Australia)",
        "en-AU",
        &["en_AU"],
        [
            "8ae1f19d4840d957728ad90555d5a8dff6cc5c046279c95ff0c00fc0a0136c7b",
            "aa07c46571f306b79fc1bc534357ed357af15687381b26f891ba66e8a2caed89",
        ],
    ),
    language(
        "en-CA",
        "English (Canada)",
        "en-CA",
        &["en_CA"],
        [
            "8ae1f19d4840d957728ad90555d5a8dff6cc5c046279c95ff0c00fc0a0136c7b",
            "53096689870246a78fa408b1e7a8c49bc140bd466a84a384cfb509445fff7173",
        ],
    ),
    language(
        "es",
        "Español",
        "es",
        &["es_ES", "es"],
        [
            "892039d59db11d747061b81c3a92a52d48ba0e055b5835af1943cbd3c2fba85b",
            "907f786a8ceb3456722b20ad91dd4dbe99c5c16e45015ea63155e36f26b06d2c",
        ],
    ),
    language(
        "es-MX",
        "Español (México)",
        "es-MX",
        &["es_MX"],
        [
            "4dc9ddafc140e0fc27a40fe808ff3d77138e12bf3db5748832f03d780aadecfa",
            "bfb17f2e285505fbe7a2d8c1785906e7ed2cd7f6fd6182afb9d8ac0e7e16d202",
        ],
    ),
    language(
        "et",
        "Eesti",
        "et",
        &["et_EE"],
        [
            "f568a1003d9d49d377e87e35a4b712a243b4490ef0647992c85169d46ed948e3",
            "237ff31093ec03c7f992919b8e7c9a4d3df90cdef9859edab571ebff42c9f5e8",
        ],
    ),
    language(
        "fr",
        "Français",
        "fr",
        &["fr_FR", "fr"],
        [
            "05a735d34c912e4e381ff08ee7c747923ccf5cf9dca81d8467982fa1ca51c2b7",
            "984e933237bc1224a48f42828233be9b03228260ef67aa8e2bdddcd03a26230d",
        ],
    ),
    language(
        "hr",
        "Hrvatski",
        "hr",
        &["hr_HR"],
        [
            "230a7f0ca65159ecf8f3eea4afd79f7436415e83129b1d6b2424892074d8194d",
            "fb436f3a758cd4faf9ef4cd5c2e6e2a1e3abe535ee183095a2f59fd18dad0731",
        ],
    ),
    language(
        "hu",
        "Magyar",
        "hu",
        &["hu_HU"],
        [
            "da5cecde3c1afb67990030f1ffe8fb9859983c9305fc207abeb5475f8f002237",
            "3ac7aa0a100cabadddb4ace6c72ea3dcd6a5535aef63c8bf94f14073a71decd5",
        ],
    ),
    language(
        "it",
        "Italiano",
        "it",
        &["it_IT"],
        [
            "5770cd3e16d494c045b4a9a4a9fcd7962577e642d0384a7129c020a12cdd2c79",
            "b1348fbdb6f441ea9dd7e33b2cfcb96ead39ccd5e48bf894972774cd5aa86abb",
        ],
    ),
    language(
        "lt",
        "Lietuvių",
        "lt",
        &["lt_LT"],
        [
            "79c6f8304490d1c8b27ec93e509b2f635d9bb21d45a2d41c15162b18c8ff897c",
            "a751750b040623cf408cf1a3b6f6336141b55ac9519e54068dbeaa52eb395ccd",
        ],
    ),
    language(
        "lv",
        "Latviešu",
        "lv",
        &["lv_LV"],
        [
            "a11f646c6905d6c96f3218ada4a6cf84129c9e6169720ac1a17f1707940a2890",
            "bf7d054e28bc5e44df19410f3ed9d5fd8d6a4d8c051676650388c4e8d65c3148",
        ],
    ),
    language(
        "nb",
        "Norsk bokmål",
        "nb",
        &["nb_NO"],
        [
            "515a1e5f32ffa555d253c827830420dc5bb1d9a59ea9f720729acb0874c6a8c3",
            "e97fdf7f441b3c46e1d0761a8ad25fa1883d0977d70ea8cb04751cb1c47fa10e",
        ],
    ),
    language(
        "nl",
        "Nederlands",
        "nl",
        &["nl_NL", "nl"],
        [
            "b430d9cf5f4170d9e5072397927e1402b34aa877d1f4c8fbc00dab6370d87312",
            "be192fdc36efd39dde0fb9a5a113143e0a906782e81ed68a74a710edced378d0",
        ],
    ),
    language(
        "pl",
        "Polski",
        "pl",
        &["pl_PL"],
        [
            "de7b54a8fa37562d58b481cf3d87a63e3dcc2d74021f6403eb0e4f5df9ecc225",
            "74b6155391025419967c26913541b55b36d58e80b1028037d4a0b8ddcb18d0b7",
        ],
    ),
    language(
        "pt-BR",
        "Português (Brasil)",
        "pt",
        &["pt_BR"],
        [
            "a9f3621b94eb4d6838474bf9982027758e77dcb248815f49409b1a4a477dbd27",
            "32e2edd83541d58613bcc83ef731a79aadf85ed57e977a16c6b5f711a7a36cee",
        ],
    ),
    language(
        "pt-PT",
        "Português (Portugal)",
        "pt-PT",
        &["pt_PT"],
        [
            "975a209fcc892cb382fa5f34a28c391a39668661ce373ae071287809c5fcae24",
            "fcac21564163586df74ba88cde362bb75560548b35bcaa780558c8f97f43de04",
        ],
    ),
    language(
        "ro",
        "Română",
        "ro",
        &["ro_RO"],
        [
            "3ee127a667bdec829faee546ae32033e8f10f7c63117f9b572ef03ad9df2b76b",
            "c26a9356f598a0ae89e7be650f6bdd9ba70acce66b41d7ab14c0c68639b6ed33",
        ],
    ),
    language(
        "ru",
        "Русский",
        "ru",
        &["ru_RU"],
        [
            "38ce7d4af78e211e9bafe4bf7e3d6a2c420591136cb738ec6648f8fdf6524cd7",
            "f6047416a0204adbecf3a451b874ec8a97ee37e2cbc714466ef04d8dbcc0d6fc",
        ],
    ),
    language(
        "sk",
        "Slovenčina",
        "sk",
        &["sk_SK"],
        [
            "a79dc992b849aa2355db38eea9c4722239993639d77bc81c9c1aa79f213e723c",
            "b6cdb6fb512c44881cc91329aea0b179840f5f9a3e6cb024c2ab8547f96f5d94",
        ],
    ),
    language(
        "sl",
        "Slovenščina",
        "sl",
        &["sl_SI"],
        [
            "511043a4f9c64a966599e3d53fa1f4e9a172a87de4a7a0c2cf327098a3a605d1",
            "5bac615dbd301ddbefbdaafdae242a89e46605916d77958df22778e770a95b9e",
        ],
    ),
    language(
        "sr",
        "Српски",
        "sr",
        &["sr_RS"],
        [
            "10e11edbd55742975f0720b26a2b6669187e9b91fabc5063ee81f0db2f73279f",
            "8bdbbe464f20a5a600ccad1ff0257883c42bb6170a55440d45b4b39e002f433a",
        ],
    ),
    language(
        "sv",
        "Svenska",
        "sv",
        &["sv_SE"],
        [
            "ff8ddb979daa9f128e7489ece5edd666ada7af787933221543b7cecb2b3ed478",
            "540ff8d0d9b05aae66dd919625d3a0bd25026d1e157027e6602e5dd11a07b645",
        ],
    ),
    language(
        "tr",
        "Türkçe",
        "tr",
        &["tr_TR"],
        [
            "6a390c79b054ad427cf9a6bf6de43463953cc1918e7f727e9dd4ebd4f9702f42",
            "dc1d8f7724f4aefd117274678de431e4ea1765f2e02e6983b6ca48cbf5a7fc7c",
        ],
    ),
    language(
        "uk",
        "Українська",
        "uk",
        &["uk_UA"],
        [
            "4243327a3aa19c6db5a4fb2e0c4e3eba6ad26e7ccb8a3f4e634c28d9a2d18956",
            "48cbe32567a2c3c98f83d437bcd84ad3c11310e9df4d6c15d888b1e67654be31",
        ],
    ),
    language(
        "vi",
        "Tiếng Việt",
        "vi",
        &["vi_VN"],
        [
            "0d836ebf1d4f1e9964d931fbb76464b24037b71995c73784166a07c43e2a7ae5",
            "9c56725b43e66de33d28aac8e58124e38247c8b2be34a8469b3113169110256c",
        ],
    ),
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
    fn every_language_has_both_checksums() {
        for language in super::LANGUAGES {
            for checksum in language.sha256 {
                assert_eq!(checksum.len(), 64, "{}", language.code);
                assert!(
                    checksum
                        .chars()
                        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
                );
            }
        }
    }

    #[test]
    fn unknown_codes_show_as_they_are() {
        assert_eq!(native_name("pl"), "Polski");
        assert_eq!(native_name("xx"), "xx");
    }
}
