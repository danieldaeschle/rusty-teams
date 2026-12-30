//! What an invited person can do with a meeting besides answering it: change their own copy
//! (Show as, reminder, categories) and propose another time.

use chatsvc::{CalendarEvent, EventChange, ProposedTime, Reply};
use chrono::{DateTime, Local, NaiveDate, NaiveTime, TimeZone, Utc};
use gpui_kit::Context;
use tokio::sync::oneshot;

use crate::CalendarState;
use crate::call::can_edit;
use crate::call::schedule::{can_forward, response_for, utc_of};
use crate::runtime;

/// Own meetings are left out: a change to the organizer's event can reach the guests. The same
/// meetings Teams offers Forward on.
pub fn can_change_own_copy(event: &CalendarEvent) -> bool {
    can_forward(event)
}

/// Unknown `allow_time_proposals` hides it until the details are read. Its form has one date, so
/// all-day meetings and those that cross midnight are left out, and so are meetings already over.
pub fn can_propose_time(event: &CalendarEvent, zone: &impl TimeZone, now: DateTime<Utc>) -> bool {
    can_change_own_copy(event)
        && event.allow_time_proposals == Some(true)
        && !event.all_day
        && event.end > now
        && on_one_day(event, zone)
}

fn on_one_day(event: &CalendarEvent, zone: &impl TimeZone) -> bool {
    let day = |moment: DateTime<Utc>| moment.with_timezone(zone).date_naive();
    day(event.start) == day(event.end)
}

pub fn proposed_time(
    date: Option<NaiveDate>,
    start: NaiveTime,
    end: NaiveTime,
    zone: &impl TimeZone,
) -> Result<ProposedTime, String> {
    let error = |key: &str| app_base::ui_locale::tr(key);
    let date = date.ok_or_else(|| error("calls.meeting.err_date"))?;
    let start = utc_of(zone, date, start).ok_or_else(|| error("calls.meeting.err_start"))?;
    let end = utc_of(zone, date, end).ok_or_else(|| error("calls.meeting.err_end"))?;
    if end <= start {
        return Err(error("calls.meeting.err_order"));
    }
    Ok(ProposedTime { start, end })
}

/// `names` with `name` added at the end, or taken out when it is there.
pub fn toggled_category(names: &[String], name: &str) -> Vec<String> {
    let mut toggled: Vec<String> = names.iter().filter(|old| *old != name).cloned().collect();
    if toggled.len() == names.len() {
        toggled.push(name.to_owned());
    }
    toggled
}

/// Moving the whole series changes its time of day only, so it keeps its day and length.
pub fn can_move_series(event: &CalendarEvent, start: DateTime<Utc>, end: DateTime<Utc>) -> bool {
    let day = |moment: DateTime<Utc>| moment.with_timezone(&Local).date_naive();
    event.series_master_id.is_some()
        && day(event.start) == day(start)
        && end - start == event.end - event.start
}

/// An occurrence at `start`'s time of day on its own date, in the zone the event was written in: there
/// the series keeps its time across clock changes. Outlook also writes "UTC" for events of other
/// zones, so then the computer's zone is the better guess.
fn series_times(
    zone: Option<&str>,
    occurrence: (DateTime<Utc>, DateTime<Utc>),
    start: DateTime<Utc>,
) -> (DateTime<Utc>, DateTime<Utc>) {
    fn in_zone(
        zone: &impl TimeZone,
        (from, to): (DateTime<Utc>, DateTime<Utc>),
        start: DateTime<Utc>,
    ) -> (DateTime<Utc>, DateTime<Utc>) {
        let date = from.with_timezone(zone).date_naive();
        let new = utc_of(zone, date, start.with_timezone(zone).time()).unwrap_or(from);
        (new, new + (to - from))
    }
    let written_in = zone
        .filter(|zone| !zone.eq_ignore_ascii_case("utc"))
        .and_then(chatsvc::ical::resolve_tzid);
    match written_in {
        Some(zone) => in_zone(&zone, occurrence, start),
        None => in_zone(&Local, occurrence, start),
    }
}

/// The iCalUId of an occurrence is the one of its series, so looking it up would find the series.
pub(crate) fn lookup_uid(event: &CalendarEvent) -> Option<String> {
    let occurrence = event.series || event.series_master_id.is_some();
    event.ical_uid.clone().filter(|_| !occurrence)
}

impl CalendarState {
    pub(crate) fn edit_calendar_event(
        &mut self,
        event_id: &str,
        edit: impl Fn(&mut CalendarEvent),
        cx: &mut Context<Self>,
    ) {
        let week = &mut self.calendar_week;
        week.events
            .iter_mut()
            .chain(week.source_events.iter_mut())
            .chain(week.restored_events.iter_mut())
            .filter(|event| event.object_id == event_id)
            .for_each(&edit);
        self.save_calendar_cache();
        self.update_app(cx, |state, cx| state.edit_agenda_event(event_id, &edit, cx));
        self.report_grid(cx);
        cx.notify();
    }

    fn calendar_change_ended(&mut self, event_id: &str) {
        self.calendar_changes_in_flight.remove(event_id);
        *self
            .calendar_changes_ended
            .entry(event_id.to_owned())
            .or_default() += 1;
    }

    pub(crate) fn calendar_changes_ended(&self, event_id: &str) -> u64 {
        self.calendar_changes_ended
            .get(event_id)
            .copied()
            .unwrap_or(0)
    }

    /// Shows the change at once and takes it back when Outlook refuses it.
    pub fn change_calendar_event(
        &mut self,
        event: &CalendarEvent,
        change: EventChange,
        cx: &mut Context<Self>,
    ) {
        if self.mode.read_only {
            self.raise_notice(
                app_base::ui_locale::tr("calendar.actions.err_read_only"),
                cx,
            );
            return;
        }
        let launcher = self.launcher(cx);
        if launcher.is_none() && !self.mode.demo {
            self.raise_notice(app_base::ui_locale::tr("calls.notice.not_connected"), cx);
            return;
        }
        let event_id = event.object_id.clone();
        // A second change waits for the first: crossing answers would undo the newer one.
        if !self.calendar_changes_in_flight.insert(event_id.clone()) {
            return;
        }
        let (old_show_as, old_reminder, old_categories) =
            (event.show_as, event.reminder, event.categories.clone());
        self.edit_calendar_event(&event_id, |event| change.apply(event), cx);
        let Some(launcher) = launcher else {
            self.calendar_change_ended(&event_id);
            return;
        };
        let ical_uid = lookup_uid(event);
        let saved = runtime::spawn({
            let (event_id, change) = (event_id.clone(), change.clone());
            async move {
                launcher
                    .change_calendar_event(&event_id, ical_uid.as_deref(), &change)
                    .await
            }
        });
        cx.spawn(async move |this, cx| {
            let outcome = saved.await.unwrap_or_else(|error| Err(error.to_string()));
            this.update(cx, |state, cx| {
                state.calendar_change_ended(&event_id);
                let Err(error) = outcome else {
                    // Details read while the change was on its way may have put the old value back.
                    state.edit_calendar_event(&event_id, |event| change.apply(event), cx);
                    state.refresh_calendar(cx);
                    return;
                };
                state
                    .diagnostics
                    .record(format!("calendar: event not changed: {error}"));
                state.edit_calendar_event(
                    &event_id,
                    |event| match &change {
                        EventChange::ShowAs(_) => event.show_as = old_show_as,
                        EventChange::Reminder(_) => event.reminder = old_reminder,
                        EventChange::Categories(_) => event.categories = old_categories.clone(),
                    },
                    cx,
                );
                state.raise_notice(app_base::ui_locale::tr("calendar.actions.err_failed"), cx);
            })
            .ok();
        })
        .detach();
    }

    /// Only the user's own calendars, and the meetings Edit is offered on: the move is an edit.
    /// The grid moves a block within one day, so a meeting over midnight stays where it is.
    pub fn can_move_event(&self, event: &CalendarEvent) -> bool {
        !self.mode.read_only
            && can_edit(event)
            // All-day times are dates, ending at the next midnight; their bars move whole days.
            && (event.all_day || on_one_day(event, &Local))
            // A move still on its way would drop a second one without a word. The series counts
            // too: another week can have loaded other occurrences of it meanwhile.
            && ![Some(&event.object_id), event.series_master_id.as_ref()]
                .into_iter()
                .flatten()
                .any(|id| self.calendar_changes_in_flight.contains(id))
            && self.calendar_week.events.contains(event)
    }

    /// Shows the meeting from `start` to `end` at once, and takes it back when Outlook refuses.
    /// `series` moves every loaded occurrence to `start`'s time of day and keeps its length.
    pub fn move_calendar_event(
        &mut self,
        event: &CalendarEvent,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        series: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let master = event.series_master_id.clone().filter(|_| series);
        let mut before = vec![(event.object_id.clone(), event.start, event.end)];
        if master.is_some() {
            let agenda = &app.read(cx).calendar_events;
            for other in self.calendar_week.events.iter().chain(agenda) {
                if other.series_master_id == master
                    && other.source == event.source
                    && !before.iter().any(|(id, ..)| *id == other.object_id)
                {
                    before.push((other.object_id.clone(), other.start, other.end));
                }
            }
        }
        // As for the other changes: one at a time per event, so answers cannot cross.
        let locked: Vec<String> = before
            .iter()
            .map(|(id, ..)| id.clone())
            .chain(master.clone())
            .collect();
        if locked
            .iter()
            .any(|id| self.calendar_changes_in_flight.contains(id))
        {
            return;
        }
        self.calendar_changes_in_flight.extend(locked.clone());
        let zone = event.time_zone.as_deref();
        let after: Vec<_> = before
            .iter()
            .map(|(id, from, to)| {
                let (from, to) = match master {
                    Some(_) => series_times(zone, (*from, *to), start),
                    None => (start, end),
                };
                (id.clone(), from, to)
            })
            .collect();
        for (id, from, to) in &after {
            self.set_event_times(id, *from, *to, cx);
        }
        let saved = app.update(cx, |app, cx| match master {
            Some(master) => app.move_series(master, event.start, start, cx),
            None => app.move_meeting(event, start, end, cx),
        });
        cx.spawn(async move |this, cx| {
            let outcome = saved.await.unwrap_or_else(|error| Err(error.to_string()));
            this.update(cx, |state, cx| {
                for id in &locked {
                    state.calendar_change_ended(id);
                }
                if let Err(error) = outcome {
                    state
                        .diagnostics
                        .record(format!("calendar: event not moved: {error}"));
                    for (id, from, to) in &before {
                        state.set_event_times(id, *from, *to, cx);
                    }
                    state.raise_notice(app_base::ui_locale::tr("calendar.actions.err_failed"), cx);
                } else {
                    // A load that ran while the move was on its way may have put the old time back.
                    for (id, from, to) in &after {
                        state.set_event_times(id, *from, *to, cx);
                    }
                    state.refresh_calendar(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn set_event_times(
        &mut self,
        event_id: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        cx: &mut Context<Self>,
    ) {
        self.edit_calendar_event(
            event_id,
            |event| (event.start, event.end) = (start, end),
            cx,
        );
    }

    /// Answers with `reply` (Tentative or Decline) and a new time for the organizer to look at.
    pub fn propose_new_time(
        &mut self,
        event: &CalendarEvent,
        reply: Reply,
        time: ProposedTime,
        comment: String,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<(), String>> {
        let (sender, receiver) = oneshot::channel();
        if self.mode.read_only {
            let _ = sender.send(Err(app_base::ui_locale::tr(
                "calendar.actions.err_read_only",
            )));
            return receiver;
        }
        let event_id = event.object_id.clone();
        let answered = move |state: &mut CalendarState, cx: &mut Context<CalendarState>| {
            state.edit_calendar_event(&event_id, |event| event.response = response_for(reply), cx);
        };
        if self.mode.demo {
            answered(self, cx);
            let _ = sender.send(Ok(()));
            return receiver;
        }
        let Some(launcher) = self.launcher(cx) else {
            let _ = sender.send(Err(app_base::ui_locale::tr("calls.notice.not_connected")));
            return receiver;
        };
        let (event_id, ical_uid) = (event.object_id.clone(), lookup_uid(event));
        let sent = runtime::spawn(async move {
            launcher
                .propose_new_time(&event_id, ical_uid.as_deref(), reply, time, &comment)
                .await
        });
        cx.spawn(async move |this, cx| {
            let outcome = sent.await.unwrap_or_else(|error| Err(error.to_string()));
            if outcome.is_ok() {
                this.update(cx, |state, cx| {
                    answered(state, cx);
                    state.refresh_calendar(cx);
                })
                .ok();
            }
            let _ = sender.send(outcome);
        })
        .detach();
        receiver
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chatsvc::{CalendarSource, ResponseType};
    use chrono::FixedOffset;
    use gpui_kit::{Entity, TestAppContext};
    use store::Store;

    use super::*;
    use crate::app_state::{AppState, Mode};
    use crate::test_support::calendar_with;

    fn own_occurrence(id: &str, day: u32) -> CalendarEvent {
        let start = Utc.with_ymd_and_hms(2026, 10, day, 12, 0, 0).unwrap();
        CalendarEvent {
            object_id: id.into(),
            series: true,
            series_master_id: Some("master".into()),
            start,
            end: start + chrono::Duration::hours(1),
            response: ResponseType::Organizer,
            ..Default::default()
        }
    }

    fn loaded(
        events: &[CalendarEvent],
        mode: Mode,
        cx: &mut TestAppContext,
    ) -> (Entity<AppState>, Entity<CalendarState>) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (app, calendar) = calendar_with(store, mode, cx);
        app.update(cx, |state, _| state.calendar_events = events.to_vec());
        calendar.update(cx, |state, _| state.calendar_week.events = events.to_vec());
        (app, calendar)
    }

    fn starts(calendar: &Entity<CalendarState>, cx: &mut TestAppContext) -> Vec<DateTime<Utc>> {
        calendar.read_with(cx, |state, _| {
            state.calendar_week.events.iter().map(|e| e.start).collect()
        })
    }

    #[gpui_kit::test]
    fn only_my_own_meetings_can_be_dragged(cx: &mut TestAppContext) {
        let mine = own_occurrence("mine", 14);
        let theirs = CalendarEvent {
            response: ResponseType::Accepted,
            ..own_occurrence("theirs", 14)
        };
        let days_long = CalendarEvent {
            object_id: "days-long".into(),
            end: mine.end + chrono::Duration::days(2),
            ..mine.clone()
        };
        let all_day = CalendarEvent {
            object_id: "all-day".into(),
            all_day: true,
            ..days_long.clone()
        };
        let events = [
            mine.clone(),
            theirs.clone(),
            days_long.clone(),
            all_day.clone(),
        ];
        let (_app, calendar) = loaded(&events, Mode::default(), cx);
        calendar.read_with(cx, |state, _| {
            assert!(state.can_move_event(&mine));
            assert!(state.can_move_event(&all_day), "all-day bars move by days");
            assert!(crate::call::can_edit(&days_long));
            assert!(!state.can_move_event(&days_long), "the grid has one day");
            assert!(!state.can_move_event(&theirs));
            // A colleague's calendar is not in the user's own list.
            assert!(!state.can_move_event(&own_occurrence("colleague", 14)));
        });
        calendar.update(cx, |state, _| {
            state.calendar_changes_in_flight.insert("mine".into());
            assert!(!state.can_move_event(&mine));
        });
    }

    #[test]
    fn the_entire_series_is_offered_only_on_the_same_day() {
        let event = own_occurrence("monday", 14);
        let later = event.start + chrono::Duration::minutes(30);
        let hour = chrono::Duration::hours(1);
        assert!(can_move_series(&event, later, later + hour));
        let next_day = later + chrono::Duration::days(1);
        assert!(!can_move_series(&event, next_day, next_day + hour));
        assert!(!can_move_series(&event, event.start, event.end + hour));
        let lone = CalendarEvent {
            series_master_id: None,
            ..event
        };
        assert!(!can_move_series(&lone, later, later + hour));
    }

    #[test]
    fn a_series_keeps_its_time_in_its_own_zone_across_a_clock_change() {
        let utc = |month, day, hour| Utc.with_ymd_and_hms(2026, month, day, hour, 0, 0).unwrap();
        // 10:00 in Berlin, before and after the clocks went forward; dragged to 11:00.
        let dropped = utc(3, 30, 9);
        let berlin = Some("W. Europe Standard Time");
        let sunday_before = (utc(3, 28, 9), utc(3, 28, 10));
        assert_eq!(
            series_times(berlin, sunday_before, dropped),
            (utc(3, 28, 10), utc(3, 28, 11))
        );
        let monday_after = (utc(3, 30, 8), utc(3, 30, 9));
        assert_eq!(series_times(berlin, monday_after, dropped).0, dropped);
    }

    #[gpui_kit::test]
    fn a_second_move_of_a_series_waits_for_the_first(cx: &mut TestAppContext) {
        let (monday, next_week) = (own_occurrence("monday", 14), own_occurrence("later", 21));
        let (_app, calendar) = loaded(&[monday.clone()], Mode::default(), cx);
        calendar.update(cx, |state, cx| {
            let to = monday.start + chrono::Duration::hours(1);
            state.move_calendar_event(&monday, to, to + (monday.end - monday.start), true, cx);
            state.calendar_week.events = vec![next_week.clone()];
            assert!(!state.can_move_event(&next_week));
        });
        cx.run_until_parked();
        calendar.read_with(cx, |state, _| assert!(state.can_move_event(&next_week)));
    }

    #[gpui_kit::test]
    fn a_move_shows_at_once(cx: &mut TestAppContext) {
        let events = [own_occurrence("monday", 14), own_occurrence("tuesday", 15)];
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let hour = chrono::Duration::hours(1);
        let (_app, calendar) = loaded(&events, mode, cx);
        calendar.update(cx, |state, cx| {
            state.move_calendar_event(
                &events[0],
                events[0].start + hour,
                events[0].end + hour,
                true,
                cx,
            )
        });
        // Read before the demo's refresh makes its events again.
        assert_eq!(
            starts(&calendar, cx),
            [events[0].start + hour, events[1].start + hour]
        );
    }

    #[gpui_kit::test]
    fn a_new_end_is_shown_and_saved(cx: &mut TestAppContext) {
        let events = [own_occurrence("monday", 14)];
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let (app, calendar) = loaded(&events, mode, cx);
        let (start, end) = (
            events[0].start,
            events[0].start + chrono::Duration::hours(2),
        );
        calendar.update(cx, |state, cx| {
            state.move_calendar_event(&events[0], start, end, false, cx);
            assert_eq!(state.calendar_week.events[0].end, end);
        });
        // What the demo's refresh applies to the events it makes again.
        let mut refreshed = events.clone();
        app.read_with(cx, |state, _| state.apply_demo_edits(&mut refreshed));
        assert_eq!((refreshed[0].start, refreshed[0].end), (start, end));
    }

    #[gpui_kit::test]
    fn a_series_move_gives_every_occurrence_the_same_time(cx: &mut TestAppContext) {
        let hour = chrono::Duration::hours(1);
        let mut moved_alone = own_occurrence("tuesday", 15);
        moved_alone.start += hour * 5;
        moved_alone.end += hour * 5;
        let events = [own_occurrence("monday", 14), moved_alone];
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let (_app, calendar) = loaded(&events, mode, cx);
        let to = events[1].start + hour;
        calendar.update(cx, |state, cx| {
            state.move_calendar_event(&events[1], to, to + hour, true, cx)
        });
        let local = |moment: DateTime<Utc>| moment.with_timezone(&Local);
        let moved = starts(&calendar, cx);
        assert_eq!(moved[1], to);
        assert_eq!(local(moved[0]).time(), local(to).time());
        assert_eq!(
            local(moved[0]).date_naive(),
            local(events[0].start).date_naive()
        );
    }

    #[gpui_kit::test]
    fn a_refused_move_goes_back(cx: &mut TestAppContext) {
        let events = [own_occurrence("monday", 14), own_occurrence("tuesday", 15)];
        for series in [false, true] {
            // Not connected, so the request fails.
            let (app, calendar) = loaded(&events, Mode::default(), cx);
            let to = events[0].start + chrono::Duration::hours(1);
            calendar.update(cx, |state, cx| {
                state.move_calendar_event(
                    &events[0],
                    to,
                    to + chrono::Duration::hours(1),
                    series,
                    cx,
                );
                assert_eq!(state.calendar_week.events[0].start, to);
                assert_eq!(state.calendar_week.events[1] != events[1], series);
            });
            cx.run_until_parked();
            assert_eq!(starts(&calendar, cx), [events[0].start, events[1].start]);
            assert!(app.read_with(cx, |state, _| state.notice.is_some()));
        }
    }

    fn invited() -> CalendarEvent {
        let start = Utc.with_ymd_and_hms(2026, 10, 14, 9, 0, 0).unwrap();
        CalendarEvent {
            object_id: "event".into(),
            start,
            end: start + chrono::Duration::hours(1),
            response: ResponseType::NotResponded,
            allow_time_proposals: Some(true),
            ..Default::default()
        }
    }

    #[test]
    fn only_an_invited_outlook_meeting_has_the_actions() {
        assert!(can_change_own_copy(&invited()));
        for event in [
            CalendarEvent {
                response: ResponseType::Organizer,
                ..invited()
            },
            CalendarEvent {
                source: CalendarSource::Google,
                ..invited()
            },
            CalendarEvent {
                cancelled: true,
                ..invited()
            },
        ] {
            assert!(!can_change_own_copy(&event));
            assert!(!can_propose_time(&event, &Utc, event.start));
        }
    }

    #[test]
    fn a_new_time_needs_the_organizers_leave_and_a_single_day() {
        let before = invited().start - chrono::Duration::days(1);
        assert!(can_propose_time(&invited(), &Utc, before));
        assert!(!can_propose_time(&invited(), &Utc, invited().end));
        for allow_time_proposals in [None, Some(false)] {
            assert!(!can_propose_time(
                &CalendarEvent {
                    allow_time_proposals,
                    ..invited()
                },
                &Utc,
                before
            ));
        }
        // 09:00-10:00 UTC crosses midnight fourteen and a half hours further east.
        let east = FixedOffset::east_opt(14 * 3600 + 1800).unwrap();
        assert!(!can_propose_time(&invited(), &east, before));
        assert!(!can_propose_time(
            &CalendarEvent {
                all_day: true,
                ..invited()
            },
            &Utc,
            before
        ));
    }

    #[test]
    fn the_proposed_time_is_read_in_the_users_zone() {
        let zone = FixedOffset::east_opt(2 * 3600).unwrap();
        let date = NaiveDate::from_ymd_opt(2026, 10, 14);
        let time = |hour| NaiveTime::from_hms_opt(hour, 0, 0).unwrap();
        assert_eq!(
            proposed_time(date, time(11), time(12), &zone),
            Ok(ProposedTime {
                start: Utc.with_ymd_and_hms(2026, 10, 14, 9, 0, 0).unwrap(),
                end: Utc.with_ymd_and_hms(2026, 10, 14, 10, 0, 0).unwrap(),
            })
        );
        assert!(proposed_time(date, time(12), time(12), &zone).is_err());
        assert!(proposed_time(None, time(11), time(12), &zone).is_err());
    }

    #[test]
    fn a_category_toggles_and_the_others_stay() {
        let names = ["Blue".to_owned(), "Green".to_owned()];
        assert_eq!(toggled_category(&names, "Blue"), ["Green"]);
        assert_eq!(toggled_category(&names, "Red"), ["Blue", "Green", "Red"]);
    }

    #[test]
    fn an_occurrence_is_not_looked_up_by_the_series_uid() {
        let event = CalendarEvent {
            ical_uid: Some("uid".into()),
            ..invited()
        };
        assert_eq!(lookup_uid(&event).as_deref(), Some("uid"));
        assert_eq!(
            lookup_uid(&CalendarEvent {
                series: true,
                ..event.clone()
            }),
            None
        );
        assert_eq!(
            lookup_uid(&CalendarEvent {
                series_master_id: Some("master".into()),
                ..event
            }),
            None
        );
    }
}
