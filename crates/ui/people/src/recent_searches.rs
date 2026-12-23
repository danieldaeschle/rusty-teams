//! What the person searched for, kept in the cache of the account.

use store::Store;

const META_KEY: &str = "search.recent";
const MAX_KEPT: usize = 10;
const MIN_CHARS: usize = 2;

/// Newest first.
pub fn load(store: &Store) -> Vec<String> {
    let saved = store.meta(META_KEY).ok().flatten();
    saved
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

pub fn remember(store: &Store, text: &str) {
    let text = text.trim();
    if text.chars().count() < MIN_CHARS {
        return;
    }
    let searches = with_newest(load(store), text);
    if let Ok(json) = serde_json::to_string(&searches) {
        let _ = store.set_meta(META_KEY, &json);
    }
}

fn with_newest(mut searches: Vec<String>, text: &str) -> Vec<String> {
    let lowercase = text.to_lowercase();
    searches.retain(|search| search.to_lowercase() != lowercase);
    searches.insert(0, text.to_owned());
    searches.truncate(MAX_KEPT);
    searches
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remembered(texts: &[&str]) -> Vec<String> {
        let store = Store::open_in_memory().unwrap();
        for text in texts {
            remember(&store, text);
        }
        load(&store)
    }

    #[test]
    fn the_newest_search_comes_first_and_only_once() {
        assert_eq!(remembered(&[]), Vec::<String>::new());
        assert_eq!(remembered(&["budget", "retro"]), ["retro", "budget"]);
        assert_eq!(
            remembered(&["budget", "Émile", "retro", " BUDGET ", "émile"]),
            ["émile", "BUDGET", "retro"]
        );
    }

    #[test]
    fn a_text_below_two_characters_is_not_a_search() {
        assert_eq!(
            remembered(&["", " ", "b", " b ", "ab", "明日"]),
            ["明日", "ab"]
        );
    }

    #[test]
    fn the_oldest_search_goes_when_ten_are_kept() {
        let texts: Vec<String> = (0..12).map(|number| format!("text {number}")).collect();
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        let kept = remembered(&texts);
        assert_eq!(kept.len(), MAX_KEPT);
        assert_eq!((kept[0].as_str(), kept[9].as_str()), ("text 11", "text 2"));
    }

    #[test]
    fn a_damaged_list_counts_as_empty() {
        let store = Store::open_in_memory().unwrap();
        store.set_meta(META_KEY, "not json").unwrap();
        assert!(load(&store).is_empty());
        remember(&store, "budget");
        assert_eq!(load(&store), ["budget"]);
    }
}
