use store::Store;

use crate::error::Result;

const META_CUSTOM_EMOJI: &str = "custom_emoji_catalog";

/// Keeps the organization's custom emoji, so the pickers offer them before the next sign-in finishes.
pub fn store_custom_emoji(store: &Store, keys: &[String]) -> Result<()> {
    let value = serde_json::Value::from(keys.to_vec()).to_string();
    Ok(store.set_meta(META_CUSTOM_EMOJI, &value)?)
}

/// The custom emoji last fetched for this account, none when never fetched.
pub fn saved_custom_emoji(store: &Store) -> Vec<String> {
    store
        .meta(META_CUSTOM_EMOJI)
        .ok()
        .flatten()
        .and_then(|saved| serde_json::from_str::<Vec<String>>(&saved).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_fetched_custom_emoji_are_kept() {
        let store = Store::open_in_memory().unwrap();
        assert!(saved_custom_emoji(&store).is_empty());
        let fetched = vec!["party;0-demo-1".to_owned(), "wave;0-demo-2".to_owned()];
        store_custom_emoji(&store, &fetched).unwrap();
        assert_eq!(saved_custom_emoji(&store), fetched);
        store_custom_emoji(&store, &[]).unwrap();
        assert!(saved_custom_emoji(&store).is_empty());
    }

    #[test]
    fn an_unreadable_saved_list_counts_as_none() {
        let store = Store::open_in_memory().unwrap();
        store.set_meta(META_CUSTOM_EMOJI, "not json").unwrap();
        assert!(saved_custom_emoji(&store).is_empty());
    }
}
