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

pub fn plan_read(
    window_active: bool,
    covered: bool,
    user_active: bool,
    chat_unread: bool,
    trigger: ReadTrigger,
) -> Option<ReadPlan> {
    if !window_active || covered || !chat_unread {
        return None;
    }
    // Opening is a click: Teams marks it read without the idle check.
    if !user_active && trigger != ReadTrigger::Open {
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

/// Where a fetch that ends after the first paint puts the "New" divider: after the user's own newest message.
pub fn late_divider<'a>(
    messages: impl IntoIterator<Item = (&'a str, DateTime<Utc>, bool)>,
    newest_cached: DateTime<Utc>,
    fetch_started_at: DateTime<Utc>,
) -> Option<&'a str> {
    let mut first_missed = None;
    for (message_id, created_at, own) in messages {
        if created_at <= newest_cached {
            continue;
        }
        if own {
            first_missed = None;
            continue;
        }
        if first_missed.is_none()
            && missed_before_fetch(created_at, newest_cached, fetch_started_at)
        {
            first_missed = Some(message_id);
        }
    }
    first_missed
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
    fn the_late_divider_marks_the_first_missed_message_after_the_users_own() {
        let cached = Utc::now() - chrono::Duration::minutes(10);
        let started = Utc::now();
        let at = |minutes| cached + chrono::Duration::minutes(minutes);
        let missed = [
            ("old", at(-1), false),
            ("a", at(1), false),
            ("b", at(2), false),
        ];
        assert_eq!(late_divider(missed, cached, started), Some("a"));
        let replied = [("a", at(1), false), ("mine", at(2), true)];
        assert_eq!(late_divider(replied, cached, started), None);
        let answered = [
            ("a", at(1), false),
            ("mine", at(2), true),
            ("b", at(3), false),
        ];
        assert_eq!(late_divider(answered, cached, started), Some("b"));
        let after_fetch = [("late", started + chrono::Duration::seconds(1), false)];
        assert_eq!(late_divider(after_fetch, cached, started), None);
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
            let Some(plan) = plan_read(window_active, false, true, self.unread, trigger) else {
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
    fn a_message_that_arrives_while_the_user_is_idle_stays_unread() {
        assert_eq!(
            plan_read(true, false, false, true, ReadTrigger::Incoming),
            None
        );
        assert_eq!(
            plan_read(true, false, false, true, ReadTrigger::Open),
            Some(ReadPlan {
                clear_divider: false
            })
        );
        assert_eq!(
            plan_read(true, false, false, true, ReadTrigger::Activation),
            None
        );
        assert_eq!(
            plan_read(true, false, true, true, ReadTrigger::Activation),
            Some(ReadPlan {
                clear_divider: true
            })
        );
    }

    #[test]
    fn already_read_chat_sends_no_marker() {
        let mut state = unread_chat();
        state.apply(true, ReadTrigger::Activation);
        state.apply(true, ReadTrigger::Activation);
        assert_eq!(state.markers_sent, 1);
    }

    #[test]
    fn a_page_over_the_conversation_keeps_it_unread_until_it_shows_again() {
        for trigger in [
            ReadTrigger::Open,
            ReadTrigger::Activation,
            ReadTrigger::Incoming,
        ] {
            assert_eq!(plan_read(true, true, true, true, trigger), None);
        }
        assert_eq!(
            plan_read(true, false, true, true, ReadTrigger::Open),
            Some(ReadPlan {
                clear_divider: false
            })
        );
    }
}
