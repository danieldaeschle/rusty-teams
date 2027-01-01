use std::collections::{HashMap, HashSet};

use chrono::{DateTime, TimeDelta, Utc};
use store::{MessageImportance, Store};

/// As in Teams: for this long a deleted message of one's own keeps its line with "Undo".
const RESTORABLE_FOR: TimeDelta = TimeDelta::hours(24);

pub fn restore_failed_notice() -> String {
    app_base::ui_locale::tr("state.restore_failed")
}

#[derive(Debug, Default, Clone)]
pub struct RestorableDeletes {
    messages: HashMap<(String, String), DateTime<Utc>>,
    in_flight: HashSet<(String, String)>,
}

impl RestorableDeletes {
    pub fn load(store: &Store) -> RestorableDeletes {
        let stored = store
            .restorable_deletes(Utc::now() - RESTORABLE_FOR)
            .unwrap_or_default();
        RestorableDeletes {
            messages: (stored.into_iter())
                .map(|(conversation_id, message_id, at)| ((conversation_id, message_id), at))
                .collect(),
            in_flight: HashSet::new(),
        }
    }

    pub fn begin(&mut self, store: &Store, conversation_id: &str, message_id: &str) -> bool {
        let key = (conversation_id.to_owned(), message_id.to_owned());
        if !self.in_flight.insert(key.clone()) {
            return false;
        }
        if undoable(store, conversation_id, message_id) {
            self.messages.insert(key, Utc::now());
        }
        true
    }

    pub fn finish(
        &mut self,
        store: &Store,
        conversation_id: &str,
        message_id: &str,
        deleted: bool,
    ) {
        let key = (conversation_id.to_owned(), message_id.to_owned());
        self.in_flight.remove(&key);
        if !deleted {
            self.messages.remove(&key);
        } else if let Some(at) = self.messages.get(&key) {
            save(store, conversation_id, message_id, *at);
        }
    }

    pub fn remember(
        &mut self,
        store: &Store,
        conversation_id: &str,
        message_id: &str,
        at: DateTime<Utc>,
    ) {
        if undoable(store, conversation_id, message_id) {
            self.messages
                .insert((conversation_id.to_owned(), message_id.to_owned()), at);
            save(store, conversation_id, message_id, at);
        }
    }

    /// When the message was deleted, if it could still be undone.
    pub fn forget(
        &mut self,
        store: &Store,
        conversation_id: &str,
        message_id: &str,
    ) -> Option<DateTime<Utc>> {
        let at = self
            .messages
            .remove(&(conversation_id.to_owned(), message_id.to_owned()))
            .filter(|at| is_fresh(*at));
        if let Err(error) = store.remove_restorable_delete(conversation_id, message_id) {
            log::warn!("deleted message not forgotten: {error}");
        }
        at
    }

    pub fn can_undo(
        &self,
        conversation_id: &str,
        message_id: &str,
        own: bool,
        deleted: bool,
    ) -> bool {
        own && deleted
            && self
                .messages
                .get(&(conversation_id.to_owned(), message_id.to_owned()))
                .is_some_and(|at| is_fresh(*at))
    }

    pub fn in_conversation(&self, conversation_id: &str) -> HashSet<String> {
        self.messages
            .iter()
            .filter(|((conversation, _), at)| conversation == conversation_id && is_fresh(**at))
            .map(|((_, message_id), _)| message_id.clone())
            .collect()
    }
}

fn is_fresh(at: DateTime<Utc>) -> bool {
    Utc::now() - at <= RESTORABLE_FOR
}

/// Teams never offers it for an urgent message or a post in several channels.
fn undoable(store: &Store, conversation_id: &str, message_id: &str) -> bool {
    store
        .messages_by_id(conversation_id, &[message_id.to_owned()])
        .ok()
        .and_then(|mut found| found.remove(message_id))
        .is_none_or(|record| {
            let attachments = teams_core::attachments(&record);
            record.importance != MessageImportance::Urgent
                && teams_core::CrossPostMark::from_attachments(&attachments).is_none()
        })
}

fn save(store: &Store, conversation_id: &str, message_id: &str, at: DateTime<Utc>) {
    if let Err(error) = store.save_restorable_delete(conversation_id, message_id, at) {
        log::warn!("deleted message not kept for Undo: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_active_delete_attempt_can_finish() {
        let store = Store::open_in_memory().unwrap();
        let mut deletes = RestorableDeletes::default();
        assert!(deletes.begin(&store, "19:a", "m1"));
        assert!(!deletes.begin(&store, "19:a", "m1"));
        deletes.finish(&store, "19:a", "m1", true);
        assert!(deletes.can_undo("19:a", "m1", true, true));
    }

    #[test]
    fn only_own_messages_deleted_here_can_be_undone() {
        let store = Store::open_in_memory().unwrap();
        let mut deletes = RestorableDeletes::default();
        deletes.remember(&store, "19:a", "m1", Utc::now());
        assert!(deletes.can_undo("19:a", "m1", true, true));
        assert!(!deletes.can_undo("19:a", "m1", false, true));
        assert!(!deletes.can_undo("19:a", "m1", true, false));
        assert!(!deletes.can_undo("19:b", "m1", true, true));
        assert!(deletes.forget(&store, "19:a", "m1").is_some());
        assert!(!deletes.can_undo("19:a", "m1", true, true));
        assert_eq!(deletes.forget(&store, "19:a", "m1"), None);
    }

    #[test]
    fn a_delete_can_be_undone_for_a_day_also_after_a_restart() {
        let store = Store::open_in_memory().unwrap();
        let mut deletes = RestorableDeletes::default();
        let hours_ago = |hours| Utc::now() - TimeDelta::hours(hours);
        deletes.remember(&store, "19:a", "today", hours_ago(23));
        deletes.remember(&store, "19:a", "old", hours_ago(25));
        deletes.begin(&store, "19:a", "failed");
        deletes.finish(&store, "19:a", "failed", false);
        for deletes in [deletes, RestorableDeletes::load(&store)] {
            assert!(deletes.can_undo("19:a", "today", true, true));
            assert!(!deletes.can_undo("19:a", "old", true, true));
            assert_eq!(
                deletes.in_conversation("19:a"),
                HashSet::from(["today".to_owned()])
            );
        }
        RestorableDeletes::load(&store).forget(&store, "19:a", "today");
        assert!(RestorableDeletes::load(&store).messages.is_empty());
    }

    #[test]
    fn an_urgent_message_cannot_be_undone() {
        let store = Store::open_in_memory().unwrap();
        let urgent = store::MessageRecord {
            conversation_id: "19:a".to_owned(),
            message_id: "m1".to_owned(),
            importance: MessageImportance::Urgent,
            ..Default::default()
        };
        store.upsert_messages(&[urgent]).unwrap();
        let mut deletes = RestorableDeletes::default();
        assert!(deletes.begin(&store, "19:a", "m1"));
        deletes.finish(&store, "19:a", "m1", true);
        assert!(!deletes.can_undo("19:a", "m1", true, true));
    }
}
