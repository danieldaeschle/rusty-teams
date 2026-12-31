//! Meetings in the search: the ones the calendar of the app has, and the ones Teams finds.

use chatsvc::CalendarEvent;
use chrono::{DateTime, Datelike as _, Local, Utc};
use gpui_kit::component::v_flex;
use gpui_kit::*;
use teams_core::substrate_search::SearchEvent;

use super::switcher_parts::{AVATAR_SIZE, row_text};
use crate::app_state::AppState;
use crate::format;
use crate::theme;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeetingResult {
    pub subject: String,
    pub start: DateTime<Utc>,
    pub end: Option<DateTime<Utc>>,
    pub all_day: bool,
    pub organizer: Option<String>,
}

impl MeetingResult {
    pub fn is_same(&self, other: &Self) -> bool {
        self.start == other.start && self.subject.eq_ignore_ascii_case(&other.subject)
    }
}

/// The meetings the app has loaded whose subject has every word of `query`.
pub fn known_meetings(state: &AppState, query: &str) -> Vec<MeetingResult> {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    let matches = |event: &&CalendarEvent| {
        let subject = event.subject.to_lowercase();
        !event.cancelled && words.iter().all(|word| subject.contains(word))
    };
    state
        .calendar_events
        .iter()
        .chain(&state.grid_events.events)
        .filter(matches)
        .map(|event| MeetingResult {
            subject: event.subject.clone(),
            start: event.start,
            end: Some(event.end),
            all_day: event.all_day,
            organizer: event.organizer_name.clone(),
        })
        .collect()
}

pub fn found_meetings(events: &[SearchEvent]) -> Vec<MeetingResult> {
    let found = events.iter().filter_map(|event| {
        Some(MeetingResult {
            subject: event.subject.clone(),
            start: event.start?,
            end: event.end,
            all_day: false,
            organizer: event.organizer_name.clone(),
        })
    });
    found.collect()
}

/// Each meeting once: what comes next first, then the past ones from the latest on.
pub fn in_order(
    known: Vec<MeetingResult>,
    found: Vec<MeetingResult>,
    now: DateTime<Utc>,
) -> Vec<MeetingResult> {
    let mut meetings: Vec<MeetingResult> = Vec::new();
    for meeting in known.into_iter().chain(found) {
        if !meetings.iter().any(|other| other.is_same(&meeting)) {
            meetings.push(meeting);
        }
    }
    meetings.sort_by_key(|meeting| {
        let is_over = meeting.end.unwrap_or(meeting.start) < now;
        (is_over, (meeting.start - now).num_seconds().abs())
    });
    meetings
}

/// The day, the time and the organizer.
pub fn meeting_subtitle(meeting: &MeetingResult) -> String {
    let date = meeting.start.with_timezone(&Local).date_naive();
    let time = |time: DateTime<Utc>| format::clock_label(&time.with_timezone(&Local));
    let this_year = date.year() == Local::now().year();
    let mut when = if this_year {
        format::weekday_date_label(date)
    } else {
        format::weekday_date_year_label(date)
    };
    if !meeting.all_day {
        when = format!("{when}, {}", time(meeting.start));
        if let Some(end) = meeting.end {
            when = format!("{when} - {}", time(end));
        }
    }
    if let Some(organizer) = meeting.organizer.as_deref().filter(|name| !name.is_empty()) {
        when = format!("{when} · {organizer}");
    }
    when
}

pub fn meeting_row(frame: Stateful<Div>, meeting: &MeetingResult) -> Stateful<Div> {
    let date = meeting.start.with_timezone(&Local).date_naive();
    frame
        .child(
            v_flex()
                .flex_none()
                .size(px(AVATAR_SIZE))
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .bg(theme::surface_raised())
                .text_size(theme::text_small())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::accent_text())
                .child(format::calendar_day_number(date)),
        )
        .child(row_text(meeting.subject.clone(), meeting_subtitle(meeting)))
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Duration, TimeZone as _, Utc};

    use super::{MeetingResult, SearchEvent, found_meetings, in_order};

    fn meeting(subject: &str, start: DateTime<Utc>) -> MeetingResult {
        MeetingResult {
            subject: subject.into(),
            start,
            end: Some(start + Duration::hours(1)),
            all_day: false,
            organizer: None,
        }
    }

    #[test]
    fn what_comes_next_leads_and_each_meeting_is_listed_once() {
        let now = Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();
        let day = Duration::days(1);
        let known = vec![
            meeting("Sync", now + day),
            meeting("Old sync", now - day * 9),
        ];
        let found = vec![
            meeting("sync", now + day),
            meeting("Running sync", now - Duration::minutes(30)),
            meeting("Last sync", now - day),
            meeting("Later sync", now + day * 5),
        ];
        let subjects: Vec<String> = in_order(known, found, now)
            .into_iter()
            .map(|meeting| meeting.subject)
            .collect();
        assert_eq!(
            subjects,
            [
                "Running sync",
                "Sync",
                "Later sync",
                "Last sync",
                "Old sync"
            ]
        );
    }

    #[test]
    fn a_found_meeting_without_a_time_cannot_be_opened() {
        let event = SearchEvent {
            subject: "Sync".into(),
            ..SearchEvent::default()
        };
        assert!(found_meetings(&[event]).is_empty());
    }
}
