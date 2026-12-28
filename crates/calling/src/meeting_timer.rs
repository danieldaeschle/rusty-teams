use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Map, Value, json};

use crate::trouter_events::find_key;

const TIMER_STATE_KEY: &str = "timer";
const ADHOC_TIMER_KEY: &str = "adhocTimer";
const WARNING_CAP_MS: u64 = 60_000;
const WARNING_MIN_MS: u64 = 10_000;

/// Default duration shown in the Teams meeting timer setup popover (5 minutes).
pub const DEFAULT_TIMER_DURATION_MS: u64 = 300_000;
/// Shortest selectable timer duration (1 second on wire; UI steps in whole minutes).
pub const MIN_TIMER_DURATION_MS: u64 = 1_000;
/// Longest selectable timer duration (100 minutes, matching Teams web).
pub const MAX_TIMER_DURATION_MS: u64 = 6_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimerStatus {
    InProgress,
    Paused,
    #[default]
    Cancelled,
}

impl TimerStatus {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "InProgress" => Some(TimerStatus::InProgress),
            "Paused" => Some(TimerStatus::Paused),
            "Cancelled" | "Configuring" => Some(TimerStatus::Cancelled),
            _ => None,
        }
    }

    pub fn wire(self) -> &'static str {
        match self {
            TimerStatus::InProgress => "InProgress",
            TimerStatus::Paused => "Paused",
            TimerStatus::Cancelled => "Cancelled",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerTone {
    Normal,
    Warning,
    Overtime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeetingTimerAction {
    Start { duration_ms: u64 },
    Pause,
    Resume,
    Reset,
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingTimerState {
    pub status: TimerStatus,
    pub original_duration_ms: u64,
    pub remaining_duration_ms: i64,
    pub last_edit_time_ms: Option<i64>,
    pub start_time_ms: Option<i64>,
    pub section_title: String,
    pub previous_status: Option<TimerStatus>,
    pub sequence_number: u64,
    other_timers: Map<String, Value>,
}

impl Default for MeetingTimerState {
    fn default() -> Self {
        MeetingTimerState {
            status: TimerStatus::Cancelled,
            original_duration_ms: 0,
            remaining_duration_ms: 0,
            last_edit_time_ms: None,
            start_time_ms: None,
            section_title: String::new(),
            previous_status: None,
            sequence_number: 0,
            other_timers: Map::new(),
        }
    }
}

impl MeetingTimerState {
    pub fn is_active(&self) -> bool {
        matches!(self.status, TimerStatus::InProgress | TimerStatus::Paused)
    }

    /// Remaining milliseconds at `now_ms`. Negative values represent overtime.
    pub fn remaining_ms(&self, now_ms: i64) -> i64 {
        match self.status {
            TimerStatus::Cancelled => 0,
            TimerStatus::Paused => self.remaining_duration_ms,
            TimerStatus::InProgress => {
                let elapsed = self
                    .last_edit_time_ms
                    .map_or(0, |edited_at| now_ms.saturating_sub(edited_at).max(0));
                self.remaining_duration_ms.saturating_sub(elapsed)
            }
        }
    }

    /// Remaining fraction in `0.0..=1.0` for the progress bar.
    pub fn progress(&self, now_ms: i64) -> f32 {
        if self.original_duration_ms == 0 {
            return 0.0;
        }
        let remaining = self.remaining_ms(now_ms).max(0) as f32;
        (remaining / self.original_duration_ms as f32).clamp(0.0, 1.0)
    }

    /// Visual urgency tone matching Teams: normal, amber near zero, red at zero or overtime.
    pub fn tone(&self, now_ms: i64) -> TimerTone {
        if !self.is_active() {
            return TimerTone::Normal;
        }
        let remaining = self.remaining_ms(now_ms);
        if remaining <= 0 {
            return TimerTone::Overtime;
        }
        let threshold =
            (self.original_duration_ms / 10).clamp(WARNING_MIN_MS, WARNING_CAP_MS) as i64;
        if remaining <= threshold {
            TimerTone::Warning
        } else {
            TimerTone::Normal
        }
    }

    /// Serializes `adhocTimer` (plus any preserved sibling timers) into the JSON string
    /// stored in `meetingStates.timer.value.data`.
    pub fn wire_data_json(&self) -> String {
        let mut root = self.other_timers.clone();
        let last_edit_timestamp = self.last_edit_time_ms.and_then(format_iso_utc);
        let start_timestamp = self
            .start_time_ms
            .or(self.last_edit_time_ms)
            .and_then(format_iso_utc);
        let mut adhoc = Map::new();
        adhoc.insert("state".to_owned(), json!(self.status.wire()));
        adhoc.insert(
            "remainingDuration".to_owned(),
            json!(self.remaining_duration_ms),
        );
        if let Some(timestamp) = &last_edit_timestamp {
            adhoc.insert("lastEditTime".to_owned(), json!(timestamp));
        }
        if let Some(previous) = self.previous_status {
            adhoc.insert("previousState".to_owned(), json!(previous.wire()));
        }
        let sections = if self.status == TimerStatus::Cancelled {
            Vec::new()
        } else {
            let mut section = Map::new();
            section.insert("title".to_owned(), json!(self.section_title));
            section.insert(
                "originalDuration".to_owned(),
                json!(self.original_duration_ms),
            );
            if let Some(timestamp) = &start_timestamp {
                section.insert("startTime".to_owned(), json!(timestamp));
            }
            vec![Value::Object(section)]
        };
        adhoc.insert("sections".to_owned(), Value::Array(sections));
        root.insert(ADHOC_TIMER_KEY.to_owned(), Value::Object(adhoc));
        Value::Object(root).to_string()
    }
}

/// Computes the next shared timer state for a presenter action at `now_ms`.
/// Returns `None` when the action is a no-op or invalid for the current state.
pub fn apply_action(
    current: Option<&MeetingTimerState>,
    action: MeetingTimerAction,
    sequence_number: u64,
    now_ms: i64,
) -> Option<MeetingTimerState> {
    let other_timers = current
        .map(|state| state.other_timers.clone())
        .unwrap_or_default();
    let previous_status = current.map(|state| state.status);
    match action {
        MeetingTimerAction::Start { duration_ms } => {
            let clamped = duration_ms.clamp(MIN_TIMER_DURATION_MS, MAX_TIMER_DURATION_MS);
            Some(MeetingTimerState {
                status: TimerStatus::InProgress,
                original_duration_ms: clamped,
                remaining_duration_ms: clamped as i64,
                last_edit_time_ms: Some(now_ms),
                start_time_ms: Some(now_ms),
                section_title: String::new(),
                previous_status: Some(previous_status.unwrap_or(TimerStatus::Cancelled)),
                sequence_number,
                other_timers,
            })
        }
        MeetingTimerAction::Pause => {
            let existing = current.filter(|state| state.status == TimerStatus::InProgress)?;
            let remaining = existing.remaining_ms(now_ms);
            Some(MeetingTimerState {
                status: TimerStatus::Paused,
                original_duration_ms: existing.original_duration_ms,
                remaining_duration_ms: remaining,
                last_edit_time_ms: Some(now_ms),
                start_time_ms: existing.start_time_ms,
                section_title: existing.section_title.clone(),
                previous_status: Some(TimerStatus::InProgress),
                sequence_number,
                other_timers,
            })
        }
        MeetingTimerAction::Resume => {
            let existing = current.filter(|state| state.status == TimerStatus::Paused)?;
            Some(MeetingTimerState {
                status: TimerStatus::InProgress,
                original_duration_ms: existing.original_duration_ms,
                remaining_duration_ms: existing.remaining_duration_ms,
                last_edit_time_ms: Some(now_ms),
                start_time_ms: existing.start_time_ms,
                section_title: existing.section_title.clone(),
                previous_status: Some(TimerStatus::Paused),
                sequence_number,
                other_timers,
            })
        }
        MeetingTimerAction::Reset => {
            let existing = current.filter(|state| state.is_active())?;
            let duration = existing
                .original_duration_ms
                .clamp(MIN_TIMER_DURATION_MS, MAX_TIMER_DURATION_MS);
            Some(MeetingTimerState {
                status: existing.status,
                original_duration_ms: duration,
                remaining_duration_ms: duration as i64,
                last_edit_time_ms: Some(now_ms),
                start_time_ms: Some(now_ms),
                section_title: existing.section_title.clone(),
                previous_status: Some(existing.status),
                sequence_number,
                other_timers,
            })
        }
        MeetingTimerAction::Cancel => {
            current.filter(|state| state.is_active())?;
            Some(MeetingTimerState {
                status: TimerStatus::Cancelled,
                original_duration_ms: 0,
                remaining_duration_ms: 0,
                last_edit_time_ms: None,
                start_time_ms: None,
                section_title: String::new(),
                previous_status: None,
                sequence_number,
                other_timers,
            })
        }
    }
}

/// Builds the `POST updateMeetingStates` body matching Teams web (`calling-shell` `updateMeetingStatesAsync`).
///
/// A request names the state it changes, not the one it makes: the server counts up itself and
/// refuses any other number with "Invalid Sequence Number".
pub fn update_meeting_states_body(
    from: Value,
    state: &MeetingTimerState,
    status_callback_url: &str,
    operation_id: &str,
) -> Value {
    json!({
        "from": from,
        "meetingStates": {
            TIMER_STATE_KEY: {
                "value": {
                    "data": state.wire_data_json(),
                },
                "sequenceNumber": state.sequence_number.saturating_sub(1),
            }
        },
        "updateMeetingStatesStatus": status_callback_url,
        "operationId": operation_id,
    })
}

/// Result of handling a `/conversation/updateMeetingStatesStatus/` callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimerStatusOutcome {
    Ignored,
    /// The server accepted the change. Contains the reconciled state whenever it differs from
    /// what the UI was last shown (for instance after an earlier overlapping change rolled back).
    Confirmed(Option<MeetingTimerState>),
    Failed {
        rolled_back: MeetingTimerState,
    },
}

/// Tracks the shared meeting timer across conversation updates, discarding stale sequence numbers
/// and rolling back optimistic local updates if the server rejects them asynchronously.
#[derive(Debug, Clone, Default)]
pub struct MeetingTimerWatcher {
    sequence_number: u64,
    current: Option<MeetingTimerState>,
    /// What the server has: a refused change goes back to it, also when more changes were sent
    /// on top of the refused one.
    confirmed_sequence: u64,
    confirmed: Option<MeetingTimerState>,
    /// Sent changes without an answer, by operation, oldest first.
    pending: Vec<PendingChange>,
}

#[derive(Debug, Clone)]
struct PendingChange {
    operation_id: String,
    state: MeetingTimerState,
    /// A change it was made on top of was refused, so it is no longer what the user sees.
    taken_back: bool,
}

impl MeetingTimerWatcher {
    pub fn current(&self) -> Option<&MeetingTimerState> {
        self.current.as_ref()
    }

    pub fn next_sequence(&self) -> u64 {
        self.sequence_number.saturating_add(1)
    }

    pub fn record_local(&mut self, operation_id: String, state: MeetingTimerState) {
        self.pending.push(PendingChange {
            operation_id,
            state: state.clone(),
            taken_back: false,
        });
        self.sequence_number = self.sequence_number.max(state.sequence_number);
        self.current = Some(state);
    }

    /// Processes a `/conversation/updateMeetingStatesStatus/` callback body.
    /// Rolls back the matching optimistic update when the server reports a non-2xx transaction end.
    pub fn handle_status_response(&mut self, body: &Value) -> TimerStatusOutcome {
        let Some(entries) = body
            .get("updateMeetingStatesResponse")
            .and_then(Value::as_array)
        else {
            return TimerStatusOutcome::Ignored;
        };
        let mut saw_timer = false;
        let mut failed = false;
        for entry in entries {
            if entry.get("meetingStateName").and_then(Value::as_str) != Some(TIMER_STATE_KEY) {
                continue;
            }
            saw_timer = true;
            // Teams answers an accepted change with 0, "No Error.".
            let code = entry
                .pointer("/transactionEnd/code")
                .and_then(json_u64)
                .unwrap_or(0);
            if code != 0 && !(200..300).contains(&code) {
                failed = true;
            }
        }
        if !saw_timer {
            return TimerStatusOutcome::Ignored;
        }
        let operation_id = body.get("operationId").and_then(Value::as_str);
        let answered = self
            .pending
            .iter()
            .position(|change| operation_id.is_none_or(|id| id == change.operation_id));
        let Some(answered) = answered else {
            return TimerStatusOutcome::Ignored;
        };
        let PendingChange {
            state, taken_back, ..
        } = self.pending.remove(answered);
        if failed {
            if !taken_back {
                self.current = self.confirmed.clone();
                for change in &mut self.pending {
                    change.taken_back = true;
                }
            }
            // The server takes a change only on top of what it has. The later changes on their way
            // build on the refused one, so the next edit starts from the confirmed state again.
            self.sequence_number = self.confirmed_sequence;
            return TimerStatusOutcome::Failed {
                rolled_back: self.current.clone().unwrap_or_default(),
            };
        }
        if state.sequence_number >= self.confirmed_sequence {
            self.confirmed_sequence = state.sequence_number;
            self.confirmed = Some(state);
        }
        // The changes made after the accepted one count again.
        for change in self.pending.iter_mut().skip(answered) {
            if change.state.sequence_number > self.confirmed_sequence {
                change.taken_back = false;
            }
        }
        // Reconcile `current` and `sequence_number` with the newest surviving state: if a newer
        // pending edit is still in flight above `confirmed_sequence`, keep it optimistic;
        // otherwise restore `confirmed` (recovering from an earlier rejected overlapping edit).
        let (target_sequence, target_state) = self
            .pending
            .iter()
            .filter(|change| !change.taken_back)
            .map(|change| &change.state)
            .max_by_key(|pending_state| pending_state.sequence_number)
            .filter(|pending_state| pending_state.sequence_number > self.confirmed_sequence)
            .map(|pending_state| (pending_state.sequence_number, Some(pending_state.clone())))
            .unwrap_or_else(|| (self.confirmed_sequence, self.confirmed.clone()));
        self.sequence_number = target_sequence;
        let changed = self.current != target_state;
        self.current = target_state;
        let updated = changed.then(|| self.current.clone().unwrap_or_default());
        TimerStatusOutcome::Confirmed(updated)
    }

    pub fn apply(&mut self, body: &Value) -> Option<MeetingTimerState> {
        let timer_entry = match find_key(body, "meetingStates") {
            Some(states) => states.get(TIMER_STATE_KEY)?,
            None => find_key(body, TIMER_STATE_KEY)?,
        };
        let sequence = timer_entry["sequenceNumber"].as_u64().unwrap_or_default();
        let below_own_change = self.current.is_some() && sequence < self.sequence_number;
        if below_own_change && sequence <= self.confirmed_sequence {
            return None;
        }
        let parsed = parse_timer_entry(timer_entry, sequence)?;
        self.confirmed_sequence = sequence;
        self.confirmed = Some(parsed.clone());
        if below_own_change {
            // Somebody else's change, while newer ones of this user are on their way: it shows
            // once those are refused, or now when they were taken back.
            if self
                .pending
                .iter()
                .any(|change| !change.taken_back && change.state.sequence_number > sequence)
            {
                return None;
            }
        } else {
            self.sequence_number = sequence;
            self.pending
                .retain(|change| change.state.sequence_number > sequence);
        }
        let previous = self.current.replace(parsed.clone());
        let changed = match previous {
            Some(ref old) => old != &parsed,
            None => parsed.is_active(),
        };
        changed.then_some(parsed)
    }
}

/// The clock starts when the server took the change (`changed_at_ms`), as in Teams web: Teams
/// clients start a timer without a time of their own, and pause one with the time still left when
/// it last started.
fn settle_times(state: &mut MeetingTimerState, changed_at_ms: i64) {
    let was_running = state.previous_status == Some(TimerStatus::InProgress);
    match state.last_edit_time_ms {
        Some(edited_at) if was_running => {
            state.remaining_duration_ms = state
                .remaining_duration_ms
                .saturating_sub(changed_at_ms.saturating_sub(edited_at));
        }
        Some(_) if state.previous_status == Some(state.status) => return,
        _ => {}
    }
    state.last_edit_time_ms = Some(changed_at_ms);
}

fn parse_timer_entry(entry: &Value, sequence_number: u64) -> Option<MeetingTimerState> {
    // Teams web reads the value from a JSON text, a call event brings it as an object.
    let unpacked = entry["value"]
        .as_str()
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .filter(|value| value.get("data").is_some())
        .map(|value| json!({"value": value}));
    let entry = unpacked.as_ref().unwrap_or(entry);
    let raw_data = entry["value"]["data"]
        .as_str()
        .or_else(|| entry["value"].as_str());
    let mut data_object: Map<String, Value> = match raw_data {
        Some(text) => serde_json::from_str::<Value>(text)
            .ok()?
            .as_object()?
            .clone(),
        None => entry["value"].as_object()?.clone(),
    };
    let Some(adhoc_value) = data_object.remove(ADHOC_TIMER_KEY) else {
        // Sibling timer update (e.g. agendaTimer) or adhocTimer removal: advance sequence and
        // preserve sibling keys while treating adhocTimer as inactive.
        return Some(MeetingTimerState {
            status: TimerStatus::Cancelled,
            sequence_number,
            other_timers: data_object,
            ..MeetingTimerState::default()
        });
    };
    let adhoc = adhoc_value.as_object()?;
    let status = adhoc
        .get("state")
        .and_then(Value::as_str)
        .and_then(TimerStatus::parse)?;
    let remaining_duration_ms = adhoc
        .get("remainingDuration")
        .and_then(json_i64)
        .unwrap_or(0);
    let sections = adhoc.get("sections").and_then(Value::as_array);
    let sections_duration = sections
        .map(|list| {
            list.iter()
                .filter_map(|section| section.get("originalDuration").and_then(json_u64))
                .fold(0u64, u64::saturating_add)
        })
        .unwrap_or(0);
    let original_duration_ms = if sections_duration > 0 {
        sections_duration
    } else {
        remaining_duration_ms.max(0) as u64
    };
    let first_section = sections.and_then(|list| list.first());
    let start_time_ms = first_section
        .and_then(|section| section.get("startTime"))
        .and_then(Value::as_str)
        .and_then(parse_iso_utc);
    let section_title = first_section
        .and_then(|section| section.get("title"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let last_edit_time_ms = adhoc
        .get("lastEditTime")
        .and_then(Value::as_str)
        .and_then(parse_iso_utc);
    let previous_status = adhoc
        .get("previousState")
        .and_then(Value::as_str)
        .and_then(TimerStatus::parse);
    let mut state = MeetingTimerState {
        status,
        original_duration_ms,
        remaining_duration_ms,
        last_edit_time_ms,
        start_time_ms,
        section_title,
        previous_status,
        sequence_number,
        other_timers: data_object,
    };
    let changed_at_ms = entry["value"]["lastEditTime"]
        .as_str()
        .and_then(parse_iso_utc);
    match changed_at_ms {
        Some(changed_at_ms) => settle_times(&mut state, changed_at_ms),
        None => state.last_edit_time_ms = last_edit_time_ms.or(start_time_ms),
    }
    state.start_time_ms = start_time_ms.or(state.last_edit_time_ms);
    Some(state)
}

fn json_i64(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        value
            .as_f64()
            .filter(|number| number.is_finite())
            .map(|number| number.trunc() as i64)
    })
}

fn json_u64(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        value
            .as_f64()
            .filter(|number| number.is_finite() && *number >= 0.0)
            .map(|number| number.trunc() as u64)
    })
}

fn parse_iso_utc(text: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|timestamp| timestamp.timestamp_millis())
}

fn format_iso_utc(epoch_ms: i64) -> Option<String> {
    DateTime::<Utc>::from_timestamp_millis(epoch_ms)
        .map(|timestamp| timestamp.to_rfc3339_opts(SecondsFormat::Millis, true))
}

/// Formats a countdown value as `MM:SS`, or `+MM:SS` once overtime reaches at least one second.
pub fn format_countdown(remaining_ms: i64) -> String {
    if remaining_ms < 0 {
        let overtime_seconds = remaining_ms.unsigned_abs() / 1000;
        if overtime_seconds == 0 {
            return "00:00".to_owned();
        }
        let minutes = overtime_seconds / 60;
        let seconds = overtime_seconds % 60;
        return format!("+{minutes:02}:{seconds:02}");
    }
    let display_seconds = remaining_ms.saturating_add(999) / 1000;
    let minutes = display_seconds / 60;
    let seconds = display_seconds % 60;
    format!("{minutes:02}:{seconds:02}")
}

pub fn now_epoch_ms() -> i64 {
    Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_round_trip_matches_teams_update_meeting_states_shape() {
        let started_at = 1_766_620_800_000i64;
        let started = apply_action(
            None,
            MeetingTimerAction::Start {
                duration_ms: DEFAULT_TIMER_DURATION_MS,
            },
            1,
            started_at,
        )
        .expect("start produces timer state");
        let body = update_meeting_states_body(
            json!({"id": "8:orgid:me", "endpointId": "ep-1", "participantId": "p-1"}),
            &started,
            "https://trouter/callAgent/c/1/conversation/updateMeetingStatesStatus/",
            "op-1",
        );
        assert_eq!(body["operationId"], "op-1");
        assert_eq!(
            body["updateMeetingStatesStatus"],
            "https://trouter/callAgent/c/1/conversation/updateMeetingStatesStatus/"
        );
        assert_eq!(
            body["meetingStates"]["timer"]["sequenceNumber"], 0,
            "the first change goes out on no timer yet"
        );

        let mut published = body.clone();
        published["meetingStates"]["timer"]["sequenceNumber"] = json!(1);
        let mut watcher = MeetingTimerWatcher::default();
        let parsed = watcher.apply(&published).expect("timer state parsed");
        assert_eq!(parsed.status, TimerStatus::InProgress);
        assert_eq!(parsed.original_duration_ms, 300_000);
        assert_eq!(parsed.remaining_duration_ms, 300_000);
        assert_eq!(parsed.last_edit_time_ms, Some(started_at));
        assert_eq!(parsed.start_time_ms, Some(started_at));
        assert_eq!(parsed.sequence_number, 1);
        assert_eq!(parsed.remaining_ms(started_at + 4_000), 296_000);
        assert_eq!(
            format_countdown(parsed.remaining_ms(started_at + 4_000)),
            "04:56"
        );
    }

    fn from_teams(sequence: u64, changed_at: &str, adhoc: Value) -> Value {
        let data = json!({ "adhocTimer": adhoc }).to_string();
        json!({"meetingStates": {"timer": {
            "sequenceNumber": sequence,
            "value": {"lastEditTime": changed_at, "data": data},
        }}})
    }

    #[test]
    fn a_timer_started_in_another_client_counts_down_and_keeps_its_time_when_paused() {
        let at = |text: &str| parse_iso_utc(text).unwrap();
        let sections = json!([{"title": "", "originalDuration": 600_000}]);
        // Teams web starts a timer with `lastEditTime: undefined`, which leaves the key out.
        let started = from_teams(
            1,
            "2026-12-28T12:00:00.000Z",
            json!({"state": "InProgress", "remainingDuration": 600_000, "sections": sections}),
        );
        let mut watcher = MeetingTimerWatcher::default();
        let timer = watcher.apply(&started).unwrap();
        assert_eq!(timer.remaining_ms(at("2026-12-28T12:00:30.000Z")), 570_000);

        let paused = from_teams(
            2,
            "2026-12-28T12:01:00.000Z",
            json!({
                "state": "Paused", "previousState": "InProgress", "remainingDuration": 600_000,
                "lastEditTime": "2026-12-28T12:00:00.000Z", "sections": sections,
            }),
        );
        let timer = watcher.apply(&paused).unwrap();
        assert_eq!(timer.status, TimerStatus::Paused);
        assert_eq!(timer.remaining_ms(at("2026-12-28T12:09:00.000Z")), 540_000);

        let resumed = from_teams(
            3,
            "2026-12-28T12:10:00.000Z",
            json!({
                "state": "InProgress", "previousState": "Paused", "remainingDuration": 540_000,
                "lastEditTime": "2026-12-28T12:01:00.000Z", "sections": sections,
            }),
        );
        let timer = watcher.apply(&resumed).unwrap();
        assert_eq!(timer.remaining_ms(at("2026-12-28T12:10:10.000Z")), 530_000);
    }

    #[test]
    fn a_timer_as_one_json_text_is_read_too() {
        let mut body = from_teams(
            1,
            "2026-12-28T12:00:00.000Z",
            json!({"state": "InProgress", "remainingDuration": 60_000, "sections": []}),
        );
        let value = body["meetingStates"]["timer"]["value"].to_string();
        body["meetingStates"]["timer"]["value"] = json!(value);
        let timer = MeetingTimerWatcher::default().apply(&body).unwrap();
        assert_eq!(
            timer.last_edit_time_ms,
            parse_iso_utc("2026-12-28T12:00:00.000Z")
        );
    }

    #[test]
    fn the_answer_teams_gives_to_an_accepted_change_confirms_it() {
        let started = apply_action(
            None,
            MeetingTimerAction::Start {
                duration_ms: 90_000,
            },
            1,
            1_766_620_800_000,
        )
        .unwrap();
        let mut watcher = MeetingTimerWatcher::default();
        watcher.record_local("op-1".into(), started);
        // As received in a test meeting.
        let answer = json!({
            "additionalDetail": {"failureCount": 0, "successCount": 1},
            "operationId": "op-1",
            "updateMeetingStatesResponse": [{
                "meetingStateName": "timer",
                "transactionEnd": {
                    "additionalData": {"sequenceNumber": 0},
                    "code": 0,
                    "phrase": "No Error.",
                    "resultCategories": ["Success"],
                    "subCode": 5999
                }
            }]
        });
        assert_eq!(
            watcher.handle_status_response(&answer),
            TimerStatusOutcome::Confirmed(None)
        );
        assert!(watcher.current().unwrap().is_active());
    }

    #[test]
    fn pause_resume_reset_and_cancel_preserve_remaining_section_metadata_and_siblings() {
        let mut watcher = MeetingTimerWatcher::default();
        let incoming = json!({
            "meetingStates": {
                "timer": {
                    "value": {
                        "data": "{\"adhocTimer\":{\"state\":\"InProgress\",\"remainingDuration\":120000.0,\"lastEditTime\":\"2026-12-25T00:00:00.000Z\",\"previousState\":\"Cancelled\",\"sections\":[{\"title\":\"Sprint Q&A\",\"originalDuration\":120000.0,\"startTime\":\"2026-12-25T00:00:00.000Z\"}]},\"agendaTimer\":{\"state\":\"Cancelled\",\"remainingDuration\":0,\"sections\":[]}}"
                    },
                    "sequenceNumber": 4
                }
            }
        });
        let active = watcher.apply(&incoming).expect("active timer");
        let base_ms = active.last_edit_time_ms.unwrap();
        assert_eq!(active.section_title, "Sprint Q&A");
        assert_eq!(active.start_time_ms, Some(base_ms));
        assert_eq!(watcher.next_sequence(), 5);

        let paused = apply_action(
            Some(&active),
            MeetingTimerAction::Pause,
            5,
            base_ms + 30_000,
        )
        .unwrap();
        assert_eq!(paused.status, TimerStatus::Paused);
        assert_eq!(paused.remaining_duration_ms, 90_000);
        assert_eq!(paused.remaining_ms(base_ms + 80_000), 90_000);
        assert_eq!(paused.start_time_ms, Some(base_ms));
        assert_eq!(paused.section_title, "Sprint Q&A");
        assert!(paused.wire_data_json().contains("\"agendaTimer\""));
        assert!(paused.wire_data_json().contains("\"Sprint Q&A\""));

        let resumed = apply_action(
            Some(&paused),
            MeetingTimerAction::Resume,
            6,
            base_ms + 80_000,
        )
        .unwrap();
        assert_eq!(resumed.status, TimerStatus::InProgress);
        assert_eq!(resumed.start_time_ms, Some(base_ms));
        assert_eq!(resumed.remaining_ms(base_ms + 90_000), 80_000);

        let reset = apply_action(
            Some(&resumed),
            MeetingTimerAction::Reset,
            7,
            base_ms + 95_000,
        )
        .unwrap();
        assert_eq!(reset.remaining_duration_ms, 120_000);
        assert_eq!(reset.original_duration_ms, 120_000);
        assert_eq!(reset.start_time_ms, Some(base_ms + 95_000));

        let cancelled = apply_action(
            Some(&reset),
            MeetingTimerAction::Cancel,
            8,
            base_ms + 100_000,
        )
        .unwrap();
        assert!(!cancelled.is_active());
        assert_eq!(cancelled.status, TimerStatus::Cancelled);
        assert!(cancelled.wire_data_json().contains("\"agendaTimer\""));
    }

    #[test]
    fn invalid_or_noop_actions_return_none() {
        let now = 1_766_620_800_000i64;
        assert!(apply_action(None, MeetingTimerAction::Pause, 1, now).is_none());
        assert!(apply_action(None, MeetingTimerAction::Resume, 1, now).is_none());
        assert!(apply_action(None, MeetingTimerAction::Reset, 1, now).is_none());
        assert!(apply_action(None, MeetingTimerAction::Cancel, 1, now).is_none());

        let running = apply_action(
            None,
            MeetingTimerAction::Start {
                duration_ms: 60_000,
            },
            1,
            now,
        )
        .unwrap();
        assert!(apply_action(Some(&running), MeetingTimerAction::Resume, 2, now).is_none());
        let paused = apply_action(Some(&running), MeetingTimerAction::Pause, 2, now).unwrap();
        assert!(apply_action(Some(&paused), MeetingTimerAction::Pause, 3, now).is_none());
        let cancelled = apply_action(Some(&paused), MeetingTimerAction::Cancel, 3, now).unwrap();
        assert!(apply_action(Some(&cancelled), MeetingTimerAction::Cancel, 4, now).is_none());
        assert!(apply_action(Some(&cancelled), MeetingTimerAction::Reset, 4, now).is_none());
    }

    #[test]
    fn stale_sequence_numbers_and_sibling_only_updates_are_handled_safely() {
        let mut watcher = MeetingTimerWatcher::default();
        let make = |sequence_number: u64, remaining: i64| {
            json!({
                "meetingStates": {
                    "timer": {
                        "value": {
                            "data": format!(
                                "{{\"adhocTimer\":{{\"state\":\"Paused\",\"remainingDuration\":{remaining},\"sections\":[{{\"title\":\"\",\"originalDuration\":300000}}]}}}}"
                            )
                        },
                        "sequenceNumber": sequence_number
                    }
                }
            })
        };
        assert!(watcher.apply(&make(3, 180_000)).is_some());
        assert!(watcher.apply(&make(2, 240_000)).is_none());
        assert!(watcher.apply(&make(3, 180_000)).is_none());
        let newer = watcher.apply(&make(4, 150_000)).expect("newer accepted");
        assert_eq!(newer.remaining_duration_ms, 150_000);

        // Sibling-only update removes adhocTimer while advancing sequence and preserving agendaTimer.
        let sibling_only = json!({
            "meetingStates": {
                "timer": {
                    "value": {
                        "data": "{\"agendaTimer\":{\"state\":\"InProgress\",\"remainingDuration\":60000}}"
                    },
                    "sequenceNumber": 5
                }
            }
        });
        let cleared = watcher
            .apply(&sibling_only)
            .expect("clearing active timer emits cancelled state");
        assert!(!cleared.is_active());
        assert_eq!(watcher.next_sequence(), 6);
        assert!(cleared.wire_data_json().contains("\"agendaTimer\""));

        // Unrelated nested "timer" key is ignored when meetingStates is present without timer.
        let unrelated = json!({
            "meetingStates": { "other": {} },
            "nested": { "timer": { "sequenceNumber": 99, "value": { "data": "{\"adhocTimer\":{\"state\":\"InProgress\",\"remainingDuration\":60000}}" } } }
        });
        assert!(watcher.apply(&unrelated).is_none());
        assert_eq!(watcher.next_sequence(), 6);
    }

    #[test]
    fn failed_async_status_rolls_back_optimistic_state_and_sequence() {
        let mut watcher = MeetingTimerWatcher::default();
        let now = 1_000_000i64;
        let started = apply_action(
            None,
            MeetingTimerAction::Start {
                duration_ms: 120_000,
            },
            1,
            now,
        )
        .unwrap();
        watcher.record_local("op-1".to_owned(), started);
        assert_eq!(watcher.next_sequence(), 2);

        let rejection = json!({
            "operationId": "op-1",
            "updateMeetingStatesResponse": [
                {
                    "meetingStateName": "timer",
                    "transactionEnd": { "code": 403, "subCode": 0, "phrase": "Forbidden" }
                }
            ]
        });
        let outcome = watcher.handle_status_response(&rejection);
        assert!(matches!(
            outcome,
            TimerStatusOutcome::Failed { ref rolled_back } if !rolled_back.is_active()
        ));
        assert!(watcher.current().is_none());
        assert_eq!(watcher.next_sequence(), 1);
    }

    #[test]
    fn two_refused_changes_go_back_to_what_the_server_has() {
        let mut watcher = MeetingTimerWatcher::default();
        let now = 1_000_000i64;
        let duration_ms = 120_000;
        let answer = |operation: &str, code: u16| {
            json!({
                "operationId": operation,
                "updateMeetingStatesResponse": [
                    {"meetingStateName": "timer", "transactionEnd": {"code": code}}
                ]
            })
        };
        let send = |watcher: &mut MeetingTimerWatcher, operation: &str, action| {
            let next =
                apply_action(watcher.current(), action, watcher.next_sequence(), now).unwrap();
            watcher.record_local(operation.to_owned(), next);
        };
        send(
            &mut watcher,
            "start",
            MeetingTimerAction::Start { duration_ms },
        );
        assert_eq!(
            watcher.handle_status_response(&answer("start", 200)),
            TimerStatusOutcome::Confirmed(None)
        );
        send(&mut watcher, "pause", MeetingTimerAction::Pause);
        send(&mut watcher, "reset", MeetingTimerAction::Reset);
        for operation in ["pause", "reset"] {
            assert!(matches!(
                watcher.handle_status_response(&answer(operation, 403)),
                TimerStatusOutcome::Failed { rolled_back }
                    if rolled_back.status == TimerStatus::InProgress
            ));
        }
        assert_eq!(watcher.next_sequence(), 2);
        assert_eq!(
            watcher.handle_status_response(&answer("somebody-else", 403)),
            TimerStatusOutcome::Ignored
        );
    }

    #[test]
    fn a_timer_can_be_cancelled_after_changes_were_refused() {
        let answer = |operation: &str, code: u64| {
            json!({
                "operationId": operation,
                "updateMeetingStatesResponse": [
                    {"meetingStateName": "timer", "transactionEnd": {"code": code}}
                ]
            })
        };
        let mut watcher = MeetingTimerWatcher::default();
        let send = |watcher: &mut MeetingTimerWatcher, operation: &str, action| {
            let next = apply_action(
                watcher.current(),
                action,
                watcher.next_sequence(),
                1_766_620_800_000,
            )
            .unwrap();
            watcher.record_local(operation.into(), next.clone());
            let body = update_meeting_states_body(json!({}), &next, "", operation);
            body["meetingStates"]["timer"]["sequenceNumber"].as_u64()
        };
        let start = MeetingTimerAction::Start {
            duration_ms: 90_000,
        };
        assert_eq!(send(&mut watcher, "start", start), Some(0));
        watcher.handle_status_response(&answer("start", 0));
        assert_eq!(
            send(&mut watcher, "pause", MeetingTimerAction::Pause),
            Some(1)
        );
        assert_eq!(
            send(&mut watcher, "reset", MeetingTimerAction::Reset),
            Some(2)
        );
        watcher.handle_status_response(&answer("pause", 400));
        // The server still has the started timer.
        assert_eq!(
            send(&mut watcher, "cancel", MeetingTimerAction::Cancel),
            Some(1)
        );
        watcher.handle_status_response(&answer("reset", 400));
        watcher.handle_status_response(&answer("cancel", 0));
        assert!(!watcher.current().unwrap().is_active());
        assert_eq!(watcher.next_sequence(), 3);
    }

    #[test]
    fn a_cancelled_timer_stays_away_whatever_the_order_of_the_answers() {
        let now = 1_000_000i64;
        let answer = |operation: &str, code: u16| {
            json!({
                "operationId": operation,
                "updateMeetingStatesResponse": [
                    {"meetingStateName": "timer", "transactionEnd": {"code": code}}
                ]
            })
        };
        let send = |watcher: &mut MeetingTimerWatcher, operation: &str, action| {
            let next =
                apply_action(watcher.current(), action, watcher.next_sequence(), now).unwrap();
            watcher.record_local(operation.to_owned(), next);
        };
        let cancelled = |watcher: &MeetingTimerWatcher| !watcher.current().unwrap().is_active();
        for answers in [
            [("cancel", 200), ("reset", 403)],
            [("reset", 403), ("cancel", 200)],
        ] {
            let mut watcher = MeetingTimerWatcher::default();
            let duration_ms = 120_000;
            send(
                &mut watcher,
                "start",
                MeetingTimerAction::Start { duration_ms },
            );
            watcher.handle_status_response(&answer("start", 200));
            send(&mut watcher, "pause", MeetingTimerAction::Pause);
            send(&mut watcher, "reset", MeetingTimerAction::Reset);
            watcher.handle_status_response(&answer("pause", 403));
            assert_eq!(watcher.current().unwrap().sequence_number, 1);
            send(&mut watcher, "cancel", MeetingTimerAction::Cancel);
            assert_eq!(watcher.current().unwrap().sequence_number, 2);
            for (operation, code) in answers {
                watcher.handle_status_response(&answer(operation, code));
                assert!(cancelled(&watcher), "{operation} brought the timer back");
            }
            assert_eq!(watcher.next_sequence(), 3);
        }
    }

    #[test]
    fn a_change_of_somebody_else_is_kept_while_own_changes_are_on_their_way() {
        let now = 1_000_000i64;
        let refused = |operation: &str| {
            json!({
                "operationId": operation,
                "updateMeetingStatesResponse": [
                    {"meetingStateName": "timer", "transactionEnd": {"code": 409}}
                ]
            })
        };
        let start = |sequence, duration_ms| {
            apply_action(
                None,
                MeetingTimerAction::Start { duration_ms },
                sequence,
                now,
            )
            .unwrap()
        };
        let from_server = |state: &MeetingTimerState| {
            json!({"meetingStates": {"timer": {
                "value": {"data": state.wire_data_json()},
                "sequenceNumber": state.sequence_number,
            }}})
        };
        let duration =
            |watcher: &MeetingTimerWatcher| watcher.current().unwrap().original_duration_ms;
        for arrives_after_first_refusal in [false, true] {
            let mut watcher = MeetingTimerWatcher::default();
            watcher.apply(&from_server(&start(1, 60_000)));
            watcher.record_local("own-2".to_owned(), start(2, 120_000));
            watcher.record_local("own-3".to_owned(), start(3, 180_000));
            let theirs = from_server(&start(2, 240_000));
            if arrives_after_first_refusal {
                watcher.handle_status_response(&refused("own-2"));
                assert_eq!(duration(&watcher), 60_000);
                assert!(watcher.apply(&theirs).is_some());
            } else {
                assert_eq!(watcher.apply(&theirs), None);
                assert_eq!(duration(&watcher), 180_000);
                watcher.handle_status_response(&refused("own-2"));
            }
            assert_eq!(duration(&watcher), 240_000);
            watcher.handle_status_response(&refused("own-3"));
            assert_eq!(duration(&watcher), 240_000);
            assert_eq!(watcher.next_sequence(), 3);
        }
    }

    #[test]
    fn accepted_later_change_reconciles_state_after_earlier_failure() {
        let mut watcher = MeetingTimerWatcher::default();
        let now = 1_000_000i64;
        let answer = |operation: &str, code: u16| {
            json!({
                "operationId": operation,
                "updateMeetingStatesResponse": [
                    {"meetingStateName": "timer", "transactionEnd": {"code": code}}
                ]
            })
        };

        let start = apply_action(
            None,
            MeetingTimerAction::Start {
                duration_ms: 120_000,
            },
            watcher.next_sequence(),
            now,
        )
        .unwrap();
        watcher.record_local("start".to_owned(), start);
        assert_eq!(
            watcher.handle_status_response(&answer("start", 200)),
            TimerStatusOutcome::Confirmed(None)
        );

        let pause = apply_action(
            watcher.current(),
            MeetingTimerAction::Pause,
            watcher.next_sequence(),
            now + 30_000,
        )
        .unwrap();
        watcher.record_local("pause".to_owned(), pause);
        let reset = apply_action(
            watcher.current(),
            MeetingTimerAction::Reset,
            watcher.next_sequence(),
            now + 31_000,
        )
        .unwrap();
        watcher.record_local("reset".to_owned(), reset.clone());

        // Pause fails first and rolls UI back to Start@1.
        assert!(matches!(
            watcher.handle_status_response(&answer("pause", 403)),
            TimerStatusOutcome::Failed { rolled_back }
                if rolled_back.sequence_number == 1 && rolled_back.status == TimerStatus::InProgress
        ));
        assert_eq!(watcher.current().unwrap().sequence_number, 1);

        // Reset then succeeds: watcher must restore Reset@3, advance sequence, and publish it.
        assert_eq!(
            watcher.handle_status_response(&answer("reset", 200)),
            TimerStatusOutcome::Confirmed(Some(reset.clone()))
        );
        assert_eq!(watcher.current(), Some(&reset));
        assert_eq!(watcher.next_sequence(), 4);

        // With another overlapping pair where a newer pending edit survives, keep the newer
        // pending state on confirmation and roll back to the newly confirmed state if it fails.
        let resume = apply_action(
            watcher.current(),
            MeetingTimerAction::Resume,
            watcher.next_sequence(),
            now + 40_000,
        )
        .unwrap();
        watcher.record_local("resume".to_owned(), resume.clone());
        let pause_again = apply_action(
            watcher.current(),
            MeetingTimerAction::Pause,
            watcher.next_sequence(),
            now + 45_000,
        )
        .unwrap();
        watcher.record_local("pause-again".to_owned(), pause_again.clone());
        let cancel = apply_action(
            watcher.current(),
            MeetingTimerAction::Cancel,
            watcher.next_sequence(),
            now + 46_000,
        )
        .unwrap();
        watcher.record_local("cancel".to_owned(), cancel.clone());

        // Resume@4 fails first -> rolls back to Reset@3.
        assert!(matches!(
            watcher.handle_status_response(&answer("resume", 403)),
            TimerStatusOutcome::Failed { rolled_back } if rolled_back.sequence_number == 3
        ));
        // Pause@5 succeeds while Cancel@6 is still pending -> restores Cancel@6 (newest pending).
        assert_eq!(
            watcher.handle_status_response(&answer("pause-again", 200)),
            TimerStatusOutcome::Confirmed(Some(cancel))
        );
        assert_eq!(watcher.next_sequence(), 7);
        // Cancel@6 then fails -> rolls back to newly confirmed Pause@5.
        assert_eq!(
            watcher.handle_status_response(&answer("cancel", 403)),
            TimerStatusOutcome::Failed {
                rolled_back: pause_again
            }
        );
        assert_eq!(watcher.next_sequence(), 6);
    }

    #[test]
    fn tone_progress_and_overtime_formatting_match_countdown_lifecycle() {
        let started_at = 1_000_000i64;
        let state = apply_action(
            None,
            MeetingTimerAction::Start {
                duration_ms: 300_000,
            },
            1,
            started_at,
        )
        .unwrap();
        assert_eq!(state.tone(started_at), TimerTone::Normal);
        assert!((state.progress(started_at) - 1.0).abs() < 0.001);
        // 25s remaining of 5m -> within 10% (30s) warning threshold
        assert_eq!(state.tone(started_at + 275_000), TimerTone::Warning);
        // At zero and past zero -> overtime
        assert_eq!(state.tone(started_at + 300_000), TimerTone::Overtime);
        assert_eq!(
            MeetingTimerState::default().tone(started_at),
            TimerTone::Normal
        );
        assert_eq!(format_countdown(0), "00:00");
        assert_eq!(format_countdown(-500), "00:00");
        assert_eq!(format_countdown(-1_000), "+00:01");
        assert_eq!(format_countdown(-5_400), "+00:05");
        assert!(format_countdown(i64::MIN).starts_with('+'));
        assert_eq!(state.progress(started_at + 310_000), 0.0);
    }
}
