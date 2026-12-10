use std::collections::VecDeque;

use rmcp::schemars;
use serde::{Deserialize, Serialize};

const CHANGE_CAPACITY: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActiveSpeaker {
    pub mri: String,
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpeakerChange {
    pub seq: u64,
    pub observed_at_unix_ms: i64,
    pub speakers: Vec<ActiveSpeaker>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpeakerActivity {
    pub call_id: u64,
    pub call_started_at_unix_ms: i64,
    pub changes: Vec<SpeakerChange>,
    pub cursor: u64,
    pub missed_changes: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetSpeakerActivityParams {
    /// Meeting chat id as returned by list_meetings (meeting_chat_id).
    pub meeting_chat_id: String,
    /// cursor from the previous call. Omit it to get every retained change of the call; the last one is the current state.
    pub cursor: Option<u64>,
    /// Seconds to wait for a change after cursor while the call runs. Default 0, max 50.
    pub timeout_seconds: Option<u64>,
}

/// Who is speaking in one call of a meeting chat, as a list of changes. Each
/// change holds everyone speaking from its time until the next change.
#[derive(Debug)]
pub(crate) struct SpeakerLog {
    call_id: u64,
    started_at_unix_ms: i64,
    changes: VecDeque<SpeakerChange>,
    evicted: bool,
}

impl SpeakerLog {
    pub(crate) fn new(call_id: u64, started_at_unix_ms: i64) -> Self {
        SpeakerLog {
            call_id,
            started_at_unix_ms,
            changes: VecDeque::new(),
            evicted: false,
        }
    }

    pub(crate) fn call_id(&self) -> u64 {
        self.call_id
    }

    pub(crate) fn record(
        &mut self,
        seq: u64,
        at_unix_ms: i64,
        speakers: Vec<ActiveSpeaker>,
    ) -> bool {
        let speakers = normalized(speakers);
        let unchanged = match self.changes.back() {
            Some(current) => same_people(&current.speakers, &speakers),
            None => speakers.is_empty(),
        };
        if unchanged {
            return false;
        }
        self.changes.push_back(SpeakerChange {
            seq,
            observed_at_unix_ms: at_unix_ms,
            speakers,
        });
        if self.changes.len() > CHANGE_CAPACITY {
            self.changes.pop_front();
            self.evicted = true;
        }
        true
    }

    pub(crate) fn read(&self, cursor: Option<u64>) -> SpeakerActivity {
        let after = cursor.unwrap_or(0);
        let changes: Vec<SpeakerChange> = self
            .changes
            .iter()
            .filter(|change| change.seq > after)
            .cloned()
            .collect();
        let missed_changes = self.evicted
            && self
                .changes
                .front()
                .is_some_and(|oldest| after.saturating_add(1) < oldest.seq);
        SpeakerActivity {
            call_id: self.call_id,
            call_started_at_unix_ms: self.started_at_unix_ms,
            cursor: changes.last().map_or(after, |change| change.seq),
            changes,
            missed_changes,
        }
    }
}

fn normalized(mut speakers: Vec<ActiveSpeaker>) -> Vec<ActiveSpeaker> {
    speakers.sort_by(|left, right| left.mri.cmp(&right.mri));
    speakers.dedup_by(|left, right| left.mri == right.mri);
    speakers
}

fn same_people(left: &[ActiveSpeaker], right: &[ActiveSpeaker]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| left.mri == right.mri)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speaker(mri: &str) -> ActiveSpeaker {
        ActiveSpeaker {
            mri: mri.to_owned(),
            display_name: Some(mri.to_uppercase()),
        }
    }

    fn mris(change: &SpeakerChange) -> Vec<&str> {
        change
            .speakers
            .iter()
            .map(|speaker| speaker.mri.as_str())
            .collect()
    }

    #[test]
    fn overlapping_speakers_stay_together_in_one_change() {
        let mut log = SpeakerLog::new(1, 1000);
        assert!(log.record(1, 1100, vec![speaker("a")]));
        assert!(log.record(2, 1300, vec![speaker("b"), speaker("a"), speaker("b")]));
        assert!(log.record(3, 1500, Vec::new()));
        let read = log.read(None);
        let sets: Vec<Vec<&str>> = read.changes.iter().map(mris).collect();
        assert_eq!(sets, vec![vec!["a"], vec!["a", "b"], vec![]]);
        assert_eq!((read.call_id, read.call_started_at_unix_ms), (1, 1000));
        assert_eq!(read.cursor, 3);
        assert!(!read.missed_changes);
    }

    #[test]
    fn the_same_people_again_is_not_a_change() {
        let mut log = SpeakerLog::new(1, 0);
        assert!(!log.record(1, 10, Vec::new()));
        assert!(log.record(2, 20, vec![speaker("a"), speaker("b")]));
        assert!(!log.record(3, 30, vec![speaker("b"), speaker("a")]));
        assert_eq!(log.read(None).changes.len(), 1);
    }

    #[test]
    fn a_cursor_returns_only_later_changes() {
        let mut log = SpeakerLog::new(1, 0);
        log.record(4, 10, vec![speaker("a")]);
        log.record(9, 20, vec![speaker("b")]);
        let read = log.read(Some(4));
        assert_eq!(
            read.changes
                .iter()
                .map(|change| change.seq)
                .collect::<Vec<_>>(),
            [9]
        );
        let caught_up = log.read(Some(9));
        assert!(caught_up.changes.is_empty());
        assert_eq!(caught_up.cursor, 9);
    }

    #[test]
    fn a_cursor_behind_the_evicted_changes_reports_the_gap() {
        let mut log = SpeakerLog::new(1, 0);
        for seq in 1..=(CHANGE_CAPACITY as u64 + 5) {
            let who = if seq % 2 == 0 { "a" } else { "b" };
            log.record(seq, seq as i64, vec![speaker(who)]);
        }
        assert_eq!(log.read(None).changes.len(), CHANGE_CAPACITY);
        assert!(log.read(None).missed_changes);
        assert!(log.read(Some(2)).missed_changes);
        assert!(!log.read(Some(5)).missed_changes);
        assert!(!log.read(Some(u64::MAX)).missed_changes);
    }
}
