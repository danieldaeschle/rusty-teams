use chatsvc::{
    CalendarEvent, CalendarSource, EventAttendee, EventOptions, Repeat, ResponseType, all_day_date,
    apply_event_details, apply_event_schedule, split_event_body,
};
use chrono::{DateTime, Duration, Local, NaiveDate, NaiveTime, TimeZone, Timelike, Utc};
use gpui_kit::Context;
use tokio::sync::oneshot;

use super::schedule::{FormValues, Invitee, MeetingDraft, draft_with_times, in_mailbox_zone};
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
        let end_date = values.end_date.unwrap_or(date);
        let (local_start, local_end) = if values.options.all_day {
            // The form's end date is the last day of an all-day event, while the event ends at
            // the midnight after it.
            (
                date.and_time(NaiveTime::MIN),
                end_date.and_time(NaiveTime::MIN) + Duration::days(1),
            )
        } else {
            (
                date.and_time(values.start),
                end_date.and_time(values.end),
            )
        };
        MeetingDraft {
            subject: values.subject.clone(),
            start: self.original_start,
            end: self.original_end,
            local_start,
            local_end,
            time_zone_name,
            day_shift: 0,
            repeat: values.repeat,
            details: values.details.clone(),
            show_as: values.show_as,
            people: values.people.clone(),
            optional_people: values.optional_people.clone(),
            rooms: Vec::new(),
            location: values.location.clone(),
            options: values.options.clone(),
            meeting_options: Default::default(),
        }
    }

    /// The meeting from `start` to `end` instead, everything else as it was.
    fn moved_draft(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        zone: &impl TimeZone,
        time_zone_name: Option<String>,
    ) -> MeetingDraft {
        if self.original.options.all_day {
            // All-day times are dates: the caller passes the new midnights as UTC dates.
            return MeetingDraft {
                start,
                end,
                local_start: start.date_naive().and_time(NaiveTime::MIN),
                local_end: end.date_naive().and_time(NaiveTime::MIN),
                ..self.original_draft(time_zone_name)
            };
        }
        let local = |moment: DateTime<Utc>| {
            in_mailbox_zone(time_zone_name.as_deref(), moment)
                .unwrap_or_else(|| moment.with_timezone(zone).naive_local())
        };
        MeetingDraft {
            start,
            end,
            local_start: local(start),
            local_end: local(end),
            ..self.original_draft(time_zone_name.clone())
        }
    }

    /// The exact start and end of the times the user did not touch. The form has minutes only and
    /// reads a repeated hour (clocks going back) as the first one.
    pub fn kept_moments(
        &self,
        start: (Option<NaiveDate>, NaiveTime),
        end: (Option<NaiveDate>, NaiveTime),
    ) -> (Option<DateTime<Utc>>, Option<DateTime<Utc>>) {
        let untouched = |shown: (Option<NaiveDate>, NaiveTime),
                         opened: (Option<NaiveDate>, NaiveTime)| {
            shown.0 == opened.0
                && (shown.1.hour(), shown.1.minute()) == (opened.1.hour(), opened.1.minute())
        };
        let opened = &self.original;
        (
            untouched(start, (opened.date, opened.start)).then_some(self.original_start),
            untouched(end, (opened.end_date, opened.end)).then_some(self.original_end),
        )
    }

    pub fn draft_from_form(
        &self,
        values: FormValues,
        zone: &impl TimeZone,
        time_zone_name: Option<String>,
    ) -> Result<MeetingDraft, String> {
        let (start, end) =
            self.kept_moments((values.date, values.start), (values.end_date, values.end));
        draft_with_times(values, zone, time_zone_name, start, end)
    }
}

/// A meeting that also sits in a Google or CalDAV calendar stays read-only: the edit would move
/// only the Outlook copy, and the calendar would show the meeting twice.
pub fn can_edit(event: &CalendarEvent) -> bool {
    event.source == CalendarSource::Outlook
        && !event
            .sources
            .iter()
            .any(|source| matches!(source, CalendarSource::Google | CalendarSource::CalDav))
        && event.response == ResponseType::Organizer
        && !event.cancelled
}

/// The first and last days an all-day event covers, both included.
fn all_day_range(event: &CalendarEvent, zone: &impl TimeZone) -> (NaiveDate, NaiveDate) {
    let first = all_day_date(event, event.start, zone);
    let mut end = all_day_date(event, event.end, zone);
    if end <= first {
        end = first + Duration::days(1);
    }
    (first, end - Duration::days(1))
}

/// `event` must carry the full details (body and attendees), see [`AppState::load_meeting_for_edit`].
pub fn edit_for(event: &CalendarEvent, zone: &impl TimeZone) -> MeetingEdit {
    let (date, end_date, start, end) = if event.all_day {
        let (first, last) = all_day_range(event, zone);
        (
            Some(first),
            Some(last),
            NaiveTime::MIN,
            NaiveTime::MIN,
        )
    } else {
        let start = event.start.with_timezone(zone).naive_local();
        let end = event.end.with_timezone(zone).naive_local();
        (
            Some(start.date()),
            Some(end.date()),
            start.time(),
            end.time(),
        )
    };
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
    let people = |required: bool| {
        let shown = event
            .attendees
            .iter()
            .filter(|attendee| attendee.required == required);
        shown
            .filter_map(|attendee| {
                let address = attendee.address.clone()?;
                (address.to_lowercase() != organizer).then(|| Invitee {
                    user_id: String::new(),
                    name: attendee.name.clone(),
                    mail: Some(address),
                })
            })
            .collect()
    };
    MeetingEdit {
        event_id: event.object_id.clone(),
        lookup_uid: event.ical_uid.clone().filter(|_| !event.series),
        original: FormValues {
            subject: event.subject.clone(),
            date,
            start,
            end_date,
            end,
            repeat: Repeat::Never,
            details,
            show_as: event.show_as,
            people: people(true),
            optional_people: people(false),
            // Booked rooms stay with the meeting; the form can only add one.
            rooms: Vec::new(),
            location: event.location.clone(),
            options: EventOptions {
                all_day: event.all_day,
                teams_meeting: event.online,
                reminder: event.reminder,
                categories: event.categories.clone(),
                private: false,
                repeat_until: None,
                picked_zone: None,
            },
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
    event.reminder = draft.options.reminder;
    event.categories = draft.options.categories.clone();
    let rooms = draft.rooms.iter().map(|room| room.name.clone());
    event.location = rooms
        .chain(draft.location.clone())
        .reduce(|line, place| format!("{line}; {place}"));
    let invited = |person: &Invitee, required: bool| {
        let known = event
            .attendees
            .iter()
            .find(|attendee| attendee.address.is_some() && attendee.address == person.mail);
        EventAttendee {
            name: person.name.clone(),
            address: person.mail.clone(),
            response: known.map_or(ResponseType::NotResponded, |attendee| attendee.response),
            required,
        }
    };
    let required = draft.people.iter().map(|person| invited(person, true));
    let optional = draft.optional_people.iter();
    event.attendees = required
        .chain(optional.map(|person| invited(person, false)))
        .collect();
}

impl AppState {
    /// The demo makes its events again on every refresh, so the edits are applied each time.
    pub fn apply_demo_edits(&self, events: &mut [CalendarEvent]) {
        for (event_id, draft) in &self.demo_edits {
            events
                .iter_mut()
                .filter(|event| event.object_id == *event_id)
                .for_each(|event| apply_to(event, draft));
        }
    }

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
            // A body cleared elsewhere must not leave the old one in the form.
            event.body_html = None;
            apply_event_details(&mut event, &details);
            apply_event_schedule(&mut event, &details);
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

    /// Saves a meeting dragged to `start` and `end` the way the edit form does.
    pub fn move_meeting(
        &mut self,
        event: &CalendarEvent,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<(), String>> {
        let edit = edit_for(event, &Local);
        let moved = edit.moved_draft(start, end, &Local, self.own_time_zone.clone());
        self.update_meeting(edit, moved, cx)
    }

    /// Moves the series `master_id` to `to`'s time of day, dragged there from its occurrence at `from`.
    pub fn move_series(
        &mut self,
        master_id: String,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<(), String>> {
        if self.mode.demo {
            let (sender, receiver) = oneshot::channel();
            let _ = sender.send(Ok(()));
            return receiver;
        }
        self.spawn_calendar_write(
            "calls.meeting.err_edit_read_only",
            move |launcher| async move {
                launcher
                    .move_series(&master_id, from, to)
                    .await
                    .map(|()| None)
            },
            cx,
        )
    }

    pub fn update_meeting(
        &mut self,
        edit: MeetingEdit,
        edited: MeetingDraft,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<(), String>> {
        if self.mode.demo {
            let (sender, receiver) = oneshot::channel();
            self.demo_edits.push((edit.event_id, edited));
            self.refresh_calendar(cx);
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
                    .map(|()| None)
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
                "<div>Agenda</div><div>________________</div><div>Join: https://teams.microsoft.com/meet/1</div>".into(),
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
    fn only_the_organizer_edits_outlook_meetings() {
        assert!(can_edit(&own_meeting()));
        let invited = CalendarEvent {
            response: ResponseType::Accepted,
            ..own_meeting()
        };
        assert!(!can_edit(&invited));
        let google = CalendarEvent {
            source: CalendarSource::Google,
            ..own_meeting()
        };
        assert!(!can_edit(&google));
        let copied = CalendarEvent {
            sources: vec![CalendarSource::Outlook, CalendarSource::CalDav],
            ..own_meeting()
        };
        assert!(!can_edit(&copied));
        let all_day = CalendarEvent {
            all_day: true,
            ..own_meeting()
        };
        assert!(can_edit(&all_day));
        let overnight = CalendarEvent {
            end: Utc.with_ymd_and_hms(2026, 12, 15, 9, 0, 0).unwrap(),
            ..own_meeting()
        };
        assert!(can_edit(&overnight));
    }

    #[test]
    fn a_meeting_over_several_days_keeps_its_end_until_it_is_changed() {
        let start = Utc.with_ymd_and_hms(2026, 12, 14, 14, 0, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 12, 16, 9, 0, 20).unwrap();
        let meeting = CalendarEvent {
            start,
            end,
            ..own_meeting()
        };
        let edit = edit_for(&meeting, &plus_one());
        let day = |day| NaiveDate::from_ymd_opt(2026, 12, day);
        assert_eq!(edit.original.end_date, day(16));
        let original = edit.original_draft(None);
        assert_eq!(original.local_end.to_string(), "2026-12-16 10:00:20");
        let submit = |end_date| {
            let values = FormValues {
                end_date,
                ..edit.original.clone()
            };
            edit.draft_from_form(values, &plus_one(), None)
                .map(|draft| (draft.start, draft.end))
        };
        assert_eq!(submit(day(16)), Ok((start, end)));
        let longer = end + chrono::Duration::days(1);
        assert_eq!(submit(day(17)), Ok((start, longer)));
        assert!(submit(day(13)).is_err());
    }

    #[test]
    fn an_edit_of_the_title_keeps_the_optional_people() {
        let mut meeting = own_meeting();
        meeting.attendees.push(EventAttendee {
            name: "Jonas".into(),
            address: Some("jonas@example.invalid".into()),
            response: ResponseType::Accepted,
            required: false,
        });
        let edit = edit_for(&meeting, &plus_one());
        let values = FormValues {
            subject: "Planning 2".into(),
            ..edit.original.clone()
        };
        let draft = edit.draft_from_form(values, &plus_one(), None).unwrap();
        assert_eq!(draft.people, edit.original.people);
        assert_eq!(draft.optional_people, edit.original.optional_people);
        assert_eq!(draft.optional_people.len(), 1);
    }

    #[test]
    fn an_all_day_meeting_opens_with_its_days_and_keeps_its_midnights() {
        let zone = plus_one();
        // Midnight in UTC+1: Monday 14 and Tuesday 15 December, ending Wednesday at midnight.
        let start = Utc.with_ymd_and_hms(2026, 12, 13, 23, 0, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 12, 15, 23, 0, 0).unwrap();
        let event = CalendarEvent {
            all_day: true,
            start,
            end,
            ..own_meeting()
        };
        let edit = edit_for(&event, &zone);
        assert!(edit.original.options.all_day);
        assert_eq!(
            edit.original.date,
            NaiveDate::from_ymd_opt(2026, 12, 14)
        );
        assert_eq!(
            edit.original.end_date,
            NaiveDate::from_ymd_opt(2026, 12, 15)
        );
        let draft = edit
            .draft_from_form(edit.original.clone(), &zone, None)
            .unwrap();
        assert_eq!((draft.start, draft.end), (start, end));
        assert_eq!(draft.local_start.to_string(), "2026-12-14 00:00:00");
        assert_eq!(draft.local_end.to_string(), "2026-12-16 00:00:00");

        // Another last day keeps the start instant and moves the end to the next midnight.
        let mut values = edit.original.clone();
        values.end_date = NaiveDate::from_ymd_opt(2026, 12, 16);
        let longer = edit.draft_from_form(values, &zone, None).unwrap();
        assert_eq!(longer.start, start);
        assert_eq!(
            longer.end,
            Utc.with_ymd_and_hms(2026, 12, 17, 0, 0, 0).unwrap()
        );
        assert_eq!(longer.local_end.to_string(), "2026-12-17 00:00:00");

        // Dragged a day later: the caller passes date midnights as UTC dates.
        let moved_start = Utc.with_ymd_and_hms(2026, 12, 15, 0, 0, 0).unwrap();
        let moved_end = Utc.with_ymd_and_hms(2026, 12, 17, 0, 0, 0).unwrap();
        let moved = edit.moved_draft(moved_start, moved_end, &zone, None);
        assert_eq!(moved.local_start.to_string(), "2026-12-15 00:00:00");
        assert_eq!(moved.local_end.to_string(), "2026-12-17 00:00:00");
        assert_eq!((moved.start, moved.end), (moved_start, moved_end));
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
    fn a_moved_meeting_changes_only_its_times() {
        let edit = edit_for(&own_meeting(), &plus_one());
        let start = Utc.with_ymd_and_hms(2026, 12, 15, 8, 0, 0).unwrap();
        let end = start + chrono::Duration::hours(1);
        let moved = edit.moved_draft(start, end, &plus_one(), None);
        assert_eq!(moved.start, start);
        assert_eq!(moved.end, start + chrono::Duration::hours(1));
        assert_eq!(moved.local_start.to_string(), "2026-12-15 09:00:00");
        let original = edit.original_draft(None);
        let unmoved = MeetingDraft {
            start: original.start,
            end: original.end,
            local_start: original.local_start,
            local_end: original.local_end,
            ..moved
        };
        assert_eq!(format!("{unmoved:?}"), format!("{original:?}"));
    }

    #[test]
    fn an_untouched_time_stays_the_same_instant() {
        let at = |minute, second| {
            Utc.with_ymd_and_hms(2026, 12, 14, 14, minute, second)
                .unwrap()
        };
        let edit = edit_for(
            &CalendarEvent {
                start: at(0, 10),
                end: at(0, 45),
                ..own_meeting()
            },
            &plus_one(),
        );
        let time = |text: &str| text.parse::<NaiveTime>().unwrap();
        let submit = |start: &str, end: &str| {
            let values = FormValues {
                start: time(start),
                end: time(end),
                ..edit.original.clone()
            };
            edit.draft_from_form(values, &plus_one(), None)
                .map(|draft| (draft.start, draft.end))
        };
        assert_eq!(submit("15:00:00", "15:00:00"), Ok((at(0, 10), at(0, 45))));
        assert_eq!(submit("15:00:00", "15:30:00"), Ok((at(0, 10), at(30, 0))));
        assert!(submit("15:30:00", "15:00:00").is_err());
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

    #[test]
    fn one_changed_time_keeps_the_other_moment_when_the_clocks_go_back() {
        use super::super::schedule::form_moments;
        let zone = chatsvc::ical::resolve_tzid("Europe/Berlin").unwrap();
        let utc = |hour, minute| Utc.with_ymd_and_hms(2026, 10, 25, hour, minute, 0).unwrap();
        // From 2:45 in summer time to 2:15 in winter time.
        let event = CalendarEvent {
            start: utc(0, 45),
            end: utc(1, 15),
            ..own_meeting()
        };
        let edit = edit_for(&event, &zone);
        let time = |hour, minute| NaiveTime::from_hms_opt(hour, minute, 0).unwrap();
        let (date, end) = (edit.original.date, time(2, 15));
        let moments = |start, end| {
            let kept = edit.kept_moments((date, start), (date, end));
            let day = date.unwrap();
            form_moments((day.and_time(start), day.and_time(end)), &zone, kept)
        };
        assert_eq!(moments(time(2, 50), end), Ok((utc(0, 50), utc(1, 15))));
        assert!(moments(time(2, 50), time(2, 20)).is_err());
    }
}
