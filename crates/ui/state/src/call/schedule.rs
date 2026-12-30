use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;

use calling::OptionPicks;
use chatsvc::{Attendee, CalendarEvent, EventOptions, Repeat, Reply, ResponseType, ShowAs};
use chrono::{
    DateTime, Duration, NaiveDate, NaiveDateTime, NaiveTime, Offset as _, TimeZone, Timelike, Utc,
};
use gpui_kit::Context;
use graph::MeetingRoom;
use tokio::sync::oneshot;

use super::agenda::demo_join_url;
use super::launcher::CallLauncher;
use crate::app_state::AppState;
use crate::runtime;

const HALF_HOUR_MINUTES: i64 = 30;
/// Length of a new meeting when nothing else sets it (Teams: 30 minutes).
pub const DEFAULT_LENGTH_MINUTES: i64 = 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invitee {
    pub user_id: String,
    pub name: String,
    pub mail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingDraft {
    pub subject: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub local_start: NaiveDateTime,
    pub local_end: NaiveDateTime,
    pub time_zone_name: Option<String>,
    /// Days the mailbox-zone date is ahead of the picked date, see `chatsvc::NewEvent`.
    pub day_shift: i64,
    pub repeat: Repeat,
    pub details: String,
    pub show_as: ShowAs,
    pub people: Vec<Invitee>,
    pub optional_people: Vec<Invitee>,
    pub rooms: Vec<MeetingRoom>,
    /// Typed place that is not a room of the organization.
    pub location: Option<String>,
    pub options: EventOptions,
    /// Teams options to set once the meeting exists.
    pub meeting_options: OptionPicks,
}

/// The next half hour, for the default length. A window that runs to midnight ends at 23:59, so
/// that it stays on one day, as a block picked on the grid does (ADR 0023).
pub fn default_window(now: DateTime<Utc>, zone: &impl TimeZone) -> (NaiveDateTime, NaiveDateTime) {
    let local = now.with_timezone(zone).naive_local();
    let past_half_hour = i64::from(local.minute()) % HALF_HOUR_MINUTES;
    let start = local
        .with_second(0)
        .and_then(|time| time.with_nanosecond(0))
        .unwrap_or(local)
        - Duration::minutes(past_half_hour)
        + Duration::minutes(HALF_HOUR_MINUTES);
    let end = start + Duration::minutes(DEFAULT_LENGTH_MINUTES);
    let last_minute = start.date().and_time(NaiveTime::MIN)
        + Duration::minutes(super::week_grid::MINUTES_PER_DAY - 1);
    (start, end.min(last_minute))
}

pub fn utc_of(zone: &impl TimeZone, date: NaiveDate, time: NaiveTime) -> Option<DateTime<Utc>> {
    zone.from_local_datetime(&date.and_time(time))
        .earliest()
        .map(|moment| moment.with_timezone(&Utc))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormValues {
    pub subject: String,
    pub date: Option<NaiveDate>,
    pub start: NaiveTime,
    /// The last day, the same as `date` for most meetings.
    pub end_date: Option<NaiveDate>,
    pub end: NaiveTime,
    pub repeat: Repeat,
    pub details: String,
    pub show_as: ShowAs,
    pub people: Vec<Invitee>,
    pub optional_people: Vec<Invitee>,
    pub rooms: Vec<MeetingRoom>,
    /// Typed place that is not a room of the organization.
    pub location: Option<String>,
    pub options: EventOptions,
}

/// The moments the wall-clock times of the form stand for.
pub fn form_window(
    start: NaiveDateTime,
    end: NaiveDateTime,
    zone: &impl TimeZone,
) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    let window = (
        utc_of(zone, start.date(), start.time())?,
        utc_of(zone, end.date(), end.time())?,
    );
    (window.1 > window.0).then_some(window)
}

/// The moments an all-day event from `first` to `last` runs from and to: the days of the mailbox
/// zone, as the event is written. `None` for a zone we cannot place, where any answer could be
/// wrong, and when the days are the wrong way round.
pub fn all_day_window(
    first: NaiveDate,
    last: NaiveDate,
    mailbox_zone: Option<&str>,
    computer_zone: &impl TimeZone,
) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    if last < first {
        return None;
    }
    let Some(name) = chatsvc::graph_zone(mailbox_zone) else {
        return days_window(first, last, computer_zone);
    };
    if let Some(zone) = chatsvc::ical::resolve_tzid(name) {
        return days_window(first, last, &zone);
    }
    let midnight = |date: NaiveDate| {
        let naive = date.and_time(NaiveTime::MIN);
        // The offset depends on the moment and the moment on the offset, so the first is a guess.
        let guess = naive
            - teams_core::local_time(name, naive.and_utc())?
                .offset()
                .fix();
        let offset = teams_core::local_time(name, guess.and_utc())?
            .offset()
            .fix();
        Some((naive - offset).and_utc())
    };
    Some((midnight(first)?, midnight(last.succ_opt()?)?))
}

/// The whole days, as the moments their midnights stand for in `zone`.
fn days_window(
    first: NaiveDate,
    last: NaiveDate,
    zone: &impl TimeZone,
) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    let midnight = NaiveTime::MIN;
    Some((
        utc_of(zone, first, midnight)?,
        utc_of(zone, last.succ_opt()?, midnight)?,
    ))
}

/// The people of an existing meeting come with an address and an empty user id.
fn same_person(one: &Invitee, other: &Invitee) -> bool {
    (!one.user_id.is_empty() && one.user_id == other.user_id)
        || one
            .mail
            .as_ref()
            .zip(other.mail.as_ref())
            .is_some_and(|(one, other)| one.eq_ignore_ascii_case(other))
}

struct EventTimes {
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    local_start: NaiveDateTime,
    local_end: NaiveDateTime,
}

/// A day has no zone: it is the same date in the mailbox and on the computer.
fn all_day_times(first: NaiveDate, last: NaiveDate) -> EventTimes {
    let local_start = first.and_time(NaiveTime::MIN);
    let local_end = last.and_time(NaiveTime::MIN) + Duration::days(1);
    EventTimes {
        start: local_start.and_utc(),
        end: local_end.and_utc(),
        local_start,
        local_end,
    }
}

/// The moments the form's times mean, or why they cannot be saved. `kept` has the moments of the
/// times that an edit did not touch.
pub fn form_moments(
    (start, end): (NaiveDateTime, NaiveDateTime),
    zone: &impl TimeZone,
    kept: (Option<DateTime<Utc>>, Option<DateTime<Utc>>),
) -> Result<(DateTime<Utc>, DateTime<Utc>), String> {
    let start = (kept.0)
        .or_else(|| utc_of(zone, start.date(), start.time()))
        .ok_or_else(|| app_base::ui_locale::tr("calls.meeting.err_start"))?;
    let end = (kept.1)
        .or_else(|| utc_of(zone, end.date(), end.time()))
        .ok_or_else(|| app_base::ui_locale::tr("calls.meeting.err_end"))?;
    if end <= start {
        return Err(app_base::ui_locale::tr("calls.meeting.err_order"));
    }
    Ok((start, end))
}

fn timed(
    typed: (NaiveDateTime, NaiveDateTime),
    zone: &impl TimeZone,
    time_zone_name: Option<&str>,
    start: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
) -> Result<EventTimes, String> {
    let (start, end) = form_moments(typed, zone, (start, end))?;
    // The event goes out as wall-clock time in the mailbox zone. When the computer is in
    // another zone, the typed time has to be moved into that zone first, or the meeting
    // lands hours off (#882).
    Ok(EventTimes {
        start,
        end,
        local_start: in_mailbox_zone(time_zone_name, start).unwrap_or(typed.0),
        local_end: in_mailbox_zone(time_zone_name, end).unwrap_or(typed.1),
    })
}

/// The wall-clock time of `moment` in the mailbox zone named `name`.
pub(super) fn in_mailbox_zone(name: Option<&str>, moment: DateTime<Utc>) -> Option<NaiveDateTime> {
    let name = name?;
    teams_core::local_time(name, moment)
        .map(|local| local.naive_local())
        // IANA names and Windows zones the table above does not list.
        .or_else(|| {
            chatsvc::ical::resolve_tzid(name).map(|zone| moment.with_timezone(&zone).naive_local())
        })
}

/// The optional people who are not in the required field too: nobody is invited twice.
pub fn only_optional(mut optional: Vec<Invitee>, required: &[Invitee]) -> Vec<Invitee> {
    optional.retain(|person| !required.iter().any(|other| same_person(person, other)));
    optional
}

pub fn draft_from_form(
    values: FormValues,
    zone: &impl TimeZone,
    time_zone_name: Option<String>,
) -> Result<MeetingDraft, String> {
    draft_with_times(values, zone, time_zone_name, None, None)
}

/// `start` and `end` replace what the form's times would give.
pub(super) fn draft_with_times(
    values: FormValues,
    zone: &impl TimeZone,
    time_zone_name: Option<String>,
    start: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
) -> Result<MeetingDraft, String> {
    let subject = values.subject.trim();
    if subject.is_empty() {
        return Err(app_base::ui_locale::tr("calls.meeting.err_title"));
    }
    let date = values
        .date
        .ok_or_else(|| app_base::ui_locale::tr("calls.meeting.err_date"))?;
    let end_date = values.end_date.unwrap_or(date);
    if end_date < date {
        return Err(app_base::ui_locale::tr("calls.meeting.err_order"));
    }
    let times = if values.options.all_day {
        let times = all_day_times(date, end_date);
        EventTimes {
            start: start.unwrap_or(times.start),
            end: end.unwrap_or(times.end),
            ..times
        }
    } else {
        let typed = (date.and_time(values.start), end_date.and_time(values.end));
        timed(typed, zone, time_zone_name.as_deref(), start, end)?
    };
    if values
        .options
        .repeat_until
        .is_some_and(|until| until < date)
    {
        return Err(app_base::ui_locale::tr("calls.meeting.err_repeat_until"));
    }
    let optional_people = only_optional(values.optional_people, &values.people);
    Ok(MeetingDraft {
        subject: subject.to_owned(),
        start: times.start,
        end: times.end,
        local_start: times.local_start,
        local_end: times.local_end,
        day_shift: (times.local_start.date() - date).num_days(),
        time_zone_name,
        repeat: values.repeat,
        details: values.details.trim().to_owned(),
        show_as: values.show_as,
        people: values.people,
        optional_people,
        rooms: values.rooms,
        location: values
            .location
            .map(|place| place.trim().to_owned())
            .filter(|place| !place.is_empty()),
        options: values.options,
        meeting_options: OptionPicks::default(),
    })
}

pub fn attendee_for(invitee: &Invitee, looked_up: Option<String>) -> Result<Attendee, String> {
    let address = invitee.mail.clone().or(looked_up).ok_or_else(|| {
        app_base::ui_locale::tr_with(
            "calls.meeting.err_no_email",
            &[("name", invitee.name.as_str())],
        )
    })?;
    Ok(Attendee {
        name: invitee.name.clone(),
        address,
    })
}

/// Keeps every address once, and nobody as optional who is required too. Only the looked-up
/// addresses tell that a person picked by name and one typed as an address are the same.
pub fn invite_once(required: &mut Vec<Attendee>, optional: &mut Vec<Attendee>) {
    let mut seen = HashSet::new();
    for people in [required, optional] {
        people.retain(|person| seen.insert(person.address.to_ascii_lowercase()));
    }
}

pub fn response_for(reply: Reply) -> ResponseType {
    match reply {
        Reply::Accept => ResponseType::Accepted,
        Reply::Tentative => ResponseType::Tentative,
        Reply::Decline => ResponseType::Declined,
    }
}

/// Teams offers Forward on meetings you were invited to; an organizer adds people instead.
pub fn can_forward(event: &CalendarEvent) -> bool {
    event.source == chatsvc::CalendarSource::Outlook
        && event.response != ResponseType::Organizer
        && !event.cancelled
}

pub fn forward_target(event: &CalendarEvent, series: bool) -> (String, Option<String>) {
    match event.series_master_id.as_ref().filter(|_| series) {
        Some(master) => (master.clone(), None),
        None => (event.object_id.clone(), event.ical_uid.clone()),
    }
}

fn demo_event(draft: &MeetingDraft, serial: u64) -> CalendarEvent {
    CalendarEvent {
        object_id: format!("demo-new-{serial}"),
        subject: draft.subject.clone(),
        start: draft.start,
        end: draft.end,
        all_day: draft.options.all_day,
        cancelled: false,
        online: draft.options.teams_meeting,
        join_url: draft
            .options
            .teams_meeting
            .then(|| demo_join_url("demo-new")),
        thread_id: None,
        organizer_name: Some(app_base::ui_locale::tr("common.you")),
        organizer_address: None,
        ical_uid: None,
        show_as: draft.show_as,
        location: draft
            .rooms
            .iter()
            .map(|room| room.name.clone())
            .chain(draft.location.clone())
            .reduce(|line, place| format!("{line}; {place}")),
        dial_in: None,
        response: ResponseType::Organizer,
        categories: draft.options.categories.clone(),
        ..Default::default()
    }
}

impl AppState {
    pub fn load_own_time_zone(&mut self, cx: &mut Context<Self>) {
        if self.own_time_zone.is_some() || self.own_time_zone_requested || self.own_email.is_empty()
        {
            return;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            return;
        };
        self.own_time_zone_requested = true;
        let mail = self.own_email.clone();
        let looked_up = runtime::spawn(async move { launcher.time_zone_name(&mail).await });
        cx.spawn(async move |this, cx| {
            let time_zone_name = looked_up.await.ok().flatten();
            this.update(cx, |state, cx| {
                state.own_time_zone_requested = time_zone_name.is_some();
                state.own_time_zone = time_zone_name;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn create_meeting(
        &mut self,
        draft: MeetingDraft,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<(), String>> {
        let (sender, receiver) = oneshot::channel();
        if self.mode.demo {
            let event = demo_event(&draft, self.demo_meetings.len() as u64 + 1);
            self.demo_meetings.push(event);
            self.refresh_calendar(cx);
            let _ = sender.send(Ok(()));
            return receiver;
        }
        let accounts = store::load_calendar_accounts(&self.store);
        let (teams_account, store) = (self.account.clone(), self.store.clone());
        let log = self.diagnostics.clone();
        self.spawn_calendar_write(
            "calls.meeting.err_read_only",
            move |launcher| async move {
                super::meeting_create::create_across_targets(
                    launcher,
                    draft,
                    accounts,
                    teams_account,
                    store,
                    log,
                )
                .await
                .map(|created| created.warning)
            },
            cx,
        )
    }

    /// Runs a calendar write for a signed-in, writable account (`read_only_key` names the locale
    /// message for read-only mode) and reloads the calendar after it. `write` may answer with a
    /// warning to show.
    pub(super) fn spawn_calendar_write<Write, Done>(
        &mut self,
        read_only_key: &str,
        write: Write,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<(), String>>
    where
        Write: FnOnce(Arc<CallLauncher>) -> Done,
        Done: Future<Output = Result<Option<String>, String>> + Send + 'static,
    {
        let (sender, receiver) = oneshot::channel();
        if self.mode.read_only {
            let _ = sender.send(Err(app_base::ui_locale::tr(read_only_key)));
            return receiver;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            let _ = sender.send(Err(app_base::ui_locale::tr("calls.notice.not_connected")));
            return receiver;
        };
        let written = runtime::spawn(write(launcher));
        cx.spawn(async move |this, cx| {
            let outcome = written
                .await
                .unwrap_or_else(|_| Err(app_base::ui_locale::tr("calls.meeting.err_cancelled")));
            // Also after an error: a write can go through although its answer got lost.
            this.update(cx, |state, cx| {
                state.refresh_calendar(cx);
                if let Ok(Some(warning)) = &outcome {
                    state.raise_notice(warning.clone(), None, cx);
                }
            })
            .ok();
            let _ = sender.send(outcome.map(|_| ()));
        })
        .detach();
        receiver
    }

    pub fn forward_event(
        &mut self,
        event: &CalendarEvent,
        series: bool,
        people: Vec<Invitee>,
        comment: String,
    ) -> oneshot::Receiver<Result<(), String>> {
        let (sender, receiver) = oneshot::channel();
        if self.mode.demo {
            let _ = sender.send(Ok(()));
            return receiver;
        }
        if self.mode.read_only {
            let _ = sender.send(Err(app_base::ui_locale::tr(
                "calendar.forward.err_read_only",
            )));
            return receiver;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            let _ = sender.send(Err(app_base::ui_locale::tr("calls.notice.not_connected")));
            return receiver;
        };
        let (event_id, ical_uid) = forward_target(event, series);
        runtime::spawn(async move {
            let outcome = launcher
                .forward_event(&event_id, ical_uid.as_deref(), &people, &comment)
                .await;
            let _ = sender.send(outcome);
        });
        receiver
    }

    /// The service sends no names for the people in the options.
    pub fn with_option_names(
        &self,
        mut options: calling::MeetingOptions,
    ) -> calling::MeetingOptions {
        if let Some(people) = &mut options.co_organizers {
            let names = self
                .store
                .display_names(&people.object_ids())
                .unwrap_or_default();
            people.name_people(|user_id| names.get(user_id).cloned());
        }
        if let Some(interpreters) = &mut options.interpreters {
            let names = self
                .store
                .display_names(&interpreters.object_ids())
                .unwrap_or_default();
            interpreters.name_people(|user_id| names.get(user_id).cloned());
        }
        options
    }

    pub fn event_meeting_options(
        &self,
        target: calling::MeetingTarget,
        changes: Vec<calling::OptionWrite>,
    ) -> oneshot::Receiver<Result<calling::MeetingOptions, String>> {
        let (sender, receiver) = oneshot::channel();
        if self.mode.demo {
            let _ = sender.send(Ok(super::demo::demo_options()));
            return receiver;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            let _ = sender.send(Err(app_base::ui_locale::tr("calls.notice.not_connected")));
            return receiver;
        };
        runtime::spawn(async move {
            let _ = sender.send(launcher.meeting_options(&target, &changes).await);
        });
        receiver
    }
}

/// The meeting whose options the user may change: an own one with a Teams link.
pub fn options_target(event: &CalendarEvent) -> Option<calling::MeetingTarget> {
    if event.response != ResponseType::Organizer || event.cancelled || !event.online {
        return None;
    }
    calling::breakout::target_from_join_url(event.join_url.as_deref()?)
}

#[cfg(test)]
mod tests {
    use chrono::{FixedOffset, Weekday};

    use super::*;

    fn utc(hour: u32, minute: u32, second: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 13, hour, minute, second)
            .unwrap()
    }

    #[test]
    fn only_an_own_online_meeting_has_options() {
        let own = CalendarEvent {
            response: ResponseType::Organizer,
            online: true,
            join_url: Some(
                "https://teams.microsoft.com/l/meetup-join/19%3ameeting_a%40thread.v2/0?context=%7b%22Tid%22%3a%22tenant%22%2c%22Oid%22%3a%22me%22%7d"
                    .to_owned(),
            ),
            ..Default::default()
        };
        let target = options_target(&own).unwrap();
        assert_eq!(target.thread_id, "19:meeting_a@thread.v2");
        assert_eq!(
            (&*target.tenant_id, &*target.organizer_id),
            ("tenant", "me")
        );
        for other in [
            CalendarEvent {
                response: ResponseType::Accepted,
                ..own.clone()
            },
            CalendarEvent {
                cancelled: true,
                ..own.clone()
            },
            CalendarEvent {
                join_url: None,
                ..own.clone()
            },
        ] {
            assert_eq!(options_target(&other), None);
        }
    }

    fn plus_two() -> FixedOffset {
        FixedOffset::east_opt(2 * 3600).unwrap()
    }

    fn time(hour: u32, minute: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(hour, minute, 0).unwrap()
    }

    fn day() -> Option<NaiveDate> {
        NaiveDate::from_ymd_opt(2026, 10, 14)
    }

    fn invitee(name: &str, mail: Option<&str>) -> Invitee {
        Invitee {
            user_id: format!("id-{name}"),
            name: name.to_owned(),
            mail: mail.map(str::to_owned),
        }
    }

    #[test]
    fn the_default_window_starts_at_the_next_half_hour_and_lasts_thirty_minutes() {
        let (start, end) = default_window(utc(8, 12, 40), &plus_two());
        assert_eq!(start.to_string(), "2026-10-13 10:30:00");
        assert_eq!(end.to_string(), "2026-10-13 11:00:00");
        let (start, _) = default_window(utc(8, 40, 0), &plus_two());
        assert_eq!(start.to_string(), "2026-10-13 11:00:00");
    }

    #[test]
    fn a_time_on_the_half_hour_moves_to_the_following_one() {
        let (start, _) = default_window(utc(8, 30, 0), &plus_two());
        assert_eq!(start.to_string(), "2026-10-13 11:00:00");
        let (start, _) = default_window(utc(8, 0, 0), &plus_two());
        assert_eq!(start.to_string(), "2026-10-13 10:30:00");
    }

    #[test]
    fn the_late_evening_default_rolls_into_the_next_day() {
        let (start, end) = default_window(utc(21, 45, 0), &plus_two());
        assert_eq!(start.to_string(), "2026-10-14 00:00:00");
        assert_eq!(end.to_string(), "2026-10-14 00:30:00");
    }

    #[test]
    fn a_default_window_to_midnight_can_be_sent() {
        for minute in [0, 10, 29] {
            let (start, end) = default_window(utc(21, minute, 0), &plus_two());
            assert_eq!(start.to_string(), "2026-10-13 23:30:00");
            assert_eq!(end.to_string(), "2026-10-13 23:59:00");
            assert!(form_window(start, end, &plus_two()).is_some());
        }
    }

    #[test]
    fn the_form_turns_local_times_into_utc() {
        let draft = draft_from_form(
            FormValues {
                subject: " Planning ".into(),
                date: day(),
                start: time(11, 0),
                end_date: None,
                end: time(11, 30),
                repeat: Repeat::weekly_on([Weekday::Wed]),
                details: "  Agenda  ".into(),
                show_as: ShowAs::OutOfOffice,
                people: Vec::new(),
                optional_people: Vec::new(),
                rooms: Vec::new(),
                location: None,
                options: EventOptions::default(),
            },
            &plus_two(),
            Some("W. Europe Standard Time".into()),
        )
        .unwrap();
        assert_eq!(draft.subject, "Planning");
        assert_eq!(draft.details, "Agenda");
        assert_eq!(
            draft.start,
            Utc.with_ymd_and_hms(2026, 10, 14, 9, 0, 0).unwrap()
        );
        assert_eq!(
            draft.end,
            Utc.with_ymd_and_hms(2026, 10, 14, 9, 30, 0).unwrap()
        );
        assert_eq!(draft.repeat, Repeat::weekly_on([Weekday::Wed]));
        assert_eq!(draft.show_as, ShowAs::OutOfOffice);
        assert_eq!(demo_event(&draft, 1).show_as, ShowAs::OutOfOffice);
        assert_eq!(draft.local_start.to_string(), "2026-10-14 11:00:00");
        assert_eq!(draft.local_end.to_string(), "2026-10-14 11:30:00");
        assert_eq!(
            draft.time_zone_name.as_deref(),
            Some("W. Europe Standard Time")
        );
    }

    #[test]
    fn the_form_carries_rooms_and_a_trimmed_location() {
        let build = |location: &str| {
            let values = FormValues {
                subject: "Planning".into(),
                date: day(),
                start: time(11, 0),
                end_date: None,
                end: time(11, 30),
                repeat: Repeat::Never,
                details: String::new(),
                show_as: ShowAs::Busy,
                people: Vec::new(),
                optional_people: Vec::new(),
                rooms: vec![MeetingRoom {
                    name: "Room 1".into(),
                    address: "room1@example.invalid".into(),
                    ..Default::default()
                }],
                location: Some(location.into()),
                options: EventOptions::default(),
            };
            draft_from_form(values, &plus_two(), None).unwrap()
        };
        let draft = build(" Lobby ");
        assert_eq!(draft.rooms[0].address, "room1@example.invalid");
        assert_eq!(draft.location.as_deref(), Some("Lobby"));
        assert_eq!(
            demo_event(&draft, 1).location.as_deref(),
            Some("Room 1; Lobby")
        );
        assert_eq!(build("  ").location, None);
    }

    #[test]
    fn an_all_day_event_keeps_its_date_whatever_the_zones_and_the_times() {
        let person = |name: &str| invitee(name, Some(&format!("{name}@example.invalid")));
        let draft = draft_from_form(
            FormValues {
                subject: "Offsite".into(),
                date: day(),
                start: time(11, 0),
                end_date: None,
                end: time(9, 0),
                repeat: Repeat::weekly_on([
                    Weekday::Mon,
                    Weekday::Tue,
                    Weekday::Wed,
                    Weekday::Thu,
                    Weekday::Fri,
                ]),
                details: String::new(),
                show_as: ShowAs::Busy,
                people: vec![person("mara")],
                optional_people: vec![person("mara"), person("jonas")],
                rooms: Vec::new(),
                location: None,
                options: EventOptions {
                    all_day: true,
                    teams_meeting: false,
                    ..Default::default()
                },
            },
            &FixedOffset::west_opt(7 * 3600).unwrap(),
            Some("W. Europe Standard Time".into()),
        )
        .unwrap();
        assert_eq!(draft.start.to_string(), "2026-10-14 00:00:00 UTC");
        assert_eq!(draft.end.to_string(), "2026-10-15 00:00:00 UTC");
        assert_eq!(draft.local_start.to_string(), "2026-10-14 00:00:00");
        assert_eq!(draft.local_end.to_string(), "2026-10-15 00:00:00");
        assert_eq!(draft.day_shift, 0);
        // Somebody who is required already is not invited a second time.
        assert_eq!(draft.optional_people, [person("jonas")]);
        let shown = demo_event(&draft, 1);
        assert!(shown.all_day && !shown.online && shown.join_url.is_none());
    }

    #[test]
    fn an_event_over_several_days_ends_on_the_last_one() {
        let on = |day| NaiveDate::from_ymd_opt(2026, 10, day);
        let draft = |last, all_day| {
            let values = FormValues {
                subject: "Offsite".into(),
                date: on(13),
                start: time(22, 0),
                end_date: on(last),
                end: time(1, 0),
                repeat: Repeat::Never,
                details: String::new(),
                show_as: ShowAs::Busy,
                people: Vec::new(),
                optional_people: Vec::new(),
                rooms: Vec::new(),
                location: None,
                options: EventOptions {
                    all_day,
                    ..EventOptions::default()
                },
            };
            draft_from_form(values, &plus_two(), None)
        };
        let night = draft(14, false).unwrap();
        assert_eq!((night.start, night.end), (utc(20, 0, 0), utc(23, 0, 0)));
        assert_eq!(night.local_end.to_string(), "2026-10-14 01:00:00");
        let days = draft(15, true).unwrap();
        assert_eq!(days.local_start.to_string(), "2026-10-13 00:00:00");
        assert_eq!(days.local_end.to_string(), "2026-10-16 00:00:00");
        assert!(draft(13, false).is_err(), "ends before it starts");
        assert!(draft(12, true).is_err());
    }

    #[test]
    fn the_day_window_is_the_day_of_the_zone() {
        let (start, end) = days_window(day().unwrap(), day().unwrap(), &plus_two()).unwrap();
        assert_eq!(start.to_string(), "2026-10-13 22:00:00 UTC");
        assert_eq!(end.to_string(), "2026-10-14 22:00:00 UTC");
    }

    #[test]
    fn an_all_day_window_is_the_day_of_the_mailbox() {
        let winter = NaiveDate::from_ymd_opt(2026, 12, 23).unwrap();
        let window = |date, zone| {
            all_day_window(date, date, zone, &Utc)
                .map(|(start, end)| (start.to_string(), end.to_string()))
        };
        let day = |start: &str, end: &str| Some((start.to_owned(), end.to_owned()));
        assert_eq!(
            window(winter, Some("Pacific Standard Time")),
            day("2026-12-23 08:00:00 UTC", "2026-12-24 08:00:00 UTC")
        );
        // Only the table of Windows zones knows this one. The clocks change on this day.
        assert_eq!(
            window(
                NaiveDate::from_ymd_opt(2026, 10, 4).unwrap(),
                Some("Cen. Australia Standard Time")
            ),
            day("2026-10-03 14:30:00 UTC", "2026-10-04 13:30:00 UTC")
        );
        for computer in [None, Some("Customized Time Zone")] {
            assert_eq!(
                window(winter, computer),
                day("2026-12-23 00:00:00 UTC", "2026-12-24 00:00:00 UTC")
            );
        }
        assert_eq!(window(winter, Some("Somewhere Standard Time")), None);
    }

    #[test]
    fn a_window_that_ends_before_it_starts_is_none() {
        let date = day().unwrap();
        assert!(
            form_window(
                date.and_time(time(11, 0)),
                date.and_time(time(11, 0)),
                &plus_two()
            )
            .is_none()
        );
        let (start, _) = form_window(
            date.and_time(time(11, 0)),
            date.and_time(time(12, 0)),
            &plus_two(),
        )
        .unwrap();
        assert_eq!(start, Utc.with_ymd_and_hms(2026, 10, 14, 9, 0, 0).unwrap());
    }

    #[test]
    fn a_computer_in_another_zone_than_the_mailbox_keeps_the_typed_moment() {
        let pacific = FixedOffset::west_opt(7 * 3600).unwrap();
        let draft = draft_from_form(
            FormValues {
                subject: "Planning".into(),
                date: day(),
                start: time(11, 0),
                end_date: None,
                end: time(11, 30),
                repeat: Repeat::Never,
                details: String::new(),
                show_as: ShowAs::Busy,
                people: Vec::new(),
                optional_people: Vec::new(),
                rooms: Vec::new(),
                location: None,
                options: EventOptions::default(),
            },
            &pacific,
            Some("W. Europe Standard Time".into()),
        )
        .unwrap();
        assert_eq!(
            draft.start,
            Utc.with_ymd_and_hms(2026, 10, 14, 18, 0, 0).unwrap()
        );
        // 18:00 UTC is 20:00 in Berlin summer time, the wall-clock time sent with that zone.
        assert_eq!(draft.local_start.to_string(), "2026-10-14 20:00:00");
        assert_eq!(draft.local_end.to_string(), "2026-10-14 20:30:00");
    }

    #[test]
    fn a_weekly_meeting_from_another_zone_repeats_on_the_mailbox_day() {
        let pacific = FixedOffset::west_opt(7 * 3600).unwrap();
        let draft = draft_from_form(
            FormValues {
                subject: "Planning".into(),
                date: day(),
                start: time(20, 0),
                end_date: None,
                end: time(20, 30),
                repeat: Repeat::weekly_on([Weekday::Wed]),
                details: String::new(),
                show_as: ShowAs::Busy,
                people: Vec::new(),
                optional_people: Vec::new(),
                rooms: Vec::new(),
                location: None,
                options: EventOptions::default(),
            },
            &pacific,
            Some("W. Europe Standard Time".into()),
        )
        .unwrap();
        let body = chatsvc::new_event_body(&chatsvc::NewEvent {
            subject: draft.subject,
            start: draft.start,
            end: draft.end,
            local_start: draft.local_start,
            local_end: draft.local_end,
            time_zone_name: draft.time_zone_name,
            day_shift: draft.day_shift,
            attendees: Vec::new(),
            optional_attendees: Vec::new(),
            repeat: draft.repeat,
            details: draft.details,
            show_as: draft.show_as,
            rooms: Vec::new(),
            location: None,
            options: EventOptions::default(),
        });
        // Wednesday 20:00 in Pacific time is Thursday 05:00 in Berlin.
        assert_eq!(body["start"]["dateTime"], "2026-10-15T05:00:00");
        assert_eq!(body["start"]["timeZone"], "W. Europe Standard Time");
        assert_eq!(body["recurrence"]["range"]["startDate"], "2026-10-15");
        assert_eq!(
            body["recurrence"]["pattern"]["daysOfWeek"],
            serde_json::json!(["thursday"])
        );
    }

    #[test]
    fn a_weekday_meeting_keeps_the_typed_weekdays_when_the_mailbox_date_is_ahead() {
        let pacific = FixedOffset::west_opt(7 * 3600).unwrap();
        let draft = draft_from_form(
            FormValues {
                subject: "Standup".into(),
                date: NaiveDate::from_ymd_opt(2026, 10, 16),
                start: time(20, 0),
                end_date: None,
                end: time(20, 15),
                repeat: Repeat::weekly_on([
                    Weekday::Mon,
                    Weekday::Tue,
                    Weekday::Wed,
                    Weekday::Thu,
                    Weekday::Fri,
                ]),
                details: String::new(),
                show_as: ShowAs::Busy,
                people: Vec::new(),
                optional_people: Vec::new(),
                rooms: Vec::new(),
                location: None,
                options: EventOptions::default(),
            },
            &pacific,
            Some("W. Europe Standard Time".into()),
        )
        .unwrap();
        assert_eq!(draft.day_shift, 1);
        let body = chatsvc::new_event_body(&chatsvc::NewEvent {
            subject: draft.subject,
            start: draft.start,
            end: draft.end,
            local_start: draft.local_start,
            local_end: draft.local_end,
            time_zone_name: draft.time_zone_name,
            day_shift: draft.day_shift,
            attendees: Vec::new(),
            optional_attendees: Vec::new(),
            repeat: draft.repeat,
            details: draft.details,
            show_as: draft.show_as,
            rooms: Vec::new(),
            location: None,
            options: EventOptions::default(),
        });
        // Friday 20:00 in Pacific time is Saturday 05:00 in Berlin: Monday to Friday there
        // are Tuesday to Saturday in Berlin.
        assert_eq!(body["start"]["dateTime"], "2026-10-17T05:00:00");
        assert_eq!(
            body["recurrence"]["pattern"]["daysOfWeek"],
            serde_json::json!(["tuesday", "wednesday", "thursday", "friday", "saturday"])
        );
    }

    #[test]
    fn an_iana_mailbox_zone_is_converted_too() {
        let pacific = FixedOffset::west_opt(7 * 3600).unwrap();
        let draft = draft_from_form(
            FormValues {
                subject: "Planning".into(),
                date: day(),
                start: time(11, 0),
                end_date: None,
                end: time(11, 30),
                repeat: Repeat::weekly_on([Weekday::Wed]),
                details: String::new(),
                show_as: ShowAs::Busy,
                people: Vec::new(),
                optional_people: Vec::new(),
                rooms: Vec::new(),
                location: None,
                options: EventOptions::default(),
            },
            &pacific,
            Some("Europe/Berlin".into()),
        )
        .unwrap();
        assert_eq!(draft.local_start.to_string(), "2026-10-14 20:00:00");
        assert_eq!(draft.day_shift, 0);
    }

    #[test]
    fn an_unknown_mailbox_zone_keeps_the_typed_wall_clock_time() {
        let draft = draft_from_form(
            FormValues {
                subject: "Planning".into(),
                date: day(),
                start: time(11, 0),
                end_date: None,
                end: time(11, 30),
                repeat: Repeat::Never,
                details: String::new(),
                show_as: ShowAs::Busy,
                people: Vec::new(),
                optional_people: Vec::new(),
                rooms: Vec::new(),
                location: None,
                options: EventOptions::default(),
            },
            &plus_two(),
            Some("Somewhere Standard Time".into()),
        )
        .unwrap();
        assert_eq!(draft.local_start.to_string(), "2026-10-14 11:00:00");
    }

    #[test]
    fn the_form_rejects_a_missing_title_date_or_backwards_times() {
        let build = |subject: &str, date, start, end| {
            let values = FormValues {
                subject: subject.into(),
                date,
                start,
                end_date: None,
                end,
                repeat: Repeat::Never,
                details: String::new(),
                show_as: ShowAs::Busy,
                people: Vec::new(),
                optional_people: Vec::new(),
                rooms: Vec::new(),
                location: None,
                options: EventOptions::default(),
            };
            draft_from_form(values, &plus_two(), None)
        };
        assert_eq!(
            build(" ", day(), time(9, 0), time(10, 0)).unwrap_err(),
            "Add a title."
        );
        assert_eq!(
            build("x", None, time(9, 0), time(10, 0)).unwrap_err(),
            "Pick a date."
        );
        assert_eq!(
            build("x", day(), time(10, 0), time(10, 0)).unwrap_err(),
            "The end must be after the start."
        );
        assert!(build("x", day(), time(11, 0), time(10, 0)).is_err());
    }

    #[test]
    fn an_invitee_uses_the_known_address_before_a_looked_up_one() {
        let known = invitee("Mara", Some("mara@example.invalid"));
        let attendee = attendee_for(&known, Some("other@example.invalid".into())).unwrap();
        assert_eq!(attendee.address, "mara@example.invalid");
        let unknown = invitee("Jonas", None);
        let attendee = attendee_for(&unknown, Some("jonas@example.invalid".into())).unwrap();
        assert_eq!(attendee.address, "jonas@example.invalid");
        assert_eq!(attendee.name, "Jonas");
    }

    #[test]
    fn everybody_is_invited_once_and_required_wins() {
        let people = |addresses: &[&str]| -> Vec<Attendee> {
            let person = |address: &&str| Attendee {
                name: address.to_string(),
                address: address.to_string(),
            };
            addresses.iter().map(person).collect()
        };
        let mut required = people(&["mara@example.invalid", "MARA@example.invalid"]);
        let mut optional = people(&[
            "Mara@example.invalid",
            "jonas@example.invalid",
            "Jonas@example.invalid",
        ]);
        invite_once(&mut required, &mut optional);
        assert_eq!(required, people(&["mara@example.invalid"]));
        assert_eq!(optional, people(&["jonas@example.invalid"]));
    }

    #[test]
    fn an_invitee_without_any_address_is_an_error_naming_the_person() {
        let error = attendee_for(&invitee("Jonas", None), None).unwrap_err();
        assert_eq!(error, "No email address found for Jonas.");
    }

    #[test]
    fn replies_map_to_the_shown_response() {
        assert_eq!(response_for(Reply::Accept), ResponseType::Accepted);
        assert_eq!(response_for(Reply::Tentative), ResponseType::Tentative);
        assert_eq!(response_for(Reply::Decline), ResponseType::Declined);
    }

    #[test]
    fn only_an_invited_outlook_meeting_can_be_forwarded() {
        let invited = CalendarEvent {
            object_id: "occurrence".into(),
            response: ResponseType::Accepted,
            ..Default::default()
        };
        assert!(can_forward(&invited));
        assert!(!can_forward(&CalendarEvent {
            response: ResponseType::Organizer,
            ..invited.clone()
        }));
        assert!(!can_forward(&CalendarEvent {
            cancelled: true,
            ..invited.clone()
        }));
        assert!(!can_forward(&CalendarEvent {
            source: chatsvc::CalendarSource::Google,
            ..invited
        }));
    }

    #[test]
    fn a_series_is_forwarded_through_its_master() {
        let event = CalendarEvent {
            object_id: "occurrence".into(),
            ical_uid: Some("uid".into()),
            series: true,
            series_master_id: Some("master".into()),
            ..Default::default()
        };
        assert_eq!(
            forward_target(&event, false),
            ("occurrence".to_owned(), Some("uid".to_owned()))
        );
        assert_eq!(forward_target(&event, true), ("master".to_owned(), None));
    }
}
