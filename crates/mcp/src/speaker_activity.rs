use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use rmcp::schemars;

const CHANGE_CAPACITY: usize = 2000;
/// How long the speaker log of a finished call stays readable, so a client that
/// transcribes the end of the meeting after leaving still finds its speakers.
const ENDED_RETENTION_MS: i64 = 15 * 60 * 1000;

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
    pub in_call: bool,
    pub call_started_at_unix_ms: i64,
    pub changes: Vec<SpeakerChange>,
    pub next_cursor: u64,
    pub missed_changes: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetSpeakerActivityParams {
    /// Meeting chat id as returned by list_meetings (meeting_chat_id).
    pub meeting_chat_id: String,
    /// next_cursor from the previous call. Omit it to get every retained change; the last one is the current state.
    pub cursor: Option<u64>,
    /// Seconds to wait for a change after cursor when there is none yet. Default 0, max 50.
    pub timeout_seconds: Option<u64>,
}

/// Who is speaking in one call of a meeting chat, as a list of changes. Each
/// change holds everyone speaking from its time until the next change.
#[derive(Debug)]
pub(crate) struct SpeakerLog {
    call_id: u64,
    started_at_unix_ms: i64,
    ended_at_unix_ms: Option<i64>,
    changes: VecDeque<SpeakerChange>,
    evicted: bool,
}

impl SpeakerLog {
    pub(crate) fn new(call_id: u64, started_at_unix_ms: i64) -> Self {
        SpeakerLog {
            call_id,
            started_at_unix_ms,
            ended_at_unix_ms: None,
            changes: VecDeque::new(),
            evicted: false,
        }
    }

    pub(crate) fn call_id(&self) -> u64 {
        self.call_id
    }

    pub(crate) fn expired(&self, now_unix_ms: i64) -> bool {
        self.ended_at_unix_ms
            .is_some_and(|ended| now_unix_ms - ended > ENDED_RETENTION_MS)
    }

    /// Adds a change unless it repeats the current speakers. Returns whether it was added.
    pub(crate) fn record(
        &mut self,
        seq: u64,
        at_unix_ms: i64,
        speakers: Vec<ActiveSpeaker>,
    ) -> bool {
        if self.ended_at_unix_ms.is_some() {
            return false;
        }
        let speakers = normalized(speakers);
        let current = self.changes.back().map(|change| change.speakers.as_slice());
        let unchanged = match current {
            Some(current) => same_people(current, &speakers),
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

    /// Closes the log: whoever was speaking stops at `at_unix_ms`. Returns whether a change was added.
    pub(crate) fn end(&mut self, seq: u64, at_unix_ms: i64) -> bool {
        if self.ended_at_unix_ms.is_some() {
            return false;
        }
        let added = self.record(seq, at_unix_ms, Vec::new());
        self.ended_at_unix_ms = Some(at_unix_ms);
        added
    }

    pub(crate) fn read(&self, cursor: Option<u64>) -> SpeakerActivity {
        let after = cursor.unwrap_or(0);
        let changes: Vec<SpeakerChange> = self
            .changes
            .iter()
            .filter(|change| change.seq > after)
            .cloned()
            .collect();
        let oldest = self.changes.front().map(|change| change.seq);
        let missed_changes = self.evicted
            && oldest.is_some_and(|oldest| cursor.is_none_or(|cursor| cursor + 1 < oldest));
        let next_cursor = changes.last().map_or(after, |change| change.seq);
        SpeakerActivity {
            in_call: self.ended_at_unix_ms.is_none(),
            call_started_at_unix_ms: self.started_at_unix_ms,
            changes,
            next_cursor,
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
        assert_eq!(read.next_cursor, 3);
        assert!(read.in_call && !read.missed_changes);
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
        assert_eq!(caught_up.next_cursor, 9);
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
    }

    #[test]
    fn ending_closes_the_last_speakers_and_stops_recording() {
        let mut log = SpeakerLog::new(1, 0);
        log.record(1, 10, vec![speaker("a")]);
        assert!(log.end(2, 50));
        assert!(!log.record(3, 60, vec![speaker("b")]));
        let read = log.read(None);
        assert!(!read.in_call);
        assert_eq!(read.changes.last().map(mris), Some(vec![]));
        assert!(!log.expired(50 + ENDED_RETENTION_MS));
        assert!(log.expired(51 + ENDED_RETENTION_MS));
    }
}
