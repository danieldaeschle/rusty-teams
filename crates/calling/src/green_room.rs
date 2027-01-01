//! The green room: presenters meet there first, and one of them starts the meeting for the
//! attendees.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::trouter_events::find_key;

/// Teams web: `updateMeetingLiveStateCompletionTimeoutSec`.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(45);
/// Another presenter was faster: `StagingRoomIncorrectSequence` and
/// `StagingRoomActionAlreadyInProgress` in Teams web, which reports neither as a failure.
const SOMEBODY_ELSE_STARTS: [i64; 2] = [6021, 6022];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    #[default]
    Staging,
    Live,
    Ended,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StartRequest {
    operation: String,
    sent: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GreenRoom {
    enabled: bool,
    inside: bool,
    phase: Phase,
    sequence: u64,
    request: Option<StartRequest>,
}

impl GreenRoom {
    /// You are in the green room and nobody has started the meeting yet.
    pub fn is_waiting(&self) -> bool {
        self.enabled && self.inside && self.phase == Phase::Staging
    }

    pub fn is_starting(&self) -> bool {
        self.request.is_some()
    }

    /// The number of the state that a start replaces.
    pub(crate) fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Meeting details and your own entry in the roster. True when something changed.
    pub fn apply(&mut self, body: &Value, own_mri: &str, own_endpoint: &str) -> bool {
        let before = self.clone();
        if let Some(capability) = find_key(body, "meetingCapability") {
            if let Some(enabled) = capability["stagingRoomEnabled"].as_bool() {
                self.enabled = enabled;
            }
            let state = &capability["meetingLiveState"];
            let sequence = state["seqNum"].as_u64();
            // An update that was late must not bring the button back.
            if sequence.is_none_or(|sequence| sequence >= self.sequence) {
                self.sequence = sequence.unwrap_or(self.sequence);
                match state["phase"].as_str() {
                    Some("live") => self.phase = Phase::Live,
                    Some("ended") => self.phase = Phase::Ended,
                    Some(_) => self.phase = Phase::Staging,
                    None => {}
                }
            }
        }
        // An entry without groups says nothing about them.
        let endpoint = body["participants"][own_mri]["endpoints"].get(own_endpoint);
        if let Some(details) = endpoint.and_then(|endpoint| endpoint.get("meetingGroupDetails")) {
            self.inside = details["groups"]["greenGroup"]
                .as_array()
                .is_some_and(|groups| !groups.is_empty());
        }
        if self.phase != Phase::Staging {
            self.request = None;
        }
        *self != before
    }

    pub fn start(&mut self, operation: String, now: Instant) {
        self.request = Some(StartRequest {
            operation,
            sent: now,
        });
    }

    /// The server's answer to the start. True when the meeting could not be started.
    pub fn answered(&mut self, body: &Value) -> bool {
        let answer = &body["updateMeetingLiveStateResponse"];
        let Some(request) = &self.request else {
            return false;
        };
        if answer["operationId"].as_str() != Some(&request.operation) {
            return false;
        }
        self.request = None;
        let result = &answer["result"];
        if result["code"].as_i64() == Some(0) {
            self.phase = Phase::Live;
            // The server counts on from the state this start replaced.
            self.sequence += 1;
            return false;
        }
        let reason = result["subCode"].as_i64();
        !reason.is_some_and(|reason| SOMEBODY_ELSE_STARTS.contains(&reason))
    }

    /// True once when no answer came in time.
    pub fn take_overdue(&mut self, now: Instant) -> bool {
        self.request
            .take_if(|request| now.saturating_duration_since(request.sent) >= ANSWER_TIMEOUT)
            .is_some()
    }
}

pub fn start_meeting_body(from: Value, sequence: u64, status_url: &str, operation: &str) -> Value {
    json!({
        "from": from,
        "meetingLiveState": {"phase": "live", "sequenceNumber": sequence},
        "links": {"updateMeetingLiveStateStatus": status_url},
        "operationId": operation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: &str = "8:orgid:ada";

    fn details(phase: &str, sequence: u64) -> Value {
        json!({"meetingDetails": {"meetingCapability": {
            "stagingRoomEnabled": true,
            "meetingLiveState": {"phase": phase, "seqNum": sequence},
        }}})
    }

    fn roster(endpoint: Value) -> Value {
        json!({"participants": {OWN: {"endpoints": {"own": endpoint}}}})
    }

    fn waiting() -> GreenRoom {
        let mut room = GreenRoom::default();
        assert!(room.apply(&details("staging", 3), OWN, "own"));
        assert!(!room.is_waiting(), "an attendee is not in the green room");
        let inside = json!({"meetingGroupDetails": {"groups": {"greenGroup": [{"id": "g"}]}}});
        assert!(room.apply(&roster(inside), OWN, "own"));
        assert!(room.is_waiting());
        room
    }

    fn answer(operation: &str, code: i64, reason: i64) -> Value {
        json!({"updateMeetingLiveStateResponse": {
            "operationId": operation,
            "result": {"code": code, "subCode": reason},
        }})
    }

    #[test]
    fn only_the_green_room_waits_until_the_meeting_is_live() {
        let mut room = waiting();
        assert_eq!(room.sequence(), 3);
        assert!(!room.apply(&roster(json!({"call": {}})), OWN, "own"));
        assert!(room.is_waiting());
        room.start("op".into(), Instant::now());
        room.apply(&details("live", 4), OWN, "own");
        assert!(!room.is_waiting() && !room.is_starting());
        room.apply(&details("staging", 3), OWN, "own");
        assert!(!room.is_waiting(), "the update was late");
        let mut left = waiting();
        left.apply(&roster(json!({"meetingGroupDetails": {}})), OWN, "own");
        assert!(!left.is_waiting());
    }

    #[test]
    fn a_refused_start_is_reported_unless_somebody_else_was_faster() {
        for (code, reason, failed) in [(0, 0, false), (403, 0, true), (409, 6021, false)] {
            let mut room = waiting();
            room.start("op".into(), Instant::now());
            assert!(!room.answered(&answer("other", 403, 0)));
            assert!(room.is_starting());
            assert_eq!(room.answered(&answer("op", code, reason)), failed, "{code}");
            assert!(!room.is_starting());
            assert_eq!(room.is_waiting(), code != 0);
            room.apply(&details("staging", 3), OWN, "own");
            assert_eq!(room.is_waiting(), code != 0, "the update was late");
        }
        let mut room = waiting();
        room.start("op".into(), Instant::now());
        let unreadable = json!({"updateMeetingLiveStateResponse": {"operationId": "op"}});
        assert!(room.answered(&unreadable) && room.is_waiting());
    }

    #[test]
    fn a_start_without_an_answer_can_be_tried_again() {
        let now = Instant::now();
        let mut room = waiting();
        room.start("op".into(), now);
        assert!(!room.take_overdue(now));
        assert!(room.take_overdue(now + ANSWER_TIMEOUT));
        assert!(room.is_waiting() && !room.is_starting());
    }
}
