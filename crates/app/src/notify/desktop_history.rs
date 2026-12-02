//! Conversations whose message notifications may still sit in the desktop's notification history.
//!
//! A message notification that leaves the toast stack stays in the desktop's history (ADR 0015),
//! and docks such as Ubuntu's count those entries on the app icon. Once its conversation is read,
//! here or on another device, the entry is withdrawn so the count goes down.

use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub struct DesktopHistory {
    /// Conversation id to whether it was seen unread since its last notification. Only a
    /// conversation seen unread is withdrawn when it reads as read: one that never showed as
    /// unread while its toast was up (a channel reply the sidebar does not mark) keeps its desktop
    /// entry, and is no longer tracked.
    conversations: HashMap<String, bool>,
}

impl DesktopHistory {
    pub fn is_empty(&self) -> bool {
        self.conversations.is_empty()
    }

    pub fn published(&mut self, conversation_id: &str, unread: bool) {
        match self.conversations.get_mut(conversation_id) {
            Some(seen_unread) => *seen_unread |= unread,
            None => {
                self.conversations
                    .insert(conversation_id.to_owned(), unread);
            }
        }
    }

    /// Replace keys of the notifications to withdraw: conversations that were unread and are read
    /// now. A conversation whose toast is still `showing` waits until the toast is gone.
    pub fn read_since(&mut self, unread: &HashSet<&str>, showing: &HashSet<&str>) -> Vec<String> {
        let mut withdraw = Vec::new();
        self.conversations.retain(|conversation_id, seen_unread| {
            if unread.contains(conversation_id.as_str()) {
                *seen_unread = true;
                return true;
            }
            if showing.contains(conversation_id.as_str()) {
                return true;
            }
            if *seen_unread {
                withdraw.push(format!("conversation:{conversation_id}"));
            }
            false
        });
        withdraw.sort();
        withdraw
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::DesktopHistory;

    #[test]
    fn a_read_conversation_is_withdrawn_once() {
        let mut history = DesktopHistory::default();
        history.published("a", true);
        assert!(
            history
                .read_since(&HashSet::from(["a"]), &HashSet::new())
                .is_empty()
        );
        assert_eq!(
            history.read_since(&HashSet::new(), &HashSet::new()),
            ["conversation:a"]
        );
        assert!(
            history
                .read_since(&HashSet::new(), &HashSet::new())
                .is_empty()
        );
    }

    #[test]
    fn unread_seen_after_the_notification_counts() {
        let mut history = DesktopHistory::default();
        history.published("a", false);
        history.read_since(&HashSet::from(["a"]), &HashSet::new());
        assert_eq!(
            history.read_since(&HashSet::new(), &HashSet::new()),
            ["conversation:a"]
        );
    }

    #[test]
    fn a_conversation_never_unread_keeps_its_entry_and_is_dropped() {
        let mut history = DesktopHistory::default();
        history.published("thread", false);
        assert!(
            history
                .read_since(&HashSet::new(), &HashSet::new())
                .is_empty()
        );
        assert!(history.is_empty());
    }

    #[test]
    fn unread_seen_while_the_toast_shows_counts() {
        let mut history = DesktopHistory::default();
        history.published("a", false);
        assert!(
            history
                .read_since(&HashSet::new(), &HashSet::from(["a"]))
                .is_empty()
        );
        history.read_since(&HashSet::from(["a"]), &HashSet::from(["a"]));
        assert_eq!(
            history.read_since(&HashSet::new(), &HashSet::new()),
            ["conversation:a"]
        );
    }

    #[test]
    fn a_showing_toast_waits() {
        let mut history = DesktopHistory::default();
        history.published("a", true);
        assert!(
            history
                .read_since(&HashSet::new(), &HashSet::from(["a"]))
                .is_empty()
        );
        assert_eq!(
            history.read_since(&HashSet::new(), &HashSet::new()),
            ["conversation:a"]
        );
    }
}
