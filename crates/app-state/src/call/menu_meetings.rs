//! Today's next meetings for the macOS menu bar menu. Read-only over the calendar poll
//! that also feeds Upcoming and the meeting start reminder.

use std::collections::HashSet;

use chatsvc::{CalendarEvent, ResponseType};
use chrono::{DateTime, FixedOffset, Utc};
use gpui_kit::Context;

use super::reminder::{ReminderPhase, phase_at, reminder_source_events};
use super::week_grid::is_effective_all_day;
use crate::app_state::{AppEvent, AppState};
use crate::org_actions::OrgRequest;

pub const MENU_MEETING_LIMIT: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuMeeting {
    pub event_id: String,
    pub start: DateTime<Utc>,
    pub clock: String,
    pub title: String,
    /// Set while the meeting start reminder would show for it: soon, started or live.
    pub mark: Option<ReminderPhase>,
}

/// Starts today, or started earlier and ends today: a block over several days is not today's meeting.
fn is_listed(event: &CalendarEvent, now: DateTime<Utc>, offset: FixedOffset) -> bool {
    let today = now.with_timezone(&offset).date_naive();
    let start_day = event.start.with_timezone(&offset).date_naive();
    let end_day = event.end.with_timezone(&offset).date_naive();
    !event.cancelled
        && event.response != ResponseType::Declined
        && event.end > now
        && (start_day == today || (start_day < today && end_day == today))
        && !is_effective_all_day(event, offset)
}

/// Meetings of today that have not ended, earliest first, at most [`MENU_MEETING_LIMIT`].
pub fn next_today(
    events: &[&CalendarEvent],
    live_threads: &HashSet<String>,
    now: DateTime<Utc>,
    offset: FixedOffset,
) -> Vec<MenuMeeting> {
    let mut listed: Vec<&CalendarEvent> = events
        .iter()
        .copied()
        .filter(|event| is_listed(event, now, offset))
        .collect();
    listed.sort_by_key(|event| (event.start, event.end));
    listed
        .into_iter()
        .take(MENU_MEETING_LIMIT)
        .map(|event| {
            let live = event
                .thread_id
                .as_ref()
                .is_some_and(|thread_id| live_threads.contains(thread_id));
            MenuMeeting {
                event_id: event.object_id.clone(),
                start: event.start,
                clock: app_base::format::clock_label(&event.start.with_timezone(&offset)),
                title: if event.subject.is_empty() {
                    app_base::ui_locale::tr("calendar.peek.no_title")
                } else {
                    event.subject.clone()
                },
                mark: phase_at(event, now, live),
            }
        })
        .collect()
}

fn joinable_url(event: &CalendarEvent) -> Option<&str> {
    event
        .join_url
        .as_deref()
        .filter(|_| event.online && !event.cancelled)
}

impl AppState {
    pub fn menu_meetings(&self, now: DateTime<Utc>, offset: FixedOffset) -> Vec<MenuMeeting> {
        let events = reminder_source_events(&self.calendar_events, &self.calendar_week);
        let live_threads: HashSet<String> = events
            .iter()
            .filter_map(|event| event.thread_id.clone())
            .filter(|thread_id| self.running_meeting(thread_id).is_some())
            .collect();
        next_today(&events, &live_threads, now, offset)
    }

    /// A meeting with a join link opens the pre-join screen like Join in Upcoming;
    /// any other opens its details, in this org's window, which shows first.
    pub fn open_menu_meeting(&mut self, meeting: &MenuMeeting, cx: &mut Context<Self>) {
        let Some(event) = reminder_source_events(&self.calendar_events, &self.calendar_week)
            .into_iter()
            .find(|event| event.object_id == meeting.event_id && event.start == meeting.start)
            .cloned()
        else {
            return;
        };
        if let Some(url) = joinable_url(&event) {
            let subject = event.subject.clone();
            self.join_calendar_meeting(Some(url), &subject, cx);
            return;
        }
        if !self.shown
            && let Some(home) = self.orgs.list.iter().find(|org| !org.guest).cloned()
        {
            cx.emit(AppEvent::Org(OrgRequest::Show {
                org: home,
                open_conversation: None,
            }));
        }
        self.request_calendar_event_peek(event, cx);
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, TimeZone};

    use super::*;

    fn at(hour: u32, minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 13, hour, minute, 0).unwrap()
    }

    fn zero() -> FixedOffset {
        FixedOffset::east_opt(0).unwrap()
    }

    fn event(id: &str, start: DateTime<Utc>, minutes: i64) -> CalendarEvent {
        CalendarEvent {
            object_id: id.into(),
            subject: format!("Meeting {id}"),
            start,
            end: start + Duration::minutes(minutes),
            online: true,
            join_url: Some("https://teams.microsoft.com/l/meetup-join/x".into()),
            response: ResponseType::Accepted,
            ..Default::default()
        }
    }

    fn ids(meetings: &[MenuMeeting]) -> Vec<&str> {
        meetings
            .iter()
            .map(|meeting| meeting.event_id.as_str())
            .collect()
    }

    fn listed(events: &[CalendarEvent], now: DateTime<Utc>) -> Vec<MenuMeeting> {
        let refs: Vec<&CalendarEvent> = events.iter().collect();
        next_today(&refs, &HashSet::new(), now, zero())
    }

    #[test]
    fn only_the_next_three_of_today_show_earliest_first() {
        let events = [
            event("late", at(16, 0), 30),
            event("over", at(8, 0), 30),
            event("running", at(9, 30), 60),
            event("tomorrow", at(9, 0) + Duration::days(1), 30),
            event("soon", at(10, 3), 30),
            event("noon", at(12, 0), 30),
        ];
        let meetings = listed(&events, at(10, 0));
        assert_eq!(ids(&meetings), ["running", "soon", "noon"]);
    }

    #[test]
    fn a_block_over_several_days_is_left_out_but_one_ending_today_stays() {
        let events = [
            event("three-days", at(9, 0) - Duration::days(1), 3 * 24 * 60),
            event("overnight", at(23, 0) - Duration::days(1), 12 * 60),
        ];
        let meetings = listed(&events, at(10, 0));
        assert_eq!(ids(&meetings), ["overnight"]);
    }

    #[test]
    fn nothing_left_today_gives_an_empty_list() {
        let events = [
            event("over", at(8, 0), 30),
            event("tomorrow", at(9, 0) + Duration::days(1), 30),
        ];
        assert!(listed(&events, at(10, 0)).is_empty());
    }

    #[test]
    fn cancelled_declined_and_all_day_events_are_left_out() {
        let cancelled = CalendarEvent {
            cancelled: true,
            ..event("cancelled", at(11, 0), 30)
        };
        let declined = CalendarEvent {
            response: ResponseType::Declined,
            ..event("declined", at(11, 0), 30)
        };
        let all_day = CalendarEvent {
            all_day: true,
            ..event("all-day", at(0, 0), 24 * 60)
        };
        let kept = event("kept", at(11, 0), 30);
        let meetings = listed(&[cancelled, declined, all_day, kept], at(10, 0));
        assert_eq!(ids(&meetings), ["kept"]);
    }

    #[test]
    fn today_follows_the_local_offset() {
        let events = [event("local-evening", at(22, 30), 30)];
        let plus_two = FixedOffset::east_opt(2 * 3600).unwrap();
        let refs: Vec<&CalendarEvent> = events.iter().collect();
        // 22:30 UTC is 00:30 the next day at +02:00.
        assert!(next_today(&refs, &HashSet::new(), at(10, 0), plus_two).is_empty());
        assert_eq!(
            next_today(&refs, &HashSet::new(), at(10, 0), zero()).len(),
            1
        );
    }

    #[test]
    fn the_mark_follows_the_meeting_start_reminder() {
        let events = [
            event("soon", at(10, 4), 30),
            event("later", at(10, 6), 30),
            CalendarEvent {
                thread_id: Some("thread".into()),
                ..event("live", at(9, 58), 30)
            },
        ];
        let refs: Vec<&CalendarEvent> = events.iter().collect();
        let live_threads = HashSet::from(["thread".to_owned()]);
        let meetings = next_today(&refs, &live_threads, at(10, 0), zero());
        let marks: Vec<(&str, Option<ReminderPhase>)> = meetings
            .iter()
            .map(|meeting| (meeting.event_id.as_str(), meeting.mark))
            .collect();
        assert_eq!(
            marks,
            [
                ("live", Some(ReminderPhase::Live)),
                ("soon", Some(ReminderPhase::Soon)),
                ("later", None),
            ]
        );
    }

    #[test]
    fn a_meeting_without_a_link_has_no_mark_and_opens_details() {
        let in_person = CalendarEvent {
            online: false,
            join_url: None,
            ..event("room", at(10, 2), 30)
        };
        let meetings = listed(std::slice::from_ref(&in_person), at(10, 0));
        assert_eq!(meetings[0].mark, None);
        assert_eq!(joinable_url(&in_person), None);
        assert!(joinable_url(&event("online", at(10, 2), 30)).is_some());
    }

    #[test]
    fn an_untitled_meeting_shows_the_no_title_text_and_the_start_clock() {
        let untitled = CalendarEvent {
            subject: String::new(),
            ..event("untitled", at(11, 0), 30)
        };
        let meeting = &listed(&[untitled], at(10, 0))[0];
        assert_eq!(
            meeting.title,
            app_base::ui_locale::tr("calendar.peek.no_title")
        );
        assert_eq!(
            meeting.clock,
            app_base::format::clock_label(&at(11, 0).with_timezone(&zero()))
        );
    }
}
