use std::borrow::Cow;

use rust_i18n::SimpleBackend;

const FOLDER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/locales");

/// The catalogs in the checkout this build came from, parsed the way `rust_i18n::i18n!` does.
pub(crate) fn from_disk() -> SimpleBackend {
    let catalogs = rust_i18n_support::try_load_locales(FOLDER, |_| false, true)
        .unwrap_or_else(|error| panic!("debug builds read their texts from {FOLDER}: {error}"));
    let mut backend = SimpleBackend::new();
    for (locale, texts) in catalogs {
        let texts = texts
            .into_iter()
            .map(|(key, text)| (Cow::Owned(key), Cow::Owned(text)))
            .collect();
        backend.add_translations(Cow::Owned(locale), texts);
    }
    backend
}
