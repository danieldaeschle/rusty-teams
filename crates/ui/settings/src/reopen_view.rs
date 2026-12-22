//! What the main window showed when the app quit, so the next start opens it again.
//! Kept in the org's local database: every account and org gets its own place back.

use app_base::diagnostics::SessionDiagnostics;
use serde::{Deserialize, Serialize};
use store::Store;

use crate::app_state::Selection;

const META_LAST_VIEW: &str = "ui.last_view";
const META_REOPEN: &str = "ui.reopen_last_view";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastView {
    pub tab: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// Root post of the channel conversation that was open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_root_id: Option<String>,
}

impl LastView {
    pub fn new(tab: &str, selection: Option<&Selection>, thread_root_id: Option<String>) -> Self {
        LastView {
            tab: tab.to_owned(),
            conversation_id: selection.map(|selection| selection.conversation_id().to_owned()),
            thread_root_id: thread_root_id
                .filter(|_| matches!(selection, Some(Selection::Channel(_)))),
        }
    }
}

/// Teams opens where the user left off, so this is on until the user turns it off.
pub fn load_reopen(store: &Store) -> bool {
    store.meta(META_REOPEN).ok().flatten().as_deref() != Some("false")
}

pub fn save_reopen(store: &Store, enabled: bool) {
    let _ = store.set_meta(META_REOPEN, if enabled { "true" } else { "false" });
}

pub fn load(store: &Store) -> Option<LastView> {
    if !load_reopen(store) {
        return None;
    }
    let value = store.meta(META_LAST_VIEW).ok().flatten()?;
    serde_json::from_str(&value).ok()
}

pub fn save(store: &Store, view: &LastView, log: &SessionDiagnostics) {
    let Ok(value) = serde_json::to_string(view) else {
        return;
    };
    if let Err(error) = store.set_meta(META_LAST_VIEW, &value) {
        log.record_debug(format!("warn teams: last view not saved: {error}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_view_comes_back_until_the_setting_is_off() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(load(&store), None);
        let channel = Selection::Channel("19:channel".to_owned());
        let view = LastView::new("channels", Some(&channel), Some("170".to_owned()));
        save(&store, &view, &SessionDiagnostics::default());
        assert_eq!(load(&store), Some(view.clone()));
        save_reopen(&store, false);
        assert_eq!(load(&store), None);
        save_reopen(&store, true);
        assert_eq!(load(&store), Some(view));
    }

    #[test]
    fn only_a_channel_keeps_an_open_thread() {
        let chat = Selection::Chat("19:chat".to_owned());
        let view = LastView::new("chats", Some(&chat), Some("170".to_owned()));
        assert_eq!(view.thread_root_id, None);
    }

    #[test]
    fn an_unreadable_value_starts_fresh() {
        let store = Store::open_in_memory().unwrap();
        store.set_meta(META_LAST_VIEW, "not json").unwrap();
        assert_eq!(load(&store), None);
    }
}
