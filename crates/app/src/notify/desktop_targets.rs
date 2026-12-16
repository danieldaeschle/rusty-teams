use std::collections::VecDeque;

use app_base::orgs::Org;
use gpui_kit::Entity;

use crate::app_state::AppState;

const CAPACITY: usize = 200;

#[derive(Clone, Debug, PartialEq)]
pub struct DesktopTarget {
    pub conversation_id: String,
    pub message_id: String,
    pub org: Option<Org>,
    pub source: Option<Entity<AppState>>,
    pub is_channel: bool,
    pub proposal_id: Option<String>,
}

#[derive(Default)]
pub struct DesktopTargets {
    entries: VecDeque<(u64, DesktopTarget)>,
}

impl DesktopTargets {
    pub fn remember(&mut self, id: u64, target: DesktopTarget) {
        if let Some(entry) = self.entries.iter_mut().find(|(known, _)| *known == id) {
            entry.1 = target;
            return;
        }
        if self.entries.len() == CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back((id, target));
    }

    pub fn get(&self, id: u64) -> Option<&DesktopTarget> {
        self.entries
            .iter()
            .find(|(known, _)| *known == id)
            .map(|(_, target)| target)
    }
}

#[cfg(test)]
mod tests {
    use super::{CAPACITY, DesktopTarget, DesktopTargets};

    fn target(conversation_id: &str) -> DesktopTarget {
        DesktopTarget {
            conversation_id: conversation_id.to_owned(),
            message_id: "m".to_owned(),
            org: None,
            source: None,
            is_channel: false,
            proposal_id: None,
        }
    }

    #[test]
    fn a_target_outlives_its_toast() {
        let mut targets = DesktopTargets::default();
        targets.remember(1, target("a"));
        targets.remember(2, target("b"));
        assert_eq!(targets.get(1), Some(&target("a")));
        assert_eq!(targets.get(3), None);
    }

    #[test]
    fn remembering_again_updates_without_growing() {
        let mut targets = DesktopTargets::default();
        targets.remember(1, target("a"));
        targets.remember(1, target("b"));
        assert_eq!(targets.get(1), Some(&target("b")));
        assert_eq!(targets.entries.len(), 1);
    }

    #[test]
    fn the_oldest_target_goes_first() {
        let mut targets = DesktopTargets::default();
        for id in 0..=CAPACITY as u64 {
            targets.remember(id, target("a"));
        }
        assert_eq!(targets.get(0), None);
        assert!(targets.get(1).is_some());
        assert!(targets.get(CAPACITY as u64).is_some());
    }
}
