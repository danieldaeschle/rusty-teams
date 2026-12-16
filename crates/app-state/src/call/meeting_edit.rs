use chatsvc::{
    CalendarEvent, CalendarSource, Repeat, ResponseType, apply_event_details, split_event_body,
};
use chrono::{DateTime, NaiveDateTime, TimeZone, Timelike, Utc};
use gpui_kit::Context;
use tokio::sync::oneshot;

use super::schedule::{FormValues, Invitee, MeetingDraft};
use crate::app_state::AppState;
use crate::runtime;

/// An Outlook meeting the organizer opened in the meeting form.
#[derive(Debug, Clone)]
pub struct MeetingEdit {
    pub event_id: String,
    /// Fallback id lookup for the Graph calls. None for a series occurrence: the lookup finds the
    /// series master, and the edit would land on the whole series.
    pub lookup_uid: Option<String>,
    pub original: FormValues,
    pub original_start: DateTime<Utc>,
    pub original_end: DateTime<Utc>,
    /// One occurrence of a series: the edit changes only this occurrence, the pattern stays.
    pub occurrence: bool,
}

impl MeetingEdit {
    /// The meeting as it was, without the form's checks: an untitled meeting is still editable.
    fn original_draft(&self, time_zone_name: Option<String>) -> MeetingDraft {
        let values = &self.original;
        let date = values
            .date
            .unwrap_or_else(|| self.original_start.date_naive());
        MeetingDraft {
            subject: values.subject.clone(),
            start: self.original_start,
            end: self.original_end,
            local_start: date.and_time(values.start),
            local_end: date.and_time(values.end),
            time_zone_name,
            repeat: values.repeat,
            details: values.details.clone(),
            show_as: values.show_as,
            people: values.people.clone(),
        }
    }

    /// The form has minutes only and reads a repeated hour (clocks going back) as the first one,
    /// so an untouched time would come back as another instant. Untouched times stay as they were.
    fn keep_untouched_times(&self, edited: &mut MeetingDraft) {
        let opened = self.original_draft(None);
        if to_minute(edited.local_start) == to_minute(opened.local_start)
            && to_minute(edited.local_end) == to_minute(opened.local_end)
        {
            edited.start = self.original_start;
            edited.end = self.original_end;
        }
    }
}

fn to_minute(time: NaiveDateTime) -> Option<NaiveDateTime> {
    time.with_second(0)?.with_nanosecond(0)
}

/// The form shows one day with a start and an end time, so all-day and multi-day meetings stay
/// read-only here. So does a meeting that also sits in a Google or CalDAV calendar: the edit would
/// move only the Outlook copy, and the calendar would show the meeting twice.
pub fn can_edit(event: &CalendarEvent, zone: &impl TimeZone) -> bool {
    event.source == CalendarSource::Outlook
        && !event
            .sources
            .iter()
            .any(|source| matches!(source, CalendarSource::Google | CalendarSource::CalDav))
        && event.response == ResponseType::Organizer
        && !event.cancelled
        && !event.all_day
        && event.start.with_timezone(zone).date_naive()
            == event.end.with_timezone(zone).date_naive()
}

/// `event` must carry the full details (body and attendees), see [`AppState::load_meeting_for_edit`].
pub fn edit_for(event: &CalendarEvent, zone: &impl TimeZone) -> MeetingEdit {
    let start = event.start.with_timezone(zone).naive_local();
    let end = event.end.with_timezone(zone).naive_local();
    let details = event
        .body_html
        .as_deref()
        .map(|html| split_event_body(html).0)
        .unwrap_or_default();
    let organizer = event
        .organizer_address
        .as_deref()
        .map(str::to_lowercase)
        .unwrap_or_default();
    let people = event
        .attendees
        .iter()
        .filter_map(|attendee| {
            let address = attendee.address.clone()?;
            (address.to_lowercase() != organizer).then(|| Invitee {
                user_id: String::new(),
                name: attendee.name.clone(),
                mail: Some(address),
            })
        })
        .collect();
    MeetingEdit {
        event_id: event.object_id.clone(),
        lookup_uid: event.ical_uid.clone().filter(|_| !event.series),
        original: FormValues {
            subject: event.subject.clone(),
            date: Some(start.date()),
            start: start.time(),
            end: end.time(),
            repeat: Repeat::Never,
            details,
            show_as: event.show_as,
            people,
        },
        original_start: event.start,
        original_end: event.end,
        occurrence: event.series,
    }
}

fn apply_to(event: &mut CalendarEvent, draft: &MeetingDraft) {
    event.subject = draft.subject.clone();
    event.start = draft.start;
    event.end = draft.end;
    event.show_as = draft.show_as;
    event.body_html = Some(format!("<div>{}</div>", draft.details));
}

impl AppState {
    /// The meeting with its full body and attendee list, read fresh from the server, so the form
    /// never starts from a truncated preview.
    pub fn load_meeting_for_edit(
        &mut self,
        event: CalendarEvent,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<CalendarEvent, String>> {
        let (sender, receiver) = oneshot::channel();
        if self.mode.demo {
            let _ = sender.send(Ok(event));
            return receiver;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            let _ = sender.send(Err(app_base::ui_locale::tr("calls.notice.not_connected")));
            return receiver;
        };
        let lookup_uid = event.ical_uid.clone().filter(|_| !event.series);
        let loaded = runtime::spawn(async move {
            let details = launcher
                .calendar_event_details(&event.object_id, lookup_uid.as_deref())
                .await?;
            let mut event = event;
            apply_event_details(&mut event, &details);
            Ok(event)
        });
        cx.spawn(async move |_, _| {
            let outcome = loaded
                .await
                .unwrap_or_else(|_| Err(app_base::ui_locale::tr("calls.meeting.err_cancelled")));
            let _ = sender.send(outcome);
        })
        .detach();
        receiver
    }

    pub fn update_meeting(
        &mut self,
        edit: MeetingEdit,
        mut edited: MeetingDraft,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<(), String>> {
        edit.keep_untouched_times(&mut edited);
        if self.mode.demo {
            let (sender, receiver) = oneshot::channel();
            let created_here = self
                .demo_meetings
                .iter()
                .any(|event| event.object_id == edit.event_id);
            for event in self
                .demo_meetings
                .iter_mut()
                .chain(self.calendar_events.iter_mut())
                .chain(self.calendar_week.events.iter_mut())
                .filter(|event| event.object_id == edit.event_id)
            {
                apply_to(event, &edited);
            }
            if created_here {
                self.refresh_calendar(cx);
            } else {
                self.calls_list.invalidate();
                cx.emit(crate::app_state::AppEvent::CallHistory);
                cx.notify();
            }
            let _ = sender.send(Ok(()));
            return receiver;
        }
        let original = edit.original_draft(self.own_time_zone.clone());
        self.spawn_calendar_write(
            "calls.meeting.err_edit_read_only",
            move |launcher| async move {
                launcher
                    .update_meeting(&edit.event_id, edit.lookup_uid.as_deref(), original, edited)
                    .await
            },
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use chatsvc::{EventAttendee, ShowAs};
    use chrono::FixedOffset;

    use super::*;

    fn plus_one() -> FixedOffset {
        FixedOffset::east_opt(3600).unwrap()
    }

    fn own_meeting() -> CalendarEvent {
        CalendarEvent {
            object_id: "AAMk".into(),
            ical_uid: Some("uid-1".into()),
            subject: "Planning".into(),
            start: Utc.with_ymd_and_hms(2026, 12, 14, 14, 0, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 12, 14, 15, 0, 0).unwrap(),
            response: ResponseType::Organizer,
            organizer_address: Some("me@example.invalid".into()),
            show_as: ShowAs::OutOfOffice,
            body_html: Some(
                "<div>Agenda</div><div><span>________________</span></div><div>Join</div>".into(),
            ),
            attendees: vec![
                EventAttendee {
                    name: "Me".into(),
                    address: Some("ME@example.invalid".into()),
                    response: ResponseType::Organizer,
                    required: true,
                },
                EventAttendee {
                    name: "Mara Lindqvist".into(),
                    address: Some("mara@example.invalid".into()),
                    response: ResponseType::Accepted,
                    required: true,
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn only_the_organizer_edits_one_day_outlook_meetings() {
        assert!(can_edit(&own_meeting(), &plus_one()));
        let invited = CalendarEvent {
            response: ResponseType::Accepted,
            ..own_meeting()
        };
        assert!(!can_edit(&invited, &plus_one()));
        let google = CalendarEvent {
            source: CalendarSource::Google,
            ..own_meeting()
        };
        assert!(!can_edit(&google, &plus_one()));
        let copied = CalendarEvent {
            sources: vec![CalendarSource::Outlook, CalendarSource::CalDav],
            ..own_meeting()
        };
        assert!(!can_edit(&copied, &plus_one()));
        let all_day = CalendarEvent {
            all_day: true,
            ..own_meeting()
        };
        assert!(!can_edit(&all_day, &plus_one()));
        let overnight = CalendarEvent {
            end: Utc.with_ymd_and_hms(2026, 12, 15, 9, 0, 0).unwrap(),
            ..own_meeting()
        };
        assert!(!can_edit(&overnight, &plus_one()));
    }

    #[test]
    fn the_form_opens_with_the_meeting_in_local_time() {
        let edit = edit_for(&own_meeting(), &plus_one());
        assert_eq!(edit.original.subject, "Planning");
        assert_eq!(edit.original.start.to_string(), "15:00:00");
        assert_eq!(edit.original.end.to_string(), "16:00:00");
        assert_eq!(edit.original.date.unwrap().to_string(), "2026-12-14");
        assert_eq!(edit.original.show_as, ShowAs::OutOfOffice);
        assert_eq!(edit.original.details, "Agenda");
        assert_eq!(edit.original.people.len(), 1);
        assert_eq!(
            edit.original.people[0].mail.as_deref(),
            Some("mara@example.invalid")
        );
        assert_eq!(edit.lookup_uid.as_deref(), Some("uid-1"));
        assert!(!edit.occurrence);
    }

    #[test]
    fn an_occurrence_never_looks_up_its_series() {
        let occurrence = CalendarEvent {
            series: true,
            ..own_meeting()
        };
        let edit = edit_for(&occurrence, &plus_one());
        assert!(edit.occurrence);
        assert!(edit.lookup_uid.is_none());
    }

    #[test]
    fn untouched_times_stay_the_same_instant() {
        let seconds = CalendarEvent {
            start: Utc.with_ymd_and_hms(2026, 12, 14, 14, 0, 45).unwrap(),
            ..own_meeting()
        };
        let edit = edit_for(&seconds, &plus_one());
        let from_form = |start: &str| MeetingDraft {
            start: Utc.with_ymd_and_hms(2026, 12, 14, 13, 0, 0).unwrap(),
            local_start: format!("2026-12-14T{start}").parse().unwrap(),
            ..edit.original_draft(None)
        };
        let mut untouched = from_form("15:00:00");
        edit.keep_untouched_times(&mut untouched);
        assert_eq!(untouched.start, seconds.start);
        let mut moved = from_form("14:00:00");
        let start = moved.start;
        edit.keep_untouched_times(&mut moved);
        assert_eq!(moved.start, start);
    }

    #[test]
    fn an_untitled_meeting_keeps_its_original_without_the_form_checks() {
        let untitled = CalendarEvent {
            subject: String::new(),
            ..own_meeting()
        };
        let draft = edit_for(&untitled, &plus_one()).original_draft(None);
        assert_eq!(draft.subject, "");
        assert_eq!(draft.start, untitled.start);
        assert_eq!(draft.local_start.to_string(), "2026-12-14 15:00:00");
    }
}
