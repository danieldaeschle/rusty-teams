use std::time::Duration;

use calling::MeetingTarget;
use calling::meeting::LiveMeeting;
pub use chatsvc::format_meeting_id;
use chatsvc::{CalendarEvent, DialIn, join_info_text_with_details, normalize_join_url};
use chrono::{DateTime, NaiveDate, Utc};

const CHANNEL_THREAD_SUFFIX: &str = "@thread.tacv2";

/// How long "Copy join info" shows its confirmation state before returning to the default label.
pub const JOIN_INFO_COPIED_DURATION: Duration = Duration::from_secs(2);

/// Meeting invitation, join link, meeting ID/passcode, and phone dial-in details shown in the
/// in-call Meeting info side panel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MeetingInfo {
    pub join_url: Option<String>,
    pub meeting_code: Option<String>,
    pub passcode: Option<String>,
    pub dial_in: Option<DialIn>,
    pub start: Option<DateTime<Utc>>,
    pub end: Option<DateTime<Utc>>,
    /// The first day of an all-day meeting. A day has no time zone, unlike `start`.
    pub all_day: Option<NaiveDate>,
    pub location: Option<String>,
    pub organizer: Option<String>,
}

impl MeetingInfo {
    /// Builds meeting info by merging the explicit join URL (when joined via a link or event),
    /// any matching calendar event, live meeting metadata, and the signaling [`MeetingTarget`].
    pub fn from_sources(
        explicit_join_url: Option<&str>,
        event: Option<&CalendarEvent>,
        live: Option<&LiveMeeting>,
        target: Option<&MeetingTarget>,
    ) -> Self {
        let target_text = |key: &str| {
            target
                .and_then(|target| target.meeting_data.as_ref())
                .and_then(|data| data.get(key))
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        };
        let join_url = explicit_join_url
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                event
                    .and_then(|event| event.join_url.as_deref())
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
            })
            .or_else(|| target_text("meetingUrl"))
            .or_else(|| target.and_then(meetup_join_url));
        let meeting_code = target_text("meetingCode").or_else(|| {
            live.and_then(|live| live.meeting_code.as_deref())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        });
        let passcode = target_text("passcode").or_else(|| {
            live.and_then(|live| live.passcode.as_deref())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        });
        let dial_in = event.and_then(|event| event.dial_in.clone());
        let location = event
            .and_then(|event| event.location.as_deref())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let organizer = event
            .and_then(|event| event.organizer_name.as_deref())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        MeetingInfo {
            join_url,
            meeting_code,
            passcode,
            dial_in,
            start: event.map(|event| event.start),
            end: event.map(|event| event.end),
            all_day: event
                .filter(|event| event.all_day)
                .map(|event| chatsvc::all_day_date(event, event.start, &chrono::Local)),
            location,
            organizer,
        }
    }

    /// Merges newly synced calendar/live details into existing meeting info. A freshly derived
    /// `join_url` replaces an earlier synthesized fallback (e.g. after a channel Meet Now post ID
    /// is anchored or a calendar event finishes syncing).
    pub fn merge(&mut self, fresh: MeetingInfo) {
        if fresh.join_url.is_some() {
            self.join_url = fresh.join_url;
        }
        if fresh.meeting_code.is_some() {
            self.meeting_code = fresh.meeting_code;
        }
        if fresh.passcode.is_some() {
            self.passcode = fresh.passcode;
        }
        if fresh.dial_in.is_some() {
            self.dial_in = fresh.dial_in;
        }
        if fresh.start.is_some() && fresh.end.is_some() {
            self.start = fresh.start;
            self.end = fresh.end;
            self.all_day = fresh.all_day;
        }
        if fresh.location.is_some() {
            self.location = fresh.location;
        }
        if fresh.organizer.is_some() {
            self.organizer = fresh.organizer;
        }
    }

    /// Fills only fields that are currently unset (used for `--demo` fallbacks so real/test
    /// calendar metadata is never overwritten).
    pub fn fill_missing(&mut self, fallback: MeetingInfo) {
        if self.join_url.is_none() {
            self.join_url = fallback.join_url;
        }
        if self.meeting_code.is_none() {
            self.meeting_code = fallback.meeting_code;
        }
        if self.passcode.is_none() {
            self.passcode = fallback.passcode;
        }
        if self.dial_in.is_none() {
            self.dial_in = fallback.dial_in;
        }
        if self.start.is_none() || self.end.is_none() {
            self.start = fallback.start;
            self.end = fallback.end;
            self.all_day = fallback.all_day;
        }
        if self.location.is_none() {
            self.location = fallback.location;
        }
        if self.organizer.is_none() {
            self.organizer = fallback.organizer;
        }
    }

    /// Plain text placed on the clipboard by "Copy join info".
    pub fn copy_text(&self) -> Option<String> {
        join_info_text_with_details(
            self.join_url.as_deref(),
            self.meeting_code.as_deref(),
            self.passcode.as_deref(),
            self.dial_in.as_ref(),
        )
    }

    pub fn is_empty(&self) -> bool {
        let has_join_url = self
            .join_url
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty());
        let has_meeting_code = self
            .meeting_code
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty());
        let has_dial_in = self.dial_in.as_ref().is_some_and(|dial_in| {
            !dial_in.toll_number.trim().is_empty() && !dial_in.conference_id.trim().is_empty()
        });
        let has_schedule = self.start.is_some() && self.end.is_some();
        let has_location = self
            .location
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty());
        let has_organizer = self
            .organizer
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty());
        !has_join_url
            && !has_meeting_code
            && !has_dial_in
            && !has_schedule
            && !has_location
            && !has_organizer
    }

    /// Synthetic meeting info for `--demo` calls and visual layout checks.
    pub fn demo(now: DateTime<Utc>) -> Self {
        let start = now - chrono::Duration::minutes(5);
        let end = now + chrono::Duration::minutes(25);
        MeetingInfo {
            join_url: Some("https://teams.microsoft.com/meet/234567890123?p=kP9x2M".to_owned()),
            meeting_code: Some("234567890123".to_owned()),
            passcode: Some("kP9x2M".to_owned()),
            dial_in: Some(DialIn {
                toll_number: "+1 555-010-2020".to_owned(),
                conference_id: "482 910 334".to_owned(),
                toll_free_number: Some("+1 800-555-0199".to_owned()),
                dialin_url: Some("https://dialin.teams.microsoft.com/example".to_owned()),
            }),
            start: Some(start),
            end: Some(end),
            all_day: None,
            location: Some("Microsoft Teams Meeting".to_owned()),
            organizer: Some("Mara Lindqvist".to_owned()),
        }
    }
}

/// Finds the calendar event matching a running meeting by its normalized join URL or thread ID.
///
/// Channel meetings share a single `@thread.tacv2` channel thread ID across unrelated meetings, so
/// channel threads are matched only by their join URL. For recurring series (multiple occurrences
/// sharing the same thread or link), non-cancelled occurrences overlapping or closest to `now` are
/// preferred.
pub fn find_matching_event<'a>(
    events: impl IntoIterator<Item = &'a CalendarEvent>,
    thread_id: Option<&str>,
    join_url: Option<&str>,
    now: DateTime<Utc>,
) -> Option<&'a CalendarEvent> {
    let thread_id = thread_id.map(str::trim).filter(|value| !value.is_empty());
    let is_channel_thread = thread_id.is_some_and(|id| id.ends_with(CHANNEL_THREAD_SUFFIX));
    let normalized_url = join_url
        .map(normalize_join_url)
        .filter(|value| !value.is_empty());
    let parsed_target_thread = join_url.and_then(|url| match teams_core::parse_meeting_link(url) {
        Some(teams_core::MeetingLink::Thread(meeting)) => Some((
            meeting.thread_id,
            meeting
                .message_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty() && *id != "0")
                .map(str::to_owned),
        )),
        _ => None,
    });

    let mut url_matches = Vec::new();
    let mut thread_matches = Vec::new();
    for event in events {
        if let Some(event_url) = event.join_url.as_deref() {
            let normalized_event = normalize_join_url(event_url);
            if normalized_url.as_deref().is_some_and(|target_url| {
                !normalized_event.is_empty() && normalized_event == target_url
            }) {
                url_matches.push(event);
                continue;
            }
            if let Some((target_thread, target_message)) = &parsed_target_thread
                && let Some(teams_core::MeetingLink::Thread(event_meeting)) =
                    teams_core::parse_meeting_link(event_url)
            {
                let event_message = event_meeting
                    .message_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty() && *id != "0");
                let same_post = if target_thread.ends_with(CHANNEL_THREAD_SUFFIX) {
                    target_message.is_some() && target_message.as_deref() == event_message
                } else {
                    target_message.as_deref() == event_message
                };
                if event_meeting.thread_id == *target_thread && same_post {
                    url_matches.push(event);
                    continue;
                }
            }
        }
        if !is_channel_thread
            && let (Some(target_thread), Some(event_thread)) =
                (thread_id, event.thread_id.as_deref())
            && target_thread == event_thread
        {
            thread_matches.push(event);
        }
    }

    let candidates = if !url_matches.is_empty() {
        url_matches
    } else {
        thread_matches
    };
    pick_best_occurrence(candidates, now)
}

fn pick_best_occurrence<'a>(
    candidates: Vec<&'a CalendarEvent>,
    now: DateTime<Utc>,
) -> Option<&'a CalendarEvent> {
    let active: Vec<&'a CalendarEvent> = candidates
        .iter()
        .copied()
        .filter(|event| !event.cancelled)
        .collect();
    let pool = if active.is_empty() {
        candidates
    } else {
        active
    };
    pool.into_iter().min_by_key(|event| {
        let distance_seconds = if now < event.start {
            (event.start - now).num_seconds()
        } else if now > event.end {
            (now - event.end).num_seconds()
        } else {
            0
        };
        let has_dial_in = event.dial_in.is_none();
        (distance_seconds, has_dial_in)
    })
}

/// Reconstructs a standard Teams `/l/meetup-join/...` URL from a [`MeetingTarget`] when no
/// explicit invite link was stored on the call.
pub fn meetup_join_url(target: &MeetingTarget) -> Option<String> {
    teams_core::meetup_join_url(
        &target.thread_id,
        target.message_id.as_deref(),
        &target.tenant_id,
        &target.organizer_id,
    )
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone as _;
    use serde_json::json;

    use super::*;

    fn sample_target() -> MeetingTarget {
        MeetingTarget {
            thread_id: "19:meeting_abc@thread.v2".into(),
            message_id: None,
            tenant_id: "tenant-1".into(),
            organizer_id: "org-1".into(),
            meeting_data: Some(json!({
                "meetingCode": "234567890123",
                "passcode": "kP9x2M"
            })),
        }
    }

    #[test]
    fn an_all_day_meeting_keeps_its_date_in_every_time_zone() {
        let start = Utc.with_ymd_and_hms(2026, 12, 25, 0, 0, 0).unwrap();
        let event = CalendarEvent {
            start,
            end: start + chrono::Duration::days(1),
            all_day: true,
            ..Default::default()
        };
        let info = MeetingInfo::from_sources(None, Some(&event), None, None);
        assert_eq!(info.all_day, NaiveDate::from_ymd_opt(2026, 12, 25));
    }

    #[test]
    fn builds_join_info_from_calendar_event_and_target() {
        let start = Utc.with_ymd_and_hms(2026, 12, 25, 10, 0, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 12, 25, 10, 30, 0).unwrap();
        let event = CalendarEvent {
            subject: "Standup".into(),
            start,
            end,
            thread_id: Some("19:meeting_abc@thread.v2".into()),
            join_url: Some("https://teams.microsoft.com/l/meetup-join/19%3ameeting_abc".into()),
            organizer_name: Some("Mara Lindqvist".into()),
            location: Some("Room 4.01".into()),
            dial_in: Some(DialIn {
                toll_number: "+49 30 123456".into(),
                conference_id: "987 654 321".into(),
                toll_free_number: Some("+49 800 000000".into()),
                dialin_url: Some("https://dialin.teams.microsoft.com/abc".into()),
            }),
            ..Default::default()
        };
        let target = sample_target();
        let info = MeetingInfo::from_sources(None, Some(&event), None, Some(&target));
        assert_eq!(info.organizer.as_deref(), Some("Mara Lindqvist"));
        assert_eq!(info.location.as_deref(), Some("Room 4.01"));
        assert_eq!(info.meeting_code.as_deref(), Some("234567890123"));
        assert_eq!(info.passcode.as_deref(), Some("kP9x2M"));
        let copy = info.copy_text().expect("copy text");
        assert!(copy.contains("Join: https://teams.microsoft.com/l/meetup-join/19%3ameeting_abc"));
        assert!(copy.contains("Meeting ID: 234 567 890 123"));
        assert!(copy.contains("Passcode: kP9x2M"));
        assert!(copy.contains("+49 30 123456,,987 654 321#"));
        assert!(copy.contains("+49 800 000000,,987 654 321#"));
        assert!(copy.contains("Phone conference ID: 987 654 321#"));
    }

    #[test]
    fn fallback_meetup_join_url_parses_back_to_the_same_target() {
        let target = sample_target();
        let url = meetup_join_url(&target).expect("join url");
        let parsed = teams_core::parse_meeting_link(&url).expect("valid teams link");
        match parsed {
            teams_core::MeetingLink::Thread(meeting) => {
                assert_eq!(meeting.thread_id, "19:meeting_abc@thread.v2");
                assert_eq!(meeting.tenant_id, "tenant-1");
                assert_eq!(meeting.organizer_id, "org-1");
            }
            other => panic!("expected Thread link, got {other:?}"),
        }
    }

    #[test]
    fn find_matching_event_matches_by_thread_or_join_url() {
        let now = Utc.with_ymd_and_hms(2026, 12, 25, 10, 15, 0).unwrap();
        let event = CalendarEvent {
            object_id: "evt-1".into(),
            thread_id: Some("19:meeting_xyz@thread.v2".into()),
            join_url: Some(
                "https://teams.microsoft.com/l/meetup-join/19%3ameeting_xyz%40thread.v2/0".into(),
            ),
            start: Utc.with_ymd_and_hms(2026, 12, 25, 10, 0, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 12, 25, 10, 30, 0).unwrap(),
            ..Default::default()
        };
        assert!(
            find_matching_event(
                std::iter::once(&event),
                Some("19:meeting_xyz@thread.v2"),
                None,
                now
            )
            .is_some()
        );
        assert!(
            find_matching_event(
                std::iter::once(&event),
                None,
                Some("https://teams.microsoft.com/l/meetup-join/19%3ameeting_xyz%40thread.v2/0"),
                now
            )
            .is_some()
        );
        assert!(
            find_matching_event(
                std::iter::once(&event),
                Some("19:other@thread.v2"),
                None,
                now
            )
            .is_none()
        );
    }

    #[test]
    fn find_matching_event_isolates_channel_meetings_and_picks_active_occurrence() {
        let now = Utc.with_ymd_and_hms(2026, 12, 25, 14, 10, 0).unwrap();
        let channel_event = CalendarEvent {
            object_id: "chan-a".into(),
            thread_id: Some("19:chan123@thread.tacv2".into()),
            join_url: Some(
                "https://teams.microsoft.com/l/meetup-join/19%3achan123%40thread.tacv2/111".into(),
            ),
            start: Utc.with_ymd_and_hms(2026, 12, 25, 14, 0, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 12, 25, 14, 30, 0).unwrap(),
            ..Default::default()
        };
        // A sibling channel meeting with a different join URL (or no join URL) must not inherit
        // another scheduled meeting from the same channel thread.
        assert!(
            find_matching_event(
                std::iter::once(&channel_event),
                Some("19:chan123@thread.tacv2"),
                Some("https://teams.microsoft.com/l/meetup-join/19%3achan123%40thread.tacv2/222"),
                now
            )
            .is_none()
        );
        assert!(
            find_matching_event(
                std::iter::once(&channel_event),
                Some("19:chan123@thread.tacv2"),
                None,
                now
            )
            .is_none()
        );

        // Recurring occurrences: skip past & cancelled occurrences and pick the active one.
        let past = CalendarEvent {
            object_id: "occ-past".into(),
            thread_id: Some("19:meeting_series@thread.v2".into()),
            start: Utc.with_ymd_and_hms(2026, 12, 18, 14, 0, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 12, 18, 14, 30, 0).unwrap(),
            ..Default::default()
        };
        let cancelled = CalendarEvent {
            object_id: "occ-cancelled".into(),
            thread_id: Some("19:meeting_series@thread.v2".into()),
            start: Utc.with_ymd_and_hms(2026, 12, 25, 14, 0, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 12, 25, 14, 30, 0).unwrap(),
            cancelled: true,
            ..Default::default()
        };
        let current = CalendarEvent {
            object_id: "occ-current".into(),
            thread_id: Some("19:meeting_series@thread.v2".into()),
            start: Utc.with_ymd_and_hms(2026, 12, 25, 14, 0, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 12, 25, 15, 0, 0).unwrap(),
            ..Default::default()
        };
        let picked = find_matching_event(
            [&past, &cancelled, &current],
            Some("19:meeting_series@thread.v2"),
            None,
            now,
        )
        .expect("matched occurrence");
        assert_eq!(picked.object_id, "occ-current");
    }

    #[test]
    fn fill_missing_preserves_existing_metadata() {
        let now = Utc.with_ymd_and_hms(2026, 12, 25, 14, 0, 0).unwrap();
        let mut info = MeetingInfo {
            organizer: Some("Real Organizer".into()),
            location: Some("Conf Room A".into()),
            ..Default::default()
        };
        info.fill_missing(MeetingInfo::demo(now));
        assert_eq!(info.organizer.as_deref(), Some("Real Organizer"));
        assert_eq!(info.location.as_deref(), Some("Conf Room A"));
        assert!(info.dial_in.is_some());
    }
}
