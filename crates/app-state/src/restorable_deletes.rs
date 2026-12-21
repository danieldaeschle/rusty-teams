use std::collections::HashSet;

pub fn restore_failed_notice() -> String {
    app_base::ui_locale::tr("state.restore_failed")
}

#[derive(Debug, Default, Clone)]
pub struct RestorableDeletes {
    messages: HashSet<(String, String)>,
    in_flight: HashSet<(String, String)>,
}

impl RestorableDeletes {
    pub fn begin(&mut self, conversation_id: &str, message_id: &str) -> bool {
        if !self
            .in_flight
            .insert((conversation_id.to_owned(), message_id.to_owned()))
        {
            return false;
        }
        self.remember(conversation_id, message_id);
        true
    }

    pub fn finish(&mut self, conversation_id: &str, message_id: &str, deleted: bool) {
        self.in_flight
            .remove(&(conversation_id.to_owned(), message_id.to_owned()));
        if !deleted {
            self.forget(conversation_id, message_id);
        }
    }

    pub fn remember(&mut self, conversation_id: &str, message_id: &str) {
        self.messages
            .insert((conversation_id.to_owned(), message_id.to_owned()));
    }

    pub fn forget(&mut self, conversation_id: &str, message_id: &str) -> bool {
        self.messages
            .remove(&(conversation_id.to_owned(), message_id.to_owned()))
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
                .contains(&(conversation_id.to_owned(), message_id.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_active_delete_attempt_can_finish() {
        let mut deletes = RestorableDeletes::default();
        assert!(deletes.begin("19:a", "m1"));
        assert!(!deletes.begin("19:a", "m1"));
        deletes.finish("19:a", "m1", true);
        assert!(deletes.can_undo("19:a", "m1", true, true));
    }

    #[test]
    fn only_own_messages_deleted_in_this_session_can_be_undone() {
        let mut deletes = RestorableDeletes::default();
        deletes.remember("19:a", "m1");
        assert!(deletes.can_undo("19:a", "m1", true, true));
        assert!(!deletes.can_undo("19:a", "m1", false, true));
        assert!(!deletes.can_undo("19:a", "m1", true, false));
        assert!(!deletes.can_undo("19:b", "m1", true, true));
        assert!(deletes.forget("19:a", "m1"));
        assert!(!deletes.can_undo("19:a", "m1", true, true));
        assert!(!deletes.forget("19:a", "m1"));
    }
}
