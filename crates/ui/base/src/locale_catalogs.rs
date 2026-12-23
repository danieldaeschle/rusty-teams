use std::borrow::Cow;
use std::path::{Path, PathBuf};

use rust_i18n::SimpleBackend;

/// `cargo run` and `cargo test` name the crate they run from. Checkouts that share a target
/// folder also share this build, so the compiled-in path can belong to another checkout.
fn folder() -> PathBuf {
    std::env::var_os("CARGO_MANIFEST_DIR")
        .and_then(|running_crate| {
            Path::new(&running_crate)
                .ancestors()
                .map(|folder| folder.join("crates/ui/base/locales"))
                .find(|folder| folder.is_dir())
        })
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("locales"))
}

/// The catalogs in the checkout, parsed the way `rust_i18n::i18n!` does.
pub(crate) fn from_disk() -> SimpleBackend {
    let folder = folder();
    let catalogs = rust_i18n_support::try_load_locales(&folder.to_string_lossy(), |_| false, true)
        .unwrap_or_else(|error| {
            panic!(
                "debug builds read their texts from {}: {error}",
                folder.display()
            )
        });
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
