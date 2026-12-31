use std::collections::VecDeque;

use app_base::orgs::Org;
use gpui_kit::Entity;

use super::calendar_alerts::EventTarget;
use crate::app_state::AppState;
use crate::notify::stack::ToastModel;

const CAPACITY: usize = 200;

#[derive(Clone, Debug)]
pub struct DesktopTarget {
    pub pending: Option<Box<super::rules::Incoming>>,
    /// The message, for the card that keeps a reply which could not be sent.
    pub message: Option<Box<super::rules::Incoming>>,
    /// The card of an alert that is no new message, until the system took it.
    pub card: Option<Box<ToastModel>>,
    /// A reminder, a calendar change or a status: it stays when messages of its chat come or are
    /// read.
    pub stands_alone: bool,
    pub conversation_id: String,
    pub message_id: String,
    pub org: Option<Org>,
    pub source: Option<Entity<AppState>>,
    pub is_channel: bool,
    pub mention: bool,
    pub seen_unread: bool,
    pub proposal_id: Option<String>,
    /// A draft or a finished run of an agent: its chat is one of the home org.
    pub from_agent: bool,
    /// The calendar event of an invitation, update or cancellation.
    pub event: Option<EventTarget>,
}

#[derive(Default)]
pub struct DesktopTargets {
    entries: VecDeque<(u64, DesktopTarget)>,
}

impl DesktopTargets {
    pub fn remember(&mut self, id: u64, target: DesktopTarget) -> Option<u64> {
        if let Some(entry) = self.entries.iter_mut().find(|(known, _)| *known == id) {
            entry.1 = target;
            return None;
        }
        let evicted = (self.entries.len() == CAPACITY).then(|| self.entries.pop_front().unwrap().0);
        self.entries.push_back((id, target));
        evicted
    }

    /// Whether an alert without a mention still stands for this conversation.
    pub fn has_plain_message(&self, conversation_id: &str, source: &Entity<AppState>) -> bool {
        self.entries.iter().any(|(_, target)| {
            !target.mention
                && !target.stands_alone
                && target.conversation_id == conversation_id
                && target.source.as_ref() == Some(source)
        })
    }

    pub fn take_pending(&mut self, id: u64) -> Option<Box<super::rules::Incoming>> {
        self.entries
            .iter_mut()
            .find(|(key, _)| *key == id)?
            .1
            .pending
            .take()
    }

    pub fn take_card(&mut self, id: u64) -> Option<Box<ToastModel>> {
        self.entries
            .iter_mut()
            .find(|(key, _)| *key == id)?
            .1
            .card
            .take()
    }

    pub fn remove(&mut self, id: u64) {
        self.entries.retain(|(known, _)| *known != id);
    }

    /// The alerts of the messages of a chat, not its reminders.
    pub fn withdraw_messages(
        &mut self,
        conversation_id: &str,
        source: &Entity<AppState>,
    ) -> Vec<u64> {
        self.take_ids(|target| {
            !target.stands_alone
                && target.conversation_id == conversation_id
                && target.source.as_ref() == Some(source)
        })
    }

    pub fn forget(&mut self, source: &Entity<AppState>) -> Vec<u64> {
        self.take_ids(|target| target.source.as_ref() == Some(source))
    }

    pub fn withdraw(&mut self, conversation: Option<(&str, &Entity<AppState>)>) -> Vec<u64> {
        self.take_ids(|target| {
            conversation.is_none_or(|(chat, source)| {
                chat == target.conversation_id && target.source.as_ref() == Some(source)
            })
        })
    }

    fn take_ids(&mut self, take: impl Fn(&DesktopTarget) -> bool) -> Vec<u64> {
        let mut ids = Vec::new();
        self.entries.retain(|(id, target)| {
            let remove = take(target);
            if remove {
                ids.push(*id);
            }
            !remove
        });
        ids
    }

    // Delivery can precede the sidebar delta. Only dismiss on a known
    // unread -> read transition for the same account.
    pub fn read_since(
        &mut self,
        mut unread: impl FnMut(&DesktopTarget) -> Option<bool>,
    ) -> Vec<u64> {
        let mut ids = Vec::new();
        self.entries.retain_mut(|(id, target)| {
            if target.stands_alone {
                return true;
            }
            match unread(target) {
                Some(true) => target.seen_unread = true,
                Some(false) if target.seen_unread => {
                    ids.push(*id);
                    return false;
                }
                _ => {}
            }
            true
        });
        ids
    }

    pub fn get(&self, id: u64) -> Option<&DesktopTarget> {
        self.entries
            .iter()
            .find(|(known, _)| *known == id)
            .map(|(_, target)| target)
    }

    /// The most recent target of a message notification, to open its chat.
    ///
    /// Reminders, calendar invitations, status changes and the demo notification
    /// stand alone, carry an event or are not a chat, so they do not count. The
    /// entries are kept newest last, so the search runs from the back.
    pub fn latest_message_target(&self) -> Option<&DesktopTarget> {
        self.entries
            .iter()
            .rev()
            .find(|(_, target)| {
                !target.stands_alone
                    && target.event.is_none()
                    && !target.conversation_id.is_empty()
                    && target.conversation_id != "test-notification"
            })
            .map(|(_, target)| target)
    }
}

#[cfg(test)]
mod tests {
    use super::{CAPACITY, DesktopTarget, DesktopTargets};

    fn target(conversation_id: &str) -> DesktopTarget {
        DesktopTarget {
            pending: None,
            message: None,
            card: None,
            stands_alone: false,
            mention: false,
            conversation_id: conversation_id.to_owned(),
            message_id: "m".to_owned(),
            org: None,
            source: None,
            is_channel: false,
            seen_unread: false,
            proposal_id: None,
            from_agent: false,
            event: None,
        }
    }

    #[gpui_kit::test]
    fn read_and_muted_notifications_are_withdrawn(cx: &mut gpui_kit::TestAppContext) {
        use super::AppState;
        use gpui_kit::AppContext;
        let source = cx.new(|_| {
            AppState::new(
                std::sync::Arc::new(store::Store::open_in_memory().unwrap()),
                Default::default(),
            )
        });
        let target = |id: &str| DesktopTarget {
            source: Some(source.clone()),
            ..target(id)
        };
        let mut targets = DesktopTargets::default();
        targets.remember(1, target("a"));
        targets.remember(
            2,
            DesktopTarget {
                mention: true,
                ..target("b")
            },
        );
        assert!(targets.has_plain_message("a", &source));
        assert!(!targets.has_plain_message("b", &source));
        targets.remember(3, target("a"));
        targets.remember(4, super::tests::target("a"));
        assert_eq!(targets.withdraw(Some(("a", &source))), [1, 3]);
        assert!(targets.get(1).is_none());
        assert_eq!(targets.forget(&source), [2]);
        assert_eq!(targets.withdraw(None), [4]);
        assert!(targets.withdraw(None).is_empty());
    }

    #[test]
    fn remote_reads_wait_for_unread_and_known_state() {
        let mut targets = DesktopTargets::default();
        targets.remember(1, target("a"));
        targets.remember(2, target("b"));
        assert!(targets.read_since(|_| Some(false)).is_empty());
        assert!(
            targets
                .read_since(|t| Some(t.conversation_id == "a"))
                .is_empty()
        );
        assert!(targets.read_since(|_| None).is_empty());
        assert_eq!(targets.read_since(|_| Some(false)), [1]);
        assert!(targets.get(2).is_some());
    }

    #[test]
    fn a_target_outlives_its_toast() {
        let mut targets = DesktopTargets::default();
        targets.remember(1, target("a"));
        targets.remember(2, target("b"));
        assert_eq!(targets.get(1).unwrap().conversation_id, "a");
        assert!(targets.get(3).is_none());
    }

    #[test]
    fn remembering_again_updates_without_growing() {
        let mut targets = DesktopTargets::default();
        targets.remember(1, target("a"));
        targets.remember(1, target("b"));
        assert_eq!(targets.get(1).unwrap().conversation_id, "b");
        assert_eq!(targets.entries.len(), 1);
    }

    #[test]
    fn the_oldest_target_goes_first() {
        let mut targets = DesktopTargets::default();
        for id in 0..=CAPACITY as u64 {
            let evicted = targets.remember(id, target("a"));
            assert_eq!(evicted, (id == CAPACITY as u64).then_some(0));
        }
        assert!(targets.get(0).is_none());
        assert!(targets.get(1).is_some());
        assert!(targets.get(CAPACITY as u64).is_some());
    }

    #[test]
    fn latest_message_target_skips_standalone_events_and_the_demo() {
        let event = || {
            super::calendar_alerts::EventTarget {
                start: chrono::Utc::now(),
                subjects: Vec::new(),
                entry_id: None,
            }
        };
        let mut targets = DesktopTargets::default();
        // A standalone reminder, a calendar invitation and the demo notification
        // are not a chat.
        targets.remember(
            1,
            DesktopTarget {
                stands_alone: true,
                ..target("reminder")
            },
        );
        targets.remember(
            2,
            DesktopTarget {
                event: Some(event()),
                ..target("invitation")
            },
        );
        targets.remember(2, target("test-notification"));
        assert!(targets.latest_message_target().is_none());

        // The first real message notification is the latest one.
        targets.remember(3, target("chat-a"));
        assert_eq!(
            targets.latest_message_target().unwrap().conversation_id,
            "chat-a"
        );

        // A newer notification wins, even if it is not the newest entry.
        targets.remember(
            4,
            DesktopTarget {
                stands_alone: true,
                ..target("another-reminder")
            },
        );
        targets.remember(
            5,
            DesktopTarget {
                event: Some(event()),
                ..target("another-invitation")
            },
        );
        targets.remember(6, target("chat-b"));
        assert_eq!(
            targets.latest_message_target().unwrap().conversation_id,
            "chat-b"
        );
    }
}
