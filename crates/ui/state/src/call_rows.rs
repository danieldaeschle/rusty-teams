use std::collections::{HashMap, HashSet};

use app_base::format::Zone;
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, Utc};
use store::MessageRecord;
use teams_core::roster_event::{RosterChange, RosterEvent, SharedHistory};
use teams_core::{CallEvent, CallPhase, CallType, ImageRef};

use crate::format;

const MAX_AVATARS: usize = 4;
const AUTO_STOP_SECONDS: i64 = 5;
const WEEKDAY_STAMP_DAYS: i64 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallIcon {
    Call,
    Missed,
    Video,
    Record,
    RecordStop,
    Saved,
    Roster,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallParticipant {
    pub user_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingCard {
    pub message_id: String,
    pub duration: Option<String>,
    pub url: Option<String>,
    pub thumbnail: Option<ImageRef>,
    pub transcript: bool,
    pub expires_in_days: Option<i64>,
    pub organizer_id: Option<String>,
}

/// The card Teams puts under the "Meeting ended" or "Call ended" line of one with a recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecapCard {
    pub title: String,
    pub date_line: String,
    pub recording: RecordingCard,
}

/// A meeting or recording event as Teams draws it: one muted line, icon in the avatar column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallNotice {
    pub stamp: String,
    pub text: String,
    pub emphasis: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallCard {
    pub title: String,
    pub detail: String,
    pub icon: CallIcon,
    pub missed: bool,
    pub started: bool,
    pub participants: Vec<CallParticipant>,
    pub extra_participants: usize,
    pub notice: CallNotice,
    pub recap: Option<RecapCard>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeetingSlot {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

/// What the meeting rows need beyond the messages: the chat topic, the calendar occurrences
/// and the recording expiry the Recap tab reads, keyed by the saved recording message id.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MeetingInfo {
    pub title: Option<String>,
    pub slots: Vec<MeetingSlot>,
    pub expiry_days: HashMap<String, i64>,
}

pub struct CallNames<'a> {
    pub my_user_id: Option<&'a str>,
    pub names: &'a HashMap<String, String>,
}

impl CallNames<'_> {
    fn name(&self, user_id: Option<&str>, given: Option<&str>) -> Option<String> {
        given
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .or_else(|| self.names.get(user_id?).cloned())
    }

    pub(crate) fn roster_line(&self, event: &RosterEvent) -> String {
        roster_text(event, |user_id, given| {
            // "You changed their display name" would be about somebody else. Teams has the name there too.
            (event.change == RosterChange::NamesChanged)
                .then(|| self.name(user_id, given))
                .flatten()
                .unwrap_or_else(|| self.roster_name(user_id, given))
        })
    }

    fn roster_name(&self, user_id: Option<&str>, given: Option<&str>) -> String {
        if user_id.is_some() && user_id == self.my_user_id {
            return app_base::ui_locale::tr("common.you");
        }
        self.name(user_id, given)
            .unwrap_or_else(|| app_base::ui_locale::tr("state.unknown_user"))
    }
}

/// A member added, removed or leaving: one muted line with the people icon, like Teams.
pub fn roster_card(
    event: &RosterEvent,
    created_at: DateTime<Utc>,
    names: &CallNames,
    clock: &CallClock,
) -> CallCard {
    CallCard {
        title: String::new(),
        detail: String::new(),
        icon: CallIcon::Roster,
        missed: false,
        started: false,
        participants: Vec::new(),
        extra_participants: 0,
        notice: CallNotice {
            stamp: notice_stamp(created_at, clock),
            text: names.roster_line(event),
            emphasis: None,
        },
        recap: None,
    }
}

pub struct CallClock<'a> {
    pub offset: Zone,
    pub today: NaiveDate,
    pub meeting: &'a MeetingInfo,
}

struct SavedRecording {
    message_id: String,
    event: CallEvent,
}

/// Which call events of a timeline show as rows: Teams keeps one row per recording start and stop,
/// hides transcript notices and, for calls (not meetings), the start once the call ended.
pub struct CallTimeline {
    hidden: Vec<bool>,
    finished: HashSet<String>,
    transcripts: HashSet<String>,
    newest_open_start: Option<usize>,
    started_at: HashMap<String, DateTime<Utc>>,
    ended_at: HashMap<String, DateTime<Utc>>,
    saved: HashMap<String, SavedRecording>,
}

impl CallTimeline {
    pub fn new(events: &[Option<CallEvent>]) -> Self {
        Self::with_records(events, &[])
    }

    pub fn with_records(events: &[Option<CallEvent>], records: &[&MessageRecord]) -> Self {
        let finished: HashSet<String> = events
            .iter()
            .flatten()
            .filter(|event| event.phase == CallPhase::Ended)
            .map(|event| event.call_id.clone())
            .collect();
        let transcripts: HashSet<String> = events
            .iter()
            .flatten()
            .filter(|event| event.phase == CallPhase::TranscriptStarted)
            .map(|event| event.call_id.clone())
            .collect();
        let mut shown_once: HashSet<(String, CallPhase)> = HashSet::new();
        let hidden = events
            .iter()
            .map(|event| {
                let Some(event) = event else {
                    return false;
                };
                match event.phase {
                    CallPhase::TranscriptStarted => true,
                    CallPhase::RecordingStarted | CallPhase::RecordingStopped => {
                        !shown_once.insert((event.call_id.clone(), event.phase))
                    }
                    CallPhase::Started => {
                        event.call_type == CallType::Call && finished.contains(&event.call_id)
                    }
                    _ => false,
                }
            })
            .collect();
        let newest_open_start = events.iter().rposition(|event| {
            event.as_ref().is_some_and(|event| {
                event.phase == CallPhase::Started && !finished.contains(&event.call_id)
            })
        });
        let mut started_at = HashMap::new();
        let mut ended_at = HashMap::new();
        let mut saved = HashMap::new();
        for (event, record) in events.iter().zip(records) {
            let Some(event) = event else {
                continue;
            };
            match event.phase {
                CallPhase::Started => {
                    started_at
                        .entry(event.call_id.clone())
                        .or_insert(record.created_at);
                }
                CallPhase::Ended => {
                    ended_at.insert(event.call_id.clone(), record.created_at);
                }
                CallPhase::RecordingSaved => {
                    saved.insert(
                        event.call_id.clone(),
                        SavedRecording {
                            message_id: record.message_id.clone(),
                            event: event.clone(),
                        },
                    );
                }
                _ => {}
            }
        }
        CallTimeline {
            hidden,
            finished,
            transcripts,
            newest_open_start,
            started_at,
            ended_at,
            saved,
        }
    }

    pub fn hides(&self, index: usize) -> bool {
        self.hidden.get(index).copied().unwrap_or(false)
    }

    pub fn is_live_start(&self, index: usize) -> bool {
        self.newest_open_start == Some(index)
    }

    pub fn finished(&self, call_id: &str) -> bool {
        self.finished.contains(call_id)
    }

    pub fn has_transcript(&self, call_id: &str) -> bool {
        self.transcripts.contains(call_id)
    }

    /// A recording that stops with the meeting end has no one who stopped it; Teams then says
    /// "Recording stopped." instead of naming the recorder.
    fn stopped_by_meeting_end(&self, event: &CallEvent, created_at: DateTime<Utc>) -> bool {
        self.ended_at.get(&event.call_id).is_some_and(|ended_at| {
            (*ended_at - created_at).num_seconds().abs() <= AUTO_STOP_SECONDS
        })
    }

    fn recap(
        &self,
        ended: &CallEvent,
        ended_at: DateTime<Utc>,
        clock: &CallClock,
    ) -> Option<RecapCard> {
        if ended.phase != CallPhase::Ended {
            return None;
        }
        let saved = self.saved.get(&ended.call_id)?;
        let started_at = self
            .started_at
            .get(&ended.call_id)
            .copied()
            .or_else(|| {
                ended
                    .duration_seconds
                    .map(|seconds| ended_at - chrono::Duration::seconds(seconds as i64))
            })
            .unwrap_or(ended_at);
        let recording = recording_card(
            &saved.event,
            &saved.message_id,
            self.has_transcript(&ended.call_id),
            clock.meeting,
        )?;
        let title = clock
            .meeting
            .title
            .clone()
            .filter(|title| !title.trim().is_empty())
            .map(|title| match ended.call_type {
                CallType::Meeting => title,
                CallType::Call => {
                    app_base::ui_locale::tr_with("state.call.recap_call_with", &[("name", &title)])
                }
            })
            .or_else(|| saved.event.recording.as_ref()?.title())
            .unwrap_or_else(|| app_base::ui_locale::tr("state.call.meeting"));
        Some(RecapCard {
            title,
            date_line: recap_date_line(started_at, ended_at, clock),
            recording,
        })
    }
}

/// Teams dates the recap card with the scheduled occurrence; without a calendar match the call's
/// own start and end stand in.
fn recap_date_line(
    started_at: DateTime<Utc>,
    ended_at: DateTime<Utc>,
    clock: &CallClock,
) -> String {
    let slot = clock
        .meeting
        .slots
        .iter()
        .filter(|slot| slot.start <= ended_at && slot.end >= started_at)
        .min_by_key(|slot| (slot.start - started_at).num_seconds().abs())
        .copied()
        .unwrap_or(MeetingSlot {
            start: started_at,
            end: ended_at,
        });
    format!(
        "{} - {}",
        recap_start_label(clock.offset.at(slot.start)),
        app_base::format::clock_label(&clock.offset.at(slot.end))
    )
}

/// "Thursday, 16. November 2026 14:30" in the app language and regional format.
fn recap_start_label(start: DateTime<FixedOffset>) -> String {
    format!(
        "{} {}",
        format::weekday_long_date_label(start.date_naive()),
        format::clock_label(&start)
    )
}

/// Teams writes the weekday in full on these lines ("Thursday 11:45"), unlike message times.
fn notice_stamp(time: DateTime<Utc>, clock: &CallClock) -> String {
    let local = clock.offset.at(time);
    let days_ago = (clock.today - local.date_naive()).num_days();
    if (2..=WEEKDAY_STAMP_DAYS).contains(&days_ago) {
        format!(
            "{} {}",
            format::weekday_name(local.weekday(), format::WeekdayWidth::Full),
            app_base::format::clock_label(&local)
        )
    } else {
        format::post_time_label(time, clock.today, clock.offset)
    }
}

fn participants(event: &CallEvent, names: &CallNames) -> Vec<CallParticipant> {
    event
        .participant_ids
        .iter()
        .enumerate()
        .filter_map(|(index, user_id)| {
            let given = event.participant_names.get(index).map(String::as_str);
            Some(CallParticipant {
                user_id: user_id.clone(),
                name: names.name(Some(user_id), given)?,
            })
        })
        .collect()
}

fn recording_card(
    event: &CallEvent,
    message_id: &str,
    transcript: bool,
    meeting: &MeetingInfo,
) -> Option<RecordingCard> {
    let recording = event.recording.as_ref()?;
    Some(RecordingCard {
        message_id: message_id.to_owned(),
        duration: event
            .duration_seconds
            .filter(|seconds| *seconds > 0)
            .map(duration_text),
        url: recording.url.clone(),
        thumbnail: recording.thumbnail_url().map(|url| ImageRef {
            id: format!("recording-{message_id}"),
            url,
            width: None,
            height: None,
            alt: None,
        }),
        transcript,
        expires_in_days: meeting.expiry_days.get(message_id).copied(),
        organizer_id: recording.organizer_id.clone(),
    })
}

fn day_count(days: i64) -> String {
    if days == 1 {
        app_base::ui_locale::tr("state.call.day_one")
    } else {
        app_base::ui_locale::tr_with("state.call.day_other", &[("count", &days.to_string())])
    }
}

struct NoticeSource<'a> {
    event: &'a CallEvent,
    message_id: &'a str,
    missed: bool,
    stopped_by_meeting_end: bool,
}

/// Same wording as `RosterEvent::text` (Teams wording), in the UI language.
fn roster_text(
    event: &RosterEvent,
    name_of: impl Fn(Option<&str>, Option<&str>) -> String,
) -> String {
    use app_base::ui_locale::{tr, tr_with};
    let initiator = name_of(
        event.initiator_id.as_deref(),
        event.initiator_name.as_deref(),
    );
    let initiator_among_others = event.change == RosterChange::Added
        && event.member_ids.len() > 1
        && event.initiator_id.is_some();
    let targets: Vec<String> = event
        .member_ids
        .iter()
        .zip(&event.member_names)
        .filter(|(user_id, _)| {
            !initiator_among_others || event.initiator_id.as_deref() != Some(user_id.as_str())
        })
        .map(|(user_id, name)| name_of(Some(user_id), name.as_deref()))
        .collect();
    let targets = match targets.as_slice() {
        [] => String::new(),
        [only] => only.clone(),
        [first, second] => tr_with(
            "state.roster.join_two",
            &[("first", first), ("second", second)],
        ),
        [first, rest @ ..] => tr_with(
            "state.roster.join_others",
            &[("first", first), ("count", &rest.len().to_string())],
        ),
    };
    let topic = event.topic.as_deref().unwrap_or_default();
    match event.change {
        RosterChange::Left => tr_with("state.roster.left", &[("initiator", &initiator)]),
        RosterChange::Renamed => match &event.topic {
            Some(topic) => tr_with(
                "state.roster.renamed",
                &[("initiator", &initiator), ("topic", topic)],
            ),
            None => tr_with("state.roster.renamed_none", &[("initiator", &initiator)]),
        },
        RosterChange::Removed => tr_with(
            "state.roster.removed",
            &[("initiator", &initiator), ("targets", &targets)],
        ),
        RosterChange::Invited if event.member_ids.len() == 1 => {
            tr_with("state.roster.invited_one", &[("targets", &targets)])
        }
        RosterChange::Invited => tr_with("state.roster.invited_many", &[("targets", &targets)]),
        RosterChange::MeetingNamed => tr_with(
            "state.roster.meeting_named",
            &[("initiator", &initiator), ("topic", topic)],
        ),
        RosterChange::AppAdded => {
            let app = event
                .app_name
                .clone()
                .unwrap_or_else(|| tr("state.roster.unnamed_app"));
            tr_with(
                "state.roster.app_added",
                &[("initiator", &initiator), ("app", &app)],
            )
        }
        RosterChange::AppRemoved => {
            let app = event
                .app_name
                .clone()
                .unwrap_or_else(|| tr("state.roster.unnamed_app"));
            tr_with(
                "state.roster.removed",
                &[("initiator", &initiator), ("targets", &app)],
            )
        }
        RosterChange::MessagePinned => tr_with("state.roster.pinned", &[("initiator", &initiator)]),
        RosterChange::MessageUnpinned => {
            tr_with("state.roster.unpinned", &[("initiator", &initiator)])
        }
        RosterChange::PictureChanged => {
            tr_with("state.roster.picture_changed", &[("initiator", &initiator)])
        }
        RosterChange::RetentionDeleted => tr("state.roster.retention_deleted"),
        RosterChange::EarlierHidden => tr("state.roster.earlier_hidden"),
        RosterChange::NamesChanged => {
            let first = event.first_renamed(&name_of);
            match (&event.topic, event.member_ids.len()) {
                (Some(name), _) => tr_with(
                    "state.roster.name_changed",
                    &[("name", &first), ("new_name", name)],
                ),
                (None, 2) => tr_with("state.roster.names_changed_two", &[("name", &first)]),
                (None, count) => tr_with(
                    "state.roster.names_changed",
                    &[
                        ("name", &first),
                        ("count", &count.saturating_sub(1).to_string()),
                    ],
                ),
            }
        }
        RosterChange::NamesRestored => tr("state.roster.names_restored"),
        RosterChange::Added => {
            let args = [
                ("initiator", initiator.as_str()),
                ("targets", targets.as_str()),
            ];
            match event.history {
                SharedHistory::None => tr_with("state.roster.added", &args),
                SharedHistory::All => tr_with("state.roster.added_all_history", &args),
                SharedHistory::Days(1) => tr_with("state.roster.added_history_day", &args),
                SharedHistory::Days(days) => tr_with(
                    "state.roster.added_history_days",
                    &[
                        ("initiator", initiator.as_str()),
                        ("targets", targets.as_str()),
                        ("days", &days.to_string()),
                    ],
                ),
            }
        }
    }
}

/// Same wording as `CallEvent::title`, in the UI language.
fn event_title(event: &CallEvent, missed: bool) -> String {
    app_base::ui_locale::tr(match (event.phase, event.call_type) {
        _ if missed => "state.call.title_missed",
        (CallPhase::Started, CallType::Call) => "state.call.title_call_started",
        (CallPhase::Ended, CallType::Call) => "state.call.title_call_ended",
        (CallPhase::Started, CallType::Meeting) => "state.call.title_meeting_started",
        (CallPhase::Ended, CallType::Meeting) => "state.call.title_meeting_ended",
        (CallPhase::RecordingStarted, _) => "state.call.title_recording_started",
        (CallPhase::RecordingStopped, _) => "state.call.title_recording_stopped",
        (CallPhase::RecordingSaved, _) => "state.call.title_recording_ready",
        (CallPhase::TranscriptStarted, _) => "state.call.title_transcript_started",
    })
}

/// Same shape as `teams_core::format_duration` ("1h 2m 3s"), with the unit words of the UI language.
fn duration_text(seconds: u64) -> String {
    use app_base::ui_locale::tr_with;
    let hours = seconds / 3600;
    let minutes = seconds % 3600 / 60;
    let remainder = seconds % 60;
    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(tr_with(
            "state.call.duration_hours",
            &[("n", &hours.to_string())],
        ));
    }
    if minutes > 0 || (hours > 0 && remainder > 0) {
        parts.push(tr_with(
            "state.call.duration_minutes",
            &[("n", &minutes.to_string())],
        ));
    }
    if remainder > 0 || (hours == 0 && minutes == 0) {
        parts.push(tr_with(
            "state.call.duration_seconds",
            &[("n", &remainder.to_string())],
        ));
    }
    parts.join(" ")
}

fn notice_text(source: NoticeSource, names: &CallNames, meeting: &MeetingInfo) -> String {
    let NoticeSource {
        event,
        message_id,
        missed,
        stopped_by_meeting_end,
    } = source;
    let initiator = || {
        names.name(
            event.initiator_id.as_deref(),
            event.initiator_name.as_deref(),
        )
    };
    match (event.phase, event.call_type) {
        _ if missed => app_base::ui_locale::tr("state.call.missed"),
        (CallPhase::Ended, CallType::Meeting) => app_base::ui_locale::tr_with(
            "state.call.title_colon",
            &[("title", &event_title(event, false))],
        ),
        (CallPhase::Ended, CallType::Call) => event_title(event, false),
        (CallPhase::RecordingStarted, _) => match initiator() {
            Some(name) => app_base::ui_locale::tr_with(
                "state.call.started_recording_period",
                &[("name", &name)],
            ),
            None => event_title(event, false),
        },
        (CallPhase::RecordingStopped, _) => match initiator().filter(|_| !stopped_by_meeting_end) {
            Some(name) => app_base::ui_locale::tr_with(
                "state.call.stopped_recording_period",
                &[("name", &name)],
            ),
            None => app_base::ui_locale::tr_with(
                "state.call.title_period",
                &[("title", &event_title(event, false))],
            ),
        },
        (CallPhase::RecordingSaved, _) => {
            let saved = saved_to(event, names);
            match meeting.expiry_days.get(message_id) {
                Some(days) => app_base::ui_locale::tr_with(
                    "state.call.saved_and_expires",
                    &[("saved", &saved), ("days", &day_count(*days))],
                ),
                None => format!("{saved}."),
            }
        }
        _ => event_title(event, false),
    }
}

fn saved_to(event: &CallEvent, names: &CallNames) -> String {
    let organizer_id = event
        .recording
        .as_ref()
        .and_then(|recording| recording.organizer_id.as_deref());
    if organizer_id.is_some() && organizer_id == names.my_user_id {
        return app_base::ui_locale::tr("state.call.recording_saved_yours");
    }
    match names.name(organizer_id, None) {
        Some(owner) => {
            app_base::ui_locale::tr_with("state.call.recording_saved_owner", &[("owner", &owner)])
        }
        None => app_base::ui_locale::tr("state.call.recording_saved"),
    }
}

fn title(event: &CallEvent, missed: bool, names: &CallNames) -> String {
    match event.phase {
        CallPhase::RecordingStarted => {
            match names.name(
                event.initiator_id.as_deref(),
                event.initiator_name.as_deref(),
            ) {
                Some(name) => {
                    app_base::ui_locale::tr_with("state.call.started_recording", &[("name", &name)])
                }
                None => event_title(event, false),
            }
        }
        CallPhase::RecordingSaved => saved_to(event, names),
        _ => event_title(event, missed),
    }
}

pub struct CallSource<'a> {
    pub event: &'a CallEvent,
    pub message_id: &'a str,
    pub created_at: DateTime<Utc>,
    pub time: &'a str,
}

pub fn call_card(
    source: CallSource,
    names: &CallNames,
    clock: &CallClock,
    timeline: &CallTimeline,
) -> CallCard {
    let CallSource {
        event,
        message_id,
        created_at,
        time,
    } = source;
    let missed = event.missed(names.my_user_id);
    let detail = match (event.phase, event.duration_seconds) {
        (CallPhase::Ended, Some(seconds)) if !missed => {
            format!("{} \u{b7} {time}", duration_text(seconds))
        }
        _ => time.to_owned(),
    };
    let mut people = if event.phase == CallPhase::Ended && event.call_type == CallType::Meeting {
        participants(event, names)
    } else {
        Vec::new()
    };
    let extra_participants = people.len().saturating_sub(MAX_AVATARS);
    people.truncate(MAX_AVATARS);
    let notice = CallNotice {
        stamp: notice_stamp(created_at, clock),
        text: notice_text(
            NoticeSource {
                event,
                message_id,
                missed,
                stopped_by_meeting_end: timeline.stopped_by_meeting_end(event, created_at),
            },
            names,
            clock.meeting,
        ),
        emphasis: event
            .duration_seconds
            .filter(|_| event.phase == CallPhase::Ended && !missed)
            .map(duration_text),
    };
    CallCard {
        title: title(event, missed, names),
        detail,
        icon: match (missed, event.phase, event.call_type) {
            (true, _, _) => CallIcon::Missed,
            (false, CallPhase::RecordingStarted, _) => CallIcon::Record,
            (false, CallPhase::RecordingSaved, _) => CallIcon::Saved,
            (false, CallPhase::RecordingStopped | CallPhase::TranscriptStarted, _) => {
                CallIcon::RecordStop
            }
            (false, _, CallType::Meeting) => CallIcon::Video,
            (false, _, CallType::Call) => CallIcon::Call,
        },
        missed,
        started: event.phase == CallPhase::Started,
        participants: people,
        extra_participants,
        recap: timeline.recap(event, created_at, clock),
        notice,
    }
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;
    use chrono::TimeZone;
    use teams_core::Recording;

    use super::*;

    fn event(phase: CallPhase, call_type: CallType, call_id: &str) -> CallEvent {
        CallEvent {
            phase,
            call_type,
            call_id: call_id.to_owned(),
            duration_seconds: None,
            initiator_id: Some("organizer".to_owned()),
            initiator_name: None,
            participant_ids: Vec::new(),
            participant_names: Vec::new(),
            recording: None,
            huddle: false,
        }
    }

    fn fixture_records() -> Vec<MessageRecord> {
        let path = format!(
            "{}/../../core/tests/fixtures/call_events/meeting_chat_recording.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let page: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        page["value"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .map(|message| {
                let message: graph::Message = serde_json::from_value(message.clone()).unwrap();
                teams_core::message_record("meeting-chat", &message).unwrap()
            })
            .collect()
    }

    fn names() -> HashMap<String, String> {
        HashMap::from([
            (
                "00000000-0000-4000-8000-000000000002".to_owned(),
                "Vera Organizer".to_owned(),
            ),
            (
                "00000000-0000-4000-8000-000000000004".to_owned(),
                "Sam Recorder".to_owned(),
            ),
        ])
    }

    fn cards(records: &[MessageRecord], meeting: &MeetingInfo) -> Vec<CallCard> {
        let events: Vec<Option<CallEvent>> = records.iter().map(teams_core::call_event).collect();
        let timeline = CallTimeline::with_records(&events, &records.iter().collect::<Vec<_>>());
        let names = names();
        let lookup = CallNames {
            my_user_id: Some("me"),
            names: &names,
        };
        let clock = CallClock {
            offset: FixedOffset::east_opt(0).unwrap().into(),
            today: NaiveDate::from_ymd_opt(2026, 10, 30).unwrap(),
            meeting,
        };
        events
            .iter()
            .zip(records)
            .enumerate()
            .filter(|(index, _)| !timeline.hides(*index))
            .map(|(_, (event, record))| {
                call_card(
                    CallSource {
                        event: event.as_ref().unwrap(),
                        message_id: &record.message_id,
                        created_at: record.created_at,
                        time: "16:15",
                    },
                    &lookup,
                    &clock,
                    &timeline,
                )
            })
            .collect()
    }

    fn notice_line(card: &CallCard) -> String {
        let notice = &card.notice;
        match &notice.emphasis {
            Some(emphasis) => format!("{} {emphasis}", notice.text),
            None => notice.text.clone(),
        }
    }

    #[test]
    fn a_changed_name_is_told_with_the_name_from_before() {
        let _language = app_base::ui_locale::locale_test_lock();
        let names = HashMap::from([("me".to_owned(), "Mia Muster".to_owned())]);
        let lookup = CallNames {
            my_user_id: Some("me"),
            names: &names,
        };
        let line = |detail: serde_json::Value| {
            lookup.roster_line(&RosterEvent::from_graph(&detail, None).unwrap())
        };
        let changed = |members: serde_json::Value, name: Option<&str>| {
            line(serde_json::json!({
                "@odata.type": "membersChangedTheirNames",
                "members": members,
                "newDisplayName": name,
            }))
        };
        let me = serde_json::json!({"id": "me", "displayName": null});
        let ben = serde_json::json!({"id": "ben", "displayName": "Benny"});
        assert_eq!(
            changed(serde_json::json!([me]), Some("Mia")),
            "Mia Muster changed their display name to Mia."
        );
        assert_eq!(
            changed(serde_json::json!([ben, me]), None),
            "Benny and 1 other changed their display names."
        );
        assert_eq!(
            changed(serde_json::json!([ben, me, me]), None),
            "Benny and 2 others changed their display names."
        );
        assert_eq!(
            line(serde_json::json!({"@odata.type": "originalNamesRestored"})),
            "Original display names have been restored."
        );
    }

    #[test]
    fn recorded_meeting_shows_as_teams_notices() {
        let shown = cards(&fixture_records(), &MeetingInfo::default());
        let lines: Vec<String> = shown.iter().map(notice_line).collect();
        assert_eq!(
            lines,
            [
                "Meeting started",
                "Sam Recorder started recording.",
                "Recording stopped.",
                "Meeting ended: 16m 28s",
                "Recording has been saved to Vera Organizer's OneDrive.",
            ]
        );
        let icons: Vec<CallIcon> = shown.iter().map(|card| card.icon).collect();
        assert_eq!(
            icons,
            [
                CallIcon::Video,
                CallIcon::Record,
                CallIcon::RecordStop,
                CallIcon::Video,
                CallIcon::Saved,
            ]
        );
        assert!(
            shown
                .iter()
                .all(|card| card.recap.is_none() == (card.title != "Meeting ended"))
        );
    }

    #[test]
    fn a_recording_stopped_before_the_end_names_who_stopped_it() {
        let mut records = fixture_records();
        for record in records.iter_mut() {
            if teams_core::call_event(record)
                .is_some_and(|event| event.phase == CallPhase::RecordingStopped)
            {
                record.created_at -= chrono::Duration::minutes(2);
            }
        }
        let shown = cards(&records, &MeetingInfo::default());
        assert_eq!(notice_line(&shown[2]), "Sam Recorder stopped recording.");
    }

    #[test]
    fn ended_meeting_carries_the_recap_card_of_its_recording() {
        let records = fixture_records();
        let saved_id = records.last().unwrap().message_id.clone();
        let meeting = MeetingInfo {
            title: Some("Weekly sync".to_owned()),
            slots: Vec::new(),
            expiry_days: HashMap::from([(saved_id.clone(), 56)]),
        };
        let shown = cards(&records, &meeting);
        let ended = shown
            .iter()
            .find(|card| card.title == "Meeting ended")
            .unwrap();
        let recap = ended.recap.as_ref().unwrap();
        assert_eq!(recap.title, "Weekly sync");
        assert_eq!(recap.recording.message_id, saved_id);
        assert_eq!(recap.recording.duration.as_deref(), Some("13m 34s"));
        assert_eq!(recap.recording.expires_in_days, Some(56));
        assert!(recap.recording.transcript);
        assert!(
            recap
                .recording
                .thumbnail
                .as_ref()
                .unwrap()
                .url
                .contains("/thumbnails/")
        );
        assert!(shown.iter().filter(|card| card.recap.is_some()).count() == 1);
        assert_eq!(
            notice_line(shown.last().unwrap()),
            "Recording has been saved to Vera Organizer's OneDrive and will expire in 56 days."
        );
    }

    #[test]
    fn a_recorded_call_carries_the_recap_card_too() {
        let events: Vec<CallEvent> = fixture_records()
            .iter()
            .filter_map(teams_core::call_event)
            .map(|event| CallEvent {
                call_type: CallType::Call,
                ..event
            })
            .collect();
        let records = fixture_records();
        let shown: Vec<Option<CallEvent>> = events.iter().cloned().map(Some).collect();
        let timeline = CallTimeline::with_records(&shown, &records.iter().collect::<Vec<_>>());
        let meeting = MeetingInfo {
            title: Some("Mara Lindqvist".to_owned()),
            ..MeetingInfo::default()
        };
        let clock = CallClock {
            offset: FixedOffset::east_opt(0).unwrap().into(),
            today: NaiveDate::from_ymd_opt(2026, 10, 30).unwrap(),
            meeting: &meeting,
        };
        let recaps: Vec<RecapCard> = events
            .iter()
            .zip(&records)
            .filter_map(|(event, record)| timeline.recap(event, record.created_at, &clock))
            .collect();
        assert_eq!(recaps.len(), 1);
        assert_eq!(recaps[0].title, "Call with Mara Lindqvist");
        assert!(recaps[0].recording.url.is_some());
    }

    #[test]
    fn recap_date_prefers_the_calendar_occurrence() {
        // Day first, as the regional format of the United Kingdom writes it.
        format::set_date_locale(Some("en-GB"));
        let started_at = Utc.with_ymd_and_hms(2026, 10, 15, 9, 46, 0).unwrap();
        let ended_at = Utc.with_ymd_and_hms(2026, 10, 15, 9, 55, 0).unwrap();
        let mut meeting = MeetingInfo::default();
        let clock = |meeting: &MeetingInfo| {
            recap_date_line(
                started_at,
                ended_at,
                &CallClock {
                    offset: FixedOffset::east_opt(2 * 3600).unwrap().into(),
                    today: NaiveDate::from_ymd_opt(2026, 10, 17).unwrap(),
                    meeting,
                },
            )
        };
        assert_eq!(clock(&meeting), "Thursday, 15 October 2026 11:46 - 11:55");
        meeting.slots = vec![
            MeetingSlot {
                start: Utc.with_ymd_and_hms(2026, 10, 14, 9, 45, 0).unwrap(),
                end: Utc.with_ymd_and_hms(2026, 10, 14, 10, 0, 0).unwrap(),
            },
            MeetingSlot {
                start: Utc.with_ymd_and_hms(2026, 10, 15, 9, 45, 0).unwrap(),
                end: Utc.with_ymd_and_hms(2026, 10, 15, 10, 0, 0).unwrap(),
            },
        ];
        assert_eq!(clock(&meeting), "Thursday, 15 October 2026 11:45 - 12:00");
    }

    #[test]
    fn notice_stamps_spell_out_the_weekday_like_teams() {
        let meeting = MeetingInfo::default();
        let clock = CallClock {
            offset: FixedOffset::east_opt(0).unwrap().into(),
            today: NaiveDate::from_ymd_opt(2026, 10, 17).unwrap(),
            meeting: &meeting,
        };
        let stamp = |day: u32| {
            notice_stamp(
                Utc.with_ymd_and_hms(2026, 10, day, 11, 45, 0).unwrap(),
                &clock,
            )
        };
        assert_eq!(stamp(17), "11:45");
        assert_eq!(stamp(16), "Yesterday 11:45");
        assert_eq!(stamp(15), "Thursday 11:45");
    }

    #[test]
    fn ended_meeting_lists_named_participants_up_to_four() {
        let shown = cards(&fixture_records(), &MeetingInfo::default());
        let ended = shown
            .iter()
            .find(|card| card.title == "Meeting ended")
            .unwrap();
        assert_eq!(ended.detail, "16m 28s \u{b7} 16:15");
        let shown_names: Vec<&str> = ended
            .participants
            .iter()
            .map(|person| person.name.as_str())
            .collect();
        assert_eq!(
            shown_names,
            ["Person 1", "Person 2", "Person 3", "Person 4"]
        );
        assert_eq!(ended.extra_participants, 20);
    }

    #[test]
    fn meeting_start_stays_but_a_finished_call_start_hides() {
        let events = vec![
            Some(event(CallPhase::Started, CallType::Meeting, "meeting")),
            Some(event(CallPhase::Ended, CallType::Meeting, "meeting")),
            Some(event(CallPhase::Started, CallType::Call, "call")),
            Some(event(CallPhase::Ended, CallType::Call, "call")),
            Some(event(CallPhase::Started, CallType::Meeting, "live")),
            None,
        ];
        let timeline = CallTimeline::new(&events);
        assert!(!timeline.hides(0));
        assert!(timeline.hides(2));
        assert!(!timeline.hides(5));
        assert!(timeline.is_live_start(4));
        assert!(!timeline.is_live_start(0));
        assert!(timeline.finished("meeting"));
    }

    #[test]
    fn calls_read_like_teams_and_my_recording_is_in_my_onedrive() {
        let names = HashMap::new();
        let lookup = CallNames {
            my_user_id: Some("me"),
            names: &names,
        };
        let line = |event: &CallEvent, missed: bool| {
            notice_text(
                NoticeSource {
                    event,
                    message_id: "m",
                    missed,
                    stopped_by_meeting_end: false,
                },
                &lookup,
                &MeetingInfo::default(),
            )
        };
        let ended = event(CallPhase::Ended, CallType::Call, "c");
        assert_eq!(line(&ended, false), "Call ended");
        assert_eq!(line(&ended, true), "Call missed");
        assert_eq!(
            line(&event(CallPhase::Ended, CallType::Meeting, "c"), false),
            "Meeting ended:"
        );
        let mut saved = event(CallPhase::RecordingSaved, CallType::Call, "c");
        saved.recording = Some(Recording {
            name: None,
            url: Some("https://contoso.example/rec.mp4".to_owned()),
            organizer_id: Some("me".to_owned()),
        });
        assert_eq!(
            line(&saved, false),
            "Recording has been saved to your OneDrive."
        );
    }
}
