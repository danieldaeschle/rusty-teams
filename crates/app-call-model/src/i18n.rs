use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

/// Translation for labels whose callers need a `&'static str`.
///
/// Each distinct text is leaked once, so memory stays bounded by the catalog size times the
/// languages a session switches through.
pub fn tr_static(key: &str) -> &'static str {
    static SEEN: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let text = app_base::ui_locale::tr(key);
    let mut seen = SEEN
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(known) = seen.get(text.as_str()) {
        return known;
    }
    let leaked: &'static str = Box::leak(text.into_boxed_str());
    seen.insert(leaked);
    leaked
}
