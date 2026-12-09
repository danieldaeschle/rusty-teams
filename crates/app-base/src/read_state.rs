use chrono::{DateTime, Utc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadTrigger {
    Open,
    Activation,
    Incoming,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ReadPlan {
    pub clear_divider: bool,
}

pub fn plan_read(window_active: bool, chat_unread: bool, trigger: ReadTrigger) -> Option<ReadPlan> {
    if !window_active || !chat_unread {
        return None;
    }
    Some(ReadPlan {
        clear_divider: trigger != ReadTrigger::Open,
    })
}

pub fn missed_before_fetch(
    created_at: DateTime<Utc>,
    newest_cached: DateTime<Utc>,
    fetch_started_at: DateTime<Utc>,
) -> bool {
    created_at > newest_cached && created_at <= fetch_started_at
}

/// A reply sent while the fetch ran means the chat was read: a "New" divider would only push the reply down.
pub fn replied_since(
    own_created: impl IntoIterator<Item = DateTime<Utc>>,
    fetch_started_at: DateTime<Utc>,
) -> bool {
    own_created
        .into_iter()
        .any(|created_at| created_at >= fetch_started_at)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JumpTarget {
    LastRead(usize),
    Newest,
}

pub fn jump_target(
    last_read_index: Option<usize>,
    top_item: usize,
    scrolled_up: bool,
) -> Option<JumpTarget> {
    match last_read_index {
        _ if scrolled_up => Some(JumpTarget::Newest),
        Some(index) if index < top_item => Some(JumpTarget::LastRead(index)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn a_reply_during_the_fetch_suppresses_the_late_divider() {
        let started = Utc::now();
        let before = started - chrono::Duration::seconds(30);
        let after = started + chrono::Duration::seconds(2);
        assert!(!replied_since([before], started));
        assert!(replied_since([before, after], started));
        assert!(!replied_since([], started));
    }

    #[test]
    fn jump_goes_to_last_read_from_the_newest_and_to_the_newest_from_anywhere_else() {
        assert_eq!(
            jump_target(Some(4), 10, false),
            Some(JumpTarget::LastRead(4))
        );
        assert_eq!(jump_target(Some(4), 2, true), Some(JumpTarget::Newest));
        assert_eq!(jump_target(Some(4), 3, true), Some(JumpTarget::Newest));
        assert_eq!(jump_target(None, 3, true), Some(JumpTarget::Newest));
        assert_eq!(jump_target(Some(4), 4, false), None);
        assert_eq!(jump_target(None, 0, false), None);
    }

    struct LocalState {
        unread_counts: HashMap<String, u32>,
        unread: bool,
        first_unread: Option<String>,
        markers_sent: u32,
    }

    impl LocalState {
        fn apply(&mut self, window_active: bool, trigger: ReadTrigger) {
            let Some(plan) = plan_read(window_active, self.unread, trigger) else {
                return;
            };
            self.unread = false;
            self.unread_counts.remove("chat");
            if plan.clear_divider {
                self.first_unread = None;
            }
            self.markers_sent += 1;
        }
    }

    fn unread_chat() -> LocalState {
        LocalState {
            unread_counts: HashMap::from([("chat".to_owned(), 1)]),
            unread: true,
            first_unread: Some("message".to_owned()),
            markers_sent: 0,
        }
    }

    #[test]
    fn inactive_window_keeps_badge_and_divider() {
        let mut state = unread_chat();
        state.apply(false, ReadTrigger::Incoming);
        assert!(state.unread);
        assert_eq!(state.unread_counts.get("chat"), Some(&1));
        assert!(state.first_unread.is_some());
        assert_eq!(state.markers_sent, 0);
    }

    #[test]
    fn activation_clears_badge_and_divider_together() {
        let mut state = unread_chat();
        state.apply(false, ReadTrigger::Incoming);
        state.apply(true, ReadTrigger::Activation);
        assert!(!state.unread);
        assert!(state.unread_counts.is_empty());
        assert!(state.first_unread.is_none());
        assert_eq!(state.markers_sent, 1);
    }

    #[test]
    fn opening_an_unread_chat_keeps_the_divider() {
        let mut state = unread_chat();
        state.apply(true, ReadTrigger::Open);
        assert!(!state.unread);
        assert!(state.first_unread.is_some());
    }

    #[test]
    fn incoming_message_in_active_window_clears_divider() {
        let mut state = unread_chat();
        state.apply(true, ReadTrigger::Incoming);
        assert!(state.first_unread.is_none());
    }

    #[test]
    fn only_messages_missed_before_the_fetch_count_as_new() {
        let at = |seconds| DateTime::<Utc>::from_timestamp(seconds, 0).unwrap();
        let (newest_cached, fetch_started_at) = (at(100), at(200));
        assert!(!missed_before_fetch(
            at(100),
            newest_cached,
            fetch_started_at
        ));
        assert!(missed_before_fetch(
            at(150),
            newest_cached,
            fetch_started_at
        ));
        assert!(missed_before_fetch(
            at(200),
            newest_cached,
            fetch_started_at
        ));
        assert!(!missed_before_fetch(
            at(201),
            newest_cached,
            fetch_started_at
        ));
    }

    #[test]
    fn already_read_chat_sends_no_marker() {
        let mut state = unread_chat();
        state.apply(true, ReadTrigger::Activation);
        state.apply(true, ReadTrigger::Activation);
        assert_eq!(state.markers_sent, 1);
    }
}
